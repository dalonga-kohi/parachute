//! Main window placement, tray, capture exclusion, single instance.
//!
//! The window is a rail (always visible) plus a panel that opens beside it. The user can drag
//! it anywhere; its position is kept as an *anchor*, the rail's centre, so opening or closing
//! the panel never moves the rail. The panel opens on whichever side of the rail has more room.
//!
//! With the minimal HUD on, the closed state is a floating blob with a prompt under it instead
//! of the rail: "orb" (blob only) and "hud" (blob + prompt). The HUD has its own anchor, the
//! top centre of the window, so the blob stays put while the prompt grows below it. It starts
//! at the top centre of the screen.

use crate::state::Core;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::TrayIconBuilder;
use tauri::{App, AppHandle, Emitter, Manager, PhysicalPosition, PhysicalSize, WebviewWindow};

/// Logical sizes for each layout. The rail is docked to the right edge of the work area.
fn layout_size(layout: &str) -> (f64, f64) {
    match layout {
        "panel" => (468.0, 420.0),
        "settings" => (468.0, 640.0),
        "orb" => (HUD_ORB, HUD_ORB),
        "hud" => (480.0, 248.0),
        _ => (RAIL_WIDTH, 420.0),
    }
}

/// The floating HUD layouts (blob only, blob + prompt).
pub fn is_hud(layout: &str) -> bool {
    matches!(layout, "orb" | "hud")
}

/// The layout shown while the panel is closed.
pub fn idle_layout(settings: &parachute_core::config::Settings) -> &'static str {
    if settings.minimal_hud { "orb" } else { "rail" }
}

/// Logical size of the blob-only HUD window (the blob plus room for its glow).
const HUD_ORB: f64 = 120.0;
/// Default gap between the top of the work area and the HUD.
const HUD_TOP: f64 = 8.0;

const EDGE_MARGIN: f64 = 12.0;
/// Logical width of the rail column (rail + window padding); the rail is centred in it.
const RAIL_WIDTH: f64 = 72.0;
/// After the last move event, how long to wait before treating a drag as finished.
const DRAG_SETTLE: Duration = Duration::from_millis(150);

/// Which side of the window the rail sits on; the panel opens on the other side.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Dock {
    Left,
    #[default]
    Right,
}

impl Dock {
    pub fn as_str(self) -> &'static str {
        match self {
            Dock::Left => "left",
            Dock::Right => "right",
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
struct Anchor {
    x: i32,
    y: i32,
}

/// Window placement state (managed by Tauri).
#[derive(Default)]
pub struct Placement {
    /// Rail centre in physical virtual-screen px, once the user has dragged the window.
    anchor: Mutex<Option<Anchor>>,
    /// HUD top centre in physical virtual-screen px, once the user has dragged the HUD.
    hud: Mutex<Option<Anchor>>,
    dock: Mutex<Dock>,
    /// Last position we set ourselves; move events reporting it are not user drags.
    placed: Mutex<Option<(i32, i32)>>,
    drag_gen: AtomicU64,
}

impl Placement {
    fn path(hud: bool) -> std::path::PathBuf {
        parachute_core::config::data_dir().join(if hud { "hud.json" } else { "window.json" })
    }
    fn load() -> Self {
        let read = |hud| std::fs::read(Self::path(hud)).ok().and_then(|b| serde_json::from_slice(&b).ok());
        Self { anchor: Mutex::new(read(false)), hud: Mutex::new(read(true)), ..Default::default() }
    }
    fn save(&self, hud: bool) {
        let Some(a) = *(if hud { &self.hud } else { &self.anchor }).lock() else { return };
        let path = Self::path(hud);
        let tmp = path.with_extension("json.tmp");
        let ok = serde_json::to_vec(&a)
            .map_err(anyhow::Error::from)
            .and_then(|b| Ok(std::fs::write(&tmp, b)?))
            .and_then(|_| Ok(std::fs::rename(&tmp, &path)?));
        if let Err(e) = ok {
            tracing::warn!("save window position: {e:#}");
        }
    }
    pub fn dock(&self) -> Dock {
        *self.dock.lock()
    }
}

/// Rectangle in physical px: (x, y, w, h).
type Area = (i32, i32, i32, i32);

/// Where the window goes for a rail anchor, inside the work area `work`.
/// Returns the window's top-left and which side the rail is on.
fn place(anchor: (i32, i32), (pw, ph): (i32, i32), rail_w: i32, work: Area) -> ((i32, i32), Dock) {
    let (wx, wy, ww, wh) = work;
    let half = rail_w / 2;
    // Keep the rail itself fully on screen.
    let cx = anchor.0.clamp(wx + half, (wx + ww - half).max(wx + half));
    let cy = anchor.1.clamp(wy + ph.min(wh) / 2, (wy + wh - ph.min(wh) / 2).max(wy));
    let dock = if cx < wx + ww / 2 { Dock::Left } else { Dock::Right };
    let x = match dock {
        Dock::Right => cx + half - pw,
        Dock::Left => cx - half,
    };
    let x = x.clamp(wx, (wx + ww - pw).max(wx));
    let y = (cy - ph / 2).clamp(wy, (wy + wh - ph).max(wy));
    ((x, y), dock)
}

/// Where the HUD window goes for a top-centre anchor, inside the work area `work`.
fn place_hud(anchor: (i32, i32), (w, h): (i32, i32), work: Area) -> (i32, i32) {
    let (wx, wy, ww, wh) = work;
    let x = (anchor.0 - w / 2).clamp(wx, (wx + ww - w).max(wx));
    let y = anchor.1.clamp(wy, (wy + wh - h).max(wy));
    (x, y)
}

/// Rail centre for a window at `pos` with size `size`, docked on `dock`.
fn anchor_of(pos: (i32, i32), (w, h): (i32, i32), rail_w: i32, dock: Dock) -> (i32, i32) {
    let cx = match dock {
        Dock::Right => pos.0 + w - rail_w / 2,
        Dock::Left => pos.0 + rail_w / 2,
    };
    (cx, pos.1 + h / 2)
}

fn main_window(app: &AppHandle) -> Option<WebviewWindow> {
    app.get_webview_window("main")
}

pub fn setup(app: &App) -> anyhow::Result<()> {
    let handle = app.handle();
    app.manage(Placement::load());
    let win = main_window(handle).ok_or_else(|| anyhow::anyhow!("main window missing"))?;
    exclude_from_capture(&win);
    #[cfg(windows)]
    if let Ok(hwnd) = win.hwnd() {
        parachute_win::set_own_windows(vec![hwnd.0 as isize]);
    }
    let layout = handle.try_state::<Arc<Core>>().map(|c| c.layout.lock().clone()).unwrap_or_else(|| "rail".into());
    apply_layout(handle, &layout)?;
    win.show()?;
    Ok(())
}

/// Work area of the monitor that contains `p`, with its scale factor.
fn monitor_for(win: &WebviewWindow, p: Option<(i32, i32)>) -> anyhow::Result<(Area, f64)> {
    let area = |m: &tauri::Monitor| {
        let w = m.work_area();
        (w.position.x, w.position.y, w.size.width as i32, w.size.height as i32)
    };
    if let Some((x, y)) = p {
        for m in win.available_monitors()? {
            let a = area(&m);
            if x >= a.0 && y >= a.1 && x < a.0 + a.2 && y < a.1 + a.3 {
                return Ok((a, m.scale_factor()));
            }
        }
    }
    let m = win
        .current_monitor()?
        .or(win.primary_monitor()?)
        .ok_or_else(|| anyhow::anyhow!("no monitor"))?;
    Ok((area(&m), m.scale_factor()))
}

/// Resize/reposition the window for a layout. The rail stays where the user put it (by default
/// at the right edge of the work area, vertically centred); the panel opens toward the side
/// with more room.
pub fn apply_layout(app: &AppHandle, layout: &str) -> anyhow::Result<()> {
    if layout != "panel" { stop_live(app); }
    let win = main_window(app).ok_or_else(|| anyhow::anyhow!("main window missing"))?;
    let placement = app.state::<Placement>();
    if is_hud(layout) {
        let anchor = placement.hud.lock().map(|a| (a.x, a.y));
        let (work, scale) = monitor_for(&win, anchor)?;
        let (w, h) = layout_size(layout);
        let (pw, ph) = ((w * scale).round() as i32, (h * scale).round() as i32);
        let default_anchor = (work.0 + work.2 / 2, work.1 + (HUD_TOP * scale).round() as i32);
        let (x, y) = place_hud(anchor.unwrap_or(default_anchor), (pw, ph), work);
        *placement.placed.lock() = Some((x, y));
        // Growing: move first so the blob does not jump right for a frame; shrinking: resize first.
        let growing = win.outer_size().map(|s| (s.width as i32) < pw).unwrap_or(true);
        if growing {
            win.set_position(PhysicalPosition::new(x, y))?;
            win.set_size(PhysicalSize::new(pw as u32, ph as u32))?;
        } else {
            win.set_size(PhysicalSize::new(pw as u32, ph as u32))?;
            win.set_position(PhysicalPosition::new(x, y))?;
        }
        return Ok(());
    }
    let anchor = placement.anchor.lock().map(|a| (a.x, a.y));
    let (work, scale) = monitor_for(&win, anchor)?;
    let (w, h) = layout_size(layout);
    let (pw, ph) = ((w * scale).round() as i32, (h * scale).round() as i32);
    let rail_w = (RAIL_WIDTH * scale).round() as i32;
    let margin = (EDGE_MARGIN * scale).round() as i32;
    let default_anchor = (work.0 + work.2 - margin - rail_w / 2, work.1 + work.3 / 2);
    let ((x, y), dock) = place(anchor.unwrap_or(default_anchor), (pw, ph), rail_w, work);

    *placement.placed.lock() = Some((x, y));
    win.set_size(PhysicalSize::new(pw as u32, ph as u32))?;
    win.set_position(PhysicalPosition::new(x, y))?;
    let changed = {
        let mut d = placement.dock.lock();
        std::mem::replace(&mut *d, dock) != dock
    };
    if changed {
        let _ = app.emit("dock", dock.as_str());
    }
    if matches!(layout, "panel" | "settings") {
        let _ = win.set_focus();
    }
    Ok(())
}

/// The window moved. If the user dragged it, remember the new rail position; once the drag
/// has ended, re-apply the layout (clamps on screen, picks the panel side) and persist it.
pub fn on_moved(app: &AppHandle, pos: PhysicalPosition<i32>) {
    let placement = app.state::<Placement>();
    if *placement.placed.lock() == Some((pos.x, pos.y)) {
        return; // our own set_position
    }
    let Some(win) = main_window(app) else { return };
    let (Ok(size), Ok(scale)) = (win.outer_size(), win.scale_factor()) else { return };
    let current = app.try_state::<Arc<Core>>().map(|c| c.layout.lock().clone()).unwrap_or_else(|| "rail".into());
    let hud = is_hud(&current);
    let (x, y) = if hud {
        (pos.x + size.width as i32 / 2, pos.y)
    } else {
        let rail_w = (RAIL_WIDTH * scale).round() as i32;
        anchor_of((pos.x, pos.y), (size.width as i32, size.height as i32), rail_w, placement.dock())
    };
    let anchor = Anchor { x, y };
    {
        let mut a = (if hud { &placement.hud } else { &placement.anchor }).lock();
        if *a == Some(anchor) {
            return;
        }
        *a = Some(anchor);
    }
    let generation = placement.drag_gen.fetch_add(1, Ordering::SeqCst) + 1;
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        loop {
            tokio::time::sleep(DRAG_SETTLE).await;
            let placement = app.state::<Placement>();
            if placement.drag_gen.load(Ordering::SeqCst) != generation {
                return; // moved again; a newer task finishes the drag
            }
            if !mouse_button_down() {
                break;
            }
        }
        let layout = app.try_state::<Arc<Core>>().map(|c| c.layout.lock().clone()).unwrap_or_else(|| "rail".into());
        let a = app.clone();
        let _ = app.run_on_main_thread(move || {
            if let Err(e) = apply_layout(&a, &layout) {
                tracing::warn!("layout after drag: {e:#}");
            }
            a.state::<Placement>().save(hud);
        });
    });
}

/// True while a mouse button is held (the user is still dragging).
fn mouse_button_down() -> bool {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON, VK_RBUTTON};
        (GetAsyncKeyState(VK_LBUTTON.0 as i32) as u16 & 0x8000) != 0
            || (GetAsyncKeyState(VK_RBUTTON.0 as i32) as u16 & 0x8000) != 0
    }
    #[cfg(not(windows))]
    false
}

/// Show-and-open the panel, or hide when it is already open and focused.
pub fn toggle(app: &AppHandle, core: &Arc<Core>) {
    let Some(win) = main_window(app) else { return };
    let visible = win.is_visible().unwrap_or(false);
    let open = matches!(core.layout.lock().as_str(), "panel" | "settings");
    if visible && open {
        let idle = idle_layout(&core.settings.read());
        set_layout(app, core, idle);
    } else {
        let _ = win.show();
        set_layout(app, core, "panel");
        let _ = win.set_focus();
    }
}

pub(crate) fn set_layout(app: &AppHandle, core: &Arc<Core>, layout: &str) {
    if let Err(e) = apply_layout(app, layout) {
        tracing::warn!("layout: {e:#}");
    }
    *core.layout.lock() = layout.to_string();
    let _ = app.emit("layout", layout);
    if layout == "panel" { core.prewarm(); }
}

/// The wake phrase was heard. With the HUD on, stay in it (and leave focus with the user's
/// app); otherwise open the panel.
pub fn wake(app: &AppHandle, core: &Arc<Core>) {
    if core.settings.read().minimal_hud {
        if let Some(w) = main_window(app) {
            if !w.is_visible().unwrap_or(true) {
                let _ = w.show();
            }
        }
    } else {
        set_layout(app, core, "panel");
        focus_main(app);
    }
}

pub fn focus_main(app: &AppHandle) {
    if let Some(w) = main_window(app) {
        let _ = w.show();
        let _ = w.unminimize();
        let _ = w.set_focus();
    }
}

fn stop_live(app: &AppHandle) {
    if let Some(core) = app.try_state::<Arc<Core>>() {
        if core.live.lock().is_some() { core.stop(); }
    }
}

pub fn hide_main(app: &AppHandle) {
    stop_live(app);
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

#[cfg(test)]
mod tests {
    use super::*;

    const WORK: Area = (0, 0, 1920, 1040);
    const PANEL: (i32, i32) = (468, 420);
    const RAIL: (i32, i32) = (72, 420);

    #[test]
    fn default_anchor_matches_the_old_right_edge_placement() {
        let anchor = (1920 - 12 - 36, 520);
        let ((x, y), dock) = place(anchor, RAIL, 72, WORK);
        assert_eq!((x, y, dock), (1920 - 72 - 12, (1040 - 420) / 2, Dock::Right));
        let ((x, _), _) = place(anchor, PANEL, 72, WORK);
        assert_eq!(x, 1920 - 468 - 12);
    }

    #[test]
    fn rail_stays_put_when_the_panel_opens() {
        for anchor in [(300, 400), (1500, 700)] {
            let ((rx, ry), d1) = place(anchor, RAIL, 72, WORK);
            let ((px, py), d2) = place(anchor, PANEL, 72, WORK);
            assert_eq!(d1, d2);
            assert_eq!(anchor_of((rx, ry), RAIL, 72, d1), anchor_of((px, py), PANEL, 72, d2));
        }
    }

    #[test]
    fn panel_opens_toward_the_roomier_side() {
        let ((x, _), dock) = place((100, 500), PANEL, 72, WORK);
        assert_eq!(dock, Dock::Left);
        assert_eq!(x, 100 - 36);
        let (_, dock) = place((1800, 500), PANEL, 72, WORK);
        assert_eq!(dock, Dock::Right);
    }

    #[test]
    fn off_screen_anchor_is_clamped_into_the_work_area() {
        let ((x, y), _) = place((5000, -300), PANEL, 72, WORK);
        assert!(x >= 0 && x + 468 <= 1920 && y >= 0 && y + 420 <= 1040, "{x},{y}");
        let ((x, y), _) = place((-50, 5000), RAIL, 72, (1920, 0, 1280, 1000));
        assert!(x >= 1920 && y + 420 <= 1000, "{x},{y}");
    }

    #[test]
    fn hud_keeps_its_top_centre_when_the_prompt_opens() {
        let anchor = (960, 8);
        let (ox, oy) = place_hud(anchor, (120, 120), WORK);
        let (hx, hy) = place_hud(anchor, (480, 248), WORK);
        assert_eq!((ox + 60, oy), (hx + 240, hy));
        assert_eq!((ox + 60, oy), anchor);
    }

    #[test]
    fn hud_is_clamped_into_the_work_area() {
        let (x, y) = place_hud((10, -50), (480, 248), WORK);
        assert_eq!((x, y), (0, 0));
        let (x, y) = place_hud((1910, 1030), (480, 248), WORK);
        assert_eq!((x + 480, y + 248), (1920, 1040));
    }

    #[test]
    fn drag_round_trip() {
        let ((x, y), dock) = place((1000, 500), PANEL, 72, WORK);
        assert_eq!(anchor_of((x, y), PANEL, 72, dock), (1000, 500));
    }
}
