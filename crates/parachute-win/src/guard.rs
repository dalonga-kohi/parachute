//! Watches physical input so the user always comes first: it records when the user last
//! moved the mouse, clicked or typed, counts Esc presses, and reports Esc pressed twice
//! within a second. The low-level hooks only observe. Every event is passed on unchanged,
//! and the handlers do no blocking work, so system input latency is unaffected.

use parachute_core::presence::PointerWatch;
use parking_lot::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, VIRTUAL_KEY, VK_CONTROL, VK_ESCAPE, VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_MENU,
    VK_RCONTROL, VK_RMENU, VK_RSHIFT, VK_RWIN, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, GetForegroundWindow, GetMessageW, GetWindowRect, GetWindowThreadProcessId, IsWindowVisible,
    SetWindowsHookExW, HC_ACTION, KBDLLHOOKSTRUCT, LLKHF_INJECTED, LLMHF_INJECTED, MSG, MSLLHOOKSTRUCT,
    WH_KEYBOARD_LL, WH_MOUSE_LL, WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDOWN, WM_MBUTTONDOWN, WM_MOUSEHWHEEL,
    WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_RBUTTONDOWN, WM_SYSKEYDOWN, WM_SYSKEYUP, WM_XBUTTONDOWN,
};

/// Two Esc presses this close together stop everything.
const DOUBLE_ESCAPE: Duration = Duration::from_millis(1000);
/// After the agent moves the real cursor, its own pointer events settle within this time.
const AGENT_GRACE: Duration = Duration::from_millis(250);

static BASE: OnceLock<Instant> = OnceLock::new();
/// Milliseconds since BASE, plus one; 0 means never.
static LAST_INPUT: AtomicU64 = AtomicU64::new(0);
static ESCAPES: AtomicU64 = AtomicU64::new(0);
static LAST_ESCAPE: AtomicU64 = AtomicU64::new(0);
static ESCAPE_HELD: AtomicBool = AtomicBool::new(false);
static AGENT_ACTIVE: AtomicBool = AtomicBool::new(false);
static AGENT_UNTIL: AtomicU64 = AtomicU64::new(0);
static POINTER: Mutex<Option<PointerWatch>> = Mutex::new(None);
static POINTER_MODE: Mutex<String> = Mutex::new(String::new());
static OWN_WINDOWS: Mutex<Vec<isize>> = Mutex::new(Vec::new());
static ON_DOUBLE_ESCAPE: Mutex<Option<Arc<dyn Fn() + Send + Sync>>> = Mutex::new(None);
static STARTED: AtomicBool = AtomicBool::new(false);

fn now_ms() -> u64 {
    BASE.get_or_init(Instant::now).elapsed().as_millis() as u64 + 1
}

/// Install the hooks on their own thread (once).
pub fn start() {
    if STARTED.swap(true, Ordering::SeqCst) {
        return;
    }
    now_ms();
    let spawned = std::thread::Builder::new().name("parachute-input-watch".into()).spawn(|| unsafe {
        let module = GetModuleHandleW(None).ok().map(Into::into);
        let keyboard = SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_proc), module, 0);
        let mouse = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_proc), module, 0);
        if let Err(e) = &keyboard {
            tracing::warn!("input watch: keyboard hook unavailable: {e}");
        }
        if let Err(e) = &mouse {
            tracing::warn!("input watch: mouse hook unavailable: {e}");
        }
        if keyboard.is_err() && mouse.is_err() {
            return;
        }
        // Low-level hooks are called on this thread's message loop.
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {}
    });
    if let Err(e) = spawned {
        tracing::warn!("input watch: {e}");
    }
}

/// When the user last used the mouse or keyboard outside Parachute's windows.
pub fn last_user_input() -> Option<Instant> {
    let ms = LAST_INPUT.load(Ordering::SeqCst);
    (ms > 0).then(|| *BASE.get_or_init(Instant::now) + Duration::from_millis(ms - 1))
}

pub fn escape_presses() -> u64 {
    ESCAPES.load(Ordering::SeqCst)
}

/// Called (on a short-lived thread) when Esc is pressed twice within a second.
pub fn on_double_escape(f: Arc<dyn Fn() + Send + Sync>) {
    *ON_DOUBLE_ESCAPE.lock() = Some(f);
}

/// Parachute's own top-level windows: input over or into them is not the user taking over.
pub fn set_own_windows(hwnds: Vec<isize>) {
    *OWN_WINDOWS.lock() = hwnds;
}

/// "sensitive", "standard" or "controller"; anything else means standard.
pub fn set_pointer_tolerance(mode: &str) {
    *POINTER_MODE.lock() = mode.to_owned();
    *POINTER.lock() = Some(PointerWatch::new(mode));
}

fn with_pointer<T>(f: impl FnOnce(&mut PointerWatch) -> T) -> T {
    let mut guard = POINTER.lock();
    let watch = guard.get_or_insert_with(|| PointerWatch::new(&POINTER_MODE.lock()));
    f(watch)
}

/// Bracket the agent's own input, which may move the real cursor without the injected flag
/// (SetCursorPos), so it is not mistaken for the user.
pub(crate) fn agent_input(active: bool) {
    if !active {
        AGENT_UNTIL.store(now_ms() + AGENT_GRACE.as_millis() as u64, Ordering::SeqCst);
    }
    AGENT_ACTIVE.store(active, Ordering::SeqCst);
}

fn mark_user_input() {
    LAST_INPUT.store(now_ms(), Ordering::SeqCst);
}

fn agent_moving() -> bool {
    AGENT_ACTIVE.load(Ordering::SeqCst) || now_ms() < AGENT_UNTIL.load(Ordering::SeqCst)
}

fn held(vk: VIRTUAL_KEY) -> bool {
    unsafe { GetAsyncKeyState(vk.0 as i32) as u16 & 0x8000 != 0 }
}

fn foreground_is_own() -> bool {
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.0.is_null() {
            return false;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        pid == std::process::id()
    }
}

fn over_own_window(pt: POINT) -> bool {
    !own_windows_at(pt).is_empty()
}

/// Parachute's own visible windows under a screen point.
pub(crate) fn own_windows_at(pt: POINT) -> Vec<HWND> {
    OWN_WINDOWS
        .lock()
        .iter()
        .map(|&h| HWND(h as *mut core::ffi::c_void))
        .filter(|&hwnd| unsafe {
            let mut r = RECT::default();
            IsWindowVisible(hwnd).as_bool()
                && GetWindowRect(hwnd, &mut r).is_ok()
                && pt.x >= r.left && pt.x < r.right && pt.y >= r.top && pt.y < r.bottom
        })
        .collect()
}

fn escape_pressed() {
    ESCAPES.fetch_add(1, Ordering::SeqCst);
    let now = now_ms();
    let last = LAST_ESCAPE.swap(now, Ordering::SeqCst);
    if last > 0 && now - last <= DOUBLE_ESCAPE.as_millis() as u64 {
        LAST_ESCAPE.store(0, Ordering::SeqCst);
        if let Some(f) = ON_DOUBLE_ESCAPE.lock().clone() {
            // Never do the work inside the hook.
            std::thread::spawn(move || f());
        }
    }
}

fn is_modifier(vk: u32) -> bool {
    [VK_SHIFT, VK_CONTROL, VK_MENU, VK_LSHIFT, VK_RSHIFT, VK_LCONTROL, VK_RCONTROL, VK_LMENU, VK_RMENU, VK_LWIN, VK_RWIN]
        .iter()
        .any(|k| k.0 as u32 == vk)
}

unsafe extern "system" fn keyboard_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        let k = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
        let injected = k.flags.0 & LLKHF_INJECTED.0 != 0;
        let msg = wparam.0 as u32;
        if !injected {
            let down = msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN;
            let up = msg == WM_KEYUP || msg == WM_SYSKEYUP;
            if k.vkCode == VK_ESCAPE.0 as u32 {
                // Auto-repeat while held is one press.
                if down && !ESCAPE_HELD.swap(true, Ordering::SeqCst) {
                    escape_pressed();
                } else if up {
                    ESCAPE_HELD.store(false, Ordering::SeqCst);
                }
            } else if down
                && !is_modifier(k.vkCode)
                // Parachute's global shortcuts use Ctrl+Alt.
                && !(held(VK_CONTROL) && held(VK_MENU))
                && !foreground_is_own()
            {
                mark_user_input();
            }
        }
    }
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

unsafe extern "system" fn mouse_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        let m = unsafe { &*(lparam.0 as *const MSLLHOOKSTRUCT) };
        let injected = m.flags & LLMHF_INJECTED != 0;
        let pt = (m.pt.x, m.pt.y);
        if injected || agent_moving() {
            // Restart from here so the agent's moves don't add up to a user move later.
            with_pointer(|w| w.reset(pt, now_ms()));
        } else {
            match wparam.0 as u32 {
                WM_MOUSEMOVE => {
                    if with_pointer(|w| w.sample(pt, now_ms())) && !over_own_window(m.pt) {
                        mark_user_input();
                    }
                }
                WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN | WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
                    if !over_own_window(m.pt) {
                        mark_user_input();
                    }
                }
                _ => {}
            }
        }
    }
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}
