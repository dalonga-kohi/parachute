//! Local voice I/O: Windows speech recognition (STT) and speech synthesis (TTS).
//!
//! Nothing here sends audio to the model. Recognition uses the Windows recognizer
//! (`Windows.Media.SpeechRecognition`); free-form dictation in Windows depends on the
//! "Online speech recognition" privacy setting, which we detect and explain.
//!
//! All WinRT objects live on one dedicated MTA worker thread; the public methods only
//! post commands to it, so they never block the caller.

use parachute_core::platform::{Voice, VoiceSink};
use parachute_core::types::VoiceEvent;
use parachute_core::Result;
use parking_lot::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::time::Duration;

use windows::core::HSTRING;
use windows::Foundation::{TimeSpan, TypedEventHandler};
use windows::Globalization::Language;
use windows::Media::Core::MediaSource;
use windows::Media::Playback::{MediaPlayer, MediaPlayerAudioCategory};
use windows::Media::SpeechRecognition::{
    SpeechContinuousRecognitionCompletedEventArgs, SpeechContinuousRecognitionResultGeneratedEventArgs,
    SpeechContinuousRecognitionSession, SpeechRecognitionConfidence, SpeechRecognitionHypothesisGeneratedEventArgs,
    ISpeechRecognitionConstraint, SpeechRecognitionResultStatus, SpeechRecognitionScenario, SpeechRecognitionTopicConstraint, SpeechRecognizer,
};
use windows::Media::SpeechSynthesis::{SpeechSynthesizer, VoiceInformation};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};

/// HRESULT returned when the speech privacy policy ("Online speech recognition") was not accepted.
const HR_SPEECH_PRIVACY_POLICY_NOT_ACCEPTED: i32 = 0x80045509u32 as i32;
/// Microphone access denied (Settings › Privacy & security › Microphone).
const HR_ACCESS_DENIED: i32 = 0x80070005u32 as i32;

enum Cmd {
    StartListening,
    StopListening,
    /// Sent by the Completed handler when a session ended while we still want to listen.
    Restart,
    Speak(String),
    StopSpeaking,
}

struct Shared {
    sink: Mutex<Option<VoiceSink>>,
    listening: AtomicBool,
    expressive: AtomicBool,
    speaking: AtomicBool,
    /// Consecutive failed sessions; stops auto-restart loops.
    failures: AtomicU32,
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
}

impl WinVoice {
    /// `language`: BCP-47 tag such as "en-US"; empty = Windows speech language.
    pub fn new(language: &str) -> Self {
        let shared = Arc::new(Shared {
            sink: Mutex::new(None),
            listening: AtomicBool::new(false),
            expressive: AtomicBool::new(true),
            speaking: AtomicBool::new(false),
            failures: AtomicU32::new(0),
        });
        let (tx, rx) = channel();
        let worker_shared = shared.clone();
        let worker_tx = tx.clone();
        let lang = language.trim().to_string();
        std::thread::Builder::new()
            .name("parachute-voice".into())
            .spawn(move || worker(rx, worker_tx, worker_shared, lang))
            .expect("spawn voice thread");
        Self { shared, tx }
    }
}

impl Voice for WinVoice {
    fn set_sink(&self, sink: VoiceSink) {
        *self.shared.sink.lock() = Some(sink);
    }
    fn start_listening(&self) -> Result<()> {
        self.shared.failures.store(0, Ordering::SeqCst);
        self.shared.listening.store(true, Ordering::SeqCst);
        self.tx.send(Cmd::StartListening).map_err(|_| anyhow::anyhow!("voice thread stopped"))
    }
    fn stop_listening(&self) {
        self.shared.listening.store(false, Ordering::SeqCst);
        let _ = self.tx.send(Cmd::StopListening);
    }
    fn is_listening(&self) -> bool {
        self.shared.listening.load(Ordering::SeqCst)
    }
    fn speak(&self, text: &str) -> Result<()> {
        let text = text.trim();
        if text.is_empty() {
            return Ok(());
        }
        self.tx.send(Cmd::Speak(text.to_string())).map_err(|_| anyhow::anyhow!("voice thread stopped"))
    }
    fn set_expressive(&self, enabled: bool) {
        self.shared.expressive.store(enabled, Ordering::SeqCst);
    }
    fn stop_speaking(&self) {
        let _ = self.tx.send(Cmd::StopSpeaking);
    }
}

impl Drop for WinVoice {
    fn drop(&mut self) {
        self.shared.listening.store(false, Ordering::SeqCst);
        let _ = self.tx.send(Cmd::StopListening);
        let _ = self.tx.send(Cmd::StopSpeaking);
    }
}

fn timespan(d: Duration) -> TimeSpan {
    TimeSpan { duration: (d.as_nanos() / 100) as i64 }
}

fn make_language(tag: &str) -> Option<Language> {
    if tag.is_empty() {
        return None;
    }
    let h = HSTRING::from(tag);
    match Language::IsWellFormed(&h) {
        Ok(true) => Language::CreateLanguage(&h).ok(),
        _ => None,
    }
}

/// Human-readable explanation for a recognition failure.
fn explain_hresult(e: &windows::core::Error) -> String {
    let code = e.code().0;
    if code == HR_SPEECH_PRIVACY_POLICY_NOT_ACCEPTED {
        "Voice needs Windows dictation: turn on Settings › Privacy & security › Speech › Online speech recognition.".into()
    } else if code == HR_ACCESS_DENIED {
        "Microphone access is blocked: allow it in Settings › Privacy & security › Microphone (and for desktop apps).".into()
    } else {
        format!("Speech recognition failed: {} (0x{:08X})", e.message(), code as u32)
    }
}

fn explain_status(status: SpeechRecognitionResultStatus) -> Option<String> {
    Some(match status {
        SpeechRecognitionResultStatus::Success
        | SpeechRecognitionResultStatus::TimeoutExceeded
        | SpeechRecognitionResultStatus::UserCanceled
        | SpeechRecognitionResultStatus::PauseLimitExceeded => return None,
        SpeechRecognitionResultStatus::MicrophoneUnavailable => {
            "No microphone available, or access to it is blocked in Windows privacy settings.".into()
        }
        SpeechRecognitionResultStatus::NetworkFailure => {
            "Windows dictation could not reach its speech service (network failure).".into()
        }
        SpeechRecognitionResultStatus::TopicLanguageNotSupported => {
            "Dictation is not available for the selected speech language. Install the language's speech pack in Windows settings.".into()
        }
        SpeechRecognitionResultStatus::AudioQualityFailure => "Microphone audio quality is too poor to recognize speech.".into(),
        other => format!("Speech recognition stopped (status {}).", other.0),
    })
}

struct Recognition {
    recognizer: SpeechRecognizer,
    session: SpeechContinuousRecognitionSession,
}

fn build_recognizer(lang: &str, with_dictation: bool) -> windows::core::Result<SpeechRecognizer> {
    let recognizer = match make_language(lang) {
        Some(l) => SpeechRecognizer::Create(&l)?,
        None => SpeechRecognizer::new()?,
    };
    if with_dictation {
        let constraint = SpeechRecognitionTopicConstraint::Create(SpeechRecognitionScenario::Dictation, &HSTRING::from("dictation"))?;
        recognizer.Constraints()?.Append(&constraint.cast::<ISpeechRecognitionConstraint>()?)?;
    }
    // Finalize utterances quickly; never give up waiting for the user to start speaking.
    let timeouts = recognizer.Timeouts()?;
    let _ = timeouts.SetEndSilenceTimeout(timespan(Duration::from_millis(700)));
    let _ = timeouts.SetInitialSilenceTimeout(timespan(Duration::from_secs(3600)));
    let _ = timeouts.SetBabbleTimeout(timespan(Duration::from_secs(0)));
    Ok(recognizer)
}

use windows::core::Interface;

fn start_recognition(lang: &str, shared: &Arc<Shared>, tx: &Sender<Cmd>) -> std::result::Result<Recognition, String> {
    // Prefer the dictation topic; fall back to the recognizer's default grammar.
    let mut last_err = String::new();
    let mut recognizer = None;
    for with_dictation in [true, false] {
        let r = match build_recognizer(lang, with_dictation) {
            Ok(r) => r,
            Err(e) => {
                last_err = explain_hresult(&e);
                continue;
            }
        };
        match r.CompileConstraintsAsync().and_then(|op| op.join()) {
            Ok(result) => {
                let status = result.Status().unwrap_or(SpeechRecognitionResultStatus::Unknown);
                if status == SpeechRecognitionResultStatus::Success {
                    recognizer = Some(r);
                    break;
                }
                last_err = explain_status(status).unwrap_or_else(|| "Could not prepare speech recognition.".into());
            }
            Err(e) => last_err = explain_hresult(&e),
        }
        let _ = r.Close();
    }
    let recognizer = recognizer.ok_or(last_err)?;

    let session = recognizer.ContinuousRecognitionSession().map_err(|e| explain_hresult(&e))?;
    let _ = session.SetAutoStopSilenceTimeout(timespan(Duration::from_secs(3600)));

    let s = shared.clone();
    recognizer
        .HypothesisGenerated(&TypedEventHandler::<SpeechRecognizer, SpeechRecognitionHypothesisGeneratedEventArgs>::new(
            move |_, args| {
                if let Some(args) = args.as_ref() {
                    if let Ok(text) = args.Hypothesis().and_then(|h| h.Text()) {
                        let text = text.to_string_lossy();
                        if !text.trim().is_empty() && s.listening.load(Ordering::SeqCst) {
                            s.emit(VoiceEvent::Partial(text));
                        }
                    }
                }
                Ok(())
            },
        ))
        .map_err(|e| explain_hresult(&e))?;

    let s = shared.clone();
    session
        .ResultGenerated(&TypedEventHandler::<
            SpeechContinuousRecognitionSession,
            SpeechContinuousRecognitionResultGeneratedEventArgs,
        >::new(move |_, args| {
            if let Some(args) = args.as_ref() {
                if let Ok(result) = args.Result() {
                    let ok_status = result.Status().map(|st| st == SpeechRecognitionResultStatus::Success).unwrap_or(false);
                    let confident = result
                        .Confidence()
                        .map(|c| c != SpeechRecognitionConfidence::Rejected)
                        .unwrap_or(false);
                    if ok_status && confident {
                        if let Ok(text) = result.Text() {
                            let text = text.to_string_lossy();
                            let text = text.trim();
                            if !text.is_empty() {
                                s.failures.store(0, Ordering::SeqCst);
                                s.emit(VoiceEvent::Final(text.to_string()));
                            }
                        }
                    }
                }
            }
            Ok(())
        }))
        .map_err(|e| explain_hresult(&e))?;

    let s = shared.clone();
    let restart_tx = tx.clone();
    session
        .Completed(&TypedEventHandler::<
            SpeechContinuousRecognitionSession,
            SpeechContinuousRecognitionCompletedEventArgs,
        >::new(move |_, args| {
            let status = args.as_ref().and_then(|a| a.Status().ok()).unwrap_or(SpeechRecognitionResultStatus::Unknown);
            if let Some(msg) = explain_status(status) {
                let n = s.failures.fetch_add(1, Ordering::SeqCst) + 1;
                if n >= 3 {
                    s.listening.store(false, Ordering::SeqCst);
                    s.emit(VoiceEvent::Error(msg));
                }
            }
            if s.listening.load(Ordering::SeqCst) {
                let _ = restart_tx.send(Cmd::Restart);
            } else {
                let _ = restart_tx.send(Cmd::StopListening);
            }
            Ok(())
        }))
        .map_err(|e| explain_hresult(&e))?;

    session.StartAsync().and_then(|op| op.join()).map_err(|e| explain_hresult(&e))?;
    Ok(Recognition { recognizer, session })
}

fn stop_recognition(rec: Option<Recognition>) {
    if let Some(rec) = rec {
        let _ = rec.session.StopAsync().and_then(|op| op.join());
        let _ = rec.recognizer.Close();
    }
}

fn pick_voice(lang: &str) -> Option<VoiceInformation> {
    let voices = SpeechSynthesizer::AllVoices().ok()?;
    let wanted = if lang.is_empty() {
        SpeechRecognizer::SystemSpeechLanguage().ok().and_then(|l| l.LanguageTag().ok()).map(|t| t.to_string_lossy())
    } else {
        Some(lang.to_string())
    }?
    .to_ascii_lowercase();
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

fn worker(rx: Receiver<Cmd>, tx: Sender<Cmd>, shared: Arc<Shared>, lang: String) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let mut rec: Option<Recognition> = None;
    let mut tts: Option<Tts> = None;

    while let Ok(cmd) = rx.recv() {
        match cmd {
            Cmd::StartListening | Cmd::Restart => {
                if !shared.listening.load(Ordering::SeqCst) {
                    continue;
                }
                let was_running = rec.is_some();
                stop_recognition(rec.take());
                if matches!(cmd, Cmd::Restart) {
                    // Back off a little after repeated failures to avoid a hot loop.
                    let n = shared.failures.load(Ordering::SeqCst);
                    if n > 0 {
                        std::thread::sleep(Duration::from_millis(250 * n as u64));
                    }
                }
                match start_recognition(&lang, &shared, &tx) {
                    Ok(r) => {
                        rec = Some(r);
                        if !was_running {
                            shared.emit(VoiceEvent::Listening(true));
                        }
                    }
                    Err(msg) => {
                        shared.listening.store(false, Ordering::SeqCst);
                        shared.emit(VoiceEvent::Error(msg));
                        shared.emit(VoiceEvent::Listening(false));
                    }
                }
            }
            Cmd::StopListening => {
                if shared.listening.load(Ordering::SeqCst) {
                    continue; // stale stop from a Completed handler while a new session is wanted
                }
                if rec.is_some() {
                    stop_recognition(rec.take());
                    shared.emit(VoiceEvent::Listening(false));
                }
            }
            Cmd::Speak(text) => {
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
    stop_recognition(rec);
}
