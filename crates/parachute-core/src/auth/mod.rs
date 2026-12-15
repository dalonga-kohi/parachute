//! Sign in with ChatGPT for open-source/local apps ("ChatGPT plan usage"), per
//! https://developers.openai.com/siwc/token-sharing-open-source (see docs/siwc-notes.md).
//!
//! Flow: persist an `ext_agent_host_id` (urn:uuid:…), start a loopback listener on
//! 127.0.0.1:1455 (or another free port) at `/auth/callback`, open the system browser at
//! `https://auth.openai.com/api/accounts/authorize` with `client_id=dynamic_agent_client`
//! (first time) or the saved issued client id, PKCE S256, state, nonce,
//! `scope=openid profile email offline_access resource.invoke chatgpt.tokens.use.direct`,
//! `resource=https://api.openai.com/v1`, `agent_name_hint=Parachute`. Exchange the code at
//! `https://auth.openai.com/api/accounts/oauth/token`, validate the ID token against JWKS,
//! check `chatgpt.tokens.use.direct` was granted, store credentials DPAPI-protected.

use crate::platform::SecretProtector;
use crate::Result;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::Arc;

pub const AGENT_NAME: &str = "Parachute";
pub const ISSUER: &str = "https://auth.openai.com";
pub const AUTHORIZE_URL: &str = "https://auth.openai.com/api/accounts/authorize";
pub const TOKEN_URL: &str = "https://auth.openai.com/api/accounts/oauth/token";
pub const RESOURCE: &str = "https://api.openai.com/v1";
pub const SCOPES: &str = "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct";
pub const PLAN_SCOPE: &str = "chatgpt.tokens.use.direct";

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct AccountSummary {
    pub client_id: String,
    pub email: String,
    pub subject: String,
    /// `chatgpt.tokens.use.direct` was granted.
    pub plan_usage: bool,
    pub active: bool,
}

/// Owns all saved ChatGPT registrations for this host plus the optional API key.
pub struct AuthManager {
    _todo: (),
}

impl AuthManager {
    /// `dir` = data dir (credentials go in `dir/accounts/`, host id in `dir/host_id`).
    pub fn new(dir: PathBuf, secrets: Arc<dyn SecretProtector>) -> Result<Arc<Self>> {
        let _ = (dir, secrets);
        todo!()
    }
    pub fn accounts(&self) -> Vec<AccountSummary> {
        todo!()
    }
    pub fn active_account(&self) -> Option<AccountSummary> {
        todo!()
    }
    pub fn set_active(&self, client_id: &str) -> Result<()> {
        let _ = client_id;
        todo!()
    }
    /// Run the browser sign-in. `reauth_client_id` = re-authorize a saved registration
    /// (also used to enable plan usage after a decline, with prompt=consent).
    /// `open_browser` must open the URL in the system browser.
    pub async fn sign_in(
        &self,
        reauth_client_id: Option<String>,
        open_browser: Arc<dyn Fn(&str) + Send + Sync>,
    ) -> Result<AccountSummary> {
        let _ = (reauth_client_id, open_browser);
        todo!()
    }
    /// Cancel an in-progress `sign_in` (closes the loopback listener).
    pub fn cancel_sign_in(&self) {
        todo!()
    }
    /// Valid access token for the active account, refreshing (serialized) when within 5 min of expiry.
    pub async fn access_token(&self) -> Result<String> {
        todo!()
    }
    /// Revoke the refresh token (best effort) and clear tokens of the active account; keeps client id + host id.
    pub async fn sign_out(&self) -> Result<()> {
        todo!()
    }
    /// Store (Some) or delete (None) an OpenAI API key, DPAPI-protected.
    pub fn set_api_key(&self, key: Option<&str>) -> Result<()> {
        let _ = key;
        todo!()
    }
    pub fn api_key(&self) -> Option<String> {
        todo!()
    }
}
