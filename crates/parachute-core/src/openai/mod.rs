//! Responses API client. Primary transport: WebSocket mode (`wss://api.openai.com/v1/responses`,
//! `response.create` events, `previous_response_id` continuation on the same socket, `response.steer`
//! for mid-turn steering). Fallback: HTTP `POST /v1/responses` with SSE (`stream: true`).
//! ChatGPT plan usage requires `store: false` and forbids several fields (see docs/siwc-notes.md).

mod error;
mod session;
mod sse;

use crate::auth::{AuthError, AuthManager};
use crate::Result;
use anyhow::{anyhow, Context};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::Arc;
use std::time::Duration;

pub use error::{ApiError, ApiErrorKind, USAGE_URL};
pub use session::ResponsesSession;

pub const API_BASE: &str = "https://api.openai.com/v1";
pub const WS_URL: &str = "wss://api.openai.com/v1/responses";

/// Request-body fields the ChatGPT plan-usage route rejects; stripped defensively.
pub const PLAN_FORBIDDEN_FIELDS: &[&str] = &[
    "background",
    "conversation",
    "max_output_tokens",
    "max_tool_calls",
    "metadata",
    "moderation",
    "multi_agent",
    "prompt",
    "prompt_cache_retention",
    "safety_identifier",
    "temperature",
    "top_logprobs",
    "top_p",
    "truncation",
    "user",
];

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ModelInfo {
    pub slug: String,
    pub display_name: String,
}

pub(crate) struct ClientInner {
    pub auth: Arc<AuthManager>,
    pub use_api_key: bool,
    /// For streaming requests (no total timeout, long read timeout).
    pub http: reqwest::Client,
}

impl ClientInner {
    pub async fn bearer(&self) -> Result<String> {
        if self.use_api_key {
            self.auth.api_key().ok_or_else(|| AuthError::NoApiKey.into())
        } else {
            self.auth.access_token().await
        }
    }
}

pub struct ModelClient {
    inner: Arc<ClientInner>,
}

impl ModelClient {
    /// `use_api_key`: authenticate with the stored API key instead of the ChatGPT account.
    pub fn new(auth: Arc<AuthManager>, use_api_key: bool) -> Arc<Self> {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .read_timeout(Duration::from_secs(180))
            .pool_idle_timeout(Duration::from_secs(90))
            .tcp_nodelay(true)
            .user_agent(concat!("Parachute/", env!("CARGO_PKG_VERSION")))
            .build()
            .expect("HTTP client configuration is valid");
        Arc::new(Self { inner: Arc::new(ClientInner { auth, use_api_key, http }) })
    }

    pub fn uses_api_key(&self) -> bool {
        self.inner.use_api_key
    }

    /// Bearer credential for the current mode (refreshes the ChatGPT token when needed).
    pub async fn bearer(&self) -> Result<String> {
        self.inner.bearer().await
    }

    /// GET /v1/models. ChatGPT tokens return `{ models: [{slug, display_name, visibility}] }` (keep visibility=="list");
    /// API keys return `{ data: [{id}] }`. Server order preserved.
    pub async fn list_models(&self) -> Result<Vec<ModelInfo>> {
        let bearer = self.inner.bearer().await?;
        let resp = self
            .inner
            .http
            .get(format!("{API_BASE}/models"))
            .bearer_auth(bearer)
            .timeout(Duration::from_secs(30))
            .send()
            .await
            .context("contacting api.openai.com")?;
        let status = resp.status().as_u16();
        let request_id = request_id(resp.headers());
        let body = resp.text().await.unwrap_or_default();
        if !(200..300).contains(&status) {
            return Err(ApiError::from_http(status, &body, request_id).into());
        }
        let v: Value = serde_json::from_str(&body).map_err(|e| anyhow!("unexpected model list: {e}"))?;
        Ok(parse_models(&v))
    }

    /// Default model: the newest slug containing "terra" (e.g. gpt-6.1-terra), else the first listed.
    pub fn pick_default_model(models: &[ModelInfo]) -> Option<String> {
        let mut best: Option<(&ModelInfo, Vec<u32>)> = None;
        for m in models.iter().filter(|m| m.slug.to_ascii_lowercase().contains("terra")) {
            let v = version_of(&m.slug);
            if best.as_ref().is_none_or(|(_, bv)| v > *bv) {
                best = Some((m, v));
            }
        }
        best.map(|(m, _)| m.slug.clone()).or_else(|| models.first().map(|m| m.slug.clone()))
    }

    /// Open a session: WebSocket when `prefer_websocket` and the handshake succeeds, else HTTP.
    pub async fn connect(&self, prefer_websocket: bool) -> Result<ResponsesSession> {
        // Credential problems must surface, not silently fall back.
        let bearer = self.inner.bearer().await?;
        if prefer_websocket {
            match ResponsesSession::connect_ws(self.inner.clone(), &bearer).await {
                Ok(s) => return Ok(s),
                Err(e) => tracing::warn!("WebSocket transport unavailable, using HTTP streaming: {e:#}"),
            }
        }
        Ok(ResponsesSession::http(self.inner.clone()))
    }
}

pub(crate) fn request_id(headers: &reqwest::header::HeaderMap) -> Option<String> {
    headers.get("x-request-id").and_then(|v| v.to_str().ok()).map(str::to_owned)
}

fn parse_models(v: &Value) -> Vec<ModelInfo> {
    if let Some(models) = v.get("models").and_then(Value::as_array) {
        return models
            .iter()
            .filter(|m| m.get("visibility").and_then(Value::as_str).is_none_or(|vis| vis == "list"))
            .filter_map(|m| {
                let slug = m.get("slug").or_else(|| m.get("id")).and_then(Value::as_str)?.to_owned();
                let display_name =
                    m.get("display_name").and_then(Value::as_str).filter(|s| !s.is_empty()).unwrap_or(&slug).to_owned();
                Some(ModelInfo { slug, display_name })
            })
            .collect();
    }
    v.get("data")
        .and_then(Value::as_array)
        .map(|data| {
            data.iter()
                .filter_map(|m| m.get("id").and_then(Value::as_str))
                .filter(|id| is_api_chat_model(id))
                .map(|id| ModelInfo { slug: id.to_owned(), display_name: id.to_owned() })
                .collect()
        })
        .unwrap_or_default()
}

/// API-key model lists include embeddings, audio, image models etc.; keep the general GPT models.
fn is_api_chat_model(id: &str) -> bool {
    const EXCLUDE: &[&str] =
        &["audio", "realtime", "tts", "transcribe", "embedding", "image", "search", "moderation", "whisper", "dall-e", "live"];
    let lower = id.to_ascii_lowercase();
    (lower.starts_with("gpt-") || lower.starts_with("o3") || lower.starts_with("o4"))
        && !EXCLUDE.iter().any(|x| lower.contains(x))
}

/// Numeric version components of a slug: "gpt-6.1-terra" → [6,1]; "gpt-6-terra-2026-11-01" → [6]. Empty if none.
fn version_of(slug: &str) -> Vec<u32> {
    slug.split('-')
        .find(|seg| !seg.is_empty() && seg.chars().next().is_some_and(|c| c.is_ascii_digit()) && seg.chars().all(|c| c.is_ascii_digit() || c == '.'))
        .map(|seg| seg.split('.').filter_map(|n| n.parse().ok()).collect())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn m(slug: &str) -> ModelInfo {
        ModelInfo { slug: slug.into(), display_name: slug.into() }
    }

    #[test]
    fn default_prefers_newest_terra() {
        let models = vec![m("gpt-6.2-sol"), m("gpt-5.6-terra"), m("gpt-6.1-terra"), m("gpt-6-astra")];
        assert_eq!(ModelClient::pick_default_model(&models).as_deref(), Some("gpt-6.1-terra"));
        let models = vec![m("gpt-6.2-sol"), m("gpt-6-astra")];
        assert_eq!(ModelClient::pick_default_model(&models).as_deref(), Some("gpt-6.2-sol"));
        assert_eq!(ModelClient::pick_default_model(&[]), None);
        let models = vec![m("gpt-6.1-terra"), m("gpt-6.10-terra")];
        assert_eq!(ModelClient::pick_default_model(&models).as_deref(), Some("gpt-6.10-terra"));
    }

    #[test]
    fn versions() {
        assert_eq!(version_of("gpt-6.1-terra"), vec![6, 1]);
        assert_eq!(version_of("gpt-6-terra-2026-11-01"), vec![6]);
        assert!(version_of("terra").is_empty());
    }

    #[test]
    fn model_list_shapes() {
        let plan = json!({"models":[
            {"slug":"gpt-6.1-terra","display_name":"GPT-6.1 Terra","visibility":"list"},
            {"slug":"internal","display_name":"x","visibility":"hide"},
            {"slug":"gpt-6.2-sol","display_name":"","visibility":"list"}]});
        let got = parse_models(&plan);
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].display_name, "GPT-6.1 Terra");
        assert_eq!(got[1].display_name, "gpt-6.2-sol");
        let api = json!({"object":"list","data":[{"id":"gpt-6.1-terra"},{"id":"text-embedding-3-large"},{"id":"gpt-realtime"},{"id":"gpt-image-2"},{"id":"gpt-6.2-sol"}]});
        let got: Vec<_> = parse_models(&api).into_iter().map(|m| m.slug).collect();
        assert_eq!(got, vec!["gpt-6.1-terra", "gpt-6.2-sol"]);
    }
}
