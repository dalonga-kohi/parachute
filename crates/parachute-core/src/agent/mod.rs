//! The computer-use agent loop.
//!
//! One turn = one Responses request. The model answers with tool calls in the `parachute`
//! namespace; `act` carries a whole batch of input steps so several actions cost a single
//! round trip. After acting we wait for the screen to settle (frame-change based, not fixed
//! sleeps, no pixel copies until it has settled), capture + encode a screenshot and the
//! UI-Automation element list in parallel, and send them back. On a WebSocket session the
//! conversation continues with `previous_response_id` (only new items are sent); otherwise, and every
//! [`CHAIN_MAX_STEPS`] steps, the pruned history is replayed.

mod context;
mod prompt;
mod realtime;
mod tools;

pub use prompt::INSTRUCTIONS;
pub use tools::{shortcut, tool_schema};

use crate::config::Settings;
use crate::openai::{ModelClient, ResponsesSession};
use crate::platform::Platform;
use crate::types::{Action, AgentEvent, CursorState, Frame, Point, Rect, SnapshotOptions, UiSnapshot};
use crate::Result;
use anyhow::{anyhow, bail};
use context::{
    build_request, describe, function_output, observation_message, prune_images, replayable,
    trim_history, user_text, Observation, RequestParams, Screenshot,
};
use parking_lot::{Mutex, RwLock};
use serde_json::Value;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};
use tokio::sync::watch;

/// Used when the settings leave the model empty and the model list can't be fetched.
pub const FALLBACK_MODEL: &str = "gpt-6.1-terra";
/// Start a fresh (pruned) server-side chain after this many chained steps.
pub const CHAIN_MAX_STEPS: u32 = 25;
const KEEP_IMAGES: usize = 2;
const MAX_HISTORY_ITEMS: usize = 300;
/// No server event for this long = stalled stream.
const STREAM_IDLE: Duration = Duration::from_secs(90);
/// How long to wait for the automatic continuation after a steer.
const CONTINUATION_WAIT: Duration = Duration::from_secs(10);
/// Sending a message or permanently deleting waits this long for Esc.
const REVIEW_PAUSE: Duration = Duration::from_secs(3);
/// Physical input this recent means the user is using the PC: the agent yields.
const TAKEOVER_RECENT: Duration = Duration::from_millis(600);
/// The agent resumes after the user's mouse and keyboard have been still this long.
const TAKEOVER_IDLE: Duration = Duration::from_millis(1200);

/// A UI snapshot in flight, tagged with the screen sequence number it started at.
type Snapshot = (u64, tokio::task::JoinHandle<Result<UiSnapshot>>);

#[derive(Default)]
struct Conversation {
    history: Vec<Value>,
    /// `history[sent_upto..]` has not been sent on the current server chain yet.
    sent_upto: usize,
    last_response_id: Option<String>,
    chain_steps: u32,
    /// Session generation the chain lives on (WebSocket-local cache).
    session_gen: u64,
}

pub struct Agent {
    platform: Platform,
    client: RwLock<Arc<ModelClient>>,
    settings: RwLock<Settings>,
    running: AtomicBool,
    cancel_tx: watch::Sender<bool>,
    steer_tx: UnboundedSender<String>,
    steer_rx: tokio::sync::Mutex<UnboundedReceiver<String>>,
    conv: Mutex<Conversation>,
    session: tokio::sync::Mutex<Option<(u64, Arc<ResponsesSession>)>>,
    session_gen: AtomicU64,
    session_stale: AtomicBool,
    model_cache: Mutex<Option<String>>,
}

/// Marker error for a user cancel.
#[derive(Debug)]
struct Cancelled;
impl std::fmt::Display for Cancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("stopped")
    }
}
impl std::error::Error for Cancelled {}

fn is_cancelled(e: &anyhow::Error) -> bool {
    e.downcast_ref::<Cancelled>().is_some()
}

impl Agent {
    pub fn new(platform: Platform, client: Arc<ModelClient>, settings: Settings) -> Arc<Self> {
        let (steer_tx, steer_rx) = mpsc::unbounded_channel();
        let (cancel_tx, _) = watch::channel(false);
        Arc::new(Self {
            platform,
            client: RwLock::new(client),
            settings: RwLock::new(settings),
            running: AtomicBool::new(false),
            cancel_tx,
            steer_tx,
            steer_rx: tokio::sync::Mutex::new(steer_rx),
            conv: Mutex::new(Conversation::default()),
            session: tokio::sync::Mutex::new(None),
            session_gen: AtomicU64::new(0),
            session_stale: AtomicBool::new(false),
            model_cache: Mutex::new(None),
        })
    }

    pub fn update_settings(&self, settings: Settings) {
        let mut s = self.settings.write();
        if s.prefer_websocket != settings.prefer_websocket {
            self.session_stale.store(true, Ordering::SeqCst);
        }
        if s.model != settings.model {
            *self.model_cache.lock() = None;
        }
        self.platform.input.set_cursor_mode(settings.cursor_mode);
        *s = settings;
    }

    /// Replace the model client (after sign-in / account switch / API-key toggle).
    pub fn set_client(&self, client: Arc<ModelClient>) {
        *self.client.write() = client;
        *self.model_cache.lock() = None;
        self.session_stale.store(true, Ordering::SeqCst);
    }

    /// Run one task to completion (or cancel). Conversation context carries over between tasks
    /// until `reset_conversation`. Returns Err only for setup failures; run errors are emitted as events.
    pub async fn run(self: &Arc<Self>, task: String, events: UnboundedSender<AgentEvent>) -> Result<()> {
        self.run_inner(task, events, None).await
    }

    /// Live input belongs to one task. Closing the channel stops screen and audio transmission.
    pub async fn run_live(
        self: &Arc<Self>, events: UnboundedSender<AgentEvent>, audio: mpsc::Receiver<Vec<u8>>,
    ) -> Result<()> {
        self.run_inner("Live voice".into(), events, Some(audio)).await
    }

    async fn run_inner(
        self: &Arc<Self>, task: String, events: UnboundedSender<AgentEvent>,
        audio: Option<mpsc::Receiver<Vec<u8>>>,
    ) -> Result<()> {
        if self.running.compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst).is_err() {
            let _ = events.send(AgentEvent::Error { message: "A task is already running.".into() });
            return Ok(());
        }
        let _guard = RunGuard(self.clone());
        self.cancel_tx.send_replace(false);
        let mut steer_rx = self.steer_rx.lock().await;
        while steer_rx.try_recv().is_ok() {}
        let settings = self.settings.read().clone();
        let mut run = Run {
            agent: self.clone(),
            events,
            steer_rx: &mut steer_rx,
            cancel: self.cancel_tx.subscribe(),
            settings,
            obs: None,
            cursor: None,
            pending_steers: Vec::new(),
            deferred: Vec::new(),
            input_tokens: 0,
            output_tokens: 0,
            step: 0,
        };
        run.go(task, audio).await;
        Ok(())
    }

    /// Add user guidance to the running task (mid-turn steering). Returns false if nothing is running.
    pub fn steer(&self, text: String) -> bool {
        let text = text.trim().to_string();
        if !self.is_running() || text.is_empty() {
            return false;
        }
        self.steer_tx.send(text).is_ok()
    }

    pub fn cancel(&self) {
        if self.is_running() {
            self.cancel_tx.send_replace(true);
        }
        self.platform.voice.stop_speaking();
    }

    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }

    pub fn reset_conversation(&self) {
        *self.conv.lock() = Conversation::default();
    }

    /// Open the transport ahead of a likely task (panel opened, speech started), so the
    /// first request skips the token refresh and handshake. No audio, transcript,
    /// screenshot or model request is sent by this warm-up.
    pub async fn warm(&self) {
        let prefer_ws = self.settings.read().prefer_websocket;
        if prefer_ws && !self.is_running() {
            let _ = self.session(true).await;
        }
    }

    async fn session(&self, prefer_ws: bool) -> Result<(u64, Arc<ResponsesSession>)> {
        let mut guard = self.session.lock().await;
        let stale = self.session_stale.swap(false, Ordering::SeqCst);
        if !stale {
            if let Some((generation, s)) = guard.as_ref() {
                if s.is_alive() {
                    return Ok((*generation, s.clone()));
                }
            }
        }
        *guard = None;
        let client = self.client.read().clone();
        let s = Arc::new(client.connect(prefer_ws).await?);
        let generation = self.session_gen.fetch_add(1, Ordering::SeqCst) + 1;
        *guard = Some((generation, s.clone()));
        Ok((generation, s))
    }

    async fn drop_session(&self) {
        *self.session.lock().await = None;
    }

    async fn resolve_model(&self) -> String {
        let configured = self.settings.read().model.clone();
        if !configured.is_empty() {
            return configured;
        }
        if let Some(m) = self.model_cache.lock().clone() {
            return m;
        }
        let client = self.client.read().clone();
        let picked = match tokio::time::timeout(Duration::from_secs(10), client.list_models()).await {
            Ok(Ok(list)) => ModelClient::pick_default_model(&list),
            _ => None,
        };
        let model = picked.unwrap_or_else(|| FALLBACK_MODEL.to_string());
        *self.model_cache.lock() = Some(model.clone());
        model
    }
}

/// Resets run state and the overlay however the run ends.
struct RunGuard(Arc<Agent>);
impl Drop for RunGuard {
    fn drop(&mut self) {
        let o = &self.0.platform.overlay;
        o.caption(None);
        o.hide_agent_cursor();
        o.set_active_border(false);
        self.0.running.store(false, Ordering::SeqCst);
    }
}

struct ToolCall {
    call_id: String,
    name: String,
    arguments: String,
}

struct Turn {
    calls: Vec<ToolCall>,
    text: String,
    first_ms: u32,
    total_ms: u32,
}

/// Result of one tool call.
struct ToolResult {
    output: String,
    observe: bool,
    done: Option<String>,
}

impl ToolResult {
    fn text(output: impl Into<String>) -> Self {
        Self { output: output.into(), observe: false, done: None }
    }
}

enum StreamEv {
    Cancel,
    Steer(String),
    Event(Option<Result<Value>>),
    Idle,
}

struct Run<'a> {
    agent: Arc<Agent>,
    events: UnboundedSender<AgentEvent>,
    steer_rx: &'a mut UnboundedReceiver<String>,
    cancel: watch::Receiver<bool>,
    settings: Settings,
    obs: Option<Observation>,
    cursor: Option<Point>,
    /// Steering text not delivered through `response.steer`; goes into the next input.
    pending_steers: Vec<String>,
    /// Observation messages produced by tools (`watch`), appended after the tool outputs.
    deferred: Vec<Value>,
    input_tokens: u64,
    output_tokens: u64,
    step: u32,
}

impl Run<'_> {
    fn emit(&self, e: AgentEvent) {
        let _ = self.events.send(e);
    }

    fn cancelled(&self) -> bool {
        *self.cancel.borrow()
    }

    fn platform(&self) -> &Platform {
        &self.agent.platform
    }

    async fn go(&mut self, task: String, audio: Option<mpsc::Receiver<Vec<u8>>>) {
        self.emit(AgentEvent::RunStarted { task: task.clone() });
        self.platform().overlay.set_active_border(true);
        let outcome = match audio {
            Some(audio) => self.drive_live(audio).await,
            None => self.drive(&task).await,
        };
        let (summary, ok) = match outcome {
            Ok(r) => r,
            Err(e) if is_cancelled(&e) => ("Stopped.".to_string(), false),
            Err(e) => {
                let msg = format!("{e:#}");
                self.emit(AgentEvent::Error { message: msg.clone() });
                (msg, false)
            }
        };
        self.emit(AgentEvent::RunFinished { summary, steps: self.step, ok });
    }

    async fn drive(&mut self, task: &str) -> Result<(String, bool)> {
        let model_fut = self.agent.resolve_model();
        // Open (or check) the model connection while the first screenshot is taken, so step 1
        // doesn't pay the TLS + WebSocket handshake after observing. Errors surface (and are
        // retried) in `model_turn`.
        let warm = self.agent.session(self.settings.prefer_websocket);
        let (model, obs, _) = tokio::join!(model_fut, self.observe(None), warm);
        let obs = obs?;
        {
            if !self.settings.recall.is_empty() && self.agent.conv.lock().history.is_empty() {
                self.push_history(user_text(&self.settings.recall));
            }
            let detail = self.settings.image_detail.clone();
            let msg = observation_message(Some(&format!("Task: {task}")), &obs, &detail, None);
            self.push_history(msg);
        }
        self.obs = Some(obs);

        let mut retries = 1u32;
        loop {
            if self.cancelled() {
                return Err(Cancelled.into());
            }
            if self.step >= self.settings.max_steps.max(1) {
                return Ok(("Step limit reached.".into(), false));
            }
            self.step += 1;
            self.settings = self.agent.settings.read().clone();
            self.flush_steers();

            let turn = match self.model_turn(&model).await {
                Ok(t) => {
                    retries = 1;
                    t
                }
                Err(e) if is_cancelled(&e) => return Err(e),
                Err(e) => {
                    let alive = matches!(self.agent.session.lock().await.as_ref(), Some((_, s)) if s.is_alive());
                    if retries > 0 && !alive {
                        retries -= 1;
                        self.step -= 1;
                        self.agent.drop_session().await;
                        self.agent.conv.lock().last_response_id = None;
                        self.emit(AgentEvent::Status { text: "Reconnecting…".into() });
                        continue;
                    }
                    return Err(e);
                }
            };

            if turn.calls.is_empty() {
                self.drain_steer_channel();
                if !self.pending_steers.is_empty() {
                    continue;
                }
                let text = turn.text.trim();
                return Ok((if text.is_empty() { "Done.".into() } else { text.to_string() }, true));
            }

            let t_act = Instant::now();
            let mut need_observe = false;
            let mut finished = None;
            let mut outputs = Vec::with_capacity(turn.calls.len());
            for call in &turn.calls {
                if self.cancelled() {
                    return Err(Cancelled.into());
                }
                let before = self.deferred.len();
                let r = self.run_tool(call).await?;
                // A watch covers preceding actions only. Later actions may
                // require another observation even in the same model turn.
                if self.deferred.len() > before {
                    need_observe = false;
                }
                need_observe |= r.observe;
                outputs.push(function_output(&call.call_id, &r.output));
                if r.done.is_some() {
                    finished = r.done;
                    break;
                }
            }
            // Every call needs an output, even ones skipped after `done`.
            for call in turn.calls.iter().skip(outputs.len()) {
                outputs.push(function_output(&call.call_id, "skipped"));
            }
            let act_ms = t_act.elapsed().as_millis() as u32;
            for o in outputs {
                self.push_history(o);
            }
            let deferred = std::mem::take(&mut self.deferred);
            for m in deferred {
                self.push_history(m);
            }
            self.platform().overlay.caption(None);

            if let Some(summary) = finished {
                self.emit(AgentEvent::StepTiming {
                    step: self.step,
                    model_first_token_ms: turn.first_ms,
                    model_total_ms: turn.total_ms,
                    act_ms,
                    observe_ms: 0,
                });
                return Ok((summary, true));
            }

            let t_obs = Instant::now();
            if need_observe {
                let obs = self.observe(None).await?;
                let prefix = self.take_steers_prefix();
                let detail = self.settings.image_detail.clone();
                let msg = observation_message(prefix.as_deref(), &obs, &detail, self.obs.as_ref());
                self.push_history(msg);
                self.obs = Some(obs);
            }
            self.emit(AgentEvent::StepTiming {
                step: self.step,
                model_first_token_ms: turn.first_ms,
                model_total_ms: turn.total_ms,
                act_ms,
                observe_ms: t_obs.elapsed().as_millis() as u32,
            });
            if let Some(c) = self.cursor {
                self.platform().overlay.agent_cursor(c, CursorState::Thinking);
            }
        }
    }

    fn push_history(&self, item: Value) {
        let mut conv = self.agent.conv.lock();
        let observation = item.get("role").and_then(Value::as_str) == Some("user");
        conv.history.push(item);
        if observation {
            // Only the last few screenshots and element lists are ever replayed; free older ones
            // now. Items already on the server chain are never re-sent while the chain lives.
            prune_images(&mut conv.history, KEEP_IMAGES);
        }
    }

    fn drain_steer_channel(&mut self) {
        while let Ok(t) = self.steer_rx.try_recv() {
            self.pending_steers.push(t);
        }
    }

    fn take_steers_prefix(&mut self) -> Option<String> {
        self.drain_steer_channel();
        if self.pending_steers.is_empty() {
            return None;
        }
        let s = self.pending_steers.drain(..).map(|t| format!("User: {t}")).collect::<Vec<_>>().join("\n");
        Some(s)
    }

    /// Queued steering that arrived outside a stream becomes a user message.
    fn flush_steers(&mut self) {
        if let Some(prefix) = self.take_steers_prefix() {
            self.push_history(user_text(&prefix));
        }
    }

    async fn model_turn(&mut self, model: &str) -> Result<Turn> {
        self.emit(AgentEvent::Status { text: "Thinking…".into() });
        let (generation, sess) = self.agent.session(self.settings.prefer_websocket).await?;
        let ws = sess.is_websocket();

        let (input, prev) = {
            let mut conv = self.agent.conv.lock();
            let chain = ws
                && sess.is_alive()
                && conv.session_gen == generation
                && conv.last_response_id.is_some()
                && conv.chain_steps < CHAIN_MAX_STEPS
                && conv.sent_upto <= conv.history.len();
            if chain {
                (conv.history[conv.sent_upto..].to_vec(), conv.last_response_id.clone())
            } else {
                prune_images(&mut conv.history, KEEP_IMAGES);
                trim_history(&mut conv.history, MAX_HISTORY_ITEMS);
                conv.chain_steps = 0;
                conv.last_response_id = None;
                (conv.history.clone(), None)
            }
        };
        let tools = crate::mcp::schema(&self.settings);
        let body = build_request(
            &RequestParams {
                model,
                instructions: INSTRUCTIONS,
                tools: &tools,
                reasoning_effort: &self.settings.reasoning_effort,
                service_tier: &self.settings.service_tier,
                previous_response_id: prev.as_deref(),
            },
            input,
        );

        let t0 = Instant::now();
        sess.create(body).await?;
        {
            let mut conv = self.agent.conv.lock();
            conv.sent_upto = conv.history.len();
            conv.session_gen = generation;
        }

        let mut current_id: Option<String> = None;
        let mut calls = Vec::new();
        let mut text = String::new();
        let mut first_ms: Option<u32> = None;
        let mut in_flight_steers: Vec<String> = Vec::new();
        let mut accepted_steers: Vec<String> = Vec::new();
        let mut expect_continuation = false;
        let mut finished = false;
        let mut cancel = self.cancel.clone();

        loop {
            let idle = if finished { CONTINUATION_WAIT } else { STREAM_IDLE };
            let can_steer = ws && current_id.is_some() && !finished;
            let ev = tokio::select! {
                biased;
                _ = cancel.changed() => StreamEv::Cancel,
                Some(t) = self.steer_rx.recv(), if can_steer => StreamEv::Steer(t),
                e = sess.next_event() => StreamEv::Event(e),
                _ = tokio::time::sleep(idle) => StreamEv::Idle,
            };
            match ev {
                StreamEv::Cancel => {
                    if self.cancelled() {
                        let _ = sess.cancel().await;
                        return Err(Cancelled.into());
                    }
                }
                StreamEv::Steer(t) => {
                    let id = current_id.clone().unwrap_or_default();
                    match sess.steer(&id, &t).await {
                        Ok(()) => in_flight_steers.push(t),
                        Err(_) => self.pending_steers.push(t),
                    }
                }
                StreamEv::Idle => {
                    if finished {
                        // The expected continuation never came; treat the turn as complete.
                        break;
                    }
                    let _ = sess.cancel().await;
                    bail!("the model stopped responding");
                }
                StreamEv::Event(None) => {
                    if finished && expect_continuation {
                        // Keep reading: the automatic continuation arrives as a new response.
                        expect_continuation = false;
                        continue;
                    }
                    if finished {
                        break;
                    }
                    bail!("connection closed before the response finished");
                }
                StreamEv::Event(Some(Err(e))) => return Err(e),
                StreamEv::Event(Some(Ok(mut ev))) => {
                    let ty = ev.get("type").and_then(Value::as_str).unwrap_or("").to_owned();
                    let ty = ty.as_str();
                    if first_ms.is_none()
                        && (ty.ends_with(".delta") || ty == "response.output_item.added")
                    {
                        first_ms = Some(t0.elapsed().as_millis() as u32);
                    }
                    match ty {
                        "response.created" | "response.in_progress" => {
                            if let Some(id) = ev.pointer("/response/id").and_then(Value::as_str) {
                                if ty == "response.created" && finished {
                                    // Steering continuation started.
                                    finished = false;
                                    calls.clear();
                                    text.clear();
                                }
                                current_id = Some(id.to_string());
                            }
                        }
                        "response.output_text.delta" => {
                            if let Some(d) = ev.get("delta").and_then(Value::as_str) {
                                text.push_str(d);
                                self.emit(AgentEvent::AssistantDelta { text: d.to_string() });
                            }
                        }
                        "response.steer.accepted" => {
                            if !in_flight_steers.is_empty() {
                                accepted_steers.push(in_flight_steers.remove(0));
                            }
                        }
                        "response.steer.failed" => {
                            if !in_flight_steers.is_empty() {
                                self.pending_steers.push(in_flight_steers.remove(0));
                            }
                        }
                        "response.completed" | "response.incomplete" => {
                            let mut resp = ev.get_mut("response").map(Value::take).unwrap_or(Value::Null);
                            let steered = ty == "response.incomplete"
                                && resp.pointer("/incomplete_details/reason").and_then(Value::as_str) == Some("steered");
                            self.absorb_response(&mut resp, &mut calls, &accepted_steers);
                            accepted_steers.clear();
                            finished = true;
                            if steered {
                                expect_continuation = true;
                                // Partial calls from the interrupted response are superseded.
                                calls.clear();
                            } else if !calls.is_empty() {
                                // The server keeps accepted steering until our tool results arrive.
                                break;
                            } else if !in_flight_steers.is_empty() {
                                expect_continuation = true;
                            } else {
                                break;
                            }
                        }
                        "response.failed" => {
                            let msg = ev
                                .pointer("/response/error/message")
                                .and_then(Value::as_str)
                                .unwrap_or("the response failed");
                            bail!("{msg}");
                        }
                        "error" => {
                            let msg = ev
                                .pointer("/error/message")
                                .and_then(Value::as_str)
                                .map(str::to_string)
                                .unwrap_or_else(|| ev.to_string());
                            bail!("{msg}");
                        }
                        _ => {}
                    }
                }
            }
        }
        // Steers never acknowledged go into the next input.
        self.pending_steers.extend(in_flight_steers);

        let total_ms = t0.elapsed().as_millis() as u32;
        if !text.trim().is_empty() {
            self.emit(AgentEvent::AssistantMessage { text: text.trim().to_string() });
        }
        Ok(Turn { calls, text, first_ms: first_ms.unwrap_or(total_ms), total_ms })
    }

    /// Record a finished response: outputs into history, chain bookkeeping, usage, tool calls.
    fn absorb_response(&mut self, resp: &mut Value, calls: &mut Vec<ToolCall>, accepted_steers: &[String]) {
        let outputs = match resp.get_mut("output").map(Value::take) {
            Some(Value::Array(items)) => items,
            _ => Vec::new(),
        };
        {
            let mut conv = self.agent.conv.lock();
            for s in accepted_steers {
                conv.history.push(user_text(&format!("User: {s}")));
            }
            for item in &outputs {
                if let Some(v) = replayable(item) {
                    conv.history.push(v);
                }
            }
            conv.sent_upto = conv.history.len();
            if let Some(id) = resp.get("id").and_then(Value::as_str) {
                conv.last_response_id = Some(id.to_string());
                conv.chain_steps += 1;
            }
        }
        for item in &outputs {
            if item.get("type").and_then(Value::as_str) == Some("function_call") {
                calls.push(ToolCall {
                    call_id: item.get("call_id").and_then(Value::as_str).unwrap_or_default().to_string(),
                    name: item.get("name").and_then(Value::as_str).unwrap_or_default().to_string(),
                    arguments: item.get("arguments").and_then(Value::as_str).unwrap_or("{}").to_string(),
                });
            }
        }
        if let Some(u) = resp.get("usage") {
            self.input_tokens += u.get("input_tokens").and_then(Value::as_u64).unwrap_or(0);
            self.output_tokens += u.get("output_tokens").and_then(Value::as_u64).unwrap_or(0);
            self.emit(AgentEvent::Usage { input_tokens: self.input_tokens, output_tokens: self.output_tokens });
        }
    }

    fn start_snapshot(&self, seq: u64) -> Snapshot {
        let ui = self.platform().ui.clone();
        (seq, tokio::task::spawn_blocking(move || ui.snapshot(&SnapshotOptions::default())))
    }

    /// Wait for the screen to settle, then capture the screenshot and the UI element list.
    ///
    /// Settling only watches change sequence numbers (no pixel readback until the end). The
    /// element snapshot is started a third of the way into each quiet window and tagged with
    /// the sequence number it started at; it is used only if the screen did not change after
    /// that, so the element ids always describe the UI in the screenshot. In the common case it
    /// finishes inside the rest of the quiet window and costs no extra time.
    async fn settle(&self, already_quiet: Option<u64>) -> Result<(Arc<Frame>, Option<Snapshot>)> {
        let s = &self.settings;
        let screen = self.platform().screen.clone();
        let quiet = Duration::from_millis(s.settle_quiet_ms as u64);
        let already_quiet = already_quiet.or_else(|| {
            if self.obs.is_none() && self.step == 0 { screen.stable_seq(quiet) } else { None }
        });
        let early = quiet / 3;
        let deadline = Instant::now() + Duration::from_millis(s.settle_max_ms as u64);
        let wait_seq = |since: u64, d: Duration| {
            let screen = screen.clone();
            async move {
                tokio::task::spawn_blocking(move || screen.wait_seq(since, d))
                    .await
                    .map_err(|e| anyhow!("capture task: {e}"))?
            }
        };
        let sc = screen.clone();
        let mut seq = tokio::task::spawn_blocking(move || sc.current_seq())
            .await
            .map_err(|e| anyhow!("capture task: {e}"))??;
        // A timed-out watch already observed a full quiet window. Recheck
        // the sequence so a change at the timeout boundary still settles.
        let mut snap: Option<Snapshot> = None;
        while already_quiet != Some(seq) {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            if let Some(n) = wait_seq(seq, early.min(left)).await? {
                seq = n;
                continue;
            }
            let idle = snap.as_ref().is_none_or(|(tag, h)| *tag != seq && h.is_finished());
            if s.include_ui_tree && idle {
                snap = Some(self.start_snapshot(seq));
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            match wait_seq(seq, (quiet - early).min(left)).await? {
                Some(n) => seq = n,
                None => break, // quiet for `quiet`
            }
        }
        let sc = screen.clone();
        let frame = tokio::task::spawn_blocking(move || sc.latest())
            .await
            .map_err(|e| anyhow!("capture task: {e}"))??;
        Ok((frame, snap))
    }

    async fn observe(&self, note: Option<&str>) -> Result<Observation> {
        self.observe_after(note, None).await
    }

    async fn observe_after(&self, note: Option<&str>, already_quiet: Option<u64>) -> Result<Observation> {
        let s = &self.settings;
        let (frame, speculative) = self.settle(already_quiet).await?;
        let (max_edge, quality) = (s.max_image_edge, s.jpeg_quality);
        let cached = self.obs.as_ref().map(|o| &o.image)
            .filter(|img| img.matches(&frame, max_edge, quality));
        let encode = async {
            if let Some(image) = cached {
                return Ok::<_, anyhow::Error>(image.clone());
            }
            let f = frame.clone();
            tokio::task::spawn_blocking(move || Screenshot::encode(&f, max_edge, quality))
                .await.map_err(|e| anyhow!("encode task: {e}"))?
        };
        let snap = match speculative {
            Some((tag, h)) if tag == frame.seq => Some(h),
            // Stale (the screen changed after it started) or never started: take a fresh one
            // now, overlapping the encode.
            _ if s.include_ui_tree => Some(self.start_snapshot(frame.seq).1),
            _ => None,
        };
        let (image, snapshot) = tokio::join!(encode, async {
            match snap {
                Some(h) => h.await.ok().and_then(|r| r.ok()),
                None => None,
            }
        });
        let image = image?;
        let map = image.map;
        let monitor = Rect::new(frame.origin.x, frame.origin.y, frame.width as i32, frame.height as i32);
        let (text, elements, labels, count) = describe(snapshot.as_ref(), &map, monitor, note);
        self.emit(AgentEvent::Observation {
            seq: frame.seq,
            width: map.model_width,
            height: map.model_height,
            elements: count,
            bytes: image.bytes,
        });
        Ok(Observation {
            image,
            text,
            map,
            elements,
            labels,
            seq: frame.seq,
        })
    }

    async fn run_tool(&mut self, call: &ToolCall) -> Result<ToolResult> {
        let args: Value = match serde_json::from_str(&call.arguments) {
            Ok(v) => v,
            Err(e) => return Ok(ToolResult::text(format!("error: arguments are not valid JSON ({e})"))),
        };
        let name = tools::base_name(&call.name);
        Ok(match name {
            "act" => self.tool_act(&args).await?,
            "mcp" if !self.settings.mcp_allowed.is_empty() => {
                self.emit(AgentEvent::ActionStarted { summary: "Using an approved MCP tool".into() });
                let mut cancel = self.cancel.clone();
                let result = tokio::select! {
                    _ = cancel.changed() => return Err(Cancelled.into()),
                    result = crate::mcp::invoke(&self.settings, &args) => result,
                };
                ToolResult::text(result.unwrap_or_else(|e| format!("error: {e}")))
            }
            "draw" => self.tool_draw(&args),
            "clear_drawings" => {
                self.platform().overlay.clear(args.get("id").and_then(Value::as_str));
                ToolResult::text("ok")
            }
            "say" => {
                let text = args.get("text").and_then(Value::as_str).unwrap_or("").trim().to_string();
                if !text.is_empty() {
                    self.emit(AgentEvent::AssistantMessage { text: text.clone() });
                    if self.settings.voice_replies {
                        let _ = self.platform().voice.speak(&text);
                    }
                }
                ToolResult::text("ok")
            }
            "watch" => self.tool_watch(&args).await?,
            "list_windows" => {
                let ui = self.platform().ui.clone();
                match tokio::task::spawn_blocking(move || ui.windows()).await? {
                    Ok(ws) => {
                        let lines: Vec<String> = ws
                            .iter()
                            .take(40)
                            .map(|w| {
                                format!(
                                    "hwnd={} \"{}\" ({}){}{}",
                                    w.hwnd,
                                    w.title.replace('"', "'"),
                                    w.process,
                                    if w.minimized { " [minimized]" } else { "" },
                                    if w.foreground { " *foreground" } else { "" }
                                )
                            })
                            .collect();
                        ToolResult::text(if lines.is_empty() { "no windows".into() } else { lines.join("\n") })
                    }
                    Err(e) => ToolResult::text(format!("error: {e:#}")),
                }
            }
            "done" => {
                let s = args.get("summary").and_then(Value::as_str).unwrap_or("Done.").trim().to_string();
                ToolResult { output: "ok".into(), observe: false, done: Some(if s.is_empty() { "Done.".into() } else { s }) }
            }
            other => ToolResult::text(format!("error: unknown tool `{other}`")),
        })
    }

    async fn tool_act(&mut self, args: &Value) -> Result<ToolResult> {
        let Some(obs) = self.obs.as_ref() else {
            return Ok(ToolResult { output: "error: no observation yet".into(), observe: true, done: None });
        };
        let (steps, observe) = match tools::plan_act(args, &obs.map, &obs.elements, self.cursor) {
            Ok(p) => p,
            Err(e) => return Ok(ToolResult { output: format!("error: {e} (nothing executed)"), observe: false, done: None }),
        };
        if self.settings.review_sensitive {
            // The model's flag is one signal; the app's own control names are another, so a
            // forgotten flag does not skip the review.
            let mut kind = tools::review_kind(args);
            let mut targets = Vec::new();
            for step in &steps {
                if let Some((rect, label)) = self.click_target(step) {
                    kind = kind.or_else(|| label.and_then(|(role, name)| tools::sensitive_control(&role, &name)));
                    targets.push(rect);
                }
            }
            if let Some(kind) = kind {
                if let Some(stopped) = self.review(kind, &targets).await? {
                    return Ok(stopped);
                }
            }
        }
        let total = steps.len();
        let overlay = self.platform().overlay.clone();
        for (i, step) in steps.into_iter().enumerate() {
            if self.cancelled() {
                return Err(Cancelled.into());
            }
            if step.action.is_some() && self.settings.user_takeover && self.user_active() {
                self.yield_to_user().await?;
                let output = format!("The user took control with their mouse or keyboard; {} step(s) not run.", total - i);
                return Ok(ToolResult { output, observe: true, done: None });
            }
            self.emit(AgentEvent::ActionStarted { summary: step.summary.clone() });
            overlay.caption(Some(step.caption));
            if let Some((p, state)) = step.cursor {
                overlay.agent_cursor(p, state);
                self.cursor = Some(p);
            }
            let t = Instant::now();
            let result: std::result::Result<String, String> = if let Some(action) = step.action {
                let input = self.platform().input.clone();
                match tokio::task::spawn_blocking(move || input.execute(&action)).await {
                    Ok(Ok(r)) if r.ok => Ok(r.note),
                    Ok(Ok(r)) => Err(if r.note.is_empty() { "failed".into() } else { r.note }),
                    Ok(Err(e)) => Err(format!("{e:#}")),
                    Err(e) => Err(format!("{e}")),
                }
            } else {
                let mut cancel = self.cancel.clone();
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_millis(step.wait_ms as u64)) => Ok(String::new()),
                    _ = cancel.changed() => return Err(Cancelled.into()),
                }
            };
            let ms = t.elapsed().as_millis() as u32;
            match result {
                Ok(_) => {
                    if let Some((p, b)) = step.ripple {
                        overlay.click_ripple(p, b);
                    }
                    self.emit(AgentEvent::ActionFinished { summary: step.summary, ok: true, ms });
                }
                Err(note) => {
                    self.emit(AgentEvent::ActionFinished { summary: step.summary.clone(), ok: false, ms });
                    let output = format!(
                        "step {}/{} ({}) failed: {note}. {} later step(s) not run.",
                        i + 1,
                        total,
                        step.summary,
                        total - i - 1
                    );
                    // Always show the result of a failure.
                    return Ok(ToolResult { output, observe: true, done: None });
                }
            }
        }
        Ok(ToolResult { output: format!("ok ({total} step{})", if total == 1 { "" } else { "s" }), observe, done: None })
    }

    /// The control a click step lands on (screen rect) and its role and name, if known.
    fn click_target(&self, step: &tools::PlannedStep) -> Option<(Rect, Option<(String, String)>)> {
        let obs = self.obs.as_ref()?;
        let point = match step.action.as_ref()? {
            Action::ElementInvoke { element_id } => {
                let rect = *obs.elements.get(element_id)?;
                return Some((rect, obs.labels.get(element_id).cloned()));
            }
            Action::Click { at, .. } => at.or(step.cursor.map(|(p, _)| p)).or(self.cursor)?,
            _ => return None,
        };
        // The smallest listed control under the point is the one that receives the click.
        let hit = obs
            .elements
            .iter()
            .filter(|(_, r)| r.contains(point))
            .min_by_key(|(_, r)| r.w as i64 * r.h as i64);
        Some(match hit {
            Some((id, r)) => (*r, obs.labels.get(id).cloned()),
            None => (Rect::new(point.x - 24, point.y - 24, 48, 48), None),
        })
    }

    async fn latest_frame(&self) -> Option<Arc<Frame>> {
        let screen = self.platform().screen.clone();
        tokio::task::spawn_blocking(move || screen.latest()).await.ok()?.ok()
    }

    /// Give the user a few seconds to press Esc before a send, permanent delete or payment.
    /// Afterwards the targets must still look as they did, so a click never lands on something
    /// that moved in during the pause. Returns the tool result when nothing should run.
    async fn review(&mut self, kind: &'static str, targets: &[Rect]) -> Result<Option<ToolResult>> {
        let input = self.platform().input.clone();
        let overlay = self.platform().overlay.clone();
        let escapes = input.escape_presses();
        let before = if targets.is_empty() { None } else { self.latest_frame().await };
        let verb = match kind {
            "send" => "Sending",
            "purchase" => "Paying",
            _ => "Deleting",
        };
        let started = Instant::now();
        let mut shown = 0;
        let mut cancel = self.cancel.clone();
        loop {
            let left = REVIEW_PAUSE.saturating_sub(started.elapsed());
            if left.is_zero() {
                let after = match before { Some(_) => self.latest_frame().await, None => None };
                if let (Some(a), Some(b)) = (&before, &after) {
                    if targets.iter().any(|r| crate::frame::patch_changed(a, b, *r)) {
                        overlay.caption(None);
                        self.emit(AgentEvent::Status { text: "Target changed during review".into() });
                        let output = format!("The target changed during the review, so this {kind} was not run. Check the new screen before trying again.");
                        return Ok(Some(ToolResult { output, observe: true, done: None }));
                    }
                }
                return Ok(None);
            }
            if input.escape_presses() != escapes {
                overlay.caption(None);
                self.emit(AgentEvent::Status { text: format!("{verb} cancelled") });
                let output = format!("The user pressed Esc to cancel this {kind}. Nothing was run. Do not retry unless they ask.");
                return Ok(Some(ToolResult { output, observe: false, done: None }));
            }
            let secs = left.as_millis().div_ceil(1000) as u64;
            if secs != shown {
                shown = secs;
                let text = format!("{verb} in {secs} s · Esc to cancel");
                overlay.caption(Some(&text));
                self.emit(AgentEvent::Status { text });
            }
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_millis(50)) => {}
                _ = cancel.changed() => if self.cancelled() { return Err(Cancelled.into()) },
            }
        }
    }

    fn user_active(&self) -> bool {
        self.platform().input.last_user_input().is_some_and(|t| t.elapsed() < TAKEOVER_RECENT)
    }

    /// Wait until the user's mouse and keyboard have been still for a moment.
    async fn yield_to_user(&mut self) -> Result<()> {
        let overlay = self.platform().overlay.clone();
        overlay.caption(Some("You're in control"));
        self.emit(AgentEvent::Status { text: "Paused while you use the PC".into() });
        let mut cancel = self.cancel.clone();
        while self.platform().input.last_user_input().is_some_and(|t| t.elapsed() < TAKEOVER_IDLE) {
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_millis(100)) => {}
                _ = cancel.changed() => if self.cancelled() { return Err(Cancelled.into()) },
            }
        }
        overlay.caption(Some("Watching"));
        Ok(())
    }

    fn tool_draw(&mut self, args: &Value) -> ToolResult {
        let Some(obs) = self.obs.as_ref() else {
            return ToolResult::text("error: no observation yet");
        };
        match tools::plan_draw(args, &obs.map) {
            Ok((shapes, clear_first)) => {
                let overlay = &self.platform().overlay;
                if clear_first {
                    overlay.clear(None);
                }
                let n = shapes.len();
                for s in shapes {
                    overlay.draw(s);
                }
                ToolResult::text(format!("drew {n}"))
            }
            Err(e) => ToolResult::text(format!("error: {e}")),
        }
    }

    async fn tool_watch(&mut self, args: &Value) -> Result<ToolResult> {
        let secs = args.get("seconds").and_then(Value::as_f64).unwrap_or(5.0).clamp(0.1, 60.0);
        if let Some(reason) = args.get("reason").and_then(Value::as_str) {
            self.emit(AgentEvent::Status { text: reason.to_string() });
        }
        self.platform().overlay.caption(Some("Watching"));
        let since = self.obs.as_ref().map(|o| o.seq).unwrap_or(0);
        let screen = self.platform().screen.clone();
        let timeout = Duration::from_secs_f64(secs);
        // Sequence numbers only: the observation below reads the pixels once, after settling.
        let started = Instant::now();
        let wait = tokio::task::spawn_blocking(move || screen.wait_seq(since, timeout));
        let mut cancel = self.cancel.clone();
        let outcome = tokio::select! {
            r = wait => r.map_err(|e| anyhow!("watch task: {e}"))?,
            _ = cancel.changed() => return Err(Cancelled.into()),
        };
        let quiet = Duration::from_millis(self.settings.settle_quiet_ms as u64);
        let already_quiet = (matches!(outcome, Ok(None)) && timeout >= quiet && started.elapsed() >= timeout)
            .then_some(since);
        let note = if matches!(outcome, Ok(Some(_))) { "Screen changed." } else { "No change." };
        // `watch` carries its own observation so the loop doesn't capture twice.
        let obs = self.observe_after(None, already_quiet).await?;
        let prefix = self.take_steers_prefix();
        let detail = self.settings.image_detail.clone();
        let msg = observation_message(prefix.as_deref(), &obs, &detail, self.obs.as_ref());
        self.obs = Some(obs);
        // It must follow the function_call_output in history; `drive` appends it after outputs.
        self.deferred.push(msg);
        Ok(ToolResult::text(note))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::AuthManager;
    use crate::platform::{null, ScreenSource, UiAutomation};
    use crate::types::{MonitorInfo, WindowInfo};
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn cached_image_requires_identical_frame_and_encoding_settings() {
        let screen = null::NullScreen::new(64, 48);
        let frame = screen.latest().unwrap();
        let image = Screenshot::encode(&frame, 64, 80).unwrap();
        assert!(image.matches(&screen.latest().unwrap(), 64, 80));
        assert!(!image.matches(&frame, 32, 80));
        assert!(!image.matches(&frame, 64, 75));
        assert!(!image.matches(&Arc::new((*frame).clone()), 64, 80));
    }

    /// A screen that changes every `every` until `busy_for` has passed, then stays still.
    /// Counts pixel readbacks (`latest` / `wait_change`).
    struct ScriptedScreen {
        start: Instant,
        every: Duration,
        busy_for: Duration,
        stable: Option<u64>,
        waits: AtomicUsize,
        readbacks: AtomicUsize,
    }

    impl ScriptedScreen {
        fn new(every_ms: u64, busy_ms: u64) -> Arc<Self> {
            Arc::new(Self {
                start: Instant::now(),
                every: Duration::from_millis(every_ms),
                busy_for: Duration::from_millis(busy_ms),
                stable: None,
                waits: AtomicUsize::new(0),
                readbacks: AtomicUsize::new(0),
            })
        }
        fn seq_now(&self) -> u64 {
            let t = self.start.elapsed().min(self.busy_for);
            1 + (t.as_nanos() / self.every.as_nanos()) as u64
        }
        fn frame(&self) -> Arc<Frame> {
            let mut f = (*null::NullScreen::new(64, 48).latest().unwrap()).clone();
            f.seq = self.seq_now();
            Arc::new(f)
        }
    }

    impl ScreenSource for ScriptedScreen {
        fn monitors(&self) -> Vec<MonitorInfo> {
            vec![]
        }
        fn set_monitor(&self, _: usize) -> Result<()> {
            Ok(())
        }
        fn latest(&self) -> Result<Arc<Frame>> {
            self.readbacks.fetch_add(1, Ordering::SeqCst);
            Ok(self.frame())
        }
        fn wait_change(&self, since: u64, timeout: Duration) -> Result<Option<Arc<Frame>>> {
            Ok(self.wait_seq(since, timeout)?.map(|_| {
                self.readbacks.fetch_add(1, Ordering::SeqCst);
                self.frame()
            }))
        }
        fn stable_seq(&self, _: Duration) -> Option<u64> {
            self.stable
        }
        fn current_seq(&self) -> Result<u64> {
            Ok(self.seq_now())
        }
        fn wait_seq(&self, since: u64, timeout: Duration) -> Result<Option<u64>> {
            self.waits.fetch_add(1, Ordering::SeqCst);
            let deadline = Instant::now() + timeout;
            loop {
                let s = self.seq_now();
                if s > since {
                    return Ok(Some(s));
                }
                if Instant::now() >= deadline {
                    return Ok(None);
                }
                std::thread::sleep(Duration::from_millis(1));
            }
        }
    }

    /// Records the screen sequence number each snapshot started at, in the window title.
    struct TaggingUi(Arc<ScriptedScreen>);
    impl UiAutomation for TaggingUi {
        fn snapshot(&self, _: &SnapshotOptions) -> Result<UiSnapshot> {
            let seq = self.0.seq_now();
            std::thread::sleep(Duration::from_millis(15));
            Ok(UiSnapshot {
                window: Some(WindowInfo {
                    hwnd: 1,
                    title: format!("seq={seq}"),
                    process: "test".into(),
                    rect: Rect::new(0, 0, 64, 48),
                    minimized: false,
                    foreground: true,
                }),
                ..Default::default()
            })
        }
        fn windows(&self) -> Result<Vec<WindowInfo>> {
            Ok(vec![])
        }
    }

    async fn observe_with(screen: Arc<ScriptedScreen>, quiet_ms: u32, max_ms: u32) -> (Observation, Duration) {
        observe_after_watch(screen, quiet_ms, max_ms, None).await
    }

    async fn observe_after_watch(
        screen: Arc<ScriptedScreen>, quiet_ms: u32, max_ms: u32, quiet_seq: Option<u64>,
    ) -> (Observation, Duration) {
        let mut platform = null::platform();
        platform.screen = screen.clone();
        platform.ui = Arc::new(TaggingUi(screen));
        let dir = std::env::temp_dir().join(format!("parachute-agent-{}", uuid::Uuid::new_v4()));
        let auth = AuthManager::new(dir.clone(), platform.secrets.clone()).unwrap();
        let settings = Settings { settle_quiet_ms: quiet_ms, settle_max_ms: max_ms, ..Default::default() };
        let agent = Agent::new(platform, ModelClient::new(auth, false), settings.clone());
        let (events, _rx) = mpsc::unbounded_channel();
        let mut steer_rx = agent.steer_rx.lock().await;
        let run = Run {
            agent: agent.clone(),
            events,
            steer_rx: &mut steer_rx,
            cancel: agent.cancel_tx.subscribe(),
            settings,
            obs: None,
            cursor: None,
            pending_steers: Vec::new(),
            deferred: Vec::new(),
            input_tokens: 0,
            output_tokens: 0,
            step: 0,
        };
        let t = Instant::now();
        let obs = run.observe_after(None, quiet_seq).await.unwrap();
        let _ = std::fs::remove_dir_all(dir);
        (obs, t.elapsed())
    }

    /// Input double with scripted physical input (last input time, Esc count).
    #[derive(Default)]
    struct PresenceInput {
        log: Mutex<Vec<crate::types::Action>>,
        last: Mutex<Option<Instant>>,
        escapes: AtomicU64,
    }
    impl crate::platform::InputDriver for PresenceInput {
        fn execute(&self, action: &crate::types::Action) -> Result<crate::types::ActionReport> {
            self.log.lock().push(action.clone());
            Ok(crate::types::ActionReport { ok: true, note: String::new(), elapsed_ms: 0 })
        }
        fn set_cursor_mode(&self, _: crate::types::CursorMode) {}
        fn user_cursor(&self) -> Point {
            Point::new(0, 0)
        }
        fn last_user_input(&self) -> Option<Instant> {
            *self.last.lock()
        }
        fn escape_presses(&self) -> u64 {
            self.escapes.load(Ordering::SeqCst)
        }
    }

    /// Run one `act` call against a still screen and the given input double.
    async fn act_with(
        input: Arc<PresenceInput>, args: Value, before: impl FnOnce(&Arc<PresenceInput>),
    ) -> (ToolResult, Duration) {
        act_on(input, args, |_| {}, before).await
    }

    async fn act_on(
        input: Arc<PresenceInput>, args: Value, screen: impl FnOnce(&mut Observation),
        before: impl FnOnce(&Arc<PresenceInput>),
    ) -> (ToolResult, Duration) {
        let mut platform = null::platform();
        platform.input = input.clone();
        let dir = std::env::temp_dir().join(format!("parachute-agent-{}", uuid::Uuid::new_v4()));
        let auth = AuthManager::new(dir.clone(), platform.secrets.clone()).unwrap();
        let settings = Settings { settle_quiet_ms: 0, include_ui_tree: false, ..Default::default() };
        let agent = Agent::new(platform, ModelClient::new(auth, false), settings.clone());
        let (events, _rx) = mpsc::unbounded_channel();
        let mut steer_rx = agent.steer_rx.lock().await;
        let mut run = Run {
            agent: agent.clone(),
            events,
            steer_rx: &mut steer_rx,
            cancel: agent.cancel_tx.subscribe(),
            settings,
            obs: None,
            cursor: None,
            pending_steers: Vec::new(),
            deferred: Vec::new(),
            input_tokens: 0,
            output_tokens: 0,
            step: 0,
        };
        let mut obs = run.observe(None).await.unwrap();
        screen(&mut obs);
        run.obs = Some(obs);
        before(&input);
        let t = Instant::now();
        let result = run.tool_act(&args).await.unwrap();
        let _ = std::fs::remove_dir_all(dir);
        (result, t.elapsed())
    }

    fn send_batch() -> Value {
        serde_json::json!({"review": "send", "steps": [{"do": "key", "keys": ["enter"]}]})
    }

    #[tokio::test]
    async fn esc_during_review_cancels_the_send() {
        let input = Arc::new(PresenceInput::default());
        let (result, took) = act_with(input.clone(), send_batch(), |input| {
            let presser = input.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(200));
                presser.escapes.fetch_add(1, Ordering::SeqCst);
            });
        })
        .await;
        assert!(result.output.contains("cancel"), "{}", result.output);
        assert!(input.log.lock().is_empty());
        assert!(took < REVIEW_PAUSE);
    }

    #[tokio::test]
    async fn send_runs_after_the_review_pause() {
        let input = Arc::new(PresenceInput::default());
        let (result, took) = act_with(input.clone(), send_batch(), |_| {}).await;
        assert!(result.output.starts_with("ok"), "{}", result.output);
        assert_eq!(input.log.lock().len(), 1);
        assert!(took >= REVIEW_PAUSE);
    }

    #[tokio::test]
    async fn a_send_button_is_reviewed_without_the_model_flag() {
        let input = Arc::new(PresenceInput::default());
        let args = serde_json::json!({"steps": [{"do": "click_element", "id": "e7"}]});
        let (result, took) = act_on(input.clone(), args, |obs| {
            obs.elements.insert("e7".into(), Rect::new(10, 10, 60, 20));
            obs.labels.insert("e7".into(), ("button".into(), "Send".into()));
        }, |_| {}).await;
        assert!(result.output.starts_with("ok"), "{}", result.output);
        assert_eq!(input.log.lock().len(), 1);
        assert!(took >= REVIEW_PAUSE);
    }

    #[tokio::test]
    async fn physical_input_takes_over_and_skips_the_batch() {
        let input = Arc::new(PresenceInput::default());
        let args = serde_json::json!({"steps": [{"do": "key", "keys": ["a"]}, {"do": "key", "keys": ["b"]}]});
        let (result, took) = act_with(input.clone(), args, |input| *input.last.lock() = Some(Instant::now())).await;
        assert!(result.output.contains("took control"), "{}", result.output);
        assert!(result.observe);
        assert!(input.log.lock().is_empty());
        assert!(took >= TAKEOVER_IDLE - Duration::from_millis(50));
    }

    #[tokio::test]
    async fn startup_rechecks_the_stable_sequence_before_skipping_the_wait() {
        for (stable, skip) in [(1, true), (0, false)] {
            let mut screen = ScriptedScreen::new(10, 0);
            Arc::get_mut(&mut screen).unwrap().stable = Some(stable);
            let (_, elapsed) = observe_with(screen.clone(), 140, 1500).await;
            assert_eq!(screen.waits.load(Ordering::SeqCst) == 0, skip);
            eprintln!("startup stable={skip} elapsed={elapsed:?}");
        }
    }

    #[tokio::test]
    async fn quiet_watch_only_skips_settling_for_the_same_sequence() {
        let screen = ScriptedScreen::new(10, 0);
        let seq = screen.seq_now();
        let (_, fast) = observe_after_watch(screen.clone(), 140, 1500, Some(seq)).await;
        assert_eq!(screen.waits.load(Ordering::SeqCst), 0);
        let (_, changed) = observe_after_watch(screen.clone(), 140, 1500, Some(seq - 1)).await;
        assert!(screen.waits.load(Ordering::SeqCst) > 0);
        eprintln!("after watch: same frame {fast:?}, changed frame {changed:?}");
    }

    #[tokio::test]
    async fn settle_reads_pixels_once_and_elements_match_the_screenshot() {
        // An animation: a change every 10 ms for 120 ms, then still.
        let screen = ScriptedScreen::new(10, 120);
        let (obs, took) = observe_with(screen.clone(), 60, 1500).await;
        let final_seq = screen.seq_now();
        assert_eq!(obs.seq, final_seq, "observed the settled frame");
        // Previously every intermediate frame was read back (~13 full-screen copies here).
        assert_eq!(screen.readbacks.load(Ordering::SeqCst), 1);
        // The element list was taken after the last change, not while the UI was animating.
        assert!(obs.text.contains(&format!("seq={final_seq}")), "{}", obs.text);
        // Snapshot overlapped the quiet window: ~120 ms busy + 60 ms quiet, no extra 15 ms after.
        assert!(took < Duration::from_millis(120 + 60 + 15 + 40), "{took:?}");
    }

    #[tokio::test]
    async fn settle_gives_up_at_the_deadline_on_a_constantly_changing_screen() {
        let screen = ScriptedScreen::new(5, 60_000);
        let (obs, took) = observe_with(screen.clone(), 60, 150).await;
        assert!(took >= Duration::from_millis(150) && took < Duration::from_millis(300), "{took:?}");
        assert_eq!(screen.readbacks.load(Ordering::SeqCst), 1);
        // A fresh snapshot is taken after the deadline (the screen never went quiet).
        let tag: u64 = obs.text.split("seq=").nth(1).unwrap().split('"').next().unwrap().parse().unwrap();
        assert!(tag >= obs.seq, "{}", obs.text);
    }

    #[tokio::test]
    async fn still_screen_settles_after_one_quiet_window() {
        let screen = ScriptedScreen::new(10, 0);
        let (obs, took) = observe_with(screen.clone(), 60, 1500).await;
        assert!(took < Duration::from_millis(60 + 40), "{took:?}");
        assert_eq!(screen.readbacks.load(Ordering::SeqCst), 1);
        assert!(obs.text.contains("seq=1"), "{}", obs.text);
    }
}
