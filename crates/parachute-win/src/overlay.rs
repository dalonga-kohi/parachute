//! The agent's on-screen presence: its own cursor, click ripples, a caption pill,
//! annotations the model draws, and a glow border while the agent is active.
//!
//! Implementation: a dedicated thread owns several small *layered* windows
//! (`WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE`),
//! each backed by a premultiplied 32-bit DIB that tiny-skia renders into directly and
//! `UpdateLayeredWindow` presents. Windows are excluded from screen capture
//! (`WDA_EXCLUDEFROMCAPTURE`), so the model never sees its own drawings.
//!
//! Layers are kept small so per-frame cost stays tiny:
//! - cursor layer: a fixed box around the agent cursor (+ caption + ripples), moved each frame;
//! - annotation layer: the bounding box of all annotations, redrawn only when they change/fade;
//! - border: four thin strips along the edges of the active monitor.
//!
//! Colors: tiny-skia writes RGBA, the DIB is BGRA, so every color is created through
//! [`bgra`] (R and B swapped) and text rasters are built the same way — no per-frame swizzle.

use parachute_core::platform::Overlay;
use parachute_core::types::{Annotation, CursorState, MouseButton, Point, Rect, Shape};
use parachute_core::Result;
use std::collections::HashMap;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::{Duration, Instant};
use tiny_skia as sk;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, CreateFontW, DeleteDC, DeleteObject, GetMonitorInfoW, GetTextExtentPoint32W,
    MonitorFromPoint, SelectObject, SetBkMode, SetTextColor, TextOutW, AC_SRC_ALPHA, AC_SRC_OVER, ANTIALIASED_QUALITY,
    BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH,
    DIB_RGB_COLORS, FF_SWISS, HBITMAP, HDC, HFONT, HGDIOBJ, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    MONITOR_DEFAULTTOPRIMARY, OUT_DEFAULT_PRECIS, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, GetSystemMetrics, KillTimer,
    PostThreadMessageW, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
    RegisterClassExW, SetTimer, SetWindowDisplayAffinity, SetWindowPos, ShowWindow, TranslateMessage,
    UpdateLayeredWindow, HTTRANSPARENT, HWND_TOPMOST, MSG, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSIZE,
    SW_HIDE, SW_SHOWNOACTIVATE, ULW_ALPHA, WDA_EXCLUDEFROMCAPTURE, WM_APP, WM_NCHITTEST, WM_QUIT, WM_TIMER, WNDCLASSEXW,
    WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

/// Parachute accent: a soft periwinkle that reads on both light and dark content.
pub const ACCENT: (u8, u8, u8) = (0x8B, 0x9E, 0xFF);

const WM_OVERLAY_CMD: u32 = WM_APP + 0x31;
const FRAME_MS: u32 = 16;
const TOPMOST_EVERY: Duration = Duration::from_secs(2);

enum Cmd {
    Cursor(Point, CursorState),
    HideCursor,
    Ripple(Point, MouseButton),
    Caption(Option<String>),
    Draw(Annotation),
    Clear(Option<String>),
    Border(bool),
}

pub struct WinOverlay {
    tx: Sender<Cmd>,
    thread_id: u32,
}

impl WinOverlay {
    pub fn start() -> Result<Self> {
        let (tx, rx) = channel::<Cmd>();
        let (ready_tx, ready_rx) = channel::<std::result::Result<u32, String>>();
        std::thread::Builder::new()
            .name("parachute-overlay".into())
            .spawn(move || overlay_thread(rx, ready_tx))?;
        let thread_id = ready_rx
            .recv_timeout(Duration::from_secs(5))
            .map_err(|_| anyhow::anyhow!("overlay thread did not start"))?
            .map_err(|e| anyhow::anyhow!("overlay: {e}"))?;
        Ok(Self { tx, thread_id })
    }

    fn post(&self, cmd: Cmd) {
        if self.tx.send(cmd).is_ok() {
            unsafe {
                let _ = PostThreadMessageW(self.thread_id, WM_OVERLAY_CMD, WPARAM(0), LPARAM(0));
            }
        }
    }
}

impl Drop for WinOverlay {
    fn drop(&mut self) {
        unsafe {
            let _ = PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0));
        }
    }
}

impl Overlay for WinOverlay {
    fn agent_cursor(&self, pos: Point, state: CursorState) {
        self.post(Cmd::Cursor(pos, state));
    }
    fn hide_agent_cursor(&self) {
        self.post(Cmd::HideCursor);
    }
    fn click_ripple(&self, pos: Point, button: MouseButton) {
        self.post(Cmd::Ripple(pos, button));
    }
    fn caption(&self, text: Option<&str>) {
        self.post(Cmd::Caption(text.map(|t| t.to_string())));
    }
    fn draw(&self, annotation: Annotation) {
        self.post(Cmd::Draw(annotation));
    }
    fn clear(&self, id: Option<&str>) {
        self.post(Cmd::Clear(id.map(|s| s.to_string())));
    }
    fn set_active_border(&self, on: bool) {
        self.post(Cmd::Border(on));
    }
}

// ───────────────────────────── color helpers ─────────────────────────────

/// A tiny-skia color with R/B swapped so it lands correctly in a BGRA DIB.
fn bgra(r: u8, g: u8, b: u8, a: u8) -> sk::Color {
    sk::Color::from_rgba8(b, g, r, a)
}

fn accent(a: u8) -> sk::Color {
    bgra(ACCENT.0, ACCENT.1, ACCENT.2, a)
}

/// Parse "#RRGGBB" / "#RRGGBBAA" (also without '#'); None if malformed.
fn parse_color(s: &str) -> Option<(u8, u8, u8, u8)> {
    let h = s.trim().trim_start_matches('#');
    let byte = |i: usize| u8::from_str_radix(h.get(i..i + 2)?, 16).ok();
    match h.len() {
        6 => Some((byte(0)?, byte(2)?, byte(4)?, 255)),
        8 => Some((byte(0)?, byte(2)?, byte(4)?, byte(6)?)),
        3 => {
            let n = |i: usize| u8::from_str_radix(h.get(i..i + 1)?, 16).ok().map(|v| v * 17);
            Some((n(0)?, n(1)?, n(2)?, 255))
        }
        _ => None,
    }
}

fn mul_alpha(c: (u8, u8, u8, u8), f: f32) -> (u8, u8, u8, u8) {
    (c.0, c.1, c.2, ((c.3 as f32) * f.clamp(0.0, 1.0)).round() as u8)
}

fn paint_of(c: sk::Color) -> sk::Paint<'static> {
    let mut p = sk::Paint::default();
    p.set_color(c);
    p.anti_alias = true;
    p
}

fn stroke(width: f32) -> sk::Stroke {
    sk::Stroke { width, line_cap: sk::LineCap::Round, line_join: sk::LineJoin::Round, ..Default::default() }
}

fn ease_out_cubic(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    1.0 - (1.0 - t).powi(3)
}

fn rounded_rect(x: f32, y: f32, w: f32, h: f32, r: f32) -> Option<sk::Path> {
    let r = r.min(w / 2.0).min(h / 2.0).max(0.0);
    let k = 0.552_284_8 * r;
    let mut pb = sk::PathBuilder::new();
    pb.move_to(x + r, y);
    pb.line_to(x + w - r, y);
    pb.cubic_to(x + w - r + k, y, x + w, y + r - k, x + w, y + r);
    pb.line_to(x + w, y + h - r);
    pb.cubic_to(x + w, y + h - r + k, x + w - r + k, y + h, x + w - r, y + h);
    pb.line_to(x + r, y + h);
    pb.cubic_to(x + r - k, y + h, x, y + h - r + k, x, y + h - r);
    pb.line_to(x, y + r);
    pb.cubic_to(x, y + r - k, x + r - k, y, x + r, y);
    pb.close();
    pb.finish()
}

fn line_path(points: &[(f32, f32)]) -> Option<sk::Path> {
    let mut pb = sk::PathBuilder::new();
    let (first, rest) = points.split_first()?;
    pb.move_to(first.0, first.1);
    if rest.is_empty() {
        pb.line_to(first.0 + 0.01, first.1);
    }
    for p in rest {
        pb.line_to(p.0, p.1);
    }
    pb.finish()
}

// ───────────────────────────── monitors / DPI ─────────────────────────────

fn monitor_at(p: Point) -> (Rect, f32) {
    unsafe {
        let hmon = MonitorFromPoint(POINT { x: p.x, y: p.y }, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let rect = if GetMonitorInfoW(hmon, &mut mi).as_bool() {
            let r = mi.rcMonitor;
            Rect::new(r.left, r.top, r.right - r.left, r.bottom - r.top)
        } else {
            Rect::new(0, 0, 1920, 1080)
        };
        let (mut dx, mut dy) = (96u32, 96u32);
        let scale = if GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy).is_ok() { dx as f32 / 96.0 } else { 1.0 };
        (rect, scale.max(0.5))
    }
}

fn primary_point() -> Point {
    unsafe {
        let hmon = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        if GetMonitorInfoW(hmon, &mut mi).as_bool() {
            let r = mi.rcMonitor;
            Point::new((r.left + r.right) / 2, (r.top + r.bottom) / 2)
        } else {
            Point::new(0, 0)
        }
    }
}

// ───────────────────────────── text (GDI → alpha) ─────────────────────────────

/// Renders single-line text with GDI (grayscale AA) and converts coverage into a premultiplied
/// BGRA pixmap of the given color. Results are cached.
struct TextCache {
    dc: HDC,
    fonts: HashMap<i32, HFONT>,
    rasters: HashMap<(String, i32, [u8; 4]), sk::Pixmap>,
}

impl TextCache {
    fn new() -> Self {
        Self { dc: unsafe { CreateCompatibleDC(None) }, fonts: HashMap::new(), rasters: HashMap::new() }
    }

    fn font(&mut self, px: i32) -> HFONT {
        *self.fonts.entry(px).or_insert_with(|| unsafe {
            let make = |face: PCWSTR| {
                CreateFontW(
                    -px,
                    0,
                    0,
                    0,
                    500,
                    0,
                    0,
                    0,
                    DEFAULT_CHARSET,
                    OUT_DEFAULT_PRECIS,
                    CLIP_DEFAULT_PRECIS,
                    ANTIALIASED_QUALITY,
                    DEFAULT_PITCH.0 as u32 | FF_SWISS.0 as u32,
                    face,
                )
            };
            let f = make(w!("Segoe UI Variable Text"));
            if f.is_invalid() { make(w!("Segoe UI")) } else { f }
        })
    }

    fn raster(&mut self, text: &str, px: i32, color: (u8, u8, u8, u8)) -> Option<&sk::Pixmap> {
        let key = (text.to_string(), px, [color.0, color.1, color.2, color.3]);
        if !self.rasters.contains_key(&key) {
            if self.rasters.len() > 96 {
                self.rasters.clear();
            }
            let pm = self.render(text, px, color)?;
            self.rasters.insert(key.clone(), pm);
        }
        self.rasters.get(&key)
    }

    fn measure(&mut self, text: &str, px: i32) -> (i32, i32) {
        let font = self.font(px);
        let wide: Vec<u16> = text.encode_utf16().collect();
        unsafe {
            let old = SelectObject(self.dc, HGDIOBJ(font.0));
            let mut size = SIZE::default();
            let _ = GetTextExtentPoint32W(self.dc, &wide, &mut size);
            SelectObject(self.dc, old);
            (size.cx.max(1), size.cy.max(1))
        }
    }

    fn render(&mut self, text: &str, px: i32, color: (u8, u8, u8, u8)) -> Option<sk::Pixmap> {
        let (tw, th) = self.measure(text, px);
        let (w, h) = (tw + 2, th + 2);
        let font = self.font(px);
        let wide: Vec<u16> = text.encode_utf16().collect();
        unsafe {
            let (bmp, bits) = create_dib(self.dc, w, h)?;
            let old_bmp = SelectObject(self.dc, HGDIOBJ(bmp.0));
            let old_font = SelectObject(self.dc, HGDIOBJ(font.0));
            let len = (w * h * 4) as usize;
            let buf = std::slice::from_raw_parts_mut(bits, len);
            buf.fill(0);
            SetBkMode(self.dc, TRANSPARENT);
            SetTextColor(self.dc, COLORREF(0x00FF_FFFF));
            let _ = TextOutW(self.dc, 1, 1, &wide);
            let mut pm = sk::Pixmap::new(w as u32, h as u32)?;
            let out = pm.data_mut();
            let (cr, cg, cb, ca) = color;
            for i in 0..(w * h) as usize {
                let s = &buf[i * 4..i * 4 + 4];
                let cov = s[0].max(s[1]).max(s[2]) as u32;
                let a = cov * ca as u32 / 255;
                // premultiplied, stored B,G,R,A (BGRA DIB order)
                out[i * 4] = (cb as u32 * a / 255) as u8;
                out[i * 4 + 1] = (cg as u32 * a / 255) as u8;
                out[i * 4 + 2] = (cr as u32 * a / 255) as u8;
                out[i * 4 + 3] = a as u8;
            }
            SelectObject(self.dc, old_font);
            SelectObject(self.dc, old_bmp);
            let _ = DeleteObject(HGDIOBJ(bmp.0));
            Some(pm)
        }
    }
}

impl Drop for TextCache {
    fn drop(&mut self) {
        unsafe {
            for (_, f) in self.fonts.drain() {
                let _ = DeleteObject(HGDIOBJ(f.0));
            }
            let _ = DeleteDC(self.dc);
        }
    }
}

unsafe fn create_dib(dc: HDC, w: i32, h: i32) -> Option<(HBITMAP, *mut u8)> {
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h, // top-down
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
    let bmp = unsafe { CreateDIBSection(Some(dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0).ok()? };
    if bits.is_null() {
        return None;
    }
    Some((bmp, bits as *mut u8))
}

fn clip_text(s: &str, max: usize) -> String {
    let one_line: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if one_line.chars().count() <= max {
        one_line
    } else {
        let mut t: String = one_line.chars().take(max.saturating_sub(1)).collect();
        t.push('…');
        t
    }
}

// ───────────────────────────── layered window ─────────────────────────────

struct Layer {
    hwnd: HWND,
    dc: HDC,
    bmp: Option<HBITMAP>,
    old: Option<HGDIOBJ>,
    bits: *mut u8,
    w: i32,
    h: i32,
    visible: bool,
}

impl Layer {
    fn new() -> Option<Self> {
        unsafe {
            let hinst = GetModuleHandleW(None).ok()?;
            let hwnd = CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                w!("ParachuteOverlay"),
                w!(""),
                WS_POPUP,
                0,
                0,
                1,
                1,
                None,
                None,
                Some(hinst.into()),
                None,
            )
            .ok()?;
            if let Err(e) = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE) {
                tracing::warn!("overlay: could not exclude from capture: {e}");
            }
            Some(Self { hwnd, dc: CreateCompatibleDC(None), bmp: None, old: None, bits: std::ptr::null_mut(), w: 0, h: 0, visible: false })
        }
    }

    /// Ensure the backing DIB is exactly w×h; returns false on failure.
    fn resize(&mut self, w: i32, h: i32) -> bool {
        let (w, h) = (w.max(1), h.max(1));
        if w == self.w && h == self.h && !self.bits.is_null() {
            return true;
        }
        unsafe {
            if let Some(old) = self.old.take() {
                SelectObject(self.dc, old);
            }
            if let Some(b) = self.bmp.take() {
                let _ = DeleteObject(HGDIOBJ(b.0));
            }
            match create_dib(self.dc, w, h) {
                Some((bmp, bits)) => {
                    self.old = Some(SelectObject(self.dc, HGDIOBJ(bmp.0)));
                    self.bmp = Some(bmp);
                    self.bits = bits;
                    self.w = w;
                    self.h = h;
                    true
                }
                None => {
                    self.bits = std::ptr::null_mut();
                    self.w = 0;
                    self.h = 0;
                    false
                }
            }
        }
    }

    /// Clear and give a tiny-skia canvas over the DIB.
    fn canvas(&mut self) -> Option<sk::PixmapMut<'_>> {
        if self.bits.is_null() {
            return None;
        }
        let len = (self.w * self.h * 4) as usize;
        let buf = unsafe { std::slice::from_raw_parts_mut(self.bits, len) };
        buf.fill(0);
        sk::PixmapMut::from_bytes(buf, self.w as u32, self.h as u32)
    }

    fn present(&mut self, x: i32, y: i32, opacity: u8) {
        if self.bits.is_null() {
            return;
        }
        unsafe {
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: opacity,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            let dst = POINT { x, y };
            let size = SIZE { cx: self.w, cy: self.h };
            let src = POINT { x: 0, y: 0 };
            let _ = UpdateLayeredWindow(
                self.hwnd,
                None,
                Some(&dst),
                Some(&size),
                Some(self.dc),
                Some(&src),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );
            if !self.visible {
                let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
                self.visible = true;
                self.raise();
            }
        }
    }

    fn hide(&mut self) {
        if self.visible {
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_HIDE);
            }
            self.visible = false;
        }
    }

    fn raise(&self) {
        if self.visible {
            unsafe {
                let _ = SetWindowPos(
                    self.hwnd,
                    Some(HWND_TOPMOST),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
                );
            }
        }
    }
}

impl Drop for Layer {
    fn drop(&mut self) {
        unsafe {
            if let Some(old) = self.old.take() {
                SelectObject(self.dc, old);
            }
            if let Some(b) = self.bmp.take() {
                let _ = DeleteObject(HGDIOBJ(b.0));
            }
            let _ = DeleteDC(self.dc);
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_NCHITTEST {
        return LRESULT(HTTRANSPARENT as isize);
    }
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

// ───────────────────────────── scene state ─────────────────────────────

struct Ripple {
    pos: Point,
    start: Instant,
    right: bool,
}

const RIPPLE_MS: f32 = 480.0;

struct CursorAnim {
    from: (f32, f32),
    to: (f32, f32),
    start: Instant,
    dur: f32,
}

struct Anno {
    a: Annotation,
    added: Instant,
}

const FADE_MS: f32 = 260.0;

struct Scene {
    // cursor
    cursor_visible: bool,
    cursor_pos: (f32, f32),
    anim: Option<CursorAnim>,
    state: CursorState,
    state_since: Instant,
    cursor_fade: Option<(Instant, bool)>, // (start, fading_in)
    click_pulse: Option<Instant>,
    caption: Option<String>,
    ripples: Vec<Ripple>,
    // annotations
    annos: Vec<Anno>,
    annos_dirty: bool,
    // border
    border_on: bool,
    border_since: Instant,
    border_fade: Option<(Instant, bool)>,
    border_monitor: Option<Rect>,
}

impl Scene {
    fn new() -> Self {
        let now = Instant::now();
        Self {
            cursor_visible: false,
            cursor_pos: (0.0, 0.0),
            anim: None,
            state: CursorState::Idle,
            state_since: now,
            cursor_fade: None,
            click_pulse: None,
            caption: None,
            ripples: Vec::new(),
            annos: Vec::new(),
            annos_dirty: false,
            border_on: false,
            border_since: now,
            border_fade: None,
            border_monitor: None,
        }
    }

    fn current_cursor(&self, now: Instant) -> (f32, f32) {
        match &self.anim {
            Some(a) => {
                let t = (now - a.start).as_secs_f32() * 1000.0 / a.dur;
                let e = ease_out_cubic(t);
                (a.from.0 + (a.to.0 - a.from.0) * e, a.from.1 + (a.to.1 - a.from.1) * e)
            }
            None => self.cursor_pos,
        }
    }

    fn apply(&mut self, cmd: Cmd) {
        let now = Instant::now();
        match cmd {
            Cmd::Cursor(p, state) => {
                let target = (p.x as f32, p.y as f32);
                if !self.cursor_visible {
                    self.cursor_visible = true;
                    self.cursor_pos = target;
                    self.anim = None;
                    self.cursor_fade = Some((now, true));
                } else {
                    let cur = self.current_cursor(now);
                    let dist = ((target.0 - cur.0).powi(2) + (target.1 - cur.1).powi(2)).sqrt();
                    if dist > 0.5 {
                        let dur = (80.0 + dist * 0.08).clamp(90.0, 180.0);
                        self.anim = Some(CursorAnim { from: cur, to: target, start: now, dur });
                    }
                    self.cursor_pos = target;
                    if let Some((_, false)) = self.cursor_fade {
                        self.cursor_fade = Some((now, true));
                    }
                }
                if state != self.state {
                    self.state = state;
                    self.state_since = now;
                }
                if state == CursorState::Clicking {
                    self.click_pulse = Some(now);
                }
            }
            Cmd::HideCursor => {
                if self.cursor_visible && !matches!(self.cursor_fade, Some((_, false))) {
                    self.cursor_fade = Some((now, false));
                }
                self.caption = None;
            }
            Cmd::Ripple(p, b) => {
                self.ripples.push(Ripple { pos: p, start: now, right: b == MouseButton::Right });
                self.click_pulse = Some(now);
                if self.ripples.len() > 8 {
                    self.ripples.remove(0);
                }
            }
            Cmd::Caption(t) => {
                self.caption = t.map(|t| clip_text(&t, 56)).filter(|t| !t.is_empty());
            }
            Cmd::Draw(a) => {
                if let Some(id) = &a.id {
                    self.annos.retain(|x| x.a.id.as_deref() != Some(id.as_str()));
                }
                self.annos.push(Anno { a, added: now });
                if self.annos.len() > 64 {
                    self.annos.remove(0);
                }
                self.annos_dirty = true;
            }
            Cmd::Clear(id) => {
                match id {
                    Some(id) => self.annos.retain(|x| x.a.id.as_deref() != Some(id.as_str())),
                    None => self.annos.clear(),
                }
                self.annos_dirty = true;
            }
            Cmd::Border(on) => {
                if on != self.border_on {
                    self.border_on = on;
                    self.border_fade = Some((now, on));
                    if on {
                        self.border_since = now;
                        self.border_monitor = None;
                    }
                }
            }
        }
    }

    /// Opacity multiplier of an annotation at `now` (fades in briefly and out before ttl ends).
    fn anno_alpha(a: &Anno, now: Instant) -> f32 {
        let age = (now - a.added).as_secs_f32() * 1000.0;
        let fade_in = (age / 140.0).min(1.0);
        let fade_out = match a.a.ttl_ms {
            Some(ttl) => ((ttl as f32 - age) / FADE_MS).clamp(0.0, 1.0),
            None => 1.0,
        };
        fade_in * fade_out
    }

    fn cursor_animating(&self, now: Instant) -> bool {
        self.anim.as_ref().map(|a| (now - a.start).as_secs_f32() * 1000.0 < a.dur).unwrap_or(false)
            || !self.ripples.is_empty()
            || self.cursor_fade.is_some()
            || self.click_pulse.map(|t| now - t < Duration::from_millis(180)).unwrap_or(false)
            || (self.cursor_visible && matches!(self.state, CursorState::Thinking | CursorState::Typing))
    }

    fn annos_animating(&self, now: Instant) -> bool {
        self.annos.iter().any(|a| {
            let age = (now - a.added).as_secs_f32() * 1000.0;
            age < 160.0 || a.a.ttl_ms.map(|t| age > t as f32 - FADE_MS - 20.0).unwrap_or(false)
        })
    }

    fn has_ttl(&self) -> bool {
        self.annos.iter().any(|a| a.a.ttl_ms.is_some())
    }
}

// ───────────────────────────── renderer ─────────────────────────────

struct Renderer {
    cursor: Layer,
    annos: Layer,
    border: [Layer; 4],
    text: TextCache,
    annos_visible_until_fade: bool,
    /// Monitor size and strip thickness the border strips were last rasterized for.
    border_drawn: Option<(i32, i32, i32)>,
}

/// Cursor layer geometry (logical units, multiplied by DPI scale).
const CURSOR_PAD: f32 = 48.0; // room around the tip for glow + ripples

impl Renderer {
    fn cursor_layer(&mut self, s: &mut Scene, now: Instant) {
        // Expire ripples / fades first.
        s.ripples.retain(|r| (now - r.start).as_secs_f32() * 1000.0 < RIPPLE_MS);
        if let Some(a) = &s.anim {
            if (now - a.start).as_secs_f32() * 1000.0 >= a.dur {
                s.anim = None;
            }
        }
        let mut opacity = 1.0f32;
        if let Some((start, fading_in)) = s.cursor_fade {
            let t = ((now - start).as_secs_f32() * 1000.0 / 150.0).min(1.0);
            opacity = if fading_in { t } else { 1.0 - t };
            if t >= 1.0 {
                s.cursor_fade = None;
                if !fading_in {
                    s.cursor_visible = false;
                    s.ripples.clear();
                }
            }
        }
        if !s.cursor_visible && s.ripples.is_empty() {
            self.cursor.hide();
            return;
        }

        let pos = s.current_cursor(now);
        let (_, scale) = monitor_at(Point::new(pos.0 as i32, pos.1 as i32));
        let pad = (CURSOR_PAD * scale).ceil();

        // Caption geometry.
        let cap_px = (12.5 * scale).round() as i32;
        let caption = s.caption.clone();
        let cap_size = caption.as_ref().map(|t| self.text.measure(t, cap_px));
        let cap_pad_x = 10.0 * scale;
        let cap_h = cap_size.map(|(_, h)| h as f32 + 9.0 * scale).unwrap_or(0.0);
        let cap_w = cap_size.map(|(w, _)| w as f32 + cap_pad_x * 2.0).unwrap_or(0.0);
        let cap_off = (20.0 * scale, 24.0 * scale);

        let w = (pad * 2.0 + if caption.is_some() { cap_off.0 + cap_w } else { 0.0 }).ceil() as i32;
        let h = (pad * 2.0).max(pad + cap_off.1 + cap_h + 8.0 * scale).ceil() as i32;
        if !self.cursor.resize(w, h) {
            return;
        }
        let origin = (pos.0 - pad, pos.1 - pad);
        let tip = (pad, pad);

        let mut text_draw: Option<(sk::Pixmap, i32, i32)> = None;
        if let (Some(t), Some(_)) = (&caption, cap_size) {
            if let Some(pm) = self.text.raster(t, cap_px, (255, 255, 255, 255)) {
                let tx = (tip.0 + cap_off.0 + cap_pad_x).round() as i32;
                let ty = (tip.1 + cap_off.1 + (cap_h - pm.height() as f32) / 2.0).round() as i32;
                text_draw = Some((pm.clone(), tx, ty));
            }
        }

        let Some(mut pm) = self.cursor.canvas() else { return };

        // Ripples (positions relative to the layer origin).
        for r in &s.ripples {
            let t = (now - r.start).as_secs_f32() * 1000.0 / RIPPLE_MS;
            let e = ease_out_cubic(t);
            let radius = (6.0 + 28.0 * e) * scale;
            let alpha = ((1.0 - t).max(0.0) * 230.0) as u8;
            let (cx, cy) = (r.pos.x as f32 - origin.0, r.pos.y as f32 - origin.1);
            if let Some(path) = sk::PathBuilder::from_circle(cx, cy, radius) {
                let c = if r.right { bgra(255, 255, 255, alpha) } else { accent(alpha) };
                pm.stroke_path(&path, &paint_of(c), &stroke(2.5 * scale), sk::Transform::identity(), None);
                if let Some(inner) = sk::PathBuilder::from_circle(cx, cy, radius * 0.55) {
                    let fill = if r.right { bgra(255, 255, 255, alpha / 5) } else { accent(alpha / 5) };
                    pm.fill_path(&inner, &paint_of(fill), sk::FillRule::Winding, sk::Transform::identity(), None);
                }
            }
        }

        if s.cursor_visible {
            let since = (now - s.state_since).as_secs_f32();
            // Soft accent glow under the pointer.
            if let Some(glow) = sk::RadialGradient::new(
                sk::Point::from_xy(tip.0 + 5.0 * scale, tip.1 + 8.0 * scale),
                0.0,
                sk::Point::from_xy(tip.0 + 5.0 * scale, tip.1 + 8.0 * scale),
                24.0 * scale,
                vec![sk::GradientStop::new(0.0, accent(110)), sk::GradientStop::new(1.0, accent(0))],
                sk::SpreadMode::Pad,
                sk::Transform::identity(),
            ) {
                if let Some(c) = sk::PathBuilder::from_circle(tip.0 + 5.0 * scale, tip.1 + 8.0 * scale, 24.0 * scale) {
                    let mut p = sk::Paint::default();
                    p.shader = glow;
                    p.anti_alias = true;
                    pm.fill_path(&c, &p, sk::FillRule::Winding, sk::Transform::identity(), None);
                }
            }

            // Thinking: a breathing ring around the tip.
            if s.state == CursorState::Thinking {
                let phase = (since * std::f32::consts::TAU / 1.4).sin() * 0.5 + 0.5;
                if let Some(ring) = sk::PathBuilder::from_circle(tip.0, tip.1, (13.0 + 3.0 * phase) * scale) {
                    pm.stroke_path(
                        &ring,
                        &paint_of(accent((120.0 + 100.0 * phase) as u8)),
                        &stroke(2.0 * scale),
                        sk::Transform::identity(),
                        None,
                    );
                }
            }

            // Pointer: sleek arrow, white with a crisp dark outline, slight press on click.
            let press = s
                .click_pulse
                .map(|t| {
                    let ms = (now - t).as_secs_f32() * 1000.0;
                    if ms < 180.0 { 1.0 - 0.12 * (1.0 - (ms / 180.0 - 0.5).abs() * 2.0) } else { 1.0 }
                })
                .unwrap_or(1.0);
            let k = scale * 1.05 * press;
            let pts: [(f32, f32); 7] =
                [(0.0, 0.0), (0.0, 17.5), (4.6, 13.4), (7.7, 20.2), (10.6, 19.0), (7.6, 12.4), (13.4, 12.4)];
            let mut pb = sk::PathBuilder::new();
            for (i, (x, y)) in pts.iter().enumerate() {
                let (x, y) = (tip.0 + x * k, tip.1 + y * k);
                if i == 0 { pb.move_to(x, y) } else { pb.line_to(x, y) }
            }
            pb.close();
            if let Some(arrow) = pb.finish() {
                // drop shadow
                let shadow = arrow.clone().transform(sk::Transform::from_translate(0.0, 1.5 * scale));
                if let Some(sh) = shadow {
                    pm.fill_path(&sh, &paint_of(bgra(0, 0, 0, 70)), sk::FillRule::Winding, sk::Transform::identity(), None);
                }
                pm.fill_path(&arrow, &paint_of(bgra(255, 255, 255, 255)), sk::FillRule::Winding, sk::Transform::identity(), None);
                pm.stroke_path(&arrow, &paint_of(bgra(10, 10, 12, 255)), &stroke(1.4 * scale), sk::Transform::identity(), None);
                // accent spine marks this as the agent's cursor
                if let Some(spine) = line_path(&[(tip.0 + 1.6 * k, tip.1 + 3.2 * k), (tip.0 + 1.6 * k, tip.1 + 12.0 * k)]) {
                    pm.stroke_path(&spine, &paint_of(accent(255)), &stroke(1.6 * scale), sk::Transform::identity(), None);
                }
            }

            // State badges (small black discs at the lower right of the pointer).
            let badge = (tip.0 + 17.0 * scale, tip.1 + 20.0 * scale);
            let badge_r = 7.0 * scale;
            let draw_disc = |pm: &mut sk::PixmapMut| {
                if let Some(d) = sk::PathBuilder::from_circle(badge.0, badge.1, badge_r) {
                    pm.fill_path(&d, &paint_of(bgra(0, 0, 0, 230)), sk::FillRule::Winding, sk::Transform::identity(), None);
                    pm.stroke_path(&d, &paint_of(bgra(255, 255, 255, 40)), &stroke(1.0 * scale), sk::Transform::identity(), None);
                }
            };
            match s.state {
                CursorState::Typing => {
                    draw_disc(&mut pm);
                    let on = (since * 2.2).fract() < 0.6;
                    if on {
                        if let Some(c) = line_path(&[(badge.0, badge.1 - 3.6 * scale), (badge.0, badge.1 + 3.6 * scale)]) {
                            pm.stroke_path(&c, &paint_of(bgra(255, 255, 255, 255)), &stroke(1.5 * scale), sk::Transform::identity(), None);
                        }
                    }
                }
                CursorState::Dragging => {
                    draw_disc(&mut pm);
                    if let Some(d) = sk::PathBuilder::from_circle(badge.0, badge.1, 2.6 * scale) {
                        pm.fill_path(&d, &paint_of(accent(255)), sk::FillRule::Winding, sk::Transform::identity(), None);
                    }
                }
                CursorState::Scrolling => {
                    draw_disc(&mut pm);
                    let (x, y, a) = (badge.0, badge.1, 2.4 * scale);
                    for dir in [-1.0f32, 1.0] {
                        let yy = y + dir * 1.6 * scale;
                        if let Some(c) = line_path(&[(x - a, yy), (x, yy + dir * a), (x + a, yy)]) {
                            pm.stroke_path(&c, &paint_of(bgra(255, 255, 255, 255)), &stroke(1.3 * scale), sk::Transform::identity(), None);
                        }
                    }
                }
                _ => {}
            }

            // Caption pill.
            if caption.is_some() && cap_w > 0.0 {
                let (x, y) = (tip.0 + cap_off.0, tip.1 + cap_off.1);
                if let Some(p) = rounded_rect(x, y, cap_w, cap_h, cap_h / 2.0) {
                    pm.fill_path(&p, &paint_of(bgra(0, 0, 0, 226)), sk::FillRule::Winding, sk::Transform::identity(), None);
                    pm.stroke_path(&p, &paint_of(bgra(255, 255, 255, 30)), &stroke(1.0 * scale), sk::Transform::identity(), None);
                }
            }
        }
        if let Some((tp, tx, ty)) = &text_draw {
            if s.cursor_visible {
                pm.draw_pixmap(*tx, *ty, tp.as_ref(), &sk::PixmapPaint::default(), sk::Transform::identity(), None);
            }
        }
        drop(pm);
        self.cursor.present(origin.0.round() as i32, origin.1.round() as i32, (opacity * 255.0) as u8);
    }

    fn anno_bounds(&mut self, a: &Annotation, scale: f32) -> Option<Rect> {
        let width = a.width.unwrap_or(4.0).max(1.0);
        let m = (width * 3.0 + 14.0 * scale).ceil() as i32;
        let r = match &a.shape {
            Shape::Arrow { from, to } => bbox(&[*from, *to]),
            Shape::Box { rect } | Shape::Highlight { rect } => Some(*rect),
            Shape::Circle { center, radius } => {
                Some(Rect::new(center.x - radius, center.y - radius, radius * 2, radius * 2))
            }
            Shape::Text { at, text, size } => {
                let px = (size.unwrap_or(15.0) * scale).round() as i32;
                let (tw, th) = self.text.measure(&clip_text(text, 140), px);
                let pad = (12.0 * scale) as i32;
                Some(Rect::new(at.x, at.y, tw + pad * 2, th + pad))
            }
            Shape::Path { points } => bbox(points),
        }?;
        Some(Rect::new(r.x - m, r.y - m, r.w + 2 * m, r.h + 2 * m))
    }

    fn anno_layer(&mut self, s: &mut Scene, now: Instant) {
        // Drop expired annotations.
        let before = s.annos.len();
        s.annos.retain(|a| a.a.ttl_ms.map(|t| (now - a.added).as_millis() < t as u128).unwrap_or(true));
        if s.annos.len() != before {
            s.annos_dirty = true;
        }
        let animating = s.annos_animating(now);
        if !s.annos_dirty && !animating {
            return;
        }
        s.annos_dirty = false;
        if s.annos.is_empty() {
            self.annos.hide();
            self.annos_visible_until_fade = false;
            return;
        }
        let scale = s
            .annos
            .first()
            .map(|a| monitor_at(anchor(&a.a.shape)).1)
            .unwrap_or(1.0);
        let mut bounds: Option<Rect> = None;
        for a in &s.annos {
            if let Some(b) = self.anno_bounds(&a.a, scale) {
                bounds = Some(match bounds {
                    Some(u) => union(u, b),
                    None => b,
                });
            }
        }
        let Some(b) = bounds else {
            self.annos.hide();
            return;
        };
        // Only the visible desktop needs pixels: a full-screen shape or wild coordinates
        // must not allocate (and clear, and present) a surface larger than the screens.
        let desktop = unsafe {
            Rect::new(
                GetSystemMetrics(SM_XVIRTUALSCREEN),
                GetSystemMetrics(SM_YVIRTUALSCREEN),
                GetSystemMetrics(SM_CXVIRTUALSCREEN),
                GetSystemMetrics(SM_CYVIRTUALSCREEN),
            )
        };
        let Some(b) = (if desktop.is_empty() { Some(b) } else { b.intersect(&desktop) }) else {
            self.annos.hide();
            return;
        };
        let b = Rect::new(b.x, b.y, b.w.min(16384), b.h.min(16384));
        if !self.annos.resize(b.w, b.h) {
            return;
        }

        // Pre-rasterize text labels (needs &mut self.text while canvas borrows self.annos).
        let mut labels: Vec<(sk::Pixmap, Point, (u8, u8, u8, u8), f32)> = Vec::new();
        for a in &s.annos {
            if let Shape::Text { at, text, size } = &a.a.shape {
                let alpha = Scene::anno_alpha(a, now);
                let bg = a.a.color.as_deref().and_then(parse_color).unwrap_or((0, 0, 0, 230));
                let lum = 0.299 * bg.0 as f32 + 0.587 * bg.1 as f32 + 0.114 * bg.2 as f32;
                let fg = if lum > 150.0 { (0, 0, 0, 255) } else { (255, 255, 255, 255) };
                let px = (size.unwrap_or(15.0) * scale).round() as i32;
                if let Some(pm) = self.text.raster(&clip_text(text, 140), px, mul_alpha(fg, alpha)) {
                    labels.push((pm.clone(), *at, mul_alpha(bg, alpha), alpha));
                }
            }
        }

        let Some(mut pm) = self.annos.canvas() else { return };
        let off = (b.x as f32, b.y as f32);
        let lp = |p: Point| (p.x as f32 - off.0, p.y as f32 - off.1);
        let id = sk::Transform::identity();

        for a in &s.annos {
            let alpha = Scene::anno_alpha(a, now);
            if alpha <= 0.0 {
                continue;
            }
            let base = a.a.color.as_deref().and_then(parse_color).unwrap_or((ACCENT.0, ACCENT.1, ACCENT.2, 255));
            let c = mul_alpha(base, alpha);
            let col = bgra(c.0, c.1, c.2, c.3);
            let shadow = bgra(0, 0, 0, (90.0 * alpha) as u8);
            let width = a.a.width.unwrap_or(4.0).max(1.0);
            let stroke_with_shadow = |pm: &mut sk::PixmapMut, path: &sk::Path| {
                pm.stroke_path(path, &paint_of(shadow), &stroke(width + 3.0 * scale), id, None);
                pm.stroke_path(path, &paint_of(col), &stroke(width), id, None);
            };
            match &a.a.shape {
                Shape::Arrow { from, to } => {
                    let (x0, y0) = lp(*from);
                    let (x1, y1) = lp(*to);
                    let (dx, dy) = (x1 - x0, y1 - y0);
                    let len = (dx * dx + dy * dy).sqrt().max(0.001);
                    let (ux, uy) = (dx / len, dy / len);
                    let head = (width * 3.2 + 8.0 * scale).min(len * 0.6);
                    let (bx, by) = (x1 - ux * head * 0.85, y1 - uy * head * 0.85);
                    if let Some(shaft) = line_path(&[(x0, y0), (bx, by)]) {
                        stroke_with_shadow(&mut pm, &shaft);
                    }
                    let (px, py) = (-uy, ux);
                    let mut pb = sk::PathBuilder::new();
                    pb.move_to(x1, y1);
                    pb.line_to(x1 - ux * head + px * head * 0.55, y1 - uy * head + py * head * 0.55);
                    pb.line_to(x1 - ux * head - px * head * 0.55, y1 - uy * head - py * head * 0.55);
                    pb.close();
                    if let Some(tri) = pb.finish() {
                        pm.stroke_path(&tri, &paint_of(shadow), &stroke(3.0 * scale), id, None);
                        pm.fill_path(&tri, &paint_of(col), sk::FillRule::Winding, id, None);
                    }
                }
                Shape::Box { rect } => {
                    let (x, y) = lp(Point::new(rect.x, rect.y));
                    if let Some(p) = rounded_rect(x, y, rect.w as f32, rect.h as f32, 10.0 * scale) {
                        stroke_with_shadow(&mut pm, &p);
                    }
                }
                Shape::Highlight { rect } => {
                    let (x, y) = lp(Point::new(rect.x, rect.y));
                    if let Some(p) = rounded_rect(x, y, rect.w as f32, rect.h as f32, 8.0 * scale) {
                        let fa = if base.3 < 255 { base.3 as f32 } else { 52.0 } * alpha;
                        pm.fill_path(&p, &paint_of(bgra(base.0, base.1, base.2, fa as u8)), sk::FillRule::Winding, id, None);
                        pm.stroke_path(&p, &paint_of(col), &stroke(2.0 * scale), id, None);
                    }
                }
                Shape::Circle { center, radius } => {
                    let (cx, cy) = lp(*center);
                    if let Some(p) = sk::PathBuilder::from_circle(cx, cy, (*radius).max(1) as f32) {
                        stroke_with_shadow(&mut pm, &p);
                    }
                }
                Shape::Path { points } => {
                    let pts: Vec<(f32, f32)> = points.iter().map(|p| lp(*p)).collect();
                    if let Some(p) = line_path(&pts) {
                        stroke_with_shadow(&mut pm, &p);
                    }
                }
                Shape::Text { .. } => {}
            }
        }
        for (tp, at, bg, _alpha) in &labels {
            let (x, y) = lp(*at);
            let pad = 12.0 * scale;
            let (w, h) = (tp.width() as f32 + pad * 2.0, tp.height() as f32 + pad);
            if let Some(p) = rounded_rect(x, y, w, h, h / 2.0) {
                pm.fill_path(&p, &paint_of(bgra(bg.0, bg.1, bg.2, bg.3)), sk::FillRule::Winding, id, None);
                pm.stroke_path(&p, &paint_of(bgra(255, 255, 255, bg.3 / 7)), &stroke(1.0 * scale), id, None);
            }
            pm.draw_pixmap(
                (x + pad).round() as i32,
                (y + (h - tp.height() as f32) / 2.0).round() as i32,
                tp.as_ref(),
                &sk::PixmapPaint::default(),
                id,
                None,
            );
        }
        drop(pm);
        self.annos.present(b.x, b.y, 255);
        self.annos_visible_until_fade = true;
    }

    fn border_layer(&mut self, s: &mut Scene, now: Instant) {
        let mut opacity = if s.border_on { 1.0 } else { 0.0 };
        if let Some((start, on)) = s.border_fade {
            let t = ((now - start).as_secs_f32() * 1000.0 / 260.0).min(1.0);
            opacity = if on { t } else { 1.0 - t };
            if t >= 1.0 {
                s.border_fade = None;
            }
        }
        if opacity <= 0.0 {
            for l in &mut self.border {
                l.hide();
            }
            return;
        }
        let anchor = if s.cursor_visible {
            Point::new(s.cursor_pos.0 as i32, s.cursor_pos.1 as i32)
        } else {
            primary_point()
        };
        let (mon, scale) = monitor_at(anchor);
        s.border_monitor = Some(mon);
        let t = (14.0 * scale).ceil() as i32;
        let since = (now - s.border_since).as_secs_f32();
        let breathe = 0.72 + 0.28 * ((since * std::f32::consts::TAU / 2.6).sin() * 0.5 + 0.5);
        // The gradient only depends on the strip sizes. Rasterize it once at full strength and
        // animate the breathing through the layer's constant alpha (a uniform scale of the
        // same pixels), so each frame only re-presents the existing bitmaps.
        let peak = 200u8;
        let alpha = (opacity * breathe * 255.0).round().clamp(0.0, 255.0) as u8;
        let key = (mon.w, mon.h, t);
        let redraw = self.border_drawn != Some(key);
        self.border_drawn = Some(key);
        // (x, y, w, h, gradient start (edge) -> end (inward))
        let strips = [
            (mon.x, mon.y, mon.w, t, (0.0, 0.0), (0.0, t as f32)),
            (mon.x, mon.y + mon.h - t, mon.w, t, (0.0, t as f32), (0.0, 0.0)),
            (mon.x, mon.y, t, mon.h, (0.0, 0.0), (t as f32, 0.0)),
            (mon.x + mon.w - t, mon.y, t, mon.h, (t as f32, 0.0), (0.0, 0.0)),
        ];
        for (layer, (x, y, w, h, g0, g1)) in self.border.iter_mut().zip(strips) {
            if !layer.resize(w, h) {
                self.border_drawn = None;
                continue;
            }
            if !redraw {
                layer.present(x, y, alpha);
                continue;
            }
            let Some(mut pm) = layer.canvas() else { continue };
            if let Some(shader) = sk::LinearGradient::new(
                sk::Point::from_xy(g0.0, g0.1),
                sk::Point::from_xy(g1.0, g1.1),
                vec![
                    sk::GradientStop::new(0.0, accent(peak)),
                    sk::GradientStop::new(0.18, accent(peak / 2)),
                    sk::GradientStop::new(1.0, accent(0)),
                ],
                sk::SpreadMode::Pad,
                sk::Transform::identity(),
            ) {
                let mut p = sk::Paint::default();
                p.shader = shader;
                if let Some(r) = sk::Rect::from_xywh(0.0, 0.0, w as f32, h as f32) {
                    pm.fill_rect(r, &p, sk::Transform::identity(), None);
                }
            }
            drop(pm);
            layer.present(x, y, alpha);
        }
    }

    fn raise_all(&self) {
        self.cursor.raise();
        self.annos.raise();
        for l in &self.border {
            l.raise();
        }
    }
}

fn anchor(shape: &Shape) -> Point {
    match shape {
        Shape::Arrow { to, .. } => *to,
        Shape::Box { rect } | Shape::Highlight { rect } => rect.center(),
        Shape::Circle { center, .. } => *center,
        Shape::Text { at, .. } => *at,
        Shape::Path { points } => points.first().copied().unwrap_or_default(),
    }
}

fn bbox(points: &[Point]) -> Option<Rect> {
    let first = points.first()?;
    let (mut x0, mut y0, mut x1, mut y1) = (first.x, first.y, first.x, first.y);
    for p in points {
        x0 = x0.min(p.x);
        y0 = y0.min(p.y);
        x1 = x1.max(p.x);
        y1 = y1.max(p.y);
    }
    Some(Rect::new(x0, y0, (x1 - x0).max(1), (y1 - y0).max(1)))
}

fn union(a: Rect, b: Rect) -> Rect {
    let x0 = a.x.min(b.x);
    let y0 = a.y.min(b.y);
    let x1 = (a.x + a.w).max(b.x + b.w);
    let y1 = (a.y + a.h).max(b.y + b.h);
    Rect::new(x0, y0, x1 - x0, y1 - y0)
}

// ───────────────────────────── thread ─────────────────────────────

fn overlay_thread(rx: Receiver<Cmd>, ready: Sender<std::result::Result<u32, String>>) {
    unsafe {
        let hinst = match GetModuleHandleW(None) {
            Ok(h) => h,
            Err(e) => {
                let _ = ready.send(Err(e.to_string()));
                return;
            }
        };
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            hInstance: hinst.into(),
            lpszClassName: w!("ParachuteOverlay"),
            ..Default::default()
        };
        RegisterClassExW(&wc); // 0 if already registered — fine

        let make = || Layer::new();
        let (Some(cursor), Some(annos), Some(b0), Some(b1), Some(b2), Some(b3)) =
            (make(), make(), make(), make(), make(), make())
        else {
            let _ = ready.send(Err("could not create overlay windows".into()));
            return;
        };
        let mut r = Renderer { cursor, annos, border: [b0, b1, b2, b3], text: TextCache::new(), annos_visible_until_fade: false, border_drawn: None };
        let mut scene = Scene::new();
        let _ = ready.send(Ok(GetCurrentThreadId()));

        let mut frame_timer: usize = 0;
        let slow_timer = SetTimer(None, 0, 2000, None);
        let mut last_raise = Instant::now();
        let mut msg = MSG::default();

        loop {
            let got = GetMessageW(&mut msg, None, 0, 0);
            if got.0 == 0 || got.0 == -1 {
                break;
            }
            let mut need_render = false;
            match msg.message {
                WM_OVERLAY_CMD => {
                    while let Ok(cmd) = rx.try_recv() {
                        scene.apply(cmd);
                    }
                    need_render = true;
                }
                WM_TIMER if msg.hwnd.is_invalid() || msg.hwnd.0.is_null() => {
                    need_render = true;
                    if msg.wParam.0 == slow_timer && last_raise.elapsed() >= TOPMOST_EVERY {
                        r.raise_all();
                        last_raise = Instant::now();
                    }
                }
                _ => {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            if !need_render {
                continue;
            }
            let now = Instant::now();
            r.cursor_layer(&mut scene, now);
            r.anno_layer(&mut scene, now);
            r.border_layer(&mut scene, now);

            let animating = scene.cursor_animating(now)
                || scene.annos_animating(now)
                || scene.border_on
                || scene.border_fade.is_some()
                || scene.has_ttl();
            if animating && frame_timer == 0 {
                frame_timer = SetTimer(None, 0, FRAME_MS, None);
            } else if !animating && frame_timer != 0 {
                let _ = KillTimer(None, frame_timer);
                frame_timer = 0;
            }
        }
        if frame_timer != 0 {
            let _ = KillTimer(None, frame_timer);
        }
        let _ = KillTimer(None, slow_timer);
        drop(r);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colors_parse() {
        assert_eq!(parse_color("#ff0080"), Some((255, 0, 128, 255)));
        assert_eq!(parse_color("FF008040"), Some((255, 0, 128, 64)));
        assert_eq!(parse_color("#fff"), Some((255, 255, 255, 255)));
        assert_eq!(parse_color("nope"), None);
    }
}
