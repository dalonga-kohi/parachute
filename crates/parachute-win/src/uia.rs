//! UI Automation access on a dedicated MTA thread.
//!
//! A snapshot is one cross-process `FindAllBuildCache` call over the target window's
//! control view (non-offscreen elements) with every property we need cached, which is
//! far faster than walking the tree. Element references are kept until the next snapshot
//! so the agent can act on `e12` without touching the user's mouse.
//!
//! Every call goes through a channel with a timeout. If an app hangs (or an `Invoke`
//! blocks behind a modal dialog) the worker thread is abandoned and a fresh one is
//! started, so a hung app can never freeze the agent.

use parachute_core::Result;
use parachute_core::platform::UiAutomation;
use parachute_core::types::{Point, Rect, SnapshotOptions, UiElement, UiSnapshot, WindowInfo};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, RECT};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx};
use windows::Win32::System::Threading::{
    GetCurrentProcessId, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    QueryFullProcessImageNameW,
};
use windows::Win32::System::Variant::{VARIANT, VT_BOOL, VT_BSTR, VT_I4, VariantClear};
use windows::Win32::UI::Accessibility::*;
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GWL_EXSTYLE, GetForegroundWindow, GetWindowLongW, GetWindowRect, GetWindowTextLengthW,
    GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindowVisible, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
};
use windows::core::{BOOL, PWSTR};

const DEFAULT_CALL_TIMEOUT: Duration = Duration::from_millis(1500);

/// Result of an element action that may need a pointer/keyboard fallback by the caller.
#[derive(Debug, Clone)]
pub enum ElementResult {
    /// Done through a UIA pattern; the note says which.
    Done(String),
    /// No pattern worked: click this screen point instead.
    ClickAt(Point),
    /// Element has keyboard focus now; caller should select-all and type the value.
    TypeAfterFocus,
}

// ---------------------------------------------------------------------------------------
// Worker plumbing
// ---------------------------------------------------------------------------------------

type Job = Box<dyn FnOnce(&mut Ctx) + Send>;

struct Ctx {
    automation: IUIAutomation,
    cache: IUIAutomationCacheRequest,
    condition: IUIAutomationCondition,
    elements: HashMap<String, (IUIAutomationElement, Rect)>,
}

pub struct UiaWorker {
    tx: Mutex<Sender<Job>>,
    /// Element centers from the last snapshot, readable without a round trip.
    centers: Mutex<HashMap<String, Rect>>,
}

fn spawn_thread() -> Result<Sender<Job>> {
    let (tx, rx) = mpsc::channel::<Job>();
    let (ready_tx, ready_rx) = mpsc::channel::<std::result::Result<(), String>>();
    std::thread::Builder::new().name("parachute-uia".into()).spawn(move || {
        let ctx = unsafe { init_ctx() };
        match ctx {
            Ok(mut ctx) => {
                let _ = ready_tx.send(Ok(()));
                run(rx, &mut ctx);
            }
            Err(e) => {
                let _ = ready_tx.send(Err(e.to_string()));
            }
        }
    })?;
    match ready_rx.recv_timeout(Duration::from_secs(5)) {
        Ok(Ok(())) => Ok(tx),
        Ok(Err(e)) => anyhow::bail!("UI Automation init failed: {e}"),
        Err(_) => anyhow::bail!("UI Automation init timed out"),
    }
}

fn run(rx: Receiver<Job>, ctx: &mut Ctx) {
    while let Ok(job) = rx.recv() {
        job(ctx);
    }
}

unsafe fn init_ctx() -> Result<Ctx> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let automation: IUIAutomation = CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)
            .or_else(|_| CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER))?;
        let cache = automation.CreateCacheRequest()?;
        for p in [
            UIA_ControlTypePropertyId,
            UIA_NamePropertyId,
            UIA_BoundingRectanglePropertyId,
            UIA_IsEnabledPropertyId,
            UIA_HasKeyboardFocusPropertyId,
            UIA_IsOffscreenPropertyId,
            UIA_ValueValuePropertyId,
            UIA_ToggleToggleStatePropertyId,
            UIA_ExpandCollapseExpandCollapseStatePropertyId,
            UIA_SelectionItemIsSelectedPropertyId,
            UIA_IsInvokePatternAvailablePropertyId,
            UIA_IsTogglePatternAvailablePropertyId,
            UIA_IsValuePatternAvailablePropertyId,
            UIA_IsSelectionItemPatternAvailablePropertyId,
            UIA_IsExpandCollapsePatternAvailablePropertyId,
            UIA_IsScrollPatternAvailablePropertyId,
            UIA_IsTextPatternAvailablePropertyId,
        ] {
            cache.AddProperty(p)?;
        }
        cache.SetTreeScope(TreeScope_Element)?;
        // Full mode: returned elements stay usable for actions (patterns, SetFocus).
        cache.SetAutomationElementMode(AutomationElementMode_Full)?;
        let control_view = automation.ControlViewCondition()?;
        let mut not_offscreen = VARIANT::default();
        (*not_offscreen.Anonymous.Anonymous).vt = VT_BOOL;
        (*not_offscreen.Anonymous.Anonymous).Anonymous.boolVal = windows::Win32::Foundation::VARIANT_FALSE;
        let onscreen = automation.CreatePropertyCondition(UIA_IsOffscreenPropertyId, &not_offscreen)?;
        let condition = automation.CreateAndCondition(&control_view, &onscreen)?;
        Ok(Ctx { automation, cache, condition, elements: HashMap::new() })
    }
}

impl UiaWorker {
    pub fn start() -> Result<Self> {
        Ok(Self { tx: Mutex::new(spawn_thread()?), centers: Mutex::new(HashMap::new()) })
    }

    /// Run `f` on the UIA thread. On timeout the worker is replaced and `Ok(None)` returned.
    fn call<T: Send + 'static>(
        &self,
        timeout: Duration,
        f: impl FnOnce(&mut Ctx) -> T + Send + 'static,
    ) -> Result<Option<T>> {
        let (rtx, rrx) = mpsc::channel();
        let job: Job = Box::new(move |ctx| {
            let _ = rtx.send(f(ctx));
        });
        let sent = self.tx.lock().send(job);
        if sent.is_err() {
            // Thread died (should not happen): restart once.
            *self.tx.lock() = spawn_thread()?;
            anyhow::bail!("UI Automation worker restarted; retry");
        }
        match rrx.recv_timeout(timeout) {
            Ok(v) => Ok(Some(v)),
            Err(RecvTimeoutError::Timeout) => {
                tracing::warn!("UI Automation call exceeded {timeout:?}; replacing worker");
                // Old thread finishes its job eventually and exits when its channel closes.
                *self.tx.lock() = spawn_thread()?;
                self.centers.lock().clear();
                Ok(None)
            }
            Err(RecvTimeoutError::Disconnected) => anyhow::bail!("UI Automation worker crashed"),
        }
    }

    /// Screen rect of an element from the last snapshot.
    #[allow(dead_code)]
    pub fn element_rect(&self, id: &str) -> Option<Rect> {
        self.centers.lock().get(id).copied()
    }

    fn element_action(
        &self,
        id: &str,
        timeout: Duration,
        f: impl FnOnce(&IUIAutomationElement, Rect) -> Result<ElementResult> + Send + 'static,
    ) -> Result<Option<ElementResult>> {
        let key = id.to_string();
        let r = self.call(timeout, move |ctx| match ctx.elements.get(&key) {
            Some((el, rect)) => f(el, *rect),
            None => Err(anyhow::anyhow!("unknown element id {key} (ids are valid until the next observation)")),
        })?;
        r.transpose()
    }

    /// Invoke → Toggle → SelectionItem.Select → ExpandCollapse → LegacyIAccessible.DoDefaultAction → ClickAt.
    pub fn invoke(&self, id: &str) -> Result<ElementResult> {
        let res = self.element_action(id, DEFAULT_CALL_TIMEOUT, |el, rect| unsafe {
            if let Ok(p) = el.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId) {
                if p.Invoke().is_ok() {
                    return Ok(ElementResult::Done("invoked".into()));
                }
            }
            if let Ok(p) = el.GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId) {
                if p.Toggle().is_ok() {
                    return Ok(ElementResult::Done("toggled".into()));
                }
            }
            if let Ok(p) = el.GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(UIA_SelectionItemPatternId) {
                if p.Select().is_ok() {
                    return Ok(ElementResult::Done("selected".into()));
                }
            }
            if let Ok(p) = el.GetCurrentPatternAs::<IUIAutomationExpandCollapsePattern>(UIA_ExpandCollapsePatternId) {
                let state = p.CurrentExpandCollapseState().unwrap_or(ExpandCollapseState_Collapsed);
                let r = if state == ExpandCollapseState_Expanded { p.Collapse() } else { p.Expand() };
                if r.is_ok() {
                    let what = if state == ExpandCollapseState_Expanded { "collapsed" } else { "expanded" };
                    return Ok(ElementResult::Done(what.into()));
                }
            }
            if let Ok(p) =
                el.GetCurrentPatternAs::<IUIAutomationLegacyIAccessiblePattern>(UIA_LegacyIAccessiblePatternId)
            {
                if p.DoDefaultAction().is_ok() {
                    return Ok(ElementResult::Done("default action".into()));
                }
            }
            Ok(ElementResult::ClickAt(rect.center()))
        })?;
        // A timed-out Invoke usually means it opened a modal dialog and is blocked behind it.
        Ok(res.unwrap_or_else(|| ElementResult::Done("invoked (app is still busy, e.g. a dialog opened)".into())))
    }

    pub fn set_value(&self, id: &str, value: &str) -> Result<ElementResult> {
        let value = value.to_string();
        let res = self.element_action(id, DEFAULT_CALL_TIMEOUT, move |el, rect| unsafe {
            if let Ok(p) = el.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId) {
                let ro = p.CurrentIsReadOnly().map(|b| b.as_bool()).unwrap_or(false);
                if !ro && p.SetValue(&windows::core::BSTR::from(value.as_str())).is_ok() {
                    return Ok(ElementResult::Done("value set".into()));
                }
            }
            if el.SetFocus().is_ok() {
                return Ok(ElementResult::TypeAfterFocus);
            }
            Ok(ElementResult::ClickAt(rect.center()))
        })?;
        res.ok_or_else(|| anyhow::anyhow!("application did not respond"))
    }

    pub fn focus(&self, id: &str) -> Result<ElementResult> {
        let res = self.element_action(id, DEFAULT_CALL_TIMEOUT, |el, rect| unsafe {
            if el.SetFocus().is_ok() {
                Ok(ElementResult::Done("focused".into()))
            } else {
                Ok(ElementResult::ClickAt(rect.center()))
            }
        })?;
        res.ok_or_else(|| anyhow::anyhow!("application did not respond"))
    }

    pub fn scroll_into_view(&self, id: &str) -> Result<ElementResult> {
        let res = self.element_action(id, DEFAULT_CALL_TIMEOUT, |el, _rect| unsafe {
            match el.GetCurrentPatternAs::<IUIAutomationScrollItemPattern>(UIA_ScrollItemPatternId) {
                Ok(p) => {
                    p.ScrollIntoView()?;
                    Ok(ElementResult::Done("scrolled into view".into()))
                }
                Err(_) => Err(anyhow::anyhow!("element does not support scrolling into view")),
            }
        })?;
        res.ok_or_else(|| anyhow::anyhow!("application did not respond"))
    }
}

// ---------------------------------------------------------------------------------------
// VARIANT helpers (windows 0.101 VARIANT has no Drop/conversions)
// ---------------------------------------------------------------------------------------

struct Var(VARIANT);
impl Drop for Var {
    fn drop(&mut self) {
        unsafe {
            let _ = VariantClear(&mut self.0);
        }
    }
}
impl Var {
    fn get(el: &IUIAutomationElement, id: UIA_PROPERTY_ID) -> Option<Var> {
        unsafe { el.GetCachedPropertyValue(id).ok().map(Var) }
    }
    fn vt(&self) -> u16 {
        unsafe { self.0.Anonymous.Anonymous.vt.0 }
    }
    fn as_bool(&self) -> Option<bool> {
        (self.vt() == VT_BOOL.0).then(|| unsafe { self.0.Anonymous.Anonymous.Anonymous.boolVal.0 != 0 })
    }
    fn as_i32(&self) -> Option<i32> {
        (self.vt() == VT_I4.0).then(|| unsafe { self.0.Anonymous.Anonymous.Anonymous.lVal })
    }
    fn as_string(&self) -> Option<String> {
        (self.vt() == VT_BSTR.0).then(|| unsafe { String::from_utf16_lossy(&self.0.Anonymous.Anonymous.Anonymous.bstrVal) })
    }
}

fn cached_bool(el: &IUIAutomationElement, id: UIA_PROPERTY_ID) -> bool {
    Var::get(el, id).and_then(|v| v.as_bool()).unwrap_or(false)
}

fn role_name(ct: UIA_CONTROLTYPE_ID) -> &'static str {
    match ct.0 {
        50000 => "button",
        50001 => "calendar",
        50002 => "checkbox",
        50003 => "combobox",
        50004 => "edit",
        50005 => "hyperlink",
        50006 => "image",
        50007 => "listitem",
        50008 => "list",
        50009 => "menu",
        50010 => "menubar",
        50011 => "menuitem",
        50012 => "progressbar",
        50013 => "radiobutton",
        50014 => "scrollbar",
        50015 => "slider",
        50016 => "spinner",
        50017 => "statusbar",
        50018 => "tab",
        50019 => "tabitem",
        50020 => "text",
        50021 => "toolbar",
        50022 => "tooltip",
        50023 => "tree",
        50024 => "treeitem",
        50025 => "custom",
        50026 => "group",
        50027 => "thumb",
        50028 => "datagrid",
        50029 => "dataitem",
        50030 => "document",
        50031 => "splitbutton",
        50032 => "window",
        50033 => "pane",
        50034 => "header",
        50035 => "headeritem",
        50036 => "table",
        50037 => "titlebar",
        50038 => "separator",
        50039 => "semanticzoom",
        50040 => "appbar",
        _ => "element",
    }
}

/// Roles that are worth listing even without a name or pattern.
fn is_interactive_role(role: &str) -> bool {
    matches!(
        role,
        "button" | "checkbox" | "combobox" | "edit" | "hyperlink" | "listitem" | "menuitem" | "radiobutton"
            | "slider" | "spinner" | "tabitem" | "treeitem" | "splitbutton" | "dataitem" | "headeritem"
    )
}

/// Containers that only add noise when unnamed.
fn is_container_role(role: &str) -> bool {
    matches!(
        role,
        "pane" | "group" | "custom" | "window" | "toolbar" | "menubar" | "statusbar" | "titlebar" | "separator"
            | "scrollbar" | "thumb" | "tooltip" | "element"
    )
}

fn snapshot_in(ctx: &mut Ctx, target: Option<(HWND, WindowInfo)>, opts: &SnapshotOptions) -> Result<(UiSnapshot, HashMap<String, Rect>)> {
    let started = Instant::now();
    ctx.elements.clear();
    let Some((hwnd, info)) = target else {
        return Ok((UiSnapshot { elapsed_ms: started.elapsed().as_millis() as u32, ..Default::default() }, HashMap::new()));
    };
    let clip = opts.clip.unwrap_or(info.rect);
    let mut snap = UiSnapshot { window: Some(info), ..Default::default() };
    let mut rects = HashMap::new();
    unsafe {
        let root = ctx.automation.ElementFromHandle(hwnd)?;
        let arr = root.FindAllBuildCache(TreeScope_Descendants, &ctx.condition, &ctx.cache)?;
        let n = arr.Length().unwrap_or(0);
        let budget = Duration::from_millis(opts.budget_ms.max(1) as u64);
        for i in 0..n {
            if snap.elements.len() >= opts.max_elements || started.elapsed() > budget {
                snap.truncated = true;
                break;
            }
            let Ok(el) = arr.GetElement(i) else { continue };
            let Ok(r) = el.CachedBoundingRectangle() else { continue };
            let rect = Rect::new(r.left, r.top, r.right - r.left, r.bottom - r.top);
            if rect.is_empty() || rect.intersect(&clip).is_none() {
                continue;
            }
            let role = el.CachedControlType().map(role_name).unwrap_or("element");
            let name = el.CachedName().map(|b| String::from_utf16_lossy(&b)).unwrap_or_default();
            let name = name.trim().chars().take(160).collect::<String>();

            let mut patterns = Vec::new();
            if cached_bool(&el, UIA_IsInvokePatternAvailablePropertyId) {
                patterns.push("invoke".to_string());
            }
            if cached_bool(&el, UIA_IsTogglePatternAvailablePropertyId) {
                patterns.push("toggle".to_string());
            }
            let has_value = cached_bool(&el, UIA_IsValuePatternAvailablePropertyId);
            if has_value {
                patterns.push("value".to_string());
            }
            if cached_bool(&el, UIA_IsSelectionItemPatternAvailablePropertyId) {
                patterns.push("select".to_string());
            }
            if cached_bool(&el, UIA_IsExpandCollapsePatternAvailablePropertyId) {
                patterns.push("expand".to_string());
            }
            if cached_bool(&el, UIA_IsScrollPatternAvailablePropertyId) {
                patterns.push("scroll".to_string());
            }
            if cached_bool(&el, UIA_IsTextPatternAvailablePropertyId) {
                patterns.push("text".to_string());
            }

            let keep = if is_container_role(role) {
                !name.is_empty() && !patterns.is_empty() || (role == "pane" && patterns.iter().any(|p| p == "scroll"))
            } else {
                !patterns.is_empty() || is_interactive_role(role) || !name.is_empty()
            };
            if !keep {
                continue;
            }

            let value = if has_value {
                Var::get(&el, UIA_ValueValuePropertyId)
                    .and_then(|v| v.as_string())
                    .map(|s| s.chars().take(200).collect::<String>())
                    .filter(|s| !s.is_empty() && *s != name)
            } else {
                None
            };
            let mut state = None;
            if patterns.iter().any(|p| p == "toggle") {
                state = Var::get(&el, UIA_ToggleToggleStatePropertyId).and_then(|v| v.as_i32()).map(|t| {
                    match t {
                        1 => "on",
                        2 => "mixed",
                        _ => "off",
                    }
                    .to_string()
                });
            }
            if state.is_none() && patterns.iter().any(|p| p == "expand") {
                state = Var::get(&el, UIA_ExpandCollapseExpandCollapseStatePropertyId)
                    .and_then(|v| v.as_i32())
                    .and_then(|s| match s {
                        0 => Some("collapsed".to_string()),
                        1 | 2 => Some("expanded".to_string()),
                        _ => None,
                    });
            }
            if state.is_none() && cached_bool(&el, UIA_SelectionItemIsSelectedPropertyId) {
                state = Some("selected".to_string());
            }

            let id = format!("e{}", snap.elements.len() + 1);
            snap.elements.push(UiElement {
                id: id.clone(),
                role: role.to_string(),
                name,
                value,
                rect,
                enabled: el.CachedIsEnabled().map(|b| b.as_bool()).unwrap_or(true),
                focused: el.CachedHasKeyboardFocus().map(|b| b.as_bool()).unwrap_or(false),
                depth: 0,
                patterns,
                state,
            });
            rects.insert(id.clone(), rect);
            ctx.elements.insert(id, (el, rect));
        }
    }
    snap.elapsed_ms = started.elapsed().as_millis() as u32;
    Ok((snap, rects))
}

impl UiAutomation for UiaWorker {
    fn snapshot(&self, opts: &SnapshotOptions) -> Result<UiSnapshot> {
        let started = Instant::now();
        let target = target_window();
        let o = opts.clone();
        // FindAll itself is one uninterruptible call; give it generous room beyond the processing budget.
        let timeout = Duration::from_millis((opts.budget_ms as u64 * 4).max(1500));
        let target_info = target.as_ref().map(|(_, w)| w.clone());
        let target = target.map(|(h, w)| (SendHwnd(h), w));
        match self.call(timeout, move |ctx| {
            let target = target.map(|(h, w)| (h.0, w));
            snapshot_in(ctx, target, &o)
        })? {
            Some(Ok((snap, rects))) => {
                *self.centers.lock() = rects;
                Ok(snap)
            }
            Some(Err(e)) => {
                self.centers.lock().clear();
                tracing::debug!("UIA snapshot failed: {e}");
                // Vision still works without the tree.
                Ok(UiSnapshot { window: target_info, truncated: true, elapsed_ms: started.elapsed().as_millis() as u32, ..Default::default() })
            }
            None => Ok(UiSnapshot { window: target_info, truncated: true, elapsed_ms: started.elapsed().as_millis() as u32, ..Default::default() }),
        }
    }

    fn windows(&self) -> Result<Vec<WindowInfo>> {
        Ok(list_windows(false))
    }
}

struct SendHwnd(HWND);
unsafe impl Send for SendHwnd {}

// ---------------------------------------------------------------------------------------
// Top-level windows
// ---------------------------------------------------------------------------------------

fn process_name(pid: u32) -> String {
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return String::new() };
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).is_ok();
        let _ = CloseHandle(h);
        if !ok {
            return String::new();
        }
        let path = String::from_utf16_lossy(&buf[..len as usize]);
        path.rsplit(['\\', '/']).next().unwrap_or("").to_string()
    }
}

fn window_rect(hwnd: HWND) -> Rect {
    unsafe {
        let mut r = RECT::default();
        if DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut r as *mut RECT as *mut core::ffi::c_void,
            std::mem::size_of::<RECT>() as u32,
        )
        .is_err()
        {
            let _ = GetWindowRect(hwnd, &mut r);
        }
        Rect::new(r.left, r.top, r.right - r.left, r.bottom - r.top)
    }
}

fn is_cloaked(hwnd: HWND) -> bool {
    let mut cloaked = 0u32;
    unsafe {
        DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, &mut cloaked as *mut u32 as *mut core::ffi::c_void, 4).is_ok()
            && cloaked != 0
    }
}

fn window_info(hwnd: HWND, fg: HWND) -> Option<(WindowInfo, u32)> {
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() || is_cloaked(hwnd) {
            return None;
        }
        let ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        if ex & WS_EX_TOOLWINDOW.0 != 0 || ex & WS_EX_NOACTIVATE.0 != 0 {
            return None;
        }
        let len = GetWindowTextLengthW(hwnd);
        if len <= 0 {
            return None;
        }
        let mut buf = vec![0u16; len as usize + 1];
        let n = GetWindowTextW(hwnd, &mut buf);
        let title = String::from_utf16_lossy(&buf[..n.max(0) as usize]);
        if title.trim().is_empty() {
            return None;
        }
        let rect = window_rect(hwnd);
        let minimized = IsIconic(hwnd).as_bool();
        if rect.is_empty() && !minimized {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        Some((
            WindowInfo {
                hwnd: hwnd.0 as i64,
                title,
                process: process_name(pid),
                rect,
                minimized,
                foreground: hwnd == fg,
            },
            pid,
        ))
    }
}

/// Visible top-level app windows in z-order (topmost first). `include_own` keeps Parachute's windows.
fn list_windows(include_own: bool) -> Vec<WindowInfo> {
    unsafe extern "system" fn cb(hwnd: HWND, data: LPARAM) -> BOOL {
        let v = unsafe { &mut *(data.0 as *mut Vec<HWND>) };
        v.push(hwnd);
        BOOL(1)
    }
    let mut hwnds: Vec<HWND> = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(cb), LPARAM(&mut hwnds as *mut _ as isize));
    }
    let fg = unsafe { GetForegroundWindow() };
    let me = unsafe { GetCurrentProcessId() };
    hwnds
        .into_iter()
        .filter_map(|h| window_info(h, fg))
        .filter(|(_, pid)| include_own || *pid != me)
        .map(|(w, _)| w)
        .collect()
}

/// The window the agent should look at: the foreground window, unless it belongs to
/// Parachute itself (the user just typed the command there) — then the topmost other app window.
fn target_window() -> Option<(HWND, WindowInfo)> {
    let me = unsafe { GetCurrentProcessId() };
    let fg = unsafe { GetForegroundWindow() };
    if !fg.0.is_null() {
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(fg, Some(&mut pid)) };
        if pid != me {
            if let Some((info, _)) = window_info(fg, fg) {
                return Some((fg, info));
            }
        }
    }
    list_windows(false)
        .into_iter()
        .find(|w| !w.minimized)
        .map(|w| (HWND(w.hwnd as *mut core::ffi::c_void), w))
}
