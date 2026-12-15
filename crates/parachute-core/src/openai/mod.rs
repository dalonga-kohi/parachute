//! Responses API client. Primary transport: WebSocket mode (`wss://api.openai.com/v1/responses`,
//! `response.create` events, `previous_response_id` continuation on the same socket, `response.steer`
//! for mid-turn steering). Fallback: HTTP `POST /v1/responses` with SSE (`stream: true`).
//! ChatGPT plan usage requires `store: false` and forbids several fields (see docs/siwc-notes.md).

use crate::auth::AuthManager;
use crate::Result;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::Arc;

pub const API_BASE: &str = "https://api.openai.com/v1";
pub const WS_URL: &str = "wss://api.openai.com/v1/responses";

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ModelInfo {
    pub slug: String,
    pub display_name: String,
}

pub struct ModelClient {
    _todo: (),
}

impl ModelClient {
    /// `use_api_key`: authenticate with the stored API key instead of the ChatGPT account.
    pub fn new(auth: Arc<AuthManager>, use_api_key: bool) -> Arc<Self> {
        let _ = (auth, use_api_key);
        todo!()
    }
    pub fn uses_api_key(&self) -> bool {
        todo!()
    }
    /// GET /v1/models. ChatGPT tokens return `{ models: [{slug, display_name, visibility}] }` (keep visibility=="list");
    /// API keys return `{ data: [{id}] }`. Server order preserved.
    pub async fn list_models(&self) -> Result<Vec<ModelInfo>> {
        todo!()
    }
    /// Default model: the newest slug containing "terra" (e.g. gpt-6.1-terra), else the first listed.
    pub fn pick_default_model(models: &[ModelInfo]) -> Option<String> {
        let _ = models;
        todo!()
    }
    /// Open a session: WebSocket when `prefer_websocket` and the handshake succeeds, else HTTP.
    pub async fn connect(&self, prefer_websocket: bool) -> Result<ResponsesSession> {
        let _ = prefer_websocket;
        todo!()
    }
}

/// One logical connection. All methods take `&self` so the agent can steer while reading events.
pub struct ResponsesSession {
    _todo: (),
}

impl ResponsesSession {
    pub fn is_websocket(&self) -> bool {
        todo!()
    }
    /// Start a response. `body` is a Responses create body (model, instructions, input, tools, reasoning,
    /// previous_response_id, …). The session forces `store:false`; for HTTP it adds `stream:true` and
    /// errors if `previous_response_id` is set (caller must replay full input over HTTP).
    pub async fn create(&self, body: Value) -> Result<()> {
        let _ = body;
        todo!()
    }
    /// Next server event of the current response (raw JSON object with "type").
    /// Returns None after `response.completed` / `response.failed` / `response.incomplete` / `error`
    /// has been yielded, or when the connection closed.
    pub async fn next_event(&self) -> Option<Result<Value>> {
        todo!()
    }
    /// Mid-turn steering (WebSocket only): `{"type":"response.steer","previous_response_id":id,"input":text}`.
    pub async fn steer(&self, response_id: &str, text: &str) -> Result<()> {
        let _ = (response_id, text);
        todo!()
    }
    /// Abort the in-flight response (closes HTTP stream / sends cancel or reconnects WS).
    pub async fn cancel(&self) -> Result<()> {
        todo!()
    }
    /// False once the underlying connection is dead; the agent then reconnects and replays history.
    pub fn is_alive(&self) -> bool {
        todo!()
    }
}
