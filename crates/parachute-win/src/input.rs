//! Mouse, keyboard, window and element actions via `SendInput` / UI Automation.
//!
//! `CursorMode::Restore` gives the agent its own pointer: a click is injected as one
//! atomic `SendInput` batch `[move→target, down, up, move→user's position]`, so the raw
//! input thread processes the click at the target and puts the real cursor back where
//! the user left it within the same input frame. `MoveMouse` only moves the agent's
//! (overlay) cursor. `CursorMode::Follow` leaves the real cursor at the target.

use crate::uia::{ElementResult, UiaWorker};
use parachute_core::Result;
use parachute_core::platform::InputDriver;
use parachute_core::types::{Action, ActionReport, CursorMode, MouseButton, Point};
use parking_lot::Mutex;
use std::sync::Arc;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{COLORREF, HWND, POINT};
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, GWL_EXSTYLE, GetCursorPos, GetForegroundWindow, GetSystemMetrics, GetWindowLongPtrW,
    GetWindowThreadProcessId, IsIconic, IsWindow, LWA_ALPHA, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN,
    SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SW_RESTORE, SW_SHOWNORMAL, SetForegroundWindow,
    SetLayeredWindowAttributes, SetWindowLongPtrW, ShowWindow, WHEEL_DELTA, WS_EX_LAYERED, WS_EX_TRANSPARENT,
};
use windows::core::{HSTRING, PCWSTR, w};

/// Pause between chunks of typed text so slow apps don't drop characters.
const TYPE_CHUNK: usize = 48;
const TYPE_CHUNK_PAUSE: Duration = Duration::from_millis(2);
const DRAG_STEP_PX: f32 = 24.0;
const DRAG_STEP_PAUSE: Duration = Duration::from_millis(8);
/// How long Parachute's own windows stay click-through after the agent's pointer input, so the
/// raw input thread has hit-tested every injected event before they take clicks again.
const PASS_THROUGH_HOLD: Duration = Duration::from_millis(60);

/// Parachute's HUD, rail and panel are hidden from the model's screenshots, so the model aims
/// at whatever it sees under them (an address bar, a search box). While the agent clicks,
/// scrolls or drags there, those windows let the input through to the app below.
struct PassThrough(Vec<(HWND, isize)>);

impl PassThrough {
    fn at(points: &[Point]) -> Self {
        let mut changed: Vec<(HWND, isize)> = Vec::new();
        for p in points {
            for hwnd in crate::guard::own_windows_at(POINT { x: p.x, y: p.y }) {
                if changed.iter().any(|(h, _)| *h == hwnd) {
                    continue;
                }
                unsafe {
                    let old = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
                    let layered = old & WS_EX_LAYERED.0 as isize != 0;
                    SetWindowLongPtrW(hwnd, GWL_EXSTYLE, old | (WS_EX_LAYERED.0 | WS_EX_TRANSPARENT.0) as isize);
                    if !layered {
                        // A newly layered window is invisible until it has attributes.
                        let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA);
                    }
                    changed.push((hwnd, old));
                }
            }
        }
        Self(changed)
    }
}

impl Drop for PassThrough {
    fn drop(&mut self) {
        if self.0.is_empty() {
            return;
        }
        std::thread::sleep(PASS_THROUGH_HOLD);
        for &(hwnd, old) in &self.0 {
            unsafe {
                SetWindowLongPtrW(hwnd, GWL_EXSTYLE, old);
            }
        }
    }
}

pub struct WinInput {
    uia: Arc<UiaWorker>,
    mode: Mutex<CursorMode>,
    /// Where the agent's own pointer is (used when an action omits a point).
    agent_pos: Mutex<Option<Point>>,
}

impl WinInput {
    pub fn new(uia: Arc<UiaWorker>, mode: CursorMode) -> Self {
        Self { uia, mode: Mutex::new(mode), agent_pos: Mutex::new(None) }
    }

    fn mode(&self) -> CursorMode {
        *self.mode.lock()
    }

    fn resolve(&self, at: Option<Point>) -> Point {
        let p = at.or(*self.agent_pos.lock()).unwrap_or_else(real_cursor);
        *self.agent_pos.lock() = Some(p);
        p
    }

    /// Wrap pointer events with a move to `target` and (Restore mode) a move back.
    fn pointer_batch(&self, target: Point, body: Vec<INPUT>) -> Result<()> {
        let _through = PassThrough::at(&[target]);
        let restore = (self.mode() == CursorMode::Restore).then(real_cursor);
        let mut batch = Vec::with_capacity(body.len() + 2);
        batch.push(mouse_move_abs(target));
        batch.extend(body);
        if let Some(home) = restore {
            batch.push(mouse_move_abs(home));
        }
        send(&batch)
    }

    fn click(&self, at: Option<Point>, button: MouseButton, count: u8) -> Result<String> {
        let p = self.resolve(at);
        let (down, up) = button_flags(button);
        let mut body = Vec::new();
        for _ in 0..count.clamp(1, 3) {
            body.push(mouse_flags(down, 0));
            body.push(mouse_flags(up, 0));
        }
        // All clicks in one batch: intervals are far below GetDoubleClickTime, so 2/3 clicks register as double/triple.
        self.pointer_batch(p, body)?;
        Ok(format!("{} click x{} at ({},{})", button_name(button), count.clamp(1, 3), p.x, p.y))
    }

    fn drag(&self, path: &[Point], button: MouseButton) -> Result<String> {
        if path.len() < 2 {
            anyhow::bail!("drag needs at least two points");
        }
        let _through = PassThrough::at(path);
        let restore = (self.mode() == CursorMode::Restore).then(real_cursor);
        let (down, up) = button_flags(button);
        send(&[mouse_move_abs(path[0]), mouse_flags(down, 0)])?;
        std::thread::sleep(DRAG_STEP_PAUSE * 2);
        let mut prev = path[0];
        for &next in &path[1..] {
            let dist = (((next.x - prev.x) as f32).powi(2) + ((next.y - prev.y) as f32).powi(2)).sqrt();
            let steps = (dist / DRAG_STEP_PX).ceil().max(1.0) as i32;
            for i in 1..=steps {
                let t = i as f32 / steps as f32;
                let p = Point::new(
                    prev.x + ((next.x - prev.x) as f32 * t).round() as i32,
                    prev.y + ((next.y - prev.y) as f32 * t).round() as i32,
                );
                send(&[mouse_move_abs(p)])?;
                std::thread::sleep(DRAG_STEP_PAUSE);
            }
            prev = next;
        }
        std::thread::sleep(DRAG_STEP_PAUSE * 2);
        let mut tail = vec![mouse_flags(up, 0)];
        if let Some(home) = restore {
            tail.push(mouse_move_abs(home));
        }
        send(&tail)?;
        *self.agent_pos.lock() = Some(prev);
        Ok(format!("dragged through {} points", path.len()))
    }

    fn scroll(&self, at: Option<Point>, dx: i32, dy: i32) -> Result<String> {
        let p = self.resolve(at);
        let mut body = Vec::new();
        if dy != 0 {
            // Positive dy = scroll down = negative wheel delta.
            body.push(mouse_flags(MOUSEEVENTF_WHEEL, (-dy * WHEEL_DELTA as i32) as u32));
        }
        if dx != 0 {
            body.push(mouse_flags(MOUSEEVENTF_HWHEEL, (dx * WHEEL_DELTA as i32) as u32));
        }
        if body.is_empty() {
            return Ok("nothing to scroll".into());
        }
        self.pointer_batch(p, body)?;
        Ok(format!("scrolled dy={dy} dx={dx} at ({},{})", p.x, p.y))
    }

    fn element(&self, action: &Action) -> Result<String> {
        match action {
            Action::ElementInvoke { element_id } => match self.uia.invoke(element_id)? {
                ElementResult::Done(n) => Ok(n),
                ElementResult::ClickAt(p) => {
                    self.click(Some(p), MouseButton::Left, 1)?;
                    Ok("clicked element center (no UIA pattern)".into())
                }
                ElementResult::TypeAfterFocus => Ok("focused".into()),
            },
            Action::ElementSetValue { element_id, value } => match self.uia.set_value(element_id, value)? {
                ElementResult::Done(n) => Ok(n),
                ElementResult::TypeAfterFocus => {
                    key_combo(&["ctrl".into(), "a".into()])?;
                    type_text(value)?;
                    Ok("focused, replaced text by typing".into())
                }
                ElementResult::ClickAt(p) => {
                    self.click(Some(p), MouseButton::Left, 1)?;
                    std::thread::sleep(Duration::from_millis(30));
                    key_combo(&["ctrl".into(), "a".into()])?;
                    type_text(value)?;
                    Ok("clicked, replaced text by typing".into())
                }
            },
            Action::ElementFocus { element_id } => match self.uia.focus(element_id)? {
                ElementResult::ClickAt(p) => {
                    self.click(Some(p), MouseButton::Left, 1)?;
                    Ok("clicked element to focus it".into())
                }
                ElementResult::Done(n) => Ok(n),
                ElementResult::TypeAfterFocus => Ok("focused".into()),
            },
            Action::ElementScrollIntoView { element_id } => match self.uia.scroll_into_view(element_id)? {
                ElementResult::Done(n) => Ok(n),
                _ => Ok("scrolled".into()),
            },
            _ => unreachable!(),
        }
    }
}

impl InputDriver for WinInput {
    fn execute(&self, action: &Action) -> Result<ActionReport> {
        crate::guard::agent_input(true);
        let report = self.execute_inner(action);
        crate::guard::agent_input(false);
        report
    }

    fn set_cursor_mode(&self, mode: CursorMode) {
        *self.mode.lock() = mode;
    }

    fn user_cursor(&self) -> Point {
        real_cursor()
    }

    fn last_user_input(&self) -> Option<Instant> {
        crate::guard::last_user_input()
    }

    fn escape_presses(&self) -> u64 {
        crate::guard::escape_presses()
    }

    fn set_pointer_tolerance(&self, mode: &str) {
        crate::guard::set_pointer_tolerance(mode);
    }
}

impl WinInput {
    fn execute_inner(&self, action: &Action) -> Result<ActionReport> {
        let started = Instant::now();
        let result: Result<String> = match action {
            Action::MoveMouse { to } => {
                *self.agent_pos.lock() = Some(*to);
                if self.mode() == CursorMode::Follow {
                    send(&[mouse_move_abs(*to)]).map(|_| format!("moved to ({},{})", to.x, to.y))
                } else {
                    Ok(format!("agent cursor at ({},{})", to.x, to.y))
                }
            }
            Action::Hover { at } => {
                *self.agent_pos.lock() = Some(*at);
                let _through = PassThrough::at(&[*at]);
                send(&[mouse_move_abs(*at)]).map(|_| format!("hovering at ({},{})", at.x, at.y))
            }
            Action::Click { at, button, count } => self.click(*at, *button, *count),
            Action::Drag { path, button } => self.drag(path, *button),
            Action::Scroll { at, dx, dy } => self.scroll(*at, *dx, *dy),
            Action::TypeText { text } => type_text(text).map(|_| format!("typed {} chars", text.chars().count())),
            Action::KeyCombo { keys } => key_combo(keys).map(|_| format!("pressed {}", keys.join("+"))),
            Action::ElementInvoke { .. }
            | Action::ElementSetValue { .. }
            | Action::ElementFocus { .. }
            | Action::ElementScrollIntoView { .. } => self.element(action),
            Action::FocusWindow { hwnd } => focus_window(*hwnd),
            Action::Launch { target, args } => launch(target, args.as_deref()),
            Action::Wait { ms } => {
                std::thread::sleep(Duration::from_millis((*ms).min(60_000) as u64));
                Ok(format!("waited {ms} ms"))
            }
        };
        let elapsed_ms = started.elapsed().as_millis() as u32;
        Ok(match result {
            Ok(note) => ActionReport { ok: true, note, elapsed_ms },
            Err(e) => ActionReport { ok: false, note: e.to_string(), elapsed_ms },
        })
    }

}

// ---------------------------------------------------------------------------------------
// Low-level helpers
// ---------------------------------------------------------------------------------------

fn real_cursor() -> Point {
    let mut p = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut p);
    }
    Point::new(p.x, p.y)
}

fn send(inputs: &[INPUT]) -> Result<()> {
    if inputs.is_empty() {
        return Ok(());
    }
    let n = unsafe { SendInput(inputs, std::mem::size_of::<INPUT>() as i32) };
    if n as usize != inputs.len() {
        // Typically UIPI: the target runs elevated and Parachute does not.
        anyhow::bail!(
            "input blocked ({}/{} events delivered); the target app may be running as administrator",
            n,
            inputs.len()
        );
    }
    Ok(())
}

fn mouse_flags(flags: MOUSE_EVENT_FLAGS, data: u32) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT { dx: 0, dy: 0, mouseData: data, dwFlags: flags, time: 0, dwExtraInfo: 0 },
        },
    }
}

/// Absolute move over the whole virtual desktop. Normalized so that Windows' conversion
/// `pixel = (n * extent) >> 16` lands exactly on the requested pixel.
fn mouse_move_abs(p: Point) -> INPUT {
    let (vx, vy, vw, vh) = unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1),
            GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1),
        )
    };
    let x = (p.x - vx).clamp(0, vw - 1) as i64;
    let y = (p.y - vy).clamp(0, vh - 1) as i64;
    let nx = ((x * 65536 + vw as i64 - 1) / vw as i64).min(65535) as i32;
    let ny = ((y * 65536 + vh as i64 - 1) / vh as i64).min(65535) as i32;
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx: nx,
                dy: ny,
                mouseData: 0,
                dwFlags: MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn button_flags(b: MouseButton) -> (MOUSE_EVENT_FLAGS, MOUSE_EVENT_FLAGS) {
    match b {
        MouseButton::Left => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP),
        MouseButton::Right => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP),
        MouseButton::Middle => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP),
    }
}

fn button_name(b: MouseButton) -> &'static str {
    match b {
        MouseButton::Left => "left",
        MouseButton::Right => "right",
        MouseButton::Middle => "middle",
    }
}

fn key_input(vk: VIRTUAL_KEY, up: bool) -> INPUT {
    let scan = unsafe { MapVirtualKeyW(vk.0 as u32, MAPVK_VK_TO_VSC) } as u16;
    let mut flags = KEYBD_EVENT_FLAGS(0);
    if is_extended(vk) {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    if up {
        flags |= KEYEVENTF_KEYUP;
    }
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: vk, wScan: scan, dwFlags: flags, time: 0, dwExtraInfo: 0 } },
    }
}

fn unicode_input(unit: u16, up: bool) -> INPUT {
    let mut flags = KEYEVENTF_UNICODE;
    if up {
        flags |= KEYEVENTF_KEYUP;
    }
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT { wVk: VIRTUAL_KEY(0), wScan: unit, dwFlags: flags, time: 0, dwExtraInfo: 0 },
        },
    }
}

fn is_extended(vk: VIRTUAL_KEY) -> bool {
    matches!(
        vk,
        VK_UP | VK_DOWN | VK_LEFT | VK_RIGHT | VK_HOME | VK_END | VK_PRIOR | VK_NEXT | VK_INSERT | VK_DELETE
            | VK_RCONTROL | VK_RMENU | VK_LWIN | VK_RWIN | VK_APPS | VK_DIVIDE | VK_NUMLOCK | VK_SNAPSHOT
            | VK_VOLUME_MUTE | VK_VOLUME_DOWN | VK_VOLUME_UP | VK_MEDIA_NEXT_TRACK | VK_MEDIA_PREV_TRACK
            | VK_MEDIA_STOP | VK_MEDIA_PLAY_PAUSE | VK_BROWSER_BACK | VK_BROWSER_FORWARD | VK_BROWSER_REFRESH
            | VK_BROWSER_HOME | VK_BROWSER_SEARCH
    )
}

/// Release modifier keys the user may be physically holding (e.g. from a hotkey), so
/// injected text doesn't turn into shortcuts.
fn release_held_modifiers() -> Result<()> {
    let mut ups = Vec::new();
    for vk in [VK_LCONTROL, VK_RCONTROL, VK_LMENU, VK_RMENU, VK_LSHIFT, VK_RSHIFT, VK_LWIN, VK_RWIN] {
        if unsafe { GetAsyncKeyState(vk.0 as i32) } as u16 & 0x8000 != 0 {
            ups.push(key_input(vk, true));
        }
    }
    send(&ups)
}

fn type_text(text: &str) -> Result<()> {
    release_held_modifiers()?;
    let mut batch: Vec<INPUT> = Vec::with_capacity(TYPE_CHUNK * 2);
    let mut count = 0usize;
    let flush = |batch: &mut Vec<INPUT>| -> Result<()> {
        send(batch)?;
        batch.clear();
        std::thread::sleep(TYPE_CHUNK_PAUSE);
        Ok(())
    };
    for ch in text.chars() {
        match ch {
            '\r' => continue,
            '\n' => {
                batch.push(key_input(VK_RETURN, false));
                batch.push(key_input(VK_RETURN, true));
            }
            '\t' => {
                batch.push(key_input(VK_TAB, false));
                batch.push(key_input(VK_TAB, true));
            }
            _ => {
                let mut buf = [0u16; 2];
                // Surrogate pairs: both units down, then both up, as Windows expects.
                let units = ch.encode_utf16(&mut buf);
                for &u in units.iter() {
                    batch.push(unicode_input(u, false));
                }
                for &u in units.iter() {
                    batch.push(unicode_input(u, true));
                }
            }
        }
        count += 1;
        if count.is_multiple_of(TYPE_CHUNK) {
            flush(&mut batch)?;
        }
    }
    if !batch.is_empty() {
        send(&batch)?;
    }
    Ok(())
}

/// Resolve a key name to a virtual key, plus whether Shift is implied (for punctuation).
fn vk_for(name: &str) -> Option<(VIRTUAL_KEY, bool)> {
    let n = name.trim().to_ascii_lowercase();
    let vk = match n.as_str() {
        "ctrl" | "control" | "lctrl" => VK_CONTROL,
        "rctrl" => VK_RCONTROL,
        "shift" | "lshift" => VK_SHIFT,
        "rshift" => VK_RSHIFT,
        "alt" | "menu" | "lalt" | "option" => VK_MENU,
        "ralt" | "altgr" => VK_RMENU,
        "win" | "windows" | "super" | "meta" | "cmd" | "command" | "lwin" => VK_LWIN,
        "rwin" => VK_RWIN,
        "enter" | "return" => VK_RETURN,
        "esc" | "escape" => VK_ESCAPE,
        "tab" => VK_TAB,
        "backspace" | "back" | "bksp" => VK_BACK,
        "delete" | "del" => VK_DELETE,
        "insert" | "ins" => VK_INSERT,
        "home" => VK_HOME,
        "end" => VK_END,
        "pageup" | "pgup" | "page_up" => VK_PRIOR,
        "pagedown" | "pgdn" | "page_down" => VK_NEXT,
        "up" | "arrowup" | "arrow_up" => VK_UP,
        "down" | "arrowdown" | "arrow_down" => VK_DOWN,
        "left" | "arrowleft" | "arrow_left" => VK_LEFT,
        "right" | "arrowright" | "arrow_right" => VK_RIGHT,
        "space" | "spacebar" => VK_SPACE,
        "capslock" | "caps" => VK_CAPITAL,
        "numlock" => VK_NUMLOCK,
        "scrolllock" => VK_SCROLL,
        "printscreen" | "prtsc" | "print" | "snapshot" => VK_SNAPSHOT,
        "pause" | "break" => VK_PAUSE,
        "apps" | "contextmenu" | "context_menu" => VK_APPS,
        "volumeup" | "volume_up" => VK_VOLUME_UP,
        "volumedown" | "volume_down" => VK_VOLUME_DOWN,
        "mute" | "volumemute" | "volume_mute" => VK_VOLUME_MUTE,
        "playpause" | "play_pause" | "mediaplaypause" => VK_MEDIA_PLAY_PAUSE,
        "nexttrack" | "next_track" | "medianext" => VK_MEDIA_NEXT_TRACK,
        "prevtrack" | "prev_track" | "mediaprev" => VK_MEDIA_PREV_TRACK,
        "stop" | "mediastop" => VK_MEDIA_STOP,
        "browserback" | "browser_back" => VK_BROWSER_BACK,
        "browserforward" | "browser_forward" => VK_BROWSER_FORWARD,
        "refresh" | "browserrefresh" => VK_BROWSER_REFRESH,
        "plus" => return vk_for("+"),
        "minus" => return vk_for("-"),
        "comma" => return vk_for(","),
        "period" | "dot" => return vk_for("."),
        "slash" => return vk_for("/"),
        "backslash" => return vk_for("\\"),
        "semicolon" => return vk_for(";"),
        "quote" | "apostrophe" => return vk_for("'"),
        "backtick" | "grave" => return vk_for("`"),
        "equals" | "equal" => return vk_for("="),
        _ => {
            if let Some(num) = n.strip_prefix('f').and_then(|s| s.parse::<u16>().ok()) {
                if (1..=24).contains(&num) {
                    return Some((VIRTUAL_KEY(VK_F1.0 + num - 1), false));
                }
            }
            if let Some(d) = n.strip_prefix("num").and_then(|s| s.parse::<u16>().ok()) {
                if d <= 9 {
                    return Some((VIRTUAL_KEY(VK_NUMPAD0.0 + d), false));
                }
            }
            let mut chars = name.chars();
            let c = chars.next()?;
            if chars.next().is_some() {
                return None;
            }
            if c.is_ascii_alphabetic() {
                return Some((VIRTUAL_KEY(c.to_ascii_uppercase() as u16), false));
            }
            if c.is_ascii_digit() {
                return Some((VIRTUAL_KEY(c as u16), false));
            }
            let mut buf = [0u16; 2];
            if c.encode_utf16(&mut buf).len() != 1 {
                return None;
            }
            let r = unsafe { VkKeyScanW(buf[0]) };
            if r == -1 {
                return None;
            }
            let vk = (r as u16) & 0xff;
            let shift = (r as u16 >> 8) & 1 != 0;
            return Some((VIRTUAL_KEY(vk), shift));
        }
    };
    Some((vk, false))
}

fn key_combo(keys: &[String]) -> Result<()> {
    if keys.is_empty() {
        anyhow::bail!("no keys given");
    }
    // Accept ["ctrl+shift+t"] as well as ["ctrl","shift","t"].
    let names: Vec<String> = keys
        .iter()
        .flat_map(|k| if k.len() > 1 && k.contains('+') { k.split('+').map(str::to_string).collect() } else { vec![k.clone()] })
        .filter(|k| !k.is_empty())
        .collect();
    let mut vks: Vec<VIRTUAL_KEY> = Vec::new();
    let mut needs_shift = false;
    for k in &names {
        let (vk, shift) = vk_for(k).ok_or_else(|| anyhow::anyhow!("unknown key '{k}'"))?;
        needs_shift |= shift;
        vks.push(vk);
    }
    if needs_shift && !vks.contains(&VK_SHIFT) {
        vks.insert(0, VK_SHIFT);
    }
    release_held_modifiers()?;
    let mut batch: Vec<INPUT> = vks.iter().map(|&vk| key_input(vk, false)).collect();
    batch.extend(vks.iter().rev().map(|&vk| key_input(vk, true)));
    send(&batch)
}

fn focus_window(hwnd: i64) -> Result<String> {
    let h = HWND(hwnd as *mut core::ffi::c_void);
    unsafe {
        if !IsWindow(Some(h)).as_bool() {
            anyhow::bail!("window {hwnd} no longer exists");
        }
        if IsIconic(h).as_bool() {
            let _ = ShowWindow(h, SW_RESTORE);
        }
        // Being the source of the last input event lifts the foreground lock; a zero-length
        // relative move is invisible and has no side effects (unlike the ALT trick).
        let _ = send(&[mouse_flags(MOUSEEVENTF_MOVE, 0)]);
        if SetForegroundWindow(h).as_bool() && GetForegroundWindow() == h {
            return Ok("window focused".into());
        }
        let fg = GetForegroundWindow();
        let fg_thread = GetWindowThreadProcessId(fg, None);
        let me = GetCurrentThreadId();
        let attached = fg_thread != 0 && fg_thread != me && AttachThreadInput(me, fg_thread, true).as_bool();
        let _ = BringWindowToTop(h);
        let ok = SetForegroundWindow(h).as_bool();
        if attached {
            let _ = AttachThreadInput(me, fg_thread, false);
        }
        if ok || GetForegroundWindow() == h {
            Ok("window focused".into())
        } else {
            anyhow::bail!("Windows refused to bring the window to the front; try clicking it")
        }
    }
}

fn start_search(name: &str) -> Result<String> {
    key_combo(&["win".into()])?;
    std::thread::sleep(Duration::from_millis(450));
    type_text(name)?;
    std::thread::sleep(Duration::from_millis(700));
    key_combo(&["enter".into()])?;
    Ok(format!("'{name}' is not a registered app name; opened the top Start search result for it"))
}

fn launch(target: &str, args: Option<&str>) -> Result<String> {
    let file = HSTRING::from(target);
    let params = args.map(HSTRING::from);
    let r = unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            &file,
            params.as_ref().map(|p| PCWSTR(p.as_ptr())).unwrap_or(PCWSTR::null()),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    let code = r.0 as isize;
    if code > 32 {
        Ok(format!("launched {target}"))
    } else if matches!(code, 2 | 3) && !target.contains(['\\', '/', ':']) && !target.trim().is_empty() {
        // Store apps and many installed apps have no name ShellExecute knows: open them the
        // way a person would, from Start search.
        start_search(target.trim())
    } else {
        let why = match code {
            2 | 3 => "not found",
            5 => "access denied",
            31 => "no app is associated with it",
            _ => "launch failed",
        };
        anyhow::bail!("could not open '{target}': {why} (code {code})")
    }
}
