use super::{audio::{Event, Segmenter}, mic::{self, Mic}, model, Shared, VoiceEvent};
use sherpa_onnx::{OfflineRecognizer, OfflineRecognizerConfig, OfflineTransducerModelConfig};
use std::sync::{Arc, atomic::{AtomicBool, Ordering::SeqCst}, mpsc::{self, Receiver, Sender}};
use std::time::{Duration, Instant};

pub enum Control { Start(u32), Finish }

struct Job {
    id: u32,
    pcm: Vec<f32>,
    complete: bool,
    superseded: Arc<AtomicBool>,
}

pub(super) fn recognizer() -> Option<OfflineRecognizer> {
    let path = |name: &str| Some(model::PARAKEET.path(name));
    let mut config = OfflineRecognizerConfig::default();
    config.model_config.transducer = OfflineTransducerModelConfig {
        encoder: path("encoder.int8.onnx"),
        decoder: path("decoder.int8.onnx"),
        joiner: path("joiner.int8.onnx"),
    };
    config.model_config.tokens = path("tokens.txt");
    config.model_config.model_type = Some("nemo_transducer".into());
    config.model_config.num_threads = std::thread::available_parallelism().map_or(4, |n| n.get().clamp(1, 4) as i32);
    OfflineRecognizer::create(&config)
}

/// Load the model, downloading it after the first request to listen if it is missing.
fn prepare(state: &Shared, fetch: &Receiver<()>) -> Option<OfflineRecognizer> {
    while !model::PARAKEET.present() {
        fetch.recv().ok()?;
        while fetch.try_recv().is_ok() {}
        let result = model::PARAKEET.fetch(|percent| {
            state.emit(VoiceEvent::Status(format!("Downloading speech model · {percent}%")));
        });
        if let Err(e) = result {
            state.emit(VoiceEvent::Error(format!("Speech model download failed: {e:#}. Turn the mic on to try again.")));
        }
    }
    let r = recognizer();
    if r.is_none() {
        state.emit(VoiceEvent::Error(format!("Cannot load the speech model in {}.", model::PARAKEET.dir().display())));
    }
    r
}

pub fn start(shared: Arc<Shared>) -> Sender<Control> {
    let (control, rx) = mpsc::channel();
    let (jobs, queue) = mpsc::sync_channel::<Job>(3);
    let (fetch, fetch_rx) = mpsc::channel::<()>();
    let ready = Arc::new(AtomicBool::new(false));
    let state = shared.clone();
    let loaded = ready.clone();
    std::thread::spawn(move || {
        // Embedded in the portable executable too.
        std::hint::black_box(include_str!("../../speech/LICENSE.txt"));
        let Some(recognizer) = prepare(&state, &fetch_rx) else { return };
        loaded.store(true, SeqCst);
        if state.listening.load(SeqCst) {
            state.emit(VoiceEvent::Status("Speech model ready".into()));
        }
        for job in queue {
            let stale = || state.session.load(SeqCst) != job.id || job.superseded.load(SeqCst);
            if stale() { continue; }
            let stream = recognizer.create_stream();
            stream.accept_waveform(16000, &job.pcm);
            recognizer.decode(&stream);
            if stale() { continue; }
            let Some(result) = stream.get_result() else {
                state.emit(VoiceEvent::Error("Speech recognition failed.".into()));
                continue;
            };
            let text = result.text.trim().to_owned();
            if job.complete && !text.is_empty() {
                state.emit(VoiceEvent::Final(text));
            } else {
                state.emit(VoiceEvent::Partial(text));
            }
        }
    });
    std::thread::spawn(move || {
        while let Ok(cmd) = rx.recv() {
            let Control::Start(id) = cmd else { continue };
            if shared.session.load(SeqCst) != id { continue; }
            if !ready.load(SeqCst) {
                let _ = fetch.send(());
            }
            let Some(mut mic) = Mic::open() else {
                shared.listening.store(false, SeqCst);
                shared.emit(VoiceEvent::Error("Cannot open microphone. Check the default input and Windows microphone permissions for desktop apps.".into()));
                shared.emit(VoiceEvent::Listening(false));
                continue;
            };
            shared.emit(VoiceEvent::Listening(true));
            let mut segment = Segmenter::default();
            let mut partial = Arc::new(AtomicBool::new(false));
            let mut dispatch = |event| match event {
                Event::Sound(name) => shared.emit(VoiceEvent::Sound(name.into())),
                Event::Audio(_, true) if !ready.load(SeqCst) => {
                    shared.emit(VoiceEvent::Status("Speech model is still loading".into()));
                }
                Event::Audio(_, false) if !ready.load(SeqCst) => {}
                Event::Audio(pcm, complete) => {
                    partial.store(true, SeqCst);
                    partial = Arc::new(AtomicBool::new(false));
                    let job = Job { id, pcm, complete, superseded: partial.clone() };
                    if jobs.try_send(job).is_err() && complete {
                        shared.emit(VoiceEvent::Error("Speech decoder busy. Please repeat the command.".into()));
                    }
                    if complete { partial = Arc::new(AtomicBool::new(false)); }
                }
            };
            let mut last_frame = Instant::now();
            let mut frame = [0f32; 320];
            loop {
                // Finish is queued before the next Start. Never flush a cancelled session.
                if !matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty)) { break; }
                match mic.read(&mut frame) {
                    mic::Read::Frame => {
                        last_frame = Instant::now();
                        if shared.speaking.load(SeqCst) {
                            segment = Segmenter::default();
                        } else if let Some(event) = segment.push(frame) { dispatch(event); }
                    }
                    mic::Read::Empty if last_frame.elapsed() < Duration::from_secs(2) =>
                        std::thread::sleep(Duration::from_millis(5)),
                    _ => {
                        shared.listening.store(false, SeqCst);
                        shared.emit(VoiceEvent::Error("Microphone disconnected. Check your input device.".into()));
                        segment = Segmenter::default();
                        break;
                    }
                }
            }
            drop(mic);
            if shared.session.load(SeqCst) == id {
                if let Some(event) = segment.finish() { dispatch(event); }
            }
            shared.emit(VoiceEvent::Listening(false));
        }
    });
    control
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Media::SpeechSynthesis::SpeechSynthesizer;
    use windows::Storage::Streams::DataReader;

    fn spoken(text: &str) -> sherpa_onnx::Wave {
        let synth = SpeechSynthesizer::new().unwrap();
        let stream = synth.SynthesizeTextToStreamAsync(&text.into()).unwrap().join().unwrap();
        let size = stream.Size().unwrap() as u32;
        let reader = DataReader::CreateDataReader(&stream).unwrap();
        reader.LoadAsync(size).unwrap().join().unwrap();
        let mut bytes = vec![0u8; size as usize];
        reader.ReadBytes(&mut bytes).unwrap();
        let path = std::env::temp_dir().join(format!("parachute-speech-{}.wav", std::process::id()));
        std::fs::write(&path, bytes).unwrap();
        let wave = sherpa_onnx::Wave::read(path.to_str().unwrap()).unwrap();
        let _ = std::fs::remove_file(path);
        wave
    }

    /// Downloads the real model (~490 MB) into the app's model folder.
    #[test]
    #[ignore]
    fn downloads_the_model_and_transcribes_speech() {
        model::PARAKEET.fetch(|_| {}).unwrap();
        assert!(model::PARAKEET.present());
        let recognizer = recognizer().unwrap();
        let wave = spoken("Open the calculator, then scroll down on YouTube.");
        let started = Instant::now();
        let stream = recognizer.create_stream();
        stream.accept_waveform(wave.sample_rate(), wave.samples());
        recognizer.decode(&stream);
        let text = stream.get_result().unwrap().text.to_lowercase();
        println!("{:?} for {:.1}s: {text}", started.elapsed(), wave.samples().len() as f32 / wave.sample_rate() as f32);
        for word in ["open", "calculator", "scroll down", "youtube"] {
            assert!(text.contains(word), "{text}");
        }
    }
}
