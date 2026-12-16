//! Tool schema (one `parachute` namespace) and parsing of model tool calls into platform actions.

use crate::frame::ModelSpace;
use crate::types::{Action, Annotation, CursorState, MouseButton, Point, Rect, Shape};
use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};
use std::collections::HashMap;

pub const NAMESPACE: &str = "parachute";
/// Longest fixed pause a `wait` step may add.
pub const MAX_WAIT_MS: u32 = 1500;

/// The single namespace tool sent with every request. Descriptions are kept short: they are
/// re-read on every turn and tokens cost latency.
pub fn tool_schema() -> Value {
    let xy = json!({"type": "number"});
    let step = json!({
        "type": "object",
        "properties": {
            "do": {"type": "string", "enum": [
                "click", "click_element", "move", "hover", "drag", "scroll", "type", "set_value",
                "key", "scroll_into_view", "focus_element", "focus_window", "launch", "shortcut"
            ]},
            "x": xy, "y": xy,
            "button": {"type": "string", "enum": ["left", "right", "middle"]},
            "count": {"type": "integer", "minimum": 1, "maximum": 3, "description": "2 = double-click"},
            "id": {"type": "string", "description": "element id from the latest observation, e.g. e12"},
            "path": {"type": "array", "items": {"type": "array", "items": {"type": "number"}, "minItems": 2, "maxItems": 2}, "description": "drag points [[x,y],...]"},
            "dy": {"type": "integer", "description": "wheel notches, + = down"},
            "dx": {"type": "integer", "description": "wheel notches, + = right"},
            "text": {"type": "string"},
            "keys": {"type": "array", "items": {"type": "string"}, "description": "chord, e.g. [\"ctrl\",\"l\"], [\"enter\"], [\"win\",\"r\"]"},
            "repeat": {"type": "integer", "minimum": 1, "maximum": 32, "description": "key step only, e.g. Tab 4 times to navigate a form"},
            "hwnd": {"type": "integer"},
            "target": {"type": "string", "description": "app name (e.g. spotify, chrome), path, URL (e.g. https://youtube.com) or ms-settings: URI. For shortcut use files, calculator, settings, display, sound, task_manager, mute, louder, quieter, play_pause, next_track, github, web_search, github_search, spotify_search, vscode, new_tab, reopen_tab or next_tab. Searches use text. Tab shortcuts require a focused browser."},
            "args": {"type": "string"}
        },
        "required": ["do"],
        "additionalProperties": false
    });
    let pt = json!({"type": "array", "items": {"type": "number"}, "minItems": 2, "maxItems": 2});
    let shape = json!({
        "type": "object",
        "properties": {
            "kind": {"type": "string", "enum": ["arrow", "box", "circle", "highlight", "text", "path"]},
            "from": pt, "to": pt,
            "x": {"type": "number"}, "y": {"type": "number"},
            "w": {"type": "number"}, "h": {"type": "number"},
            "r": {"type": "number", "description": "circle radius"},
            "text": {"type": "string"},
            "size": {"type": "number"},
            "points": {"type": "array", "items": pt},
            "color": {"type": "string", "description": "#RRGGBB"},
            "ttl_ms": {"type": "integer"},
            "id": {"type": "string"}
        },
        "required": ["kind"],
        "additionalProperties": false
    });
    json!({
        "type": "namespace",
        "name": NAMESPACE,
        "description": "Control the user's Windows PC. Coordinates are screenshot pixels.",
        "tools": [
            {
                "type": "function",
                "name": "act",
                "description": "Run a batch of input steps in order, no round trip between them. Stops at the first failing step. Returns a fresh observation unless observe=false.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "steps": {"type": "array", "items": step, "minItems": 1},
                        "observe": {"type": "boolean"},
                        "review": {"type": "string", "enum": ["send", "delete", "purchase"], "description": "set when this batch sends a message, email or post, permanently deletes something, or pays"}
                    },
                    "required": ["steps"],
                    "additionalProperties": false
                }
            },
            {
                "type": "function",
                "name": "draw",
                "description": "Draw on the user's screen to point things out (not visible in your screenshots).",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "shapes": {"type": "array", "items": shape, "minItems": 1},
                        "clear_first": {"type": "boolean"}
                    },
                    "required": ["shapes"],
                    "additionalProperties": false
                }
            },
            {
                "type": "function",
                "name": "clear_drawings",
                "description": "Remove drawings (one by id, or all).",
                "parameters": {"type": "object", "properties": {"id": {"type": "string"}}, "additionalProperties": false}
            },
            {
                "type": "function",
                "name": "say",
                "description": "Tell the user something mid-task (spoken aloud if voice is on).",
                "parameters": {"type": "object", "properties": {"text": {"type": "string"}}, "required": ["text"], "additionalProperties": false}
            },
            {
                "type": "function",
                "name": "watch",
                "description": "Wait until the screen changes or the timeout passes, then observe. Use for loads or to follow along live.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "seconds": {"type": "number", "minimum": 0.1, "maximum": 60},
                        "reason": {"type": "string"}
                    },
                    "required": ["seconds"],
                    "additionalProperties": false
                }
            },
            {
                "type": "function",
                "name": "list_windows",
                "description": "List open top-level windows with hwnd.",
                "parameters": {"type": "object", "properties": {}, "additionalProperties": false}
            },
            {
                "type": "function",
                "name": "done",
                "description": "Finish the task. summary is your reply to the user: what you did, or the complete answer when they asked for information.",
                "parameters": {"type": "object", "properties": {"summary": {"type": "string"}}, "required": ["summary"], "additionalProperties": false}
            }
        ]
    })
}

/// Normalise a function name that may come back namespaced ("parachute.act", "parachute__act").
pub fn base_name(name: &str) -> &str {
    let n = name.rsplit('.').next().unwrap_or(name);
    n.rsplit("__").next().unwrap_or(n)
}

/// One executable step: the platform action plus how to animate the agent cursor.
#[derive(Clone, Debug, PartialEq)]
pub struct PlannedStep {
    /// Short label for events/captions, e.g. `click 402,88` or `type "hello"`.
    pub summary: String,
    /// None for `wait` (handled by the agent so it is cancellable).
    pub action: Option<Action>,
    pub wait_ms: u32,
    /// Where to glide the agent cursor first (screen px) and with which state.
    pub cursor: Option<(Point, CursorState)>,
    /// Ripple after the action (clicks).
    pub ripple: Option<(Point, MouseButton)>,
    pub caption: &'static str,
}

fn num(v: &Value, k: &str) -> Result<f32> {
    v.get(k)
        .and_then(Value::as_f64)
        .map(|f| f as f32)
        .ok_or_else(|| anyhow!("missing number `{k}`"))
}

fn string<'a>(v: &'a Value, k: &str) -> Result<&'a str> {
    v.get(k).and_then(Value::as_str).ok_or_else(|| anyhow!("missing string `{k}`"))
}

fn button(v: &Value) -> MouseButton {
    match v.get("button").and_then(Value::as_str) {
        Some("right") => MouseButton::Right,
        Some("middle") => MouseButton::Middle,
        _ => MouseButton::Left,
    }
}

fn pair(v: &Value) -> Result<(f32, f32)> {
    let a = v.as_array().ok_or_else(|| anyhow!("point must be [x,y]"))?;
    if a.len() != 2 {
        bail!("point must be [x,y]");
    }
    let x = a[0].as_f64().ok_or_else(|| anyhow!("bad x"))? as f32;
    let y = a[1].as_f64().ok_or_else(|| anyhow!("bad y"))? as f32;
    Ok((x, y))
}

fn element(elements: &HashMap<String, Rect>, id: &str) -> Result<Rect> {
    elements
        .get(id)
        .copied()
        .ok_or_else(|| anyhow!("unknown element id {id} (ids come from the latest observation)"))
}

fn clip(s: &str, n: usize) -> String {
    let mut out: String = s.chars().take(n).collect();
    if s.chars().count() > n {
        out.push('…');
    }
    out.replace('\n', "⏎")
}

/// Parse one `act` step (model space) into a [`PlannedStep`] (screen space).
pub fn plan_step(
    step: &Value,
    map: &ModelSpace,
    elements: &HashMap<String, Rect>,
    last_cursor: Option<Point>,
) -> Result<PlannedStep> {
    let kind = string(step, "do")?;
    let mut p = PlannedStep {
        summary: String::new(),
        action: None,
        wait_ms: 0,
        cursor: None,
        ripple: None,
        caption: "",
    };
    match kind {
        "click" => {
            let (x, y) = (num(step, "x")?, num(step, "y")?);
            let at = map.to_screen(x, y);
            let b = button(step);
            let count = step.get("count").and_then(Value::as_u64).unwrap_or(1).clamp(1, 3) as u8;
            p.summary = match (b, count) {
                (MouseButton::Right, _) => format!("right-click {x:.0},{y:.0}"),
                (_, 2) => format!("double-click {x:.0},{y:.0}"),
                _ => format!("click {x:.0},{y:.0}"),
            };
            p.action = Some(Action::Click { at: Some(at), button: b, count });
            p.cursor = Some((at, CursorState::Clicking));
            p.ripple = Some((at, b));
            p.caption = "Clicking";
        }
        "scroll_into_view" => {
            let id = string(step, "id")?;
            element(elements, id)?;
            p.summary = format!("scroll {id} into view");
            p.action = Some(Action::ElementScrollIntoView { element_id: id.to_string() });
            p.caption = "Scrolling";
        }
        "click_element" => {
            let id = string(step, "id")?;
            let c = element(elements, id)?.center();
            p.summary = format!("click {id}");
            p.action = Some(Action::ElementInvoke { element_id: id.to_string() });
            p.cursor = Some((c, CursorState::Clicking));
            p.ripple = Some((c, MouseButton::Left));
            p.caption = "Clicking";
        }
        "move" => {
            let (x, y) = (num(step, "x")?, num(step, "y")?);
            let to = map.to_screen(x, y);
            p.summary = format!("move {x:.0},{y:.0}");
            p.action = Some(Action::MoveMouse { to });
            p.cursor = Some((to, CursorState::Moving));
            p.caption = "Moving";
        }
        "hover" => {
            let (x, y) = (num(step, "x")?, num(step, "y")?);
            let to = map.to_screen(x, y);
            p.summary = format!("hover {x:.0},{y:.0}");
            p.action = Some(Action::Hover { at: to });
            p.cursor = Some((to, CursorState::Moving));
            p.caption = "Hovering";
        }
        "drag" => {
            let pts = step
                .get("path")
                .and_then(Value::as_array)
                .ok_or_else(|| anyhow!("missing `path`"))?
                .iter()
                .map(|v| pair(v).map(|(x, y)| map.to_screen(x, y)))
                .collect::<Result<Vec<_>>>()?;
            if pts.len() < 2 {
                bail!("drag path needs at least 2 points");
            }
            p.summary = format!("drag {} pts", pts.len());
            p.cursor = Some((pts[0], CursorState::Dragging));
            p.action = Some(Action::Drag { path: pts, button: button(step) });
            p.caption = "Dragging";
        }
        "scroll" => {
            let (x, y) = (num(step, "x")?, num(step, "y")?);
            let at = map.to_screen(x, y);
            let dy = step.get("dy").and_then(Value::as_i64).unwrap_or(0).clamp(-50, 50) as i32;
            let dx = step.get("dx").and_then(Value::as_i64).unwrap_or(0).clamp(-50, 50) as i32;
            if dx == 0 && dy == 0 {
                bail!("scroll needs dy or dx");
            }
            p.summary = format!("scroll {dy:+} at {x:.0},{y:.0}");
            p.action = Some(Action::Scroll { at: Some(at), dx, dy });
            p.cursor = Some((at, CursorState::Scrolling));
            p.caption = "Scrolling";
        }
        "type" => {
            let text = string(step, "text")?;
            p.summary = format!("type \"{}\"", clip(text, 40));
            p.action = Some(Action::TypeText { text: text.to_string() });
            p.cursor = last_cursor.map(|c| (c, CursorState::Typing));
            p.caption = "Typing";
        }
        "set_value" => {
            let id = string(step, "id")?;
            let text = string(step, "text")?;
            let c = element(elements, id)?.center();
            p.summary = format!("set {id} = \"{}\"", clip(text, 40));
            p.action = Some(Action::ElementSetValue { element_id: id.to_string(), value: text.to_string() });
            p.cursor = Some((c, CursorState::Typing));
            p.caption = "Typing";
        }
        "key" => {
            let keys: Vec<String> = step
                .get("keys")
                .and_then(Value::as_array)
                .ok_or_else(|| anyhow!("missing `keys`"))?
                .iter()
                .filter_map(|k| k.as_str().map(|s| s.trim().to_lowercase()))
                .filter(|s| !s.is_empty())
                .collect();
            if keys.is_empty() {
                bail!("`keys` is empty");
            }
            p.summary = keys.join("+");
            p.action = Some(Action::KeyCombo { keys });
            p.cursor = last_cursor.map(|c| (c, CursorState::Typing));
            p.caption = "Pressing keys";
        }
        "focus_element" => {
            let id = string(step, "id")?;
            let c = element(elements, id)?.center();
            p.summary = format!("focus {id}");
            p.action = Some(Action::ElementFocus { element_id: id.to_string() });
            p.cursor = Some((c, CursorState::Moving));
            p.caption = "Focusing";
        }
        "focus_window" => {
            let hwnd = step.get("hwnd").and_then(Value::as_i64).ok_or_else(|| anyhow!("missing `hwnd`"))?;
            p.summary = format!("focus window {hwnd}");
            p.action = Some(Action::FocusWindow { hwnd });
            p.caption = "Switching window";
        }
        "shortcut" => {
            let target = string(step, "target")?;
            p.action = Some(shortcut(target, step.get("text").and_then(Value::as_str))?);
            p.summary = target.replace('_', " ");
            p.caption = "Shortcut";
        }
        "launch" => {
            let target = launch_target(string(step, "target")?);
            let args = step.get("args").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string);
            p.summary = format!("launch {}", clip(&target, 60));
            p.action = Some(Action::Launch { target, args });
            p.caption = "Opening";
        }
        // Not offered to the model any more: every batch already waits for the screen to settle
        // before observing. Kept short for models that still send one.
        "wait" => {
            let ms = step.get("ms").and_then(Value::as_u64).unwrap_or(300).min(MAX_WAIT_MS as u64) as u32;
            p.summary = format!("wait {ms}ms");
            p.wait_ms = ms;
            p.caption = "Waiting";
        }
        other => bail!("unknown step `{other}`"),
    }
    Ok(p)
}

/// What an `act` batch needs the user to review before it runs, if anything: the model's
/// `review` flag, or a permanent-delete chord (shift+delete) in the steps.
pub fn review_kind(args: &Value) -> Option<&'static str> {
    match args.get("review").and_then(Value::as_str) {
        Some("send") => return Some("send"),
        Some("delete") => return Some("delete"),
        Some("purchase") => return Some("purchase"),
        _ => {}
    }
    let steps = args.get("steps").and_then(Value::as_array)?;
    let permanent_delete = steps.iter().any(|s| {
        let keys: Vec<String> = s.get("keys").and_then(Value::as_array).into_iter().flatten()
            .filter_map(Value::as_str).map(str::to_ascii_lowercase).collect();
        keys.iter().any(|k| k == "shift") && keys.iter().any(|k| k == "delete" || k == "del")
    });
    permanent_delete.then_some("delete")
}

/// A control whose activation sends, deletes or pays, judged from its own role and name, so
/// the review does not depend on the model remembering to ask for it.
pub fn sensitive_control(role: &str, name: &str) -> Option<&'static str> {
    if !matches!(role, "button" | "splitbutton" | "menuitem" | "hyperlink") {
        return None;
    }
    let name = crate::quick::normalize(name);
    let starts = |words: &[&str]| words.iter().any(|w| name == *w || name.starts_with(&format!("{w} ")));
    if starts(&["send", "post", "publish", "submit", "tweet", "reply and send"]) {
        Some("send")
    } else if starts(&["delete", "permanently delete", "empty recycle bin", "empty trash", "erase"]) {
        Some("delete")
    } else if starts(&["pay", "buy", "buy now", "purchase", "place order", "place your order", "checkout", "check out", "confirm purchase", "complete purchase", "transfer"]) {
        Some("purchase")
    } else {
        None
    }
}

/// Parse `act` arguments. Errors name the failing step index (1-based).
pub fn plan_act(
    args: &Value,
    map: &ModelSpace,
    elements: &HashMap<String, Rect>,
    last_cursor: Option<Point>,
) -> Result<(Vec<PlannedStep>, bool)> {
    let steps = args.get("steps").and_then(Value::as_array).ok_or_else(|| anyhow!("missing `steps`"))?;
    if steps.is_empty() {
        bail!("`steps` is empty");
    }
    let observe = args.get("observe").and_then(Value::as_bool).unwrap_or(true);
    let mut cursor = last_cursor;
    let mut out = Vec::with_capacity(steps.len());
    for (i, s) in steps.iter().enumerate() {
        let p = plan_step(s, map, elements, cursor).map_err(|e| anyhow!("step {}: {e}", i + 1))?;
        if let Some((c, _)) = p.cursor {
            cursor = Some(c);
        }
        // Models often fill every field (`"repeat": 1` or `null` on a click). That must
        // never fail the batch: only key and scroll steps repeat, everything else runs once.
        let repeat = match &p.action {
            Some(Action::KeyCombo { .. } | Action::Scroll { .. }) => repeat_count(s.get("repeat")),
            _ => 1,
        };
        // Preserve cancellation and error reporting between individual presses.
        out.extend(std::iter::repeat_n(p, repeat as usize));
    }
    Ok((out, observe))
}

/// A bare domain such as `youtube.com` or `www.youtube.com/watch?v=x` is a web address to
/// Windows only with a scheme; without one, opening it fails with "not found".
pub fn launch_target(target: &str) -> String {
    let t = target.trim();
    let host = t.split(['/', '?', '#']).next().unwrap_or("");
    let tld = host.rsplit('.').next().unwrap_or("");
    let file_ext = ["exe", "lnk", "bat", "cmd", "msc", "msi", "ps1", "txt", "pdf", "docx", "xlsx", "png", "jpg", "html", "url"];
    let is_domain = !t.contains("://")
        && !t.contains(['\\', ' ', ':'])
        && host.contains('.')
        && !host.starts_with('.')
        && host.split('.').all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'))
        && (2..=12).contains(&tld.len())
        && tld.chars().all(|c| c.is_ascii_alphabetic())
        && !file_ext.contains(&tld.to_ascii_lowercase().as_str());
    if is_domain { format!("https://{t}") } else { t.to_string() }
}

/// `repeat` as a count from 1 to 32; missing, null, zero or non-numbers mean once.
fn repeat_count(v: Option<&Value>) -> u64 {
    v.and_then(|n| n.as_u64().or_else(|| n.as_f64().filter(|f| f.is_finite() && *f > 0.0).map(|f| f.round() as u64)))
        .unwrap_or(1)
        .clamp(1, 32)
}

fn parse_color(s: Option<&str>) -> Option<String> {
    let s = s?.trim();
    let hex = s.strip_prefix('#').unwrap_or(s);
    (matches!(hex.len(), 6 | 8) && hex.chars().all(|c| c.is_ascii_hexdigit())).then(|| format!("#{hex}"))
}

/// Parse `draw` shapes (model space) into screen-space annotations.
pub fn plan_draw(args: &Value, map: &ModelSpace) -> Result<(Vec<Annotation>, bool)> {
    let shapes = args.get("shapes").and_then(Value::as_array).ok_or_else(|| anyhow!("missing `shapes`"))?;
    let clear_first = args.get("clear_first").and_then(Value::as_bool).unwrap_or(false);
    let rect = |s: &Value| -> Result<Rect> {
        let (x, y, w, h) = (num(s, "x")?, num(s, "y")?, num(s, "w")?, num(s, "h")?);
        let a = map.to_screen(x, y);
        let b = map.to_screen(x + w, y + h);
        Ok(Rect::new(a.x, a.y, (b.x - a.x).max(1), (b.y - a.y).max(1)))
    };
    let mut out = Vec::with_capacity(shapes.len());
    for (i, s) in shapes.iter().enumerate() {
        let kind = string(s, "kind").map_err(|e| anyhow!("shape {}: {e}", i + 1))?;
        let shape = (|| -> Result<Shape> {
            Ok(match kind {
                "arrow" => {
                    let (fx, fy) = pair(s.get("from").ok_or_else(|| anyhow!("missing `from`"))?)?;
                    let (tx, ty) = pair(s.get("to").ok_or_else(|| anyhow!("missing `to`"))?)?;
                    Shape::Arrow { from: map.to_screen(fx, fy), to: map.to_screen(tx, ty) }
                }
                "box" => Shape::Box { rect: rect(s)? },
                "highlight" => Shape::Highlight { rect: rect(s)? },
                "circle" => Shape::Circle {
                    center: map.to_screen(num(s, "x")?, num(s, "y")?),
                    radius: (num(s, "r")? * map.scale).round().max(1.0) as i32,
                },
                "text" => Shape::Text {
                    at: map.to_screen(num(s, "x")?, num(s, "y")?),
                    text: string(s, "text")?.to_string(),
                    size: s.get("size").and_then(Value::as_f64).map(|v| v as f32 * map.scale),
                },
                "path" => {
                    let pts = s
                        .get("points")
                        .and_then(Value::as_array)
                        .ok_or_else(|| anyhow!("missing `points`"))?
                        .iter()
                        .map(|v| pair(v).map(|(x, y)| map.to_screen(x, y)))
                        .collect::<Result<Vec<_>>>()?;
                    if pts.len() < 2 {
                        bail!("path needs at least 2 points");
                    }
                    Shape::Path { points: pts }
                }
                other => bail!("unknown shape `{other}`"),
            })
        })()
        .map_err(|e| anyhow!("shape {}: {e}", i + 1))?;
        out.push(Annotation {
            id: s.get("id").and_then(Value::as_str).map(str::to_string),
            shape,
            color: parse_color(s.get("color").and_then(Value::as_str)),
            width: None,
            ttl_ms: s.get("ttl_ms").and_then(Value::as_u64).map(|v| v.min(600_000) as u32),
        });
    }
    Ok((out, clear_first))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map() -> ModelSpace {
        ModelSpace { origin: Point::new(0, 0), scale: 2.0, model_width: 1280, model_height: 720 }
    }

    #[test]
    fn schema_is_namespace() {
        let s = tool_schema();
        assert_eq!(s["type"], "namespace");
        assert_eq!(s["name"], "parachute"); // "computer" is reserved by Responses.
        let names: Vec<_> = s["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
        assert_eq!(names, ["act", "draw", "clear_drawings", "say", "watch", "list_windows", "done"]);
    }

    #[test]
    fn base_names() {
        assert_eq!(base_name("act"), "act");
        assert_eq!(base_name("parachute.act"), "act");
        assert_eq!(base_name("parachute__done"), "done");
    }

    #[test]
    fn repeat_keys_in_order_and_reject_invalid_batches() {
        let plan = |steps: Value| plan_act(&json!({"steps":steps}), &map(), &HashMap::new(), None);
        let (steps, _) = plan(json!([
            {"do":"key","keys":["shift","tab"],"repeat":4},
            {"do":"key","keys":["enter"]}
        ])).unwrap();
        assert_eq!(steps.len(), 5);
        assert!(steps[..4].iter().all(|s| s.summary == "shift+tab"));
        assert_eq!(steps[4].summary, "enter");
        for (given, runs) in [(json!(0), 1), (json!(33), 32), (json!(1.5), 2), (json!(null), 1), (json!("x"), 1)] {
            assert_eq!(plan(json!([{"do":"key","keys":["tab"],"repeat":given}])).unwrap().0.len(), runs);
        }
        assert_eq!(plan(json!([{"do":"scroll","x":1,"y":1,"dy":3,"repeat":2}])).unwrap().0.len(), 2);
    }

    #[test]
    fn repeat_on_other_steps_never_fails_the_batch() {
        // The model filling `repeat` on clicks, launches and waits used to fail every batch,
        // so only key presses worked.
        let (steps, _) = plan_act(&json!({"steps": [
            {"do":"click","x":10,"y":20,"repeat":1},
            {"do":"launch","target":"notepad","repeat":null},
            {"do":"click","x":10,"y":20,"repeat":3},
            {"do":"wait","ms":1,"repeat":2}
        ]}), &map(), &HashMap::new(), None).unwrap();
        assert_eq!(steps.len(), 4);
    }

    #[test]
    fn scroll_into_view_requires_a_current_element() {
        let step = json!({"do":"scroll_into_view","id":"e1"});
        let mut elements = HashMap::new();
        assert!(plan_step(&step, &map(), &elements, None).is_err());
        elements.insert("e1".into(), Rect::new(0, 0, 20, 10));
        let plan = plan_step(&step, &map(), &elements, None).unwrap();
        assert_eq!(plan.action, Some(Action::ElementScrollIntoView { element_id: "e1".into() }));
    }

    #[test]
    fn plans_batch_with_mapping() {
        let mut el = HashMap::new();
        el.insert("e3".to_string(), Rect::new(100, 200, 40, 20));
        let args = json!({"steps": [
            {"do": "click", "x": 10, "y": 20},
            {"do": "type", "text": "hello"},
            {"do": "key", "keys": ["Ctrl", "L"]},
            {"do": "click_element", "id": "e3"},
            {"do": "scroll", "x": 5, "y": 5, "dy": 3},
            {"do": "wait", "ms": 99999}
        ], "observe": false});
        let (steps, observe) = plan_act(&args, &map(), &el, None).unwrap();
        assert!(!observe);
        assert_eq!(review_kind(&args), None);
        assert_eq!(review_kind(&json!({"review": "send", "steps": []})), Some("send"));
        assert_eq!(review_kind(&json!({"steps": [{"do": "key", "keys": ["Shift", "Delete"]}]})), Some("delete"));
        assert_eq!(sensitive_control("button", "Send (Ctrl+Enter)"), Some("send"));
        assert_eq!(sensitive_control("button", "Sender"), None);
        assert_eq!(sensitive_control("hyperlink", "Buy now"), Some("purchase"));
        assert_eq!(sensitive_control("edit", "Send"), None);
        assert_eq!(sensitive_control("menuitem", "Delete permanently"), Some("delete"));
        assert_eq!(steps[0].action, Some(Action::Click { at: Some(Point::new(21, 41)), button: MouseButton::Left, count: 1 }));
        // `type` inherits the cursor of the previous step.
        assert_eq!(steps[1].cursor.map(|c| c.0), Some(Point::new(21, 41)));
        assert_eq!(steps[2].action, Some(Action::KeyCombo { keys: vec!["ctrl".into(), "l".into()] }));
        assert_eq!(steps[3].cursor.map(|c| c.0), Some(Point::new(120, 210)));
        assert_eq!(steps[4].action, Some(Action::Scroll { at: Some(Point::new(11, 11)), dx: 0, dy: 3 }));
        assert_eq!(steps[5].wait_ms, MAX_WAIT_MS);
        assert!(steps[5].action.is_none());
    }

    #[test]
    fn reports_failing_step() {
        let err = plan_act(&json!({"steps": [{"do": "click", "x": 1, "y": 1}, {"do": "click_element", "id": "e9"}]}), &map(), &HashMap::new(), None)
            .unwrap_err()
            .to_string();
        assert!(err.starts_with("step 2:"), "{err}");
    }

    #[test]
    fn plans_draw() {
        let (a, clear) = plan_draw(
            &json!({"shapes": [{"kind": "box", "x": 10, "y": 10, "w": 50, "h": 20, "color": "ff0000"},
                               {"kind": "circle", "x": 100, "y": 100, "r": 10}], "clear_first": true}),
            &map(),
        )
        .unwrap();
        assert!(clear);
        assert_eq!(a[0].color.as_deref(), Some("#ff0000"));
        assert!(matches!(a[0].shape, Shape::Box { rect } if rect.w == 100 && rect.h == 40));
        assert!(matches!(a[1].shape, Shape::Circle { radius: 20, .. }));
    }
}

pub fn shortcut(target: &str, query: Option<&str>) -> Result<Action> {
    let keys = |names: &[&str]| Action::KeyCombo { keys: names.iter().map(|s| s.to_string()).collect() };
    let launch = |target: &str| Action::Launch { target: target.into(), args: None };
    Ok(match target {
        "files" => launch("explorer.exe"),
        "calculator" => launch("calc.exe"),
        "settings" => launch("ms-settings:"),
        "display" => launch("ms-settings:display"),
        "sound" => launch("ms-settings:sound"),
        "task_manager" => launch("taskmgr.exe"),
        "mute" => keys(&["mute"]),
        "louder" => keys(&["volumeup"]),
        "quieter" => keys(&["volumedown"]),
        "play_pause" => keys(&["playpause"]),
        "next_track" => keys(&["nexttrack"]),
        "new_tab" => keys(&["ctrl","t"]),
        "reopen_tab" => keys(&["ctrl","shift","t"]),
        "next_tab" => keys(&["ctrl","tab"]),
        "github" => launch("https://github.com/"),
        "vscode" => launch("vscode://"),
        "web_search" | "github_search" | "spotify_search" => {
            let text = query.map(str::trim).filter(|s| !s.is_empty()).ok_or_else(|| anyhow!("Missing search text"))?;
            let base = match target {
                "github_search" => "https://github.com/search",
                "spotify_search" => "https://open.spotify.com/search",
                _ => "https://www.google.com/search",
            };
            let mut url = url::Url::parse(base)?;
            if target == "spotify_search" {
                url.path_segments_mut().unwrap().push(text);
            } else {
                url.query_pairs_mut().append_pair("q", text);
            }
            launch(url.as_str())
        }
        _ => bail!("Unknown shortcut"),
    })
}

#[test]
fn bare_domains_become_urls() {
    assert_eq!(launch_target("youtube.com"), "https://youtube.com");
    assert_eq!(launch_target(" www.youtube.com/watch?v=1 "), "https://www.youtube.com/watch?v=1");
    assert_eq!(launch_target("https://youtube.com"), "https://youtube.com");
    assert_eq!(launch_target("notepad.exe"), "notepad.exe");
    assert_eq!(launch_target("spotify"), "spotify");
    assert_eq!(launch_target("C:\\Windows\\notepad.exe"), "C:\\Windows\\notepad.exe");
    assert_eq!(launch_target("ms-settings:display"), "ms-settings:display");
    assert_eq!(launch_target("report.pdf"), "report.pdf");
}

#[test]
fn shortcuts_keep_queries_as_data() {
    assert!(shortcut("arbitrary", None).is_err());
    let Action::Launch { target, .. } = shortcut("github_search", Some("a&b")).unwrap() else { panic!() };
    assert_eq!(target, "https://github.com/search?q=a%26b");
}
