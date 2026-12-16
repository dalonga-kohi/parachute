//! Observation formatting, conversation history and request building.

use crate::frame::{ModelSpace, encode_for_model, data_url};
use crate::types::Frame;
use std::sync::{Arc, Weak};
use crate::types::{Rect, UiSnapshot, WindowInfo};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fmt::Write as _;

pub const MAX_ELEMENT_LINES: usize = 250;
pub const OMITTED_IMAGE: &str = "[older screenshot omitted]";
pub const OMITTED_ELEMENTS: &str = "[older element list omitted]";
const ELEMENTS_HEADER: &str = "\nElements (id role name @x,y wxh):";

/// Reuse the encoded pixels only. UI elements and steering text stay live.
/// A monitor switch can recycle sequence numbers, so compare allocation identity.
/// Weak keeps the allocation identity without retaining the raw frame buffer.
#[derive(Clone, Debug)]
pub struct Screenshot {
    source: Weak<Frame>,
    edge: u32,
    quality: u8,
    url: Arc<String>,
    pub bytes: usize,
    pub map: ModelSpace,
}

impl Screenshot {
    pub fn encode(frame: &Arc<Frame>, edge: u32, quality: u8) -> crate::Result<Self> {
        let enc = encode_for_model(frame, edge, quality)?;
        Ok(Self {
            source: Arc::downgrade(frame),
            edge,
            quality,
            url: Arc::new(data_url(&enc.jpeg)),
            bytes: enc.jpeg.len(),
            map: enc.map,
        })
    }

    pub fn matches(&self, frame: &Arc<Frame>, edge: u32, quality: u8) -> bool {
        self.edge == edge && self.quality == quality && self.source.as_ptr() == Arc::as_ptr(frame)
    }

    /// The same encoded image (reused because the screen did not change).
    pub fn same_image(&self, other: &Screenshot) -> bool {
        Arc::ptr_eq(&self.url, &other.url)
    }
}

/// A processed observation ready to go into the conversation.
#[derive(Clone, Debug)]
pub struct Observation {
    pub image: Screenshot,
    pub text: String,
    pub map: ModelSpace,
    /// Element id → screen-space rect (for cursor animation and validation).
    pub elements: HashMap<String, Rect>,
    /// Element id → (role, name), for local safety checks.
    pub labels: HashMap<String, (String, String)>,
    pub seq: u64,
}

fn quote(s: &str, max: usize) -> String {
    let mut out = String::with_capacity(s.len().min(max) + 2);
    out.push('"');
    for (i, c) in s.chars().enumerate() {
        if i >= max {
            out.push('…');
            break;
        }
        match c {
            '"' => out.push('\''),
            '\n' | '\r' | '\t' => out.push(' '),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Build the observation text and element map. `monitor` is the captured area in screen px.
pub fn describe(
    snapshot: Option<&UiSnapshot>,
    map: &ModelSpace,
    monitor: Rect,
    note: Option<&str>,
) -> (String, HashMap<String, Rect>, HashMap<String, (String, String)>, usize) {
    let mut text = String::with_capacity(4096);
    let _ = write!(text, "Screen {}x{}.", map.model_width, map.model_height);
    let mut elements = HashMap::new();
    let mut labels = HashMap::new();
    let mut count = 0;
    if let Some(snap) = snapshot {
        if let Some(WindowInfo { title, process, .. }) = &snap.window {
            let _ = write!(text, " Active window: {} ({process}).", quote(title, 120));
        }
        let bounds = map.bounds();
        let mut lines = 0usize;
        let mut list = String::new();
        for e in &snap.elements {
            let Some(on_screen) = e.rect.intersect(&monitor) else { continue };
            let r = map.rect_to_model(on_screen);
            if r.is_empty() || r.intersect(&bounds).is_none() {
                continue;
            }
            elements.insert(e.id.clone(), on_screen);
            labels.insert(e.id.clone(), (e.role.clone(), e.name.clone()));
            count += 1;
            if lines >= MAX_ELEMENT_LINES {
                continue;
            }
            lines += 1;
            let _ = write!(list, "\n{} {} {} @{},{} {}x{}", e.id, e.role, quote(&e.name, 60), r.x, r.y, r.w, r.h);
            if let Some(v) = e.value.as_deref().filter(|v| !v.is_empty()) {
                let _ = write!(list, " ={}", quote(v, 60));
            }
            if let Some(s) = e.state.as_deref().filter(|s| !s.is_empty()) {
                let _ = write!(list, " [{s}]");
            }
            if !e.enabled {
                list.push_str(" (disabled)");
            }
            if e.focused {
                list.push_str(" *focused");
            }
        }
        if lines > 0 {
            text.push_str(ELEMENTS_HEADER);
            text.push_str(&list);
            if count > lines || snap.truncated {
                text.push_str("\n(element list truncated)");
            }
        }
    }
    if let Some(n) = note {
        let _ = write!(text, "\n{n}");
    }
    (text, elements, labels, count)
}

pub fn user_text(text: &str) -> Value {
    json!({"type": "message", "role": "user", "content": [{"type": "input_text", "text": text}]})
}

pub const UNCHANGED_IMAGE: &str = "[screen unchanged since the last screenshot, not re-sent]";

/// `previous`: the observation sent before this one. When the screen has not changed since,
/// the image is replaced by a note instead of uploading the same pixels again.
pub fn observation_message(prefix: Option<&str>, obs: &Observation, detail: &str, previous: Option<&Observation>) -> Value {
    let text = match prefix {
        Some(p) => format!("{p}\n\n{}", obs.text),
        None => obs.text.clone(),
    };
    if previous.is_some_and(|p| p.image.same_image(&obs.image)) {
        return json!({"type": "message", "role": "user", "content": [
            {"type": "input_text", "text": format!("{text}\n{UNCHANGED_IMAGE}")}
        ]});
    }
    json!({"type": "message", "role": "user", "content": [
        {"type": "input_text", "text": text},
        {"type": "input_image", "image_url": obs.image.url.as_str(), "detail": detail}
    ]})
}

pub fn function_output(call_id: &str, output: &str) -> Value {
    json!({"type": "function_call_output", "call_id": call_id, "output": output})
}

/// Reduce a model output item to the minimal form that can be replayed with `store:false`
/// (no server ids). Reasoning items without encrypted content cannot be replayed and are dropped.
pub fn replayable(item: &Value) -> Option<Value> {
    match item.get("type")?.as_str()? {
        "function_call" => Some(json!({
            "type": "function_call",
            "call_id": item.get("call_id")?,
            "name": item.get("name")?,
            "arguments": item.get("arguments").cloned().unwrap_or(json!("{}")),
        }))
        .map(|mut v| {
            if let Some(ns) = item.get("namespace") {
                v["namespace"] = ns.clone();
            }
            v
        }),
        "message" => {
            let text: String = item
                .get("content")?
                .as_array()?
                .iter()
                .filter_map(|p| p.get("text").and_then(Value::as_str))
                .collect();
            (!text.is_empty()).then(|| {
                json!({"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": text}]})
            })
        }
        "reasoning" if item.get("encrypted_content").is_some_and(|v| !v.is_null()) => {
            let mut v = item.clone();
            if let Some(o) = v.as_object_mut() {
                o.remove("id");
                o.remove("status");
            }
            Some(v)
        }
        _ => None,
    }
}

/// Keep images only in the last `keep` user messages that carry one, and element lists only in
/// the last `keep` observations (with an image or an unchanged-screen note). Counting the two
/// separately keeps the image an unchanged note refers to.
pub fn prune_images(history: &mut [Value], keep: usize) {
    let (mut images, mut observations) = (0, 0);
    for item in history.iter_mut().rev() {
        let Some(content) = item.get_mut("content").and_then(Value::as_array_mut) else { continue };
        let kind = |p: &Value| p.get("type").and_then(Value::as_str).map(str::to_owned);
        let has_image = content.iter().any(|p| kind(p).as_deref() == Some("input_image"));
        let has_elements = content.iter().any(|p| {
            kind(p).as_deref() == Some("input_text")
                && p.get("text").and_then(Value::as_str).is_some_and(|t| t.contains(ELEMENTS_HEADER))
        });
        if has_image {
            images += 1;
        }
        if has_image || has_elements {
            observations += 1;
        }
        for p in content.iter_mut() {
            match kind(p).as_deref() {
                Some("input_image") if images > keep => {
                    *p = json!({"type": "input_text", "text": OMITTED_IMAGE});
                }
                // The element list describes a screen that is no longer shown, and its ids
                // are stale. Dropping it keeps replayed history from growing per step.
                Some("input_text") if observations > keep => {
                    if let Some(Value::String(t)) = p.get_mut("text") {
                        if let Some(short) = strip_element_list(t) {
                            *t = short;
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

/// Replace the element lines written by `describe`, keeping the text before and after them.
fn strip_element_list(text: &str) -> Option<String> {
    let start = text.find(ELEMENTS_HEADER)?;
    let rest = &text[start + ELEMENTS_HEADER.len()..];
    let mut end = rest.len();
    let mut offset = 0;
    for line in rest.split_inclusive('\n') {
        let body = line.trim_start_matches('\n');
        let is_element = body.strip_prefix('e').is_some_and(|r| {
            let digits = r.bytes().take_while(u8::is_ascii_digit).count();
            digits > 0 && r.as_bytes().get(digits) == Some(&b' ')
        });
        if !(is_element || body.trim_end() == "(element list truncated)" || body.is_empty()) {
            end = offset;
            break;
        }
        offset += line.len();
    }
    let tail = rest[end..].trim_start_matches('\n');
    let mut out = String::with_capacity(start + OMITTED_ELEMENTS.len() + tail.len() + 2);
    out.push_str(&text[..start]);
    out.push('\n');
    out.push_str(OMITTED_ELEMENTS);
    if !tail.is_empty() {
        out.push('\n');
        out.push_str(tail);
    }
    Some(out)
}

/// Drop the oldest items so history stays bounded, never starting on an orphaned
/// function_call_output (its call must precede it).
pub fn trim_history(history: &mut Vec<Value>, max_items: usize) {
    if history.len() <= max_items {
        return;
    }
    let mut cut = history.len() - max_items;
    while cut < history.len() {
        let t = history[cut].get("type").and_then(Value::as_str);
        if t == Some("function_call_output") || t == Some("function_call") {
            cut += 1;
        } else {
            break;
        }
    }
    history.drain(..cut);
}

/// Everything needed for one `response.create` body (besides `input`).
pub struct RequestParams<'a> {
    pub model: &'a str,
    pub instructions: &'a str,
    pub tools: &'a Value,
    pub reasoning_effort: &'a str,
    pub service_tier: &'a str,
    pub previous_response_id: Option<&'a str>,
}

pub fn build_request(p: &RequestParams<'_>, input: Vec<Value>) -> Value {
    let mut body = json!({
        "model": p.model,
        "instructions": p.instructions,
        "tools": [p.tools],
        "parallel_tool_calls": false,
    });
    // Move the screenshot payloads instead of serializing them into another Value.
    body["input"] = Value::Array(input);
    if !p.reasoning_effort.is_empty() {
        body["reasoning"] = json!({"effort": p.reasoning_effort});
    }
    if !p.service_tier.is_empty() {
        body["service_tier"] = json!(p.service_tier);
    }
    if let Some(id) = p.previous_response_id {
        body["previous_response_id"] = json!(id);
    }
    body
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{Point, UiElement};

    fn img_msg(n: u32) -> Value {
        json!({"type": "message", "role": "user", "content": [
            {"type": "input_text", "text": format!("obs {n}")},
            {"type": "input_image", "image_url": "data:x", "detail": "original"}]})
    }

    #[test]
    fn prunes_all_but_last_images() {
        let mut h = vec![img_msg(1), function_output("c1", "ok"), img_msg(2), img_msg(3)];
        prune_images(&mut h, 2);
        assert_eq!(h[0]["content"][1]["text"], OMITTED_IMAGE);
        assert_eq!(h[2]["content"][1]["type"], "input_image");
        assert_eq!(h[3]["content"][1]["type"], "input_image");
    }

    #[test]
    fn pruning_drops_stale_element_lists_but_keeps_other_text() {
        let obs = |n: u32| json!({"type": "message", "role": "user", "content": [
            {"type": "input_text", "text": format!("User: go\n\nScreen 10x10.{ELEMENTS_HEADER}\ne1 button \"A\" @1,1 2x2\ne12 edit \"B\" @3,3 4x4 [x]\n(element list truncated)\nNo change. {n}")},
            {"type": "input_image", "image_url": "data:x", "detail": "original"}]});
        let mut h = vec![obs(1), obs(2)];
        prune_images(&mut h, 1);
        assert_eq!(h[0]["content"][0]["text"], format!("User: go\n\nScreen 10x10.\n{OMITTED_ELEMENTS}\nNo change. 1"));
        assert!(h[1]["content"][0]["text"].as_str().unwrap().contains("e12 edit"));
        // Pruning again is a no-op.
        let before = h.clone();
        prune_images(&mut h, 1);
        assert_eq!(h, before);
        assert_eq!(strip_element_list(&format!("S.{ELEMENTS_HEADER}\ne1 a \"\" @0,0 1x1")).unwrap(), format!("S.\n{OMITTED_ELEMENTS}"));
    }

    #[test]
    fn unchanged_notes_keep_the_image_they_refer_to() {
        let el = format!("Screen 1x1.{ELEMENTS_HEADER}\ne1 button \"A\" @0,0 1x1");
        let note = |n: u32| json!({"type": "message", "role": "user", "content": [
            {"type": "input_text", "text": format!("{el}\n{UNCHANGED_IMAGE} {n}")}]});
        let mut h = vec![img_msg(1), note(2), note(3), note(4)];
        prune_images(&mut h, 2);
        assert_eq!(h[0]["content"][1]["type"], "input_image");
        assert!(!h[1]["content"][0]["text"].as_str().unwrap().contains("e1 button"));
        assert!(h[3]["content"][0]["text"].as_str().unwrap().contains("e1 button"));
    }

    #[test]
    fn trim_never_orphans_outputs() {
        let mut h = vec![
            user_text("task"),
            json!({"type": "function_call", "call_id": "a", "name": "act", "arguments": "{}"}),
            function_output("a", "ok"),
            img_msg(1),
        ];
        trim_history(&mut h, 3);
        assert_eq!(h.len(), 1);
        assert_eq!(h[0]["content"][0]["text"], "obs 1");
    }

    #[test]
    fn replayable_strips_ids() {
        let fc = json!({"type": "function_call", "id": "fc_1", "status": "completed", "call_id": "c", "name": "act", "arguments": "{}"});
        let r = replayable(&fc).unwrap();
        assert!(r.get("id").is_none());
        assert_eq!(r["call_id"], "c");
        assert!(replayable(&json!({"type": "reasoning", "id": "rs_1", "summary": []})).is_none());
        let msg = json!({"type": "message", "id": "m", "role": "assistant", "content": [{"type": "output_text", "text": "hi"}]});
        assert_eq!(replayable(&msg).unwrap()["content"][0]["text"], "hi");
    }

    #[test]
    fn describes_elements_in_model_space() {
        let map = ModelSpace { origin: Point::new(1920, 0), scale: 2.0, model_width: 1280, model_height: 720 };
        let monitor = Rect::new(1920, 0, 2560, 1440);
        let el = |id: &str, r: Rect| UiElement {
            id: id.into(),
            role: "button".into(),
            name: "Save \"now\"".into(),
            value: None,
            rect: r,
            enabled: true,
            focused: false,
            depth: 0,
            patterns: vec![],
            state: None,
        };
        let snap = UiSnapshot {
            window: None,
            elements: vec![el("e1", Rect::new(1920 + 200, 100, 80, 40)), el("e2", Rect::new(0, 0, 50, 50))],
            truncated: false,
            elapsed_ms: 1,
        };
        let (text, map_el, labels, n) = describe(Some(&snap), &map, monitor, None);
        assert_eq!(n, 1);
        assert_eq!(labels["e1"], ("button".to_string(), "Save \"now\"".to_string()));
        assert!(text.contains("e1 button \"Save 'now'\" @100,50 40x20"), "{text}");
        assert!(!text.contains("e2"));
        assert!(map_el.contains_key("e1"));
    }

    #[test]
    fn request_has_no_forbidden_fields() {
        let tools = json!({"type": "namespace"});
        let body = build_request(
            &RequestParams { model: "m", instructions: "i", tools: &tools, reasoning_effort: "low", service_tier: "", previous_response_id: Some("r1") },
            vec![user_text("x")],
        );
        for k in ["temperature", "max_output_tokens", "metadata", "user", "truncation", "service_tier"] {
            assert!(body.get(k).is_none(), "{k}");
        }
        assert_eq!(body["reasoning"]["effort"], "low");
        assert_eq!(body["previous_response_id"], "r1");
    }
}
