//! One logical Responses connection (WebSocket or HTTP/SSE).

use super::error::ApiError;
use super::sse::SseParser;
use super::{request_id, ClientInner, API_BASE, PLAN_FORBIDDEN_FIELDS, WS_URL};
use crate::Result;
use anyhow::{anyhow, bail, Context};
use futures_util::stream::SplitSink;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Map, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

type WsStream = WebSocketStream<MaybeTlsStream<TcpStream>>;
type WsSink = SplitSink<WsStream, Message>;
type EventResult = Result<Value>;

const PING_EVERY: Duration = Duration::from_secs(20);
const TERMINAL_EVENTS: &[&str] = &["response.completed", "response.failed", "response.incomplete", "error"];

pub(crate) fn is_terminal(event: &Value) -> bool {
    event.get("type").and_then(Value::as_str).is_some_and(|t| TERMINAL_EVENTS.contains(&t))
}

enum Transport {
    Ws { writer: Arc<tokio::sync::Mutex<WsSink>>, tasks: Vec<JoinHandle<()>> },
    Http { task: parking_lot::Mutex<Option<JoinHandle<()>>> },
}

/// One logical connection. All methods take `&self` so the agent can steer while reading events.
pub struct ResponsesSession {
    client: Arc<ClientInner>,
    transport: Transport,
    tx: mpsc::UnboundedSender<EventResult>,
    rx: tokio::sync::Mutex<mpsc::UnboundedReceiver<EventResult>>,
    /// The current response has produced its terminal event (or no response was started).
    done: AtomicBool,
    alive: Arc<AtomicBool>,
}

impl ResponsesSession {
    pub(crate) async fn connect_ws(client: Arc<ClientInner>, bearer: &str) -> Result<Self> {
        let mut req = WS_URL.into_client_request()?;
        let headers = req.headers_mut();
        headers.insert(
            "Authorization",
            HeaderValue::from_str(&format!("Bearer {bearer}")).map_err(|_| anyhow!("invalid credential"))?,
        );
        headers.insert("User-Agent", HeaderValue::from_static(concat!("Parachute/", env!("CARGO_PKG_VERSION"))));
        let (ws, _resp) = tokio::time::timeout(Duration::from_secs(10), tokio_tungstenite::connect_async(req))
            .await
            .map_err(|_| anyhow!("WebSocket handshake timed out"))?
            .context("WebSocket handshake failed")?;
        if let MaybeTlsStream::NativeTls(s) = ws.get_ref() {
            let _ = s.get_ref().get_ref().get_ref().set_nodelay(true);
        }
        let (sink, mut stream) = ws.split();
        let writer = Arc::new(tokio::sync::Mutex::new(sink));
        let (tx, rx) = mpsc::unbounded_channel();
        let alive = Arc::new(AtomicBool::new(true));

        let reader = {
            let tx = tx.clone();
            let alive = alive.clone();
            tokio::spawn(async move {
                let reason = loop {
                    match stream.next().await {
                        Some(Ok(Message::Text(text))) => match serde_json::from_str::<Value>(text.as_str()) {
                            Ok(v) => {
                                let _ = tx.send(Ok(v));
                            }
                            Err(e) => tracing::warn!("ignoring non-JSON WebSocket message: {e}"),
                        },
                        Some(Ok(Message::Binary(b))) => {
                            if let Ok(v) = serde_json::from_slice::<Value>(&b) {
                                let _ = tx.send(Ok(v));
                            }
                        }
                        Some(Ok(Message::Close(frame))) => {
                            break frame
                                .map(|f| format!("connection closed by server ({}: {})", u16::from(f.code), f.reason))
                                .unwrap_or_else(|| "connection closed by server".into());
                        }
                        Some(Ok(_)) => {} // ping/pong handled by tungstenite
                        Some(Err(e)) => break format!("connection lost: {e}"),
                        None => break "connection closed".into(),
                    }
                };
                alive.store(false, Ordering::SeqCst);
                let _ = tx.send(Err(anyhow!(reason)));
            })
        };
        let pinger = {
            let writer = writer.clone();
            let alive = alive.clone();
            tokio::spawn(async move {
                let mut tick = tokio::time::interval(PING_EVERY);
                tick.tick().await;
                while alive.load(Ordering::SeqCst) {
                    tick.tick().await;
                    let res = writer.lock().await.send(Message::Ping(Vec::new().into())).await;
                    if res.is_err() {
                        alive.store(false, Ordering::SeqCst);
                        break;
                    }
                }
            })
        };
        Ok(Self {
            client,
            transport: Transport::Ws { writer, tasks: vec![reader, pinger] },
            tx,
            rx: tokio::sync::Mutex::new(rx),
            done: AtomicBool::new(true),
            alive,
        })
    }

    pub(crate) fn http(client: Arc<ClientInner>) -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        Self {
            client,
            transport: Transport::Http { task: parking_lot::Mutex::new(None) },
            tx,
            rx: tokio::sync::Mutex::new(rx),
            done: AtomicBool::new(true),
            alive: Arc::new(AtomicBool::new(true)),
        }
    }

    pub fn is_websocket(&self) -> bool {
        matches!(self.transport, Transport::Ws { .. })
    }

    /// Start a response. `body` is a Responses create body (model, instructions, input, tools, reasoning,
    /// previous_response_id, …). The session forces `store:false`; for HTTP it adds `stream:true` and
    /// errors if `previous_response_id` is set (caller must replay full input over HTTP).
    pub async fn create(&self, body: Value) -> Result<()> {
        if !self.is_alive() {
            bail!("the connection to OpenAI was closed; reconnect and replay the conversation");
        }
        let body = prepare_body(body, self.is_websocket(), !self.client.use_api_key)?;
        self.drain_stale();
        self.done.store(false, Ordering::SeqCst);
        match &self.transport {
            Transport::Ws { writer, .. } => {
                let text = serde_json::to_string(&body)?;
                if let Err(e) = writer.lock().await.send(Message::text(text)).await {
                    self.alive.store(false, Ordering::SeqCst);
                    self.done.store(true, Ordering::SeqCst);
                    return Err(anyhow!("sending to OpenAI failed: {e}"));
                }
                Ok(())
            }
            Transport::Http { task } => {
                let client = self.client.clone();
                let tx = self.tx.clone();
                let handle = tokio::spawn(async move {
                    if let Err(e) = stream_http(&client, body, &tx).await {
                        let _ = tx.send(Err(e));
                    }
                });
                if let Some(old) = task.lock().replace(handle) {
                    old.abort();
                }
                Ok(())
            }
        }
    }

    /// Next server event of the current response (raw JSON object with "type").
    /// Returns None after `response.completed` / `response.failed` / `response.incomplete` / `error`
    /// has been yielded, or when the connection closed.
    ///
    /// The end of a response is reported (None) exactly once. A later call reads on: on a WebSocket the
    /// server can start a follow-up response by itself (a steered continuation), and its events arrive
    /// on the same socket without a new `create`.
    pub async fn next_event(&self) -> Option<Result<Value>> {
        if self.done.swap(false, Ordering::SeqCst) {
            return None;
        }
        if !self.is_alive() && self.is_websocket() {
            // Report what is buffered, then end.
            let mut rx = self.rx.lock().await;
            return match rx.try_recv() {
                Ok(Ok(ev)) => Some(Ok(ev)),
                Ok(Err(e)) => Some(Err(e)),
                Err(_) => None,
            };
        }
        let mut rx = self.rx.lock().await;
        match rx.recv().await {
            Some(Ok(ev)) => {
                if is_terminal(&ev) {
                    self.done.store(true, Ordering::SeqCst);
                }
                Some(Ok(ev))
            }
            Some(Err(e)) => {
                self.done.store(true, Ordering::SeqCst);
                Some(Err(e))
            }
            None => {
                self.done.store(true, Ordering::SeqCst);
                None
            }
        }
    }

    /// Mid-turn steering (WebSocket only): `{"type":"response.steer","previous_response_id":id,"input":text}`.
    pub async fn steer(&self, response_id: &str, text: &str) -> Result<()> {
        let Transport::Ws { writer, .. } = &self.transport else {
            bail!("steering needs the WebSocket transport");
        };
        if !self.is_alive() {
            bail!("connection closed");
        }
        let ev = serde_json::json!({
            "type": "response.steer",
            "previous_response_id": response_id,
            "input": text,
        });
        writer
            .lock()
            .await
            .send(Message::text(ev.to_string()))
            .await
            .map_err(|e| anyhow!("steering failed: {e}"))
    }

    /// Abort the in-flight response (closes HTTP stream / sends cancel or reconnects WS).
    ///
    /// WebSocket: there's no per-response cancel event in WebSocket mode, so the socket is closed;
    /// `is_alive()` turns false and the agent reconnects (replaying history) for the next turn.
    pub async fn cancel(&self) -> Result<()> {
        self.done.store(true, Ordering::SeqCst);
        match &self.transport {
            Transport::Ws { writer, .. } => {
                self.alive.store(false, Ordering::SeqCst);
                let mut w = writer.lock().await;
                let _ = tokio::time::timeout(Duration::from_millis(500), w.send(Message::Close(None))).await;
                let _ = tokio::time::timeout(Duration::from_millis(500), w.close()).await;
            }
            Transport::Http { task } => {
                if let Some(h) = task.lock().take() {
                    h.abort();
                }
            }
        }
        self.drain_stale();
        Ok(())
    }

    /// False once the underlying connection is dead; the agent then reconnects and replays history.
    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst)
    }

    /// Drop events left over from an aborted response.
    fn drain_stale(&self) {
        if let Ok(mut rx) = self.rx.try_lock() {
            while rx.try_recv().is_ok() {}
        }
    }
}

impl Drop for ResponsesSession {
    fn drop(&mut self) {
        match &self.transport {
            Transport::Ws { tasks, .. } => tasks.iter().for_each(JoinHandle::abort),
            Transport::Http { task } => {
                if let Some(h) = task.lock().take() {
                    h.abort();
                }
            }
        }
    }
}

/// Normalize a create body for the transport and route.
pub(crate) fn prepare_body(body: Value, websocket: bool, plan_route: bool) -> Result<Value> {
    let Value::Object(mut map) = body else { bail!("response body must be a JSON object") };
    map.insert("store".into(), Value::Bool(false));
    map.remove("stream");
    map.remove("background");
    map.remove("type");
    if plan_route {
        for f in PLAN_FORBIDDEN_FIELDS {
            if map.remove(*f).is_some() {
                tracing::debug!("removed `{f}`: not supported with ChatGPT plan usage");
            }
        }
    }
    if websocket {
        let mut out = Map::with_capacity(map.len() + 1);
        out.insert("type".into(), Value::String("response.create".into()));
        out.extend(map);
        Ok(Value::Object(out))
    } else {
        if map.get("previous_response_id").is_some_and(|v| !v.is_null()) {
            bail!("previous_response_id isn't available over HTTP with store=false; replay the full input");
        }
        map.remove("previous_response_id");
        map.remove("stream_id");
        map.remove("generate");
        map.insert("stream".into(), Value::Bool(true));
        Ok(Value::Object(map))
    }
}

async fn stream_http(client: &ClientInner, body: Value, tx: &mpsc::UnboundedSender<EventResult>) -> Result<()> {
    let bearer = client.bearer().await?;
    let resp = client
        .http
        .post(format!("{API_BASE}/responses"))
        .bearer_auth(bearer)
        .header("Accept", "text/event-stream")
        .json(&body)
        .send()
        .await
        .context("contacting api.openai.com")?;
    let status = resp.status().as_u16();
    if !(200..300).contains(&status) {
        let rid = request_id(resp.headers());
        let text = resp.text().await.unwrap_or_default();
        return Err(ApiError::from_http(status, &text, rid).into());
    }
    let mut parser = SseParser::default();
    let mut stream = resp.bytes_stream();
    let mut terminal = false;
    let emit = |payloads: Vec<String>, terminal: &mut bool| {
        for p in payloads {
            match serde_json::from_str::<Value>(&p) {
                Ok(v) => {
                    *terminal |= is_terminal(&v);
                    let _ = tx.send(Ok(v));
                }
                Err(e) => tracing::warn!("ignoring malformed stream event: {e}"),
            }
        }
    };
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.context("reading the response stream")?;
        emit(parser.feed(&chunk), &mut terminal);
    }
    emit(parser.finish(), &mut terminal);
    if !terminal {
        bail!("the response stream ended before completion");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn ws_body() {
        let b = prepare_body(
            json!({"model":"m","input":[],"stream":true,"temperature":0.2,"store":true,"previous_response_id":"r1"}),
            true,
            true,
        )
        .unwrap();
        assert_eq!(b["type"], "response.create");
        assert_eq!(b["store"], false);
        assert_eq!(b["previous_response_id"], "r1");
        assert!(b.get("stream").is_none() && b.get("temperature").is_none());
    }

    #[test]
    fn http_body() {
        let b = prepare_body(json!({"model":"m","input":[],"previous_response_id":null,"stream_id":"main"}), false, true).unwrap();
        assert_eq!(b["stream"], true);
        assert_eq!(b["store"], false);
        assert!(b.get("previous_response_id").is_none() && b.get("stream_id").is_none() && b.get("type").is_none());
        assert!(prepare_body(json!({"previous_response_id":"r"}), false, true).is_err());
        // API-key route keeps optional fields.
        let b = prepare_body(json!({"model":"m","temperature":0.1}), false, false).unwrap();
        assert_eq!(b["temperature"], 0.1);
        assert!(prepare_body(json!([1]), true, true).is_err());
    }

    #[test]
    fn terminal_events() {
        assert!(is_terminal(&json!({"type":"response.completed"})));
        assert!(is_terminal(&json!({"type":"error"})));
        assert!(!is_terminal(&json!({"type":"response.output_text.delta"})));
    }

    #[tokio::test]
    async fn http_session_without_credentials_reports_error() {
        let dir = std::env::temp_dir().join(format!("parachute-sess-{}", uuid::Uuid::new_v4()));
        let auth = crate::auth::AuthManager::new(dir.clone(), Arc::new(crate::platform::null::PlainSecrets)).unwrap();
        let client = super::super::ModelClient::new(auth, true);
        // No API key saved: connect must fail instead of silently falling back.
        assert!(client.connect(false).await.is_err());
        let s = ResponsesSession::http(client.inner.clone());
        assert!(s.next_event().await.is_none());
        s.create(json!({"model":"m","input":[]})).await.unwrap();
        let ev = s.next_event().await.unwrap();
        assert!(ev.is_err());
        assert!(s.next_event().await.is_none());
        let _ = std::fs::remove_dir_all(dir);
    }
}
