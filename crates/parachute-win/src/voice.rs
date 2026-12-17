//! Offline Parakeet input and spoken replies (Supertonic, else Windows speech) use
//! independent workers.
mod audio;
mod mic;
mod model;
mod natural;
mod recognition;
mod speaker;

use parachute_core::platform::{Voice, VoiceSink};
use parachute_core::types::VoiceEvent;
use parachute_core::Result;
use parking_lot::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use windows::core::HSTRING;
use windows::Foundation::TypedEventHandler;
use windows::Media::Core::MediaSource;
use windows::Media::Playback::{MediaPlayer, MediaPlayerAudioCategory};
use windows::Media::SpeechSynthesis::{SpeechSynthesizer, VoiceInformation};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};

enum Cmd {
    Speak(String, u32),
    StopSpeaking,
}

struct Shared {
    sink: Mutex<Option<VoiceSink>>,
    listening: AtomicBool,
    expressive: AtomicBool,
    speaking: AtomicBool,
    session: AtomicU32,
    /// Bumped by every speak and stop, so a reply still being spoken can tell it is outdated.
    reply: AtomicU32,
}

impl Shared {
    fn emit(&self, ev: VoiceEvent) {
        let sink = self.sink.lock().clone();
        if let Some(sink) = sink {
            sink(ev);
        }
    }
}

pub struct WinVoice {
    shared: Arc<Shared>,
    tx: Sender<Cmd>,
    mic: Sender<recognition::Control>,
}

impl WinVoice {
    /// `language`: BCP-47 tag such as "en-US"; empty = automatic detection.
    pub fn new(language: &str) -> Self {
        let shared = Arc::new(Shared {
            sink: Mutex::new(None),
            listening: AtomicBool::new(false),
            expressive: AtomicBool::new(true),
            speaking: AtomicBool::new(false),
            session: AtomicU32::new(0),
            reply: AtomicU32::new(0),
        });
        let (tx, rx) = channel();
        let worker_shared = shared.clone();
        let mic = recognition::start(shared.clone());
        let lang = language.trim().to_string();
        std::thread::Builder::new()
            .name("parachute-voice".into())
            .spawn(move || worker(rx, worker_shared, lang))
            .expect("spawn voice thread");
        Self { shared, tx, mic }
    }
}

impl Voice for WinVoice {
    fn set_sink(&self, sink: VoiceSink) {
        *self.shared.sink.lock() = Some(sink);
    }
    fn start_listening(&self) -> Result<()> {
        if self.shared.listening.swap(true, Ordering::SeqCst) { return Ok(()); }
        let id = self.shared.session.fetch_add(1, Ordering::SeqCst).wrapping_add(1);
        if self.mic.send(recognition::Control::Start(id)).is_err() {
            self.shared.listening.store(false, Ordering::SeqCst);
            anyhow::bail!("microphone worker stopped");
        }
        Ok(())
    }
    fn stop_listening(&self) {
        self.shared.session.fetch_add(1, Ordering::SeqCst);
        self.finish_listening();
    }
    fn finish_listening(&self) {
        self.shared.listening.store(false, Ordering::SeqCst);
        let _ = self.mic.send(recognition::Control::Finish);
    }
    fn is_listening(&self) -> bool {
        self.shared.listening.load(Ordering::SeqCst)
    }
    fn speak(&self, text: &str) -> Result<()> {
        let text = text.trim();
        if text.is_empty() {
            return Ok(());
        }
        let reply = self.shared.reply.fetch_add(1, Ordering::SeqCst).wrapping_add(1);
        self.tx.send(Cmd::Speak(text.to_string(), reply)).map_err(|_| anyhow::anyhow!("voice thread stopped"))
    }
    fn set_expressive(&self, enabled: bool) {
        self.shared.expressive.store(enabled, Ordering::SeqCst);
    }
    fn stop_speaking(&self) {
        self.shared.reply.fetch_add(1, Ordering::SeqCst);
        let _ = self.tx.send(Cmd::StopSpeaking);
    }
}

impl Drop for WinVoice {
    fn drop(&mut self) {
        self.stop_listening();
        let _ = self.tx.send(Cmd::StopSpeaking);
    }
}

fn pick_voice(lang: &str) -> Option<VoiceInformation> {
    let voices = SpeechSynthesizer::AllVoices().ok()?;
    if lang.is_empty() { return None; }
    let wanted = lang.to_ascii_lowercase();
    let primary = wanted.split('-').next().unwrap_or("").to_string();
    let mut best: Option<(i32, VoiceInformation)> = None;
    for v in voices {
        let tag = v.Language().map(|t| t.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
        let name = v.DisplayName().map(|t| t.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
        let mut score = if tag == wanted {
            10
        } else if tag.split('-').next() == Some(primary.as_str()) {
            5
        } else {
            continue;
        };
        if name.contains("natural") || name.contains("neural") {
            score += 3;
        }
        if best.as_ref().map(|(s, _)| score > *s).unwrap_or(true) {
            best = Some((score, v));
        }
    }
    best.map(|(_, v)| v)
}

struct Tts {
    synth: SpeechSynthesizer,
    player: MediaPlayer,
}

fn make_tts(lang: &str, shared: &Arc<Shared>) -> windows::core::Result<Tts> {
    let synth = SpeechSynthesizer::new()?;
    if let Some(v) = pick_voice(lang) {
        let _ = synth.SetVoice(&v);
    }
    let player = MediaPlayer::new()?;
    let _ = player.SetAudioCategory(MediaPlayerAudioCategory::Speech);
    let _ = player.SetAutoPlay(false);
    let s = shared.clone();
    player.MediaEnded(&TypedEventHandler::<MediaPlayer, windows::core::IInspectable>::new(move |_, _| {
        if s.speaking.swap(false, Ordering::SeqCst) {
            s.emit(VoiceEvent::Speaking(false));
        }
        Ok(())
    }))?;
    let s = shared.clone();
    player.MediaFailed(&TypedEventHandler::new(
        move |_: windows::core::Ref<MediaPlayer>, _: windows::core::Ref<windows::Media::Playback::MediaPlayerFailedEventArgs>| {
            if s.speaking.swap(false, Ordering::SeqCst) {
                s.emit(VoiceEvent::Speaking(false));
            }
            Ok(())
        },
    ))?;
    Ok(Tts { synth, player })
}

fn speak(tts: &Tts, text: &str, shared: &Arc<Shared>) -> windows::core::Result<()> {
    let _ = tts.player.Pause();
    let plain = || tts.synth.SynthesizeTextToStreamAsync(&HSTRING::from(text))?.join();
    let stream = if shared.expressive.load(Ordering::SeqCst) {
        let lang = tts.synth.Voice()?.Language()?.to_string_lossy();
        let mut markup = format!(r#"<speak version="1.0" xmlns="http://www.w3.org/2001/10/synthesis" xml:lang="{lang}">"#);
        for sentence in text.split_inclusive(['.', '!', '?', '\n']) {
            let (pitch, rate) = match sentence.trim_end().chars().last() {
                Some('?') => ("+10%", "-5%"),
                Some('!') => ("+7%", "+6%"),
                _ => ("+0%", "-2%"),
            };
            let safe = sentence.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
            markup.push_str(&format!(r#"<prosody pitch="{pitch}" rate="{rate}">{safe}</prosody>"#));
        }
        markup.push_str("</speak>");
        tts.synth.SynthesizeSsmlToStreamAsync(&HSTRING::from(markup))
            .and_then(|op| op.join()).or_else(|_| plain())?
    } else {
        plain()?
    };
    let content_type = stream.ContentType()?;
    let source = MediaSource::CreateFromStream(&stream, &content_type)?;
    tts.player.SetSource(&source)?;
    tts.player.Play()?;
    if !shared.speaking.swap(true, Ordering::SeqCst) {
        shared.emit(VoiceEvent::Speaking(true));
    }
    Ok(())
}

/// Speak sentence by sentence, the first while the next is synthesized. Returns false when
/// the output device cannot be opened.
fn speak_natural(voice: &natural::Natural, text: &str, language: &str, reply: u32, shared: &Arc<Shared>) -> bool {
    let current = || shared.reply.load(Ordering::SeqCst) == reply;
    let Some(mut speaker) = speaker::Speaker::open(voice.rate) else { return false };
    if !shared.speaking.swap(true, Ordering::SeqCst) {
        shared.emit(VoiceEvent::Speaking(true));
    }
    for sentence in natural::sentences(text) {
        if !current() {
            break;
        }
        match voice.synthesize(sentence, language) {
            Some(samples) => { speaker.play(&samples); }
            None => tracing::warn!("natural voice failed on a sentence"),
        }
    }
    while current() && !speaker.finished() {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    drop(speaker);
    if current() && shared.speaking.swap(false, Ordering::SeqCst) {
        shared.emit(VoiceEvent::Speaking(false));
    }
    true
}

/// Fetch the natural voice in the background; replies use Windows speech until it is ready.
fn fetch_natural(fetching: &Arc<AtomicBool>) {
    if fetching.swap(true, Ordering::SeqCst) {
        return;
    }
    let fetching = fetching.clone();
    std::thread::spawn(move || {
        if let Err(e) = model::SUPERTONIC.fetch(|_| {}) {
            tracing::warn!("natural voice download failed: {e:#}");
        }
        fetching.store(false, Ordering::SeqCst);
    });
}

fn worker(rx: Receiver<Cmd>, shared: Arc<Shared>, lang: String) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let mut tts: Option<Tts> = None;
    let mut natural: Option<natural::Natural> = None;
    let fetching = Arc::new(AtomicBool::new(false));

    while let Ok(cmd) = rx.recv() {
        match cmd {
            Cmd::Speak(text, reply) => {
                if shared.reply.load(Ordering::SeqCst) != reply {
                    continue;
                }
                if natural.is_none() {
                    natural = natural::Natural::load();
                    if natural.is_none() {
                        fetch_natural(&fetching);
                    }
                }
                if let (Some(voice), Some(language)) = (&natural, natural::language(&text, &lang)) {
                    if let Some(t) = &tts {
                        let _ = t.player.Pause();
                    }
                    if speak_natural(voice, &text, language, reply, &shared) {
                        continue;
                    }
                }
                if tts.is_none() {
                    match make_tts(&lang, &shared) {
                        Ok(t) => tts = Some(t),
                        Err(e) => {
                            shared.emit(VoiceEvent::Error(format!("Text-to-speech unavailable: {}", e.message())));
                            continue;
                        }
                    }
                }
                if let Some(t) = &tts {
                    if let Err(e) = speak(t, &text, &shared) {
                        shared.emit(VoiceEvent::Error(format!("Text-to-speech failed: {}", e.message())));
                    }
                }
            }
            Cmd::StopSpeaking => {
                if let Some(t) = &tts {
                    let _ = t.player.Pause();
                }
                if shared.speaking.swap(false, Ordering::SeqCst) {
                    shared.emit(VoiceEvent::Speaking(false));
                }
            }
        }
    }
}
