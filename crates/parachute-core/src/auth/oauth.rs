//! Network side of Sign in with ChatGPT: loopback callback, token endpoint, JWKS validation, revocation.

use crate::Result;
use anyhow::{anyhow, bail, Context};
use serde::Deserialize;
use serde_json::Value;
use std::collections::HashMap;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

pub const CALLBACK_PATH: &str = "/auth/callback";
pub const PREFERRED_PORT: u16 = 1455;
pub const JWKS_URL: &str = "https://auth.openai.com/.well-known/jwks.json";
pub const OPENID_CONFIG_URL: &str = "https://auth.openai.com/.well-known/openid-configuration";

/// Bind the loopback listener: 127.0.0.1:1455, else any free port. Returns (listener, redirect_uri).
pub async fn bind_loopback() -> Result<(TcpListener, String)> {
    let listener = match TcpListener::bind(("127.0.0.1", PREFERRED_PORT)).await {
        Ok(l) => l,
        Err(_) => TcpListener::bind(("127.0.0.1", 0)).await.context("binding the sign-in callback listener")?,
    };
    let port = listener.local_addr()?.port();
    Ok((listener, format!("http://127.0.0.1:{port}{CALLBACK_PATH}")))
}

/// A parsed callback request plus the open connection to answer on.
pub struct Callback {
    pub params: HashMap<String, String>,
    pub stream: TcpStream,
}

/// Accept connections until one hits the callback path with our `state`
/// (or an `error` + matching state). Other requests (favicon, probes) get a 404.
pub async fn wait_for_callback(listener: &TcpListener, expected_state: &str) -> Result<Callback> {
    loop {
        let (mut stream, _) = listener.accept().await?;
        let target = match tokio::time::timeout(Duration::from_secs(10), read_request_target(&mut stream)).await {
            Ok(Ok(t)) => t,
            _ => continue,
        };
        let Ok(url) = url::Url::parse(&format!("http://127.0.0.1{target}")) else {
            respond(&mut stream, 400, "Bad request").await;
            continue;
        };
        if url.path() != CALLBACK_PATH {
            respond(&mut stream, 404, "Not found").await;
            continue;
        }
        let params: HashMap<String, String> = url.query_pairs().into_owned().collect();
        if params.get("state").map(String::as_str) != Some(expected_state) {
            // Stale or forged callback: ignore it and keep waiting for ours.
            respond_page(&mut stream, false, "This sign-in link is no longer valid. Return to Parachute and try again.").await;
            continue;
        }
        return Ok(Callback { params, stream });
    }
}

async fn read_request_target(stream: &mut TcpStream) -> Result<String> {
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];
    while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
        let n = stream.read(&mut chunk).await?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
        if buf.len() > 16 * 1024 {
            bail!("request too large");
        }
    }
    let text = String::from_utf8_lossy(&buf);
    let line = text.lines().next().unwrap_or_default();
    let mut parts = line.split_whitespace();
    match (parts.next(), parts.next()) {
        (Some("GET"), Some(target)) if target.starts_with('/') => Ok(target.to_owned()),
        _ => bail!("unexpected request"),
    }
}

async fn respond(stream: &mut TcpStream, status: u16, body: &str) {
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        404 => "Not Found",
        _ => "Error",
    };
    let resp = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(resp.as_bytes()).await;
    let _ = stream.shutdown().await;
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

pub fn page_html(ok: bool, message: &str) -> String {
    let title = if ok { "You're signed in" } else { "Sign-in didn't finish" };
    let sub = if ok { "You can close this tab and return to Parachute." } else { message };
    format!(
        r#"<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>Parachute</title>
<style>html,body{{height:100%;margin:0;background:#000;color:#fff;font-family:"Segoe UI Variable","Segoe UI",system-ui,sans-serif}}
main{{height:100%;display:flex;flex-direction:column;align-items:center;justify-content:center;gap:10px;text-align:center;padding:24px;box-sizing:border-box}}
.dot{{width:10px;height:10px;border-radius:50%;background:{color};box-shadow:0 0 24px {color}}}
h1{{font-size:20px;font-weight:600;margin:8px 0 0;letter-spacing:-.01em}}p{{margin:0;color:#a1a1aa;font-size:14px;max-width:420px}}</style></head>
<body><main><div class="dot"></div><h1>{title}</h1><p>{sub}</p></main></body></html>"#,
        color = if ok { "#22c55e" } else { "#f97316" },
        title = title,
        sub = html_escape(sub),
    )
}

pub async fn respond_page(stream: &mut TcpStream, ok: bool, message: &str) {
    let body = page_html(ok, message);
    let resp = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nCache-Control: no-store\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(resp.as_bytes()).await;
    let _ = stream.shutdown().await;
}

/// Token endpoint response.
#[derive(Debug, Deserialize)]
pub struct TokenResponse {
    pub access_token: String,
    #[serde(default)]
    pub refresh_token: Option<String>,
    #[serde(default)]
    pub id_token: Option<String>,
    #[serde(default)]
    pub token_type: Option<String>,
    #[serde(default)]
    pub expires_in: Option<u64>,
    #[serde(default)]
    pub scope: Option<String>,
    /// Unix seconds (may be absent).
    #[serde(default)]
    pub earliest_refresh_at: Option<Value>,
}

/// An OAuth error from the token endpoint: `{"error": "...", "error_description": "..."}`
/// or `{"error": {"code": "...", "message": "..."}}`.
#[derive(Debug, Clone)]
pub struct OAuthError {
    pub status: u16,
    pub code: String,
    pub description: String,
}

impl std::fmt::Display for OAuthError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "OpenAI sign-in error {} ({})", self.code, self.status)?;
        if !self.description.is_empty() {
            write!(f, ": {}", self.description)?;
        }
        Ok(())
    }
}
impl std::error::Error for OAuthError {}

pub fn parse_oauth_error(status: u16, body: &str) -> OAuthError {
    let v: Value = serde_json::from_str(body).unwrap_or(Value::Null);
    let (code, description) = match v.get("error") {
        Some(Value::String(c)) => (
            c.clone(),
            v.get("error_description").and_then(Value::as_str).unwrap_or_default().to_owned(),
        ),
        Some(Value::Object(o)) => (
            o.get("code").and_then(Value::as_str).unwrap_or("unknown").to_owned(),
            o.get("message").and_then(Value::as_str).unwrap_or_default().to_owned(),
        ),
        _ => (
            "unknown".to_owned(),
            v.get("detail").and_then(Value::as_str).map(str::to_owned).unwrap_or_else(|| truncate(body, 300)),
        ),
    };
    OAuthError { status, code, description }
}

fn truncate(s: &str, n: usize) -> String {
    if s.len() <= n { s.to_owned() } else { format!("{}…", &s[..s.floor_char_boundary(n)]) }
}

/// Refresh-token failures that mean the user must sign in again.
pub fn is_unusable_refresh(code: &str) -> bool {
    matches!(
        code,
        "invalid_grant"
            | "invalid_refresh_token"
            | "token_expired"
            | "refresh_token_expired"
            | "refresh_token_invalidated"
            | "refresh_token_reused"
    )
}

pub async fn post_token(http: &reqwest::Client, form: &[(&str, &str)]) -> Result<TokenResponse> {
    let resp = http
        .post(super::TOKEN_URL)
        .timeout(Duration::from_secs(30))
        .form(form)
        .send()
        .await
        .context("contacting auth.openai.com")?;
    let status = resp.status().as_u16();
    let body = resp.text().await.unwrap_or_default();
    if !(200..300).contains(&status) {
        return Err(parse_oauth_error(status, &body).into());
    }
    serde_json::from_str(&body).map_err(|e| anyhow!("unexpected token response: {e}"))
}

pub fn earliest_refresh(v: &Option<Value>) -> u64 {
    match v {
        Some(Value::Number(n)) => n.as_u64().or_else(|| n.as_f64().map(|f| f as u64)).unwrap_or(0),
        Some(Value::String(s)) => s.parse().unwrap_or(0),
        _ => 0,
    }
}

#[derive(Debug, Deserialize)]
pub struct IdClaims {
    pub sub: String,
    #[serde(default)]
    pub email: Option<String>,
    #[serde(default)]
    pub nonce: Option<String>,
}

/// Verify an ID token: RS256 signature against the issuer's JWKS (only the fixed issuer URL is trusted),
/// issuer, audience = issued client id, expiry, and nonce.
pub async fn validate_id_token(
    http: &reqwest::Client,
    id_token: &str,
    client_id: &str,
    expected_nonce: &str,
) -> Result<IdClaims> {
    use jsonwebtoken::{decode, decode_header, jwk::JwkSet, Algorithm, DecodingKey, Validation};

    let header = decode_header(id_token).context("malformed ID token")?;
    if header.alg != Algorithm::RS256 {
        bail!("unexpected ID token algorithm {:?}", header.alg);
    }
    let kid = header.kid.clone().filter(|k| !k.trim().is_empty()).ok_or_else(|| anyhow!("ID token has no key id"))?;
    let jwks: JwkSet = http
        .get(JWKS_URL)
        .timeout(Duration::from_secs(15))
        .send()
        .await
        .context("fetching OpenAI signing keys")?
        .error_for_status()?
        .json()
        .await
        .context("parsing OpenAI signing keys")?;
    let jwk = jwks.find(&kid).ok_or_else(|| anyhow!("ID token signed with an unknown key"))?;
    let key = DecodingKey::from_jwk(jwk).context("unusable signing key")?;
    let mut validation = Validation::new(Algorithm::RS256);
    validation.set_issuer(&[super::ISSUER]);
    validation.set_audience(&[client_id]);
    validation.leeway = 5;
    validation.set_required_spec_claims(&["exp", "iss", "aud", "sub"]);
    let data = decode::<IdClaims>(id_token, &key, &validation).context("ID token failed validation")?;
    if data.claims.nonce.as_deref() != Some(expected_nonce) {
        bail!("ID token nonce mismatch");
    }
    Ok(data.claims)
}

/// Revoke a refresh token at the issuer's revocation endpoint. Retries network/5xx errors with backoff.
pub async fn revoke(http: &reqwest::Client, client_id: &str, refresh_token: &str) -> Result<()> {
    let endpoint = match http.get(OPENID_CONFIG_URL).timeout(Duration::from_secs(15)).send().await {
        Ok(r) => r
            .json::<Value>()
            .await
            .ok()
            .and_then(|v| v.get("revocation_endpoint").and_then(Value::as_str).map(str::to_owned)),
        Err(_) => None,
    };
    let endpoint = endpoint
        .filter(|e| e.starts_with(super::ISSUER))
        .unwrap_or_else(|| format!("{}/oauth/revoke", super::ISSUER));
    let mut delay = Duration::from_millis(500);
    for attempt in 0..4 {
        let res = http
            .post(&endpoint)
            .timeout(Duration::from_secs(15))
            .form(&[("token", refresh_token), ("token_type_hint", "refresh_token"), ("client_id", client_id)])
            .send()
            .await;
        match res {
            Ok(r) if r.status().is_success() => return Ok(()),
            Ok(r) if r.status().is_client_error() => {
                bail!("revocation rejected with HTTP {}", r.status().as_u16())
            }
            _ if attempt < 3 => {
                tokio::time::sleep(delay).await;
                delay *= 2;
            }
            Ok(r) => bail!("revocation failed with HTTP {}", r.status().as_u16()),
            Err(e) => return Err(e.into()),
        }
    }
    bail!("revocation not confirmed")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oauth_error_shapes() {
        let e = parse_oauth_error(400, r#"{"error":"invalid_grant","error_description":"expired"}"#);
        assert_eq!(e.code, "invalid_grant");
        assert!(is_unusable_refresh(&e.code));
        let e = parse_oauth_error(401, r#"{"error":{"code":"refresh_token_reused","message":"m"}}"#);
        assert_eq!(e.code, "refresh_token_reused");
        assert!(is_unusable_refresh(&e.code));
        let e = parse_oauth_error(503, r#"{"detail":"try later"}"#);
        assert_eq!(e.description, "try later");
        assert!(!is_unusable_refresh("invalid_client"));
    }

    #[test]
    fn page_escapes() {
        let p = page_html(false, "<script>");
        assert!(p.contains("&lt;script&gt;"));
        assert!(page_html(true, "").contains("You can close this tab"));
    }

    #[tokio::test]
    async fn callback_listener_matches_state() {
        let (listener, redirect) = bind_loopback().await.unwrap();
        assert!(redirect.starts_with("http://127.0.0.1:") && redirect.ends_with("/auth/callback"));
        let port = listener.local_addr().unwrap().port();
        let client = tokio::spawn(async move {
            for path in ["/favicon.ico", "/auth/callback?state=wrong&code=x", "/auth/callback?state=good&code=abc&client_id=oaiapp_1"] {
                let mut s = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
                s.write_all(format!("GET {path} HTTP/1.1\r\nHost: x\r\n\r\n").as_bytes()).await.unwrap();
                let mut out = String::new();
                let _ = s.read_to_string(&mut out).await;
            }
        });
        let mut cb = wait_for_callback(&listener, "good").await.unwrap();
        assert_eq!(cb.params["code"], "abc");
        assert_eq!(cb.params["client_id"], "oaiapp_1");
        respond_page(&mut cb.stream, true, "").await;
        client.await.unwrap();
    }

    #[test]
    fn earliest_refresh_parsing() {
        assert_eq!(earliest_refresh(&Some(serde_json::json!(1700000000))), 1700000000);
        assert_eq!(earliest_refresh(&Some(serde_json::json!("12"))), 12);
        assert_eq!(earliest_refresh(&None), 0);
    }
}
