//! Main window placement, tray, capture exclusion, single instance.

use crate::state::Core;
use std::sync::Arc;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::TrayIconBuilder;
use tauri::{App, AppHandle, Emitter, Manager, PhysicalPosition, PhysicalSize, WebviewWindow};

/// Logical sizes for each layout. The rail is docked to the right edge of the work area.
fn layout_size(layout: &str) -> (f64, f64) {
    match layout {
        "panel" => (468.0, 420.0),
        "settings" => (468.0, 640.0),
        _ => (72.0, 420.0),
    }
}

const EDGE_MARGIN: f64 = 12.0;

fn main_window(app: &AppHandle) -> Option<WebviewWindow> {
    app.get_webview_window("main")
}

pub fn setup(app: &App) -> anyhow::Result<()> {
    let handle = app.handle();
    let win = main_window(handle).ok_or_else(|| anyhow::anyhow!("main window missing"))?;
    exclude_from_capture(&win);
    apply_layout(handle, "rail")?;
    win.show()?;
    Ok(())
}

/// Resize/reposition the window for a layout, keeping the rail at the right edge, vertically centered.
pub fn apply_layout(app: &AppHandle, layout: &str) -> anyhow::Result<()> {
    let win = main_window(app).ok_or_else(|| anyhow::anyhow!("main window missing"))?;
    let monitor = win
        .current_monitor()?
        .or(win.primary_monitor()?)
        .ok_or_else(|| anyhow::anyhow!("no monitor"))?;
    let scale = monitor.scale_factor();
    let work = monitor.work_area();
    let (w, h) = layout_size(layout);
    let (pw, ph) = ((w * scale).round() as i32, (h * scale).round() as i32);
    let margin = (EDGE_MARGIN * scale).round() as i32;
    let x = work.position.x + work.size.width as i32 - pw - margin;
    let y = work.position.y + (work.size.height as i32 - ph) / 2;
    win.set_size(PhysicalSize::new(pw as u32, ph as u32))?;
    win.set_position(PhysicalPosition::new(x, y))?;
    if layout != "rail" {
        let _ = win.set_focus();
    }
    Ok(())
}

/// Show-and-open the panel, or hide when it is already open and focused.
pub fn toggle(app: &AppHandle, core: &Arc<Core>) {
    let Some(win) = main_window(app) else { return };
    let visible = win.is_visible().unwrap_or(false);
    let open = core.layout.lock().as_str() != "rail";
    if visible && open {
        set_layout(app, core, "rail");
    } else {
        let _ = win.show();
        set_layout(app, core, "panel");
        let _ = win.set_focus();
    }
}

fn set_layout(app: &AppHandle, core: &Arc<Core>, layout: &str) {
    if let Err(e) = apply_layout(app, layout) {
        tracing::warn!("layout: {e:#}");
    }
    *core.layout.lock() = layout.to_string();
    let _ = app.emit("layout", layout);
}

pub fn focus_main(app: &AppHandle) {
    if let Some(w) = main_window(app) {
        let _ = w.show();
        let _ = w.unminimize();
        let _ = w.set_focus();
    }
}

pub fn hide_main(app: &AppHandle) {
    if let Some(w) = main_window(app) {
        let _ = w.hide();
    }
}

pub fn setup_tray(app: &App) -> anyhow::Result<()> {
    let show = MenuItem::with_id(app, "show", "Show", true, None::<&str>)?;
    let stop = MenuItem::with_id(app, "stop", "Stop", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?;
    let sep = PredefinedMenuItem::separator(app)?;
    let menu = Menu::with_items(app, &[&show, &stop, &sep, &quit])?;
    let mut tray = TrayIconBuilder::with_id("parachute")
        .tooltip("Parachute")
        .menu(&menu)
        .on_menu_event(|app, event| {
            let core = app.try_state::<Arc<Core>>().map(|s| s.inner().clone());
            match event.id().as_ref() {
                "show" => {
                    if let Some(core) = core {
                        focus_main(app);
                        set_layout(app, &core, "panel");
                    }
                }
                "stop" => {
                    if let Some(core) = core {
                        core.stop();
                    }
                }
                "quit" => {
                    if let Some(core) = core {
                        core.stop();
                    }
                    app.exit(0);
                }
                _ => {}
            }
        });
    if let Some(icon) = app.default_window_icon() {
        tray = tray.icon(icon.clone());
    }
    tray.build(app)?;
    Ok(())
}

/// Keep Parachute's own window out of screen captures so the model never sees or targets it.
fn exclude_from_capture(win: &WebviewWindow) {
    #[cfg(windows)]
    {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::{SetWindowDisplayAffinity, WDA_EXCLUDEFROMCAPTURE};
        match win.hwnd() {
            Ok(h) => unsafe {
                let hwnd = HWND(h.0 as *mut core::ffi::c_void);
                if let Err(e) = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE) {
                    tracing::warn!("SetWindowDisplayAffinity: {e}");
                }
            },
            Err(e) => tracing::warn!("hwnd: {e}"),
        }
    }
    #[cfg(not(windows))]
    let _ = win;
}

/// Returns false when another Parachute instance is already running (it is brought forward instead).
#[cfg(windows)]
pub fn acquire_single_instance() -> bool {
    use windows::core::w;
    use windows::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
    use windows::Win32::System::Threading::CreateMutexW;
    use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, SetForegroundWindow, ShowWindow, SW_SHOW};
    unsafe {
        // The handle is intentionally leaked: it lives for the whole process.
        let _handle = CreateMutexW(None, true, w!("Local\\Parachute.SingleInstance"));
        if GetLastError() == ERROR_ALREADY_EXISTS {
            if let Ok(hwnd) = FindWindowW(None, w!("Parachute")) {
                let _ = ShowWindow(hwnd, SW_SHOW);
                let _ = SetForegroundWindow(hwnd);
            }
            return false;
        }
    }
    true
}
