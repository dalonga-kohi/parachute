//! Shared data types. All coordinates here are **physical virtual-screen pixels**
//! (the coordinate space of `SetCursorPos` under per-monitor-v2 DPI awareness),
//! unless a field says otherwise. The agent converts model-space (screenshot)
//! coordinates into this space before handing actions to the platform.

use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::Instant;

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq, Hash)]
pub struct Point {
    pub x: i32,
    pub y: i32,
}

impl Point {
    pub const fn new(x: i32, y: i32) -> Self {
        Self { x, y }
    }
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq, Hash)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    pub const fn new(x: i32, y: i32, w: i32, h: i32) -> Self {
        Self { x, y, w, h }
    }
    pub fn center(&self) -> Point {
        Point::new(self.x + self.w / 2, self.y + self.h / 2)
    }
    pub fn contains(&self, p: Point) -> bool {
        p.x >= self.x && p.y >= self.y && p.x < self.x + self.w && p.y < self.y + self.h
    }
    pub fn is_empty(&self) -> bool {
        self.w <= 0 || self.h <= 0
    }
    pub fn intersect(&self, o: &Rect) -> Option<Rect> {
        let x0 = self.x.max(o.x);
        let y0 = self.y.max(o.y);
        let x1 = (self.x + self.w).min(o.x + o.w);
        let y1 = (self.y + self.h).min(o.y + o.h);
        (x1 > x0 && y1 > y0).then(|| Rect::new(x0, y0, x1 - x0, y1 - y0))
    }
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MouseButton {
    #[default]
    Left,
    Right,
    Middle,
}

/// A low-level action the platform layer executes.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Action {
    /// Move the pointer (glides the agent cursor; may or may not move the real cursor, see `CursorMode`).
    MoveMouse { to: Point },
    /// Park the user's real cursor at a point and leave it there (opens hover menus/tooltips
    /// even in `CursorMode::Restore`).
    Hover { at: Point },
    /// Click at a point (or the current agent-cursor position when `at` is None). `count` 1..=3.
    Click { at: Option<Point>, button: MouseButton, count: u8 },
    /// Press at path[0], move through the points, release at the last one.
    Drag { path: Vec<Point>, button: MouseButton },
    /// Scroll by wheel notches (positive dy = down, positive dx = right) at a point.
    Scroll { at: Option<Point>, dx: i32, dy: i32 },
    /// Type Unicode text into the focused control (KEYEVENTF_UNICODE, handles emoji/surrogates, \n => Enter, \t => Tab).
    TypeText { text: String },
    /// Press a key chord, e.g. ["ctrl","shift","t"], ["enter"], ["win","r"], ["alt","f4"], ["f5"], ["pagedown"].
    KeyCombo { keys: Vec<String> },
    /// Hold modifier keys down while clicking etc. is expressed with KeyCombo + Click; no separate hold action.
    /// Invoke a UI-Automation element from the latest snapshot without touching the user's mouse
    /// (Invoke → Toggle → SelectionItem.Select → ExpandCollapse → LegacyIAccessible.DoDefaultAction → click center).
    ElementInvoke { element_id: String },
    /// Set the value of an editable element (ValuePattern.SetValue; falls back to focus + select-all + type).
    ElementSetValue { element_id: String, value: String },
    /// Give keyboard focus to an element (SetFocus).
    ElementFocus { element_id: String },
    /// Scroll an element into view (ScrollItemPattern).
    ElementScrollIntoView { element_id: String },
    /// Bring a top-level window to the foreground (restoring it if minimized).
    FocusWindow { hwnd: i64 },
    /// Launch an app / open a file, folder or URL via the shell (ShellExecuteW "open"), e.g. "notepad", "https://…", "ms-settings:".
    Launch { target: String, args: Option<String> },
    /// Sleep.
    Wait { ms: u32 },
}

/// How pointer actions treat the user's real mouse cursor.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CursorMode {
    /// Agent has its own (overlay) cursor; real cursor is moved only for the instant of a click/drag
    /// and restored to where the user left it. Element actions never touch it.
    #[default]
    Restore,
    /// Real cursor follows the agent (classic computer use).
    Follow,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ActionReport {
    pub ok: bool,
    /// Short human/model-readable note, e.g. "invoked via InvokePattern" or an error.
    pub note: String,
    pub elapsed_ms: u32,
}

/// One captured frame (BGRA8, top-down rows).
#[derive(Clone, Debug)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    /// Bytes per row (>= width*4).
    pub stride: u32,
    pub bgra: Arc<Vec<u8>>,
    /// Top-left of this frame in virtual-screen physical pixels (monitor origin).
    pub origin: Point,
    /// Monotonic sequence number; increases whenever the screen content changed.
    pub seq: u64,
    pub captured_at: Instant,
    /// Where the *user's* real cursor was, in virtual-screen pixels, if known.
    pub cursor: Option<Point>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct MonitorInfo {
    pub index: usize,
    pub name: String,
    /// Bounds in virtual-screen physical pixels.
    pub rect: Rect,
    pub primary: bool,
    /// DPI scale, 1.0 = 96 dpi.
    pub scale: f32,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct WindowInfo {
    pub hwnd: i64,
    pub title: String,
    pub process: String,
    pub rect: Rect,
    pub minimized: bool,
    pub foreground: bool,
}

/// A UI-Automation element from a snapshot. `id` ("e1", "e2", …) is valid until the next snapshot.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct UiElement {
    pub id: String,
    /// Control type, lowercase: "button", "edit", "hyperlink", "menuitem", "listitem", "tabitem", "checkbox", …
    pub role: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    pub rect: Rect,
    pub enabled: bool,
    pub focused: bool,
    /// Depth in the tree below the window (0 = window's direct children).
    pub depth: u16,
    /// Supported actionable patterns: "invoke", "toggle", "value", "select", "expand", "scroll", "text".
    pub patterns: Vec<String>,
    /// Toggle state / selection / expand state when relevant, e.g. "on", "off", "selected", "expanded".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct UiSnapshot {
    pub window: Option<WindowInfo>,
    pub elements: Vec<UiElement>,
    /// True when the element budget was hit and the list is incomplete.
    pub truncated: bool,
    pub elapsed_ms: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SnapshotOptions {
    /// Maximum number of elements to return.
    pub max_elements: usize,
    /// Hard time budget; return what was collected so far when exceeded.
    pub budget_ms: u32,
    /// Only elements intersecting this rect (virtual-screen pixels); None = window bounds.
    pub clip: Option<Rect>,
}

impl Default for SnapshotOptions {
    fn default() -> Self {
        Self { max_elements: 400, budget_ms: 120, clip: None }
    }
}

/// Things the model (or the app) can draw on the screen overlay.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(tag = "shape", rename_all = "snake_case")]
pub enum Shape {
    Arrow { from: Point, to: Point },
    Box { rect: Rect },
    Circle { center: Point, radius: i32 },
    /// Semi-transparent filled highlight.
    Highlight { rect: Rect },
    /// A label with a rounded background.
    Text { at: Point, text: String, size: Option<f32> },
    /// Freehand polyline.
    Path { points: Vec<Point> },
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Annotation {
    /// Optional id so it can be removed individually.
    pub id: Option<String>,
    #[serde(flatten)]
    pub shape: Shape,
    /// "#RRGGBB" or "#RRGGBBAA"; default is the agent accent color.
    pub color: Option<String>,
    /// Stroke width in physical pixels, default 4.
    pub width: Option<f32>,
    /// Auto-remove after this many ms; None = until cleared.
    pub ttl_ms: Option<u32>,
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CursorState {
    #[default]
    Idle,
    Thinking,
    Moving,
    Clicking,
    Typing,
    Dragging,
    Scrolling,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum VoiceEvent {
    /// Listening state changed.
    Listening(bool),
    /// Interim hypothesis (may change).
    Partial(String),
    Sound(String),
    /// Final utterance text.
    Final(String),
    /// TTS started/stopped speaking.
    Speaking(bool),
    /// Speech model download or loading progress.
    Status(String),
    Error(String),
}

/// Events the agent emits to the UI.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AgentEvent {
    RunStarted { task: String },
    LiveReady,
    Status { text: String },
    /// Streaming assistant text (narration to the user).
    AssistantDelta { text: String },
    AssistantMessage { text: String },
    ActionStarted { summary: String },
    ActionFinished { summary: String, ok: bool, ms: u32 },
    Observation { seq: u64, width: u32, height: u32, elements: usize, bytes: usize },
    /// Per-step latency breakdown in ms.
    StepTiming { step: u32, model_first_token_ms: u32, model_total_ms: u32, act_ms: u32, observe_ms: u32 },
    Usage { input_tokens: u64, output_tokens: u64 },
    Error { message: String },
    RunFinished { summary: String, steps: u32, ok: bool },
}
