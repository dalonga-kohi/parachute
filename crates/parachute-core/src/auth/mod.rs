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

mod oauth;
mod pkce;
mod store;

use crate::platform::SecretProtector;
use crate::Result;
use anyhow::{anyhow, Context};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use store::{now_unix, CredentialRecord, Store};

pub use oauth::OAuthError;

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
    /// Holds usable tokens. A saved-but-signed-out registration has `signed_in == false`;
    /// pass its `client_id` to `sign_in` to continue with that account.
    pub signed_in: bool,
}

/// Errors the UI should handle specially (all others are plain `anyhow` errors).
#[derive(Debug, Clone, thiserror::Error, PartialEq)]
pub enum AuthError {
    #[error("Not signed in. Continue with ChatGPT to sign in.")]
    NotSignedIn,
    #[error("Your ChatGPT session ended. Please sign in again.")]
    ReauthRequired,
    #[error("Parachute isn't allowed to use your ChatGPT plan. Enable it by signing in again and approving plan usage, or use an API key.")]
    PlanUsageNotGranted,
    #[error("Sign-in was cancelled.")]
    Cancelled,
    #[error("Sign-in was declined in the browser.")]
    Denied,
    #[error("Sign-in timed out.")]
    TimedOut,
    #[error("No OpenAI API key is saved.")]
    NoApiKey,
}

/// Refresh this long before access-token expiry.
const REFRESH_MARGIN_SECS: u64 = 5 * 60;
/// Give up waiting for the browser after this long.
const SIGN_IN_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// Owns all saved ChatGPT registrations for this host plus the optional API key.
pub struct AuthManager {
    store: Store,
    secrets: Arc<dyn SecretProtector>,
    host_id: String,
    http: reqwest::Client,
    /// client_id → record.
    records: Mutex<BTreeMap<String, CredentialRecord>>,
    active: Mutex<Option<String>>,
    /// Serializes refreshes so two callers never race a rotating refresh token.
    refresh_lock: tokio::sync::Mutex<()>,
    /// Serializes sign-in attempts.
    sign_in_lock: tokio::sync::Mutex<()>,
    cancel_sign_in: Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    api_key: Mutex<Option<String>>,
}

impl AuthManager {
    /// `dir` = data dir (credentials go in `dir/accounts/`, host id in `dir/host_id`).
    pub fn new(dir: PathBuf, secrets: Arc<dyn SecretProtector>) -> Result<Arc<Self>> {
        std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
        let store = Store { dir };
        let host_id = store.host_id()?;
        let records: BTreeMap<_, _> =
            store.load_all(secrets.as_ref()).into_iter().map(|r| (r.client_id.clone(), r)).collect();
        let active = store
            .read_active()
            .filter(|id| records.get(id).is_some_and(CredentialRecord::signed_in));
        let api_key = store.load_api_key(secrets.as_ref());
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(30))
            .user_agent(concat!("Parachute/", env!("CARGO_PKG_VERSION")))
            .build()?;
        Ok(Arc::new(Self {
            store,
            secrets,
            host_id,
            http,
            records: Mutex::new(records),
            active: Mutex::new(active),
            refresh_lock: tokio::sync::Mutex::new(()),
            sign_in_lock: tokio::sync::Mutex::new(()),
            cancel_sign_in: Mutex::new(None),
            api_key: Mutex::new(api_key),
        }))
    }

    /// This host's stable `ext_agent_host_id`.
    pub fn host_id(&self) -> &str {
        &self.host_id
    }

    fn summary(&self, r: &CredentialRecord, active: Option<&str>) -> AccountSummary {
        AccountSummary {
            client_id: r.client_id.clone(),
            email: r.email.clone(),
            subject: r.subject.clone(),
            plan_usage: r.plan_usage(),
            active: active == Some(r.client_id.as_str()) && r.signed_in(),
            signed_in: r.signed_in(),
        }
    }

    pub fn accounts(&self) -> Vec<AccountSummary> {
        let active = self.active.lock().clone();
        self.records.lock().values().map(|r| self.summary(r, active.as_deref())).collect()
    }

    pub fn active_account(&self) -> Option<AccountSummary> {
        let active = self.active.lock().clone()?;
        let records = self.records.lock();
        records.get(&active).filter(|r| r.signed_in()).map(|r| self.summary(r, Some(&active)))
    }

    pub fn set_active(&self, client_id: &str) -> Result<()> {
        let signed_in = self.records.lock().get(client_id).map(CredentialRecord::signed_in);
        match signed_in {
            None => Err(anyhow!("unknown account")),
            Some(false) => Err(AuthError::ReauthRequired.into()),
            Some(true) => {
                self.store.write_active(Some(client_id))?;
                *self.active.lock() = Some(client_id.to_owned());
                Ok(())
            }
        }
    }

    fn persist(&self, rec: &CredentialRecord) -> Result<()> {
        self.store.save(self.secrets.as_ref(), rec)?;
        self.records.lock().insert(rec.client_id.clone(), rec.clone());
        Ok(())
    }

    /// Run the browser sign-in. `reauth_client_id` = re-authorize a saved registration
    /// (also used to enable plan usage after a decline, with prompt=consent).
    /// `open_browser` must open the URL in the system browser.
    pub async fn sign_in(
        &self,
        reauth_client_id: Option<String>,
        open_browser: Arc<dyn Fn(&str) + Send + Sync>,
    ) -> Result<AccountSummary> {
        let _guard = self.sign_in_lock.try_lock().map_err(|_| anyhow!("a sign-in is already in progress"))?;
        let previous = match &reauth_client_id {
            Some(id) => Some(self.records.lock().get(id).cloned().ok_or_else(|| anyhow!("unknown account"))?),
            None => None,
        };

        let (listener, redirect_uri) = oauth::bind_loopback().await?;
        let state = pkce::random_token(32);
        let nonce = pkce::random_token(32);
        let verifier = pkce::pkce_verifier();
        let challenge = pkce::pkce_challenge(&verifier);
        let request_client_id = previous.as_ref().map(|p| p.client_id.clone()).unwrap_or_else(|| "dynamic_agent_client".into());
        let url = pkce::authorize_url(
            AUTHORIZE_URL,
            &pkce::AuthorizeParams {
                client_id: &request_client_id,
                redirect_uri: &redirect_uri,
                state: &state,
                nonce: &nonce,
                code_challenge: &challenge,
                host_id: &self.host_id,
                agent_name_hint: previous.is_none().then_some(AGENT_NAME),
                id_token_hint: previous.as_ref().map(|p| p.id_token.as_str()).filter(|t| !t.is_empty()),
                login_hint: previous.as_ref().map(|p| p.email.as_str()).filter(|e| !e.is_empty()),
                // Ask for consent again only when plan usage was not granted before.
                force_consent: previous.as_ref().is_some_and(|p| !p.plan_usage()),
            },
        );

        let (cancel_tx, cancel_rx) = tokio::sync::oneshot::channel();
        *self.cancel_sign_in.lock() = Some(cancel_tx);
        open_browser(&url);

        let callback = tokio::select! {
            r = oauth::wait_for_callback(&listener, &state) => r,
            _ = cancel_rx => Err(AuthError::Cancelled.into()),
            _ = tokio::time::sleep(SIGN_IN_TIMEOUT) => Err(AuthError::TimedOut.into()),
        };
        self.cancel_sign_in.lock().take();
        let mut cb = callback?;

        let result = self.finish_sign_in(&cb.params, previous.as_ref(), &request_client_id, &redirect_uri, &verifier, &nonce).await;
        match &result {
            Ok(_) => oauth::respond_page(&mut cb.stream, true, "").await,
            Err(e) => oauth::respond_page(&mut cb.stream, false, &e.to_string()).await,
        }
        result
    }

    async fn finish_sign_in(
        &self,
        params: &std::collections::HashMap<String, String>,
        previous: Option<&CredentialRecord>,
        request_client_id: &str,
        redirect_uri: &str,
        verifier: &str,
        nonce: &str,
    ) -> Result<AccountSummary> {
        if let Some(err) = params.get("error") {
            if err == "access_denied" {
                return Err(AuthError::Denied.into());
            }
            let desc = params.get("error_description").map(String::as_str).unwrap_or("");
            return Err(anyhow!("sign-in failed: {err} {desc}"));
        }
        let code = params.get("code").filter(|c| !c.is_empty()).ok_or_else(|| anyhow!("sign-in callback had no code"))?;
        let returned_client = params.get("client_id").filter(|c| !c.is_empty());
        let client_id = match previous {
            Some(_) => {
                if let Some(c) = returned_client {
                    if c != request_client_id {
                        return Err(anyhow!("sign-in returned a different app registration; nothing was changed"));
                    }
                }
                request_client_id.to_owned()
            }
            None => match returned_client {
                Some(c) if c != "dynamic_agent_client" => c.clone(),
                _ => return Err(anyhow!("registration did not complete (no client id returned)")),
            },
        };

        let tokens = oauth::post_token(
            &self.http,
            &[
                ("grant_type", "authorization_code"),
                ("client_id", &client_id),
                ("code", code),
                ("code_verifier", verifier),
                ("redirect_uri", redirect_uri),
                ("resource", RESOURCE),
            ],
        )
        .await?;
        let id_token = tokens.id_token.clone().ok_or_else(|| anyhow!("token response had no ID token"))?;
        let claims = oauth::validate_id_token(&self.http, &id_token, &client_id, nonce).await?;
        if let Some(prev) = previous {
            if !prev.subject.is_empty() && prev.subject != claims.sub {
                return Err(anyhow!("you signed in with a different ChatGPT account than the one selected; nothing was changed"));
            }
        }
        let scope_str = tokens.scope.clone().or_else(|| params.get("scope").cloned()).unwrap_or_default();
        let scopes = pkce::split_scopes(&scope_str);
        let refresh_token = tokens.refresh_token.clone().ok_or_else(|| anyhow!("token response had no refresh token"))?;
        let now = now_unix();
        let expires_in = tokens.expires_in.unwrap_or(3600);
        let rec = CredentialRecord {
            email: claims.email.clone().unwrap_or_else(|| previous.map(|p| p.email.clone()).unwrap_or_default()),
            issuer: ISSUER.into(),
            subject: claims.sub.clone(),
            client_id: client_id.clone(),
            ext_agent_host_id: self.host_id.clone(),
            id_token,
            access_token: tokens.access_token,
            refresh_token,
            token_type: tokens.token_type.unwrap_or_else(|| "Bearer".into()),
            expires_in,
            scopes,
            saved_at: store::utc_timestamp(now),
            expires_at: now + expires_in,
            earliest_refresh_at: oauth::earliest_refresh(&tokens.earliest_refresh_at),
        };
        self.persist(&rec)?;
        self.store.write_active(Some(&client_id))?;
        *self.active.lock() = Some(client_id);
        Ok(self.summary(&rec, Some(&rec.client_id)))
    }

    /// Cancel an in-progress `sign_in` (closes the loopback listener).
    pub fn cancel_sign_in(&self) {
        if let Some(tx) = self.cancel_sign_in.lock().take() {
            let _ = tx.send(());
        }
    }

    /// Valid access token for the active account, refreshing (serialized) when within 5 min of expiry.
    /// Fails with `AuthError::PlanUsageNotGranted` when the account did not grant plan usage.
    pub async fn access_token(&self) -> Result<String> {
        let id = self.active.lock().clone().ok_or(AuthError::NotSignedIn)?;
        let current = self.records.lock().get(&id).cloned().ok_or(AuthError::NotSignedIn)?;
        if !current.signed_in() {
            return Err(AuthError::ReauthRequired.into());
        }
        if !current.plan_usage() {
            return Err(AuthError::PlanUsageNotGranted.into());
        }
        if !needs_refresh(&current, now_unix()) {
            return Ok(current.access_token);
        }

        let _guard = self.refresh_lock.lock().await;
        // Another caller may have refreshed while we waited.
        let rec = self.records.lock().get(&id).cloned().ok_or(AuthError::NotSignedIn)?;
        if !rec.signed_in() {
            return Err(AuthError::ReauthRequired.into());
        }
        if !needs_refresh(&rec, now_unix()) {
            return Ok(rec.access_token);
        }
        let result = oauth::post_token(
            &self.http,
            &[
                ("grant_type", "refresh_token"),
                ("client_id", &rec.client_id),
                ("refresh_token", &rec.refresh_token),
                ("resource", RESOURCE),
            ],
        )
        .await;
        match result {
            Ok(tokens) => {
                let now = now_unix();
                let mut next = rec.clone();
                let expires_in = tokens.expires_in.unwrap_or(3600);
                next.access_token = tokens.access_token;
                if let Some(rt) = tokens.refresh_token {
                    next.refresh_token = rt;
                }
                if let Some(idt) = tokens.id_token {
                    next.id_token = idt;
                }
                if let Some(s) = tokens.scope {
                    next.scopes = pkce::split_scopes(&s);
                }
                if let Some(t) = tokens.token_type {
                    next.token_type = t;
                }
                next.expires_in = expires_in;
                next.expires_at = now + expires_in;
                next.earliest_refresh_at = oauth::earliest_refresh(&tokens.earliest_refresh_at);
                next.saved_at = store::utc_timestamp(now);
                self.persist(&next)?;
                Ok(next.access_token)
            }
            Err(e) => {
                if let Some(oe) = e.downcast_ref::<OAuthError>() {
                    if oauth::is_unusable_refresh(&oe.code) {
                        let mut cleared = rec;
                        cleared.clear_tokens();
                        self.persist(&cleared)?;
                        return Err(AuthError::ReauthRequired.into());
                    }
                    if oe.code == "invalid_client" {
                        return Err(anyhow!("this app registration is no longer valid; sign in with ChatGPT again ({oe})"));
                    }
                }
                // Temporary failure: keep credentials; use the current token if it is still valid.
                if rec.expires_at > now_unix() + 30 {
                    tracing::warn!("token refresh failed, using current token: {e:#}");
                    Ok(rec.access_token)
                } else {
                    Err(e.context("refreshing ChatGPT sign-in"))
                }
            }
        }
    }

    /// Revoke the refresh token (best effort) and clear tokens of the active account; keeps client id + host id.
    pub async fn sign_out(&self) -> Result<()> {
        let Some(id) = self.active.lock().clone() else { return Ok(()) };
        let _guard = self.refresh_lock.lock().await;
        let Some(mut rec) = self.records.lock().get(&id).cloned() else { return Ok(()) };
        let revoke_result = if rec.refresh_token.is_empty() {
            Ok(())
        } else {
            oauth::revoke(&self.http, &rec.client_id, &rec.refresh_token).await
        };
        rec.clear_tokens();
        self.persist(&rec)?;
        self.store.write_active(None)?;
        *self.active.lock() = None;
        revoke_result.map_err(|e| {
            anyhow!(
                "Signed out on this PC, but remote revocation wasn't confirmed ({e}). You can disconnect Parachute in ChatGPT Settings."
            )
        })
    }

    /// Store (Some) or delete (None) an OpenAI API key, DPAPI-protected.
    pub fn set_api_key(&self, key: Option<&str>) -> Result<()> {
        let key = key.map(str::trim).filter(|k| !k.is_empty());
        self.store.save_api_key(self.secrets.as_ref(), key)?;
        *self.api_key.lock() = key.map(str::to_owned);
        Ok(())
    }

    pub fn api_key(&self) -> Option<String> {
        self.api_key.lock().clone()
    }
}

fn needs_refresh(rec: &CredentialRecord, now: u64) -> bool {
    if rec.expires_at > now + REFRESH_MARGIN_SECS {
        return false;
    }
    // Respect the server's earliest refresh time while the token is still usable.
    !(rec.earliest_refresh_at > now && rec.expires_at > now + 30)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::null::PlainSecrets;

    #[test]
    fn refresh_timing() {
        let mut r = CredentialRecord { expires_at: 10_000, ..Default::default() };
        assert!(!needs_refresh(&r, 10_000 - 3600));
        assert!(needs_refresh(&r, 10_000 - 200));
        r.earliest_refresh_at = 9_900;
        assert!(!needs_refresh(&r, 9_850));
        assert!(needs_refresh(&r, 9_990));
    }

    #[tokio::test]
    async fn manager_without_accounts() {
        let dir = std::env::temp_dir().join(format!("parachute-auth-{}", uuid::Uuid::new_v4()));
        let m = AuthManager::new(dir.clone(), Arc::new(PlainSecrets)).unwrap();
        assert!(m.host_id().starts_with("urn:uuid:"));
        assert!(m.accounts().is_empty());
        assert!(m.active_account().is_none());
        let err = m.access_token().await.unwrap_err();
        assert_eq!(err.downcast_ref::<AuthError>(), Some(&AuthError::NotSignedIn));
        m.set_api_key(Some(" sk-x ")).unwrap();
        assert_eq!(m.api_key().as_deref(), Some("sk-x"));
        let m2 = AuthManager::new(dir.clone(), Arc::new(PlainSecrets)).unwrap();
        assert_eq!(m2.api_key().as_deref(), Some("sk-x"));
        assert_eq!(m2.host_id(), m.host_id());
        m2.set_api_key(None).unwrap();
        assert!(m2.api_key().is_none());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn plan_usage_gate() {
        let dir = std::env::temp_dir().join(format!("parachute-auth-{}", uuid::Uuid::new_v4()));
        let m = AuthManager::new(dir.clone(), Arc::new(PlainSecrets)).unwrap();
        let rec = CredentialRecord {
            client_id: "oaiapp_1".into(),
            access_token: "at".into(),
            refresh_token: "rt".into(),
            expires_at: now_unix() + 3600,
            scopes: vec!["openid".into()],
            ..Default::default()
        };
        m.persist(&rec).unwrap();
        m.set_active("oaiapp_1").unwrap();
        let err = m.access_token().await.unwrap_err();
        assert_eq!(err.downcast_ref::<AuthError>(), Some(&AuthError::PlanUsageNotGranted));
        let mut rec2 = rec.clone();
        rec2.scopes.push(PLAN_SCOPE.into());
        m.persist(&rec2).unwrap();
        assert_eq!(m.access_token().await.unwrap(), "at");
        assert!(m.active_account().unwrap().plan_usage);
        let _ = std::fs::remove_dir_all(dir);
    }
}
