//! Typed API errors, including the ChatGPT plan-usage (`subscription_sharing_*`) codes.

use serde_json::Value;

pub const USAGE_URL: &str = "https://chatgpt.com/settings/usage";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApiErrorKind {
    /// Plan usage isn't available for this user/workspace/policy. Don't retry.
    NotEligible,
    /// Plan (or per-app) usage limit reached. Pause and point to the usage page.
    UsageLimit,
    /// A request field, tool, input, model or service tier isn't supported on this route. Fix the body.
    UnsupportedCapability,
    /// Wrong method/endpoint for plan usage.
    RouteNotSupported,
    /// Credentials/subscriber could not be validated; sign in again if it persists.
    InvalidUser,
    /// Signed permission context doesn't authorize the operation (check client/grant config).
    NotAuthorized,
    /// Admission rejected: identity or permission not accepted (401 before the stream).
    Unauthorized,
    /// Admission rejected by policy, e.g. serving region (403 before the stream).
    Forbidden,
    /// Temporarily unavailable (503s, usage/user lookup unavailable). Retry with backoff.
    Unavailable,
    /// Ordinary rate limit (429 without a plan-usage code).
    RateLimited,
    /// `previous_response_id` is unknown on this connection; replay full input.
    PreviousResponseNotFound,
    /// WebSocket connection reached its 60-minute limit; reconnect.
    ConnectionLimit,
    /// The model slug is unknown or not available to this account.
    ModelNotFound,
    /// Anything else (bad request, server error, …).
    Other,
}

/// An error returned by the API, with everything needed to diagnose it.
#[derive(Clone, Debug)]
pub struct ApiError {
    pub kind: ApiErrorKind,
    /// HTTP status (or the `status` field of a WebSocket error event).
    pub status: Option<u16>,
    pub code: Option<String>,
    pub param: Option<String>,
    /// Server-provided message or `detail` text.
    pub message: String,
    pub request_id: Option<String>,
}

impl ApiError {
    /// Worth retrying the same request after a backoff.
    pub fn retryable(&self) -> bool {
        matches!(self.kind, ApiErrorKind::Unavailable | ApiErrorKind::RateLimited | ApiErrorKind::ConnectionLimit)
            || matches!(self.status, Some(500..=599)) && self.kind == ApiErrorKind::Other
    }

    /// The user must sign in again.
    pub fn needs_sign_in(&self) -> bool {
        matches!(self.kind, ApiErrorKind::InvalidUser | ApiErrorKind::Unauthorized)
    }

    /// Build from an HTTP error response.
    pub fn from_http(status: u16, body: &str, request_id: Option<String>) -> Self {
        let v: Value = serde_json::from_str(body).unwrap_or(Value::Null);
        let mut e = Self::from_value(&v, Some(status));
        if e.message.is_empty() {
            e.message = truncate(body.trim(), 400);
        }
        e.request_id = request_id;
        e
    }

    /// Build from a WebSocket `error` event, a `response.failed` event, or an HTTP error body.
    pub fn from_event(event: &Value) -> Self {
        let status = event.get("status").and_then(Value::as_u64).map(|s| s as u16);
        // response.failed carries the error at response.error.
        if let Some(err) = event.get("response").and_then(|r| r.get("error")).filter(|e| !e.is_null()) {
            let mut e = Self::from_value(&serde_json::json!({ "error": err }), status);
            if e.message.is_empty() {
                e.message = "The response failed.".into();
            }
            return e;
        }
        let mut e = Self::from_value(event, status);
        if e.message.is_empty() {
            e.message = truncate(&event.to_string(), 400);
        }
        e
    }

    fn from_value(v: &Value, status: Option<u16>) -> Self {
        let err = v.get("error");
        let (code, param, message) = match err {
            Some(Value::Object(o)) => (
                o.get("code").and_then(Value::as_str).map(str::to_owned),
                o.get("param").and_then(Value::as_str).map(str::to_owned),
                o.get("message").and_then(Value::as_str).unwrap_or_default().to_owned(),
            ),
            Some(Value::String(s)) => (Some(s.clone()), None, v.get("message").and_then(Value::as_str).unwrap_or_default().to_owned()),
            _ => {
                // Direct-route admission body: {"detail": "..."} — diagnostic text only.
                let detail = match v.get("detail") {
                    Some(Value::String(s)) => s.clone(),
                    Some(other) if !other.is_null() => other.to_string(),
                    _ => String::new(),
                };
                (None, None, detail)
            }
        };
        let kind = classify(code.as_deref(), status);
        Self { kind, status, code, param, message, request_id: None }
    }
}

fn classify(code: Option<&str>, status: Option<u16>) -> ApiErrorKind {
    use ApiErrorKind::*;
    match code {
        Some("subscription_sharing_user_not_eligible") => NotEligible,
        Some("subscription_sharing_usage_limit_exceeded") => UsageLimit,
        Some("subscription_sharing_usage_unavailable") | Some("subscription_sharing_user_unavailable") => Unavailable,
        Some("subscription_sharing_unsupported_capability") => UnsupportedCapability,
        Some("subscription_sharing_route_not_supported") => RouteNotSupported,
        Some("subscription_sharing_invalid_user") => InvalidUser,
        Some("chatpass_v2_scope_not_authorized") | Some("chatpass_v2_invalid_authorization_context") => NotAuthorized,
        Some("previous_response_not_found") => PreviousResponseNotFound,
        Some("websocket_connection_limit_reached") => ConnectionLimit,
        Some("model_not_found") => ModelNotFound,
        Some("rate_limit_exceeded") => RateLimited,
        _ => match status {
            Some(401) => Unauthorized,
            Some(403) => Forbidden,
            Some(429) => RateLimited,
            Some(503) => Unavailable,
            _ => Other,
        },
    }
}

fn truncate(s: &str, n: usize) -> String {
    if s.len() <= n { s.to_owned() } else { format!("{}…", &s[..s.floor_char_boundary(n)]) }
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        use ApiErrorKind::*;
        let lead = match self.kind {
            NotEligible => "ChatGPT plan usage isn't available for this account or workspace.".to_owned(),
            UsageLimit => format!("You've reached the ChatGPT usage limit for Parachute. Check or raise it at {USAGE_URL}."),
            UnsupportedCapability => format!(
                "This request uses something your ChatGPT plan route doesn't support{}.",
                self.param.as_deref().map(|p| format!(" ({p})")).unwrap_or_default()
            ),
            RouteNotSupported => "This endpoint isn't supported for ChatGPT plan usage.".to_owned(),
            InvalidUser => "Your ChatGPT account couldn't be validated. Sign in again.".to_owned(),
            NotAuthorized => "Parachute's ChatGPT permission doesn't allow this request. Sign in again and approve plan usage.".to_owned(),
            Unauthorized => "OpenAI didn't accept the sign-in for this request. Check the selected account and sign in again.".to_owned(),
            Forbidden => "OpenAI blocked this request by policy (for example, region).".to_owned(),
            Unavailable => "OpenAI is temporarily unavailable. Retrying shortly may help.".to_owned(),
            RateLimited => "Rate limited by OpenAI. Slow down and retry.".to_owned(),
            PreviousResponseNotFound => "The conversation state expired on this connection.".to_owned(),
            ConnectionLimit => "The connection reached its time limit.".to_owned(),
            ModelNotFound => "That model isn't available to this account.".to_owned(),
            Other => "OpenAI returned an error.".to_owned(),
        };
        write!(f, "{lead}")?;
        if !self.message.is_empty() {
            write!(f, " {}", self.message)?;
        }
        let mut meta = Vec::new();
        if let Some(s) = self.status {
            meta.push(format!("HTTP {s}"));
        }
        if let Some(c) = &self.code {
            meta.push(c.clone());
        }
        if let Some(r) = &self.request_id {
            meta.push(format!("request {r}"));
        }
        if !meta.is_empty() {
            write!(f, " [{}]", meta.join(", "))?;
        }
        Ok(())
    }
}

impl std::error::Error for ApiError {}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn usage_limit() {
        let e = ApiError::from_http(
            429,
            r#"{"error":{"code":"subscription_sharing_usage_limit_exceeded","message":"limit","type":"x"}}"#,
            Some("req_1".into()),
        );
        assert_eq!(e.kind, ApiErrorKind::UsageLimit);
        let s = e.to_string();
        assert!(s.contains(USAGE_URL) && s.contains("req_1") && s.contains("429"));
        assert!(!e.retryable());
    }

    #[test]
    fn detail_body() {
        let e = ApiError::from_http(503, r#"{"detail":"Direct routing unavailable"}"#, None);
        assert_eq!(e.kind, ApiErrorKind::Unavailable);
        assert_eq!(e.message, "Direct routing unavailable");
        assert!(e.retryable());
        let e = ApiError::from_http(401, r#"{"detail":"nope"}"#, None);
        assert!(e.needs_sign_in());
        let e = ApiError::from_http(502, "<html>bad gateway</html>", None);
        assert_eq!(e.kind, ApiErrorKind::Other);
        assert!(e.retryable());
        assert!(e.message.contains("bad gateway"));
    }

    #[test]
    fn unsupported_param() {
        let e = ApiError::from_http(
            400,
            r#"{"error":{"code":"subscription_sharing_unsupported_capability","param":"temperature","message":"m"}}"#,
            None,
        );
        assert_eq!(e.kind, ApiErrorKind::UnsupportedCapability);
        assert_eq!(e.param.as_deref(), Some("temperature"));
        assert!(e.to_string().contains("(temperature)"));
    }

    #[test]
    fn ws_events() {
        let e = ApiError::from_event(&json!({"type":"error","status":400,"error":{"type":"invalid_request_error","code":"previous_response_not_found","message":"gone","param":"previous_response_id"}}));
        assert_eq!(e.kind, ApiErrorKind::PreviousResponseNotFound);
        assert_eq!(e.status, Some(400));
        let e = ApiError::from_event(&json!({"type":"response.failed","response":{"id":"r","error":{"code":"server_error","message":"boom"}}}));
        assert_eq!(e.message, "boom");
        let e = ApiError::from_event(&json!({"type":"error","error":{"code":"websocket_connection_limit_reached","message":"60"}}));
        assert_eq!(e.kind, ApiErrorKind::ConnectionLimit);
        assert!(e.retryable());
    }
}
