//! Windows platform layer. On other targets this crate only exposes `platform()` returning
//! the null platform, so the workspace builds everywhere.

#[cfg(windows)]
mod capture;
#[cfg(windows)]
mod guard;
#[cfg(windows)]
mod input;
#[cfg(windows)]
mod overlay;
#[cfg(windows)]
mod secrets;
#[cfg(windows)]
mod uia;
#[cfg(windows)]
mod voice;

use parachute_core::config::Settings;
use parachute_core::platform::Platform;
use parachute_core::Result;

/// Call once at process start, before any window is created: per-monitor-v2 DPI awareness
/// (so all coordinates are physical pixels) and COM for the main thread.
pub fn init_process() {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::UI::HiDpi::{
            SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        };
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

/// Build the real Windows platform.
#[cfg(windows)]
pub fn platform(settings: &Settings) -> Result<Platform> {
    use std::sync::Arc;
    guard::set_pointer_tolerance(&settings.pointer_tolerance);
    guard::start();
    let uia = Arc::new(uia::UiaWorker::start()?);
    let input = Arc::new(input::WinInput::new(uia.clone(), settings.cursor_mode));
    Ok(Platform {
        screen: Arc::new(capture::DxgiScreen::start(settings.monitor)?),
        input,
        ui: uia,
        overlay: Arc::new(overlay::WinOverlay::start()?),
        voice: Arc::new(voice::WinVoice::new(&settings.speech_language)),
        secrets: Arc::new(secrets::Dpapi),
    })
}

#[cfg(not(windows))]
pub fn platform(_settings: &Settings) -> Result<Platform> {
    Ok(parachute_core::platform::null::platform())
}

/// Run `f` when the user presses Esc twice within a second (anywhere on the desktop).
pub fn on_double_escape(f: std::sync::Arc<dyn Fn() + Send + Sync>) {
    #[cfg(windows)]
    guard::on_double_escape(f);
    #[cfg(not(windows))]
    let _ = f;
}

/// Parachute's own top-level windows (raw HWND values). Mouse input over them is not the
/// user taking over from the agent.
pub fn set_own_windows(hwnds: Vec<isize>) {
    #[cfg(windows)]
    guard::set_own_windows(hwnds);
    #[cfg(not(windows))]
    let _ = hwnds;
}

/// Fail closed even when desktop initialization fell back to the null platform.
pub fn memory_cipher() -> Result<Box<dyn parachute_core::platform::SecretProtector>> {
    #[cfg(windows)]
    { Ok(Box::new(secrets::Dpapi)) }
    #[cfg(not(windows))]
    { anyhow::bail!("Windows account encryption unavailable") }
}
