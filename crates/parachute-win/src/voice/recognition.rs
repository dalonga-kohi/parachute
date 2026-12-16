use super::{audio::{Event, Segmenter}, Shared, VoiceEvent};
use std::ffi::{c_char, c_void, CString};
use std::sync::{Arc, atomic::{AtomicBool, Ordering::SeqCst}, mpsc::{self, Sender}};
use std::time::{Duration, Instant};

unsafe extern "C" {
    fn mic_open() -> *mut c_void;
    fn mic_read(m: *mut c_void, frame: *mut f32) -> i32;
    fn mic_close(m: *mut c_void);
    fn speech_load(data: *const u8, size: usize) -> *mut c_void;
    fn speech_decode(ctx: *mut c_void, pcm: *const f32, samples: i32,
                     language: *const c_char, out: *mut u8, capacity: i32) -> i32;
    fn whisper_free(ctx: *mut c_void);
}

#[cfg(target_arch = "x86_64")]
pub fn supported() -> bool {
    is_x86_feature_detected!("avx2") && is_x86_feature_detected!("fma")
        && is_x86_feature_detected!("f16c") && is_x86_feature_detected!("bmi2")
}

pub enum Control { Start(u32), Finish }

struct Job {
    id: u32,
    pcm: Vec<f32>,
    complete: bool,
    superseded: Arc<AtomicBool>,
}

pub fn start(shared: Arc<Shared>, language: &str) -> Sender<Control> {
    let (control, rx) = mpsc::channel();
    #[cfg(target_arch = "x86_64")]
    if !supported() { return control; }
    let (jobs, queue) = mpsc::sync_channel::<Job>(3);
    let primary = language.trim().split('-').next().unwrap_or("").to_ascii_lowercase();
    let lang = CString::new(if primary.is_empty() { "auto" } else { &primary })
        .unwrap_or_else(|_| CString::new("auto").unwrap());
    let state = shared.clone();
    std::thread::spawn(move || {
        // Embedded in the portable executable too. No microphone access during warmup.
        std::hint::black_box(include_str!("../../speech/LICENSE.txt"));
        let model = include_bytes!(concat!(env!("OUT_DIR"), "/tiny.bin"));
        let ctx = unsafe { speech_load(model.as_ptr(), model.len()) };
        let mut out = [0u8; 8192];
        for job in queue {
            let stale = || state.session.load(SeqCst) != job.id || job.superseded.load(SeqCst);
            if stale() { continue; }
            let n = if ctx.is_null() { -1 } else {
                unsafe { speech_decode(ctx, job.pcm.as_ptr(), job.pcm.len() as i32,
                                       lang.as_ptr(), out.as_mut_ptr(), out.len() as i32) }
            };
            if stale() { continue; }
            if n < 0 {
                state.emit(VoiceEvent::Error("Whisper failed. Check the speech language in Settings.".into()));
                continue;
            }
            let text = String::from_utf8_lossy(&out[..n as usize]).trim().to_owned();
            if job.complete && !text.is_empty() {
                state.emit(VoiceEvent::Final(text));
            } else {
                state.emit(VoiceEvent::Partial(text));
            }
        }
        if !ctx.is_null() { unsafe { whisper_free(ctx) }; }
    });
    std::thread::spawn(move || {
        while let Ok(cmd) = rx.recv() {
            let Control::Start(id) = cmd else { continue };
            if shared.session.load(SeqCst) != id { continue; }
            let mic = unsafe { mic_open() };
            if mic.is_null() {
                shared.listening.store(false, SeqCst);
                shared.emit(VoiceEvent::Error("Cannot open microphone. Check the default input and Windows microphone permissions for desktop apps.".into()));
                shared.emit(VoiceEvent::Listening(false));
                continue;
            }
            shared.emit(VoiceEvent::Listening(true));
            let mut segment = Segmenter::default();
            let mut partial = Arc::new(AtomicBool::new(false));
            let mut dispatch = |event| match event {
                Event::Sound(name) => shared.emit(VoiceEvent::Sound(name.into())),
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
                match unsafe { mic_read(mic, frame.as_mut_ptr()) } {
                    1 => {
                        last_frame = Instant::now();
                        if shared.speaking.load(SeqCst) {
                            segment = Segmenter::default();
                        } else if let Some(event) = segment.push(frame) { dispatch(event); }
                    }
                    0 if last_frame.elapsed() < Duration::from_secs(2) =>
                        std::thread::sleep(Duration::from_millis(5)),
                    _ => {
                        shared.listening.store(false, SeqCst);
                        shared.emit(VoiceEvent::Error("Microphone disconnected. Check your input device.".into()));
                        segment = Segmenter::default();
                        break;
                    }
                }
            }
            unsafe { mic_close(mic) };
            if shared.session.load(SeqCst) == id {
                if let Some(event) = segment.finish() { dispatch(event); }
            }
            shared.emit(VoiceEvent::Listening(false));
        }
    });
    control
}
