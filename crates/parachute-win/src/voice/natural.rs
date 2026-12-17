//! Local neural reply voice (Supertonic 3). Windows speech remains the fallback.
use super::model::SUPERTONIC;
use sherpa_onnx::{GenerationConfig, OfflineTts, OfflineTtsConfig, OfflineTtsSupertonicModelConfig};
use std::collections::HashMap;

/// Supertonic language codes keyed by whatlang's ISO 639-3 codes.
const LANGUAGES: [(&str, &str); 31] = [
    ("eng", "en"), ("kor", "ko"), ("jpn", "ja"), ("ara", "ar"), ("bul", "bg"), ("ces", "cs"),
    ("dan", "da"), ("deu", "de"), ("ell", "el"), ("spa", "es"), ("est", "et"), ("fin", "fi"),
    ("fra", "fr"), ("hin", "hi"), ("hrv", "hr"), ("hun", "hu"), ("ind", "id"), ("ita", "it"),
    ("lit", "lt"), ("lav", "lv"), ("nld", "nl"), ("pol", "pl"), ("por", "pt"), ("ron", "ro"),
    ("rus", "ru"), ("slk", "sk"), ("slv", "sl"), ("swe", "sv"), ("tur", "tr"), ("ukr", "uk"),
    ("vie", "vi"),
];

pub struct Natural {
    tts: OfflineTts,
    pub rate: u32,
}

impl Natural {
    pub fn load() -> Option<Self> {
        if !SUPERTONIC.present() {
            return None;
        }
        let path = |name: &str| Some(SUPERTONIC.path(name));
        let mut config = OfflineTtsConfig::default();
        config.model.supertonic = OfflineTtsSupertonicModelConfig {
            duration_predictor: path("duration_predictor.int8.onnx"),
            text_encoder: path("text_encoder.int8.onnx"),
            vector_estimator: path("vector_estimator.int8.onnx"),
            vocoder: path("vocoder.int8.onnx"),
            tts_json: path("tts.json"),
            unicode_indexer: path("unicode_indexer.bin"),
            voice_style: path("voice.bin"),
        };
        config.model.num_threads = std::thread::available_parallelism().map_or(4, |n| n.get().clamp(1, 4) as i32);
        let tts = OfflineTts::create(&config)?;
        let rate = tts.sample_rate() as u32;
        Some(Self { tts, rate })
    }

    pub fn synthesize(&self, sentence: &str, language: &str) -> Option<Vec<f32>> {
        let extra = HashMap::from([("lang".to_string(), serde_json::json!(language))]);
        let options = GenerationConfig { num_steps: 5, extra: Some(extra), ..Default::default() };
        let audio = self.tts.generate_with_config::<fn(&[f32], f32) -> bool>(sentence, &options, None)?;
        Some(audio.samples().to_vec())
    }
}

/// The reply's language when Supertonic can speak it. Short replies are too short to detect,
/// so they follow the reply voice setting, then English.
pub fn language(text: &str, setting: &str) -> Option<&'static str> {
    let supported = |code: &str| LANGUAGES.iter().find(|(_, c)| *c == code).map(|(_, c)| *c);
    let fallback = supported(&setting.trim().split('-').next().unwrap_or("").to_ascii_lowercase()).unwrap_or("en");
    match whatlang::detect(text) {
        Some(info) if info.confidence() >= 0.5 => {
            let code = info.lang().code();
            LANGUAGES.iter().find(|(iso, _)| *iso == code).map(|(_, c)| *c)
        }
        _ => Some(fallback),
    }
}

/// Sentences, so the first one can play while the rest are synthesized.
pub fn sentences(text: &str) -> impl Iterator<Item = &str> {
    text.split_inclusive(['.', '!', '?', '\n']).map(str::trim).filter(|s| s.chars().any(char::is_alphanumeric))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_the_reply_language() {
        assert_eq!(language("Done.", ""), Some("en"));
        assert_eq!(language("Done.", "pl-PL"), Some("pl"));
        assert_eq!(language("Otworzyłem YouTube i włączyłem film, który chciałeś obejrzeć.", ""), Some("pl"));
        assert_eq!(language("Otworzyłem YouTube.", ""), Some("pl"));
        assert_eq!(language("I found three emails from Anna about the trip next week.", "pl-PL"), Some("en"));
        assert_eq!(language("我已经打开了你的电子邮件并找到了三封新邮件。", ""), None);
    }

    /// Downloads both models (~620 MB) and plays a reply on the default output.
    #[test]
    #[ignore]
    fn speaks_a_reply_that_parakeet_understands() {
        super::super::model::PARAKEET.fetch(|_| {}).unwrap();
        SUPERTONIC.fetch(|_| {}).unwrap();
        let voice = Natural::load().unwrap();
        let text = "I found three emails from Anna. The latest one asks if Friday still works for you.";
        let language = language(text, "").unwrap();
        let mut audio = Vec::new();
        let mut speaker = super::super::speaker::Speaker::open(voice.rate).unwrap();
        for sentence in sentences(text) {
            let started = std::time::Instant::now();
            let samples = voice.synthesize(sentence, language).unwrap();
            println!("{:?} for {:.1}s: {sentence}", started.elapsed(), samples.len() as f32 / voice.rate as f32);
            assert!(speaker.play(&samples));
            audio.extend(samples);
        }
        while !speaker.finished() {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let recognizer = super::super::recognition::recognizer().unwrap();
        let stream = recognizer.create_stream();
        stream.accept_waveform(voice.rate as i32, &audio);
        recognizer.decode(&stream);
        let heard = stream.get_result().unwrap().text.to_lowercase();
        println!("heard: {heard}");
        for word in ["three emails", "anna", "friday", "works for you"] {
            assert!(heard.contains(word), "{heard}");
        }
    }

    #[test]
    fn splits_sentences() {
        let parts: Vec<_> = sentences("Done. Opened it!\nNext? ...").collect();
        assert_eq!(parts, ["Done.", "Opened it!", "Next?"]);
    }
}
