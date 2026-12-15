//! PKCE, random values and authorization-URL construction (pure, unit-tested).

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use sha2::{Digest, Sha256};

/// URL-safe random string from `n` random bytes.
pub fn random_token(n: usize) -> String {
    let mut buf = vec![0u8; n];
    rand::fill(&mut buf[..]);
    URL_SAFE_NO_PAD.encode(&buf)
}

/// PKCE verifier (43..128 chars of the unreserved set): 64 random bytes → 86 chars.
pub fn pkce_verifier() -> String {
    random_token(64)
}

/// `BASE64URL(SHA256(verifier))` without padding.
pub fn pkce_challenge(verifier: &str) -> String {
    let digest = Sha256::digest(verifier.as_bytes());
    URL_SAFE_NO_PAD.encode(&digest[..])
}

/// Parameters for one authorization attempt.
pub struct AuthorizeParams<'a> {
    pub client_id: &'a str,
    pub redirect_uri: &'a str,
    pub state: &'a str,
    pub nonce: &'a str,
    pub code_challenge: &'a str,
    pub host_id: &'a str,
    /// Only for first-time dynamic registration.
    pub agent_name_hint: Option<&'a str>,
    pub id_token_hint: Option<&'a str>,
    pub login_hint: Option<&'a str>,
    /// Ask for consent again (re-enabling plan usage after an earlier decline).
    pub force_consent: bool,
}

pub fn authorize_url(base: &str, p: &AuthorizeParams<'_>) -> String {
    let mut url = url::Url::parse(base).expect("static authorize URL is valid");
    {
        let mut q = url.query_pairs_mut();
        q.append_pair("response_type", "code");
        q.append_pair("client_id", p.client_id);
        q.append_pair("redirect_uri", p.redirect_uri);
        q.append_pair("scope", super::SCOPES);
        q.append_pair("resource", super::RESOURCE);
        q.append_pair("state", p.state);
        q.append_pair("nonce", p.nonce);
        q.append_pair("code_challenge", p.code_challenge);
        q.append_pair("code_challenge_method", "S256");
        q.append_pair("ext_agent_host_id", p.host_id);
        if let Some(name) = p.agent_name_hint {
            q.append_pair("agent_name_hint", name);
        }
        if let Some(hint) = p.id_token_hint {
            q.append_pair("id_token_hint", hint);
        }
        if let Some(hint) = p.login_hint {
            q.append_pair("login_hint", hint);
        }
        if p.force_consent {
            q.append_pair("prompt", "consent");
        }
    }
    url.into()
}

/// Space-separated scope string → list, dropping empties.
pub fn split_scopes(s: &str) -> Vec<String> {
    let mut v: Vec<String> = s
        .split(|c: char| c == ' ' || c == '+')
        .filter(|x| !x.is_empty())
        .map(str::to_owned)
        .collect();
    v.sort();
    v.dedup();
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_rfc7636_vector() {
        // RFC 7636 appendix B.
        assert_eq!(
            pkce_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }

    #[test]
    fn verifier_shape() {
        let v = pkce_verifier();
        assert!((43..=128).contains(&v.len()));
        assert!(v.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'));
        assert_ne!(v, pkce_verifier());
    }

    #[test]
    fn first_registration_url() {
        let u = authorize_url(
            super::super::AUTHORIZE_URL,
            &AuthorizeParams {
                client_id: "dynamic_agent_client",
                redirect_uri: "http://127.0.0.1:1455/auth/callback",
                state: "st",
                nonce: "no",
                code_challenge: "ch",
                host_id: "urn:uuid:1234",
                agent_name_hint: Some("Parachute"),
                id_token_hint: None,
                login_hint: None,
                force_consent: false,
            },
        );
        let parsed = url::Url::parse(&u).unwrap();
        let q: std::collections::HashMap<_, _> = parsed.query_pairs().into_owned().collect();
        assert_eq!(q["client_id"], "dynamic_agent_client");
        assert_eq!(q["redirect_uri"], "http://127.0.0.1:1455/auth/callback");
        assert_eq!(q["scope"], super::super::SCOPES);
        assert_eq!(q["resource"], "https://api.openai.com/v1");
        assert_eq!(q["code_challenge_method"], "S256");
        assert_eq!(q["ext_agent_host_id"], "urn:uuid:1234");
        assert_eq!(q["agent_name_hint"], "Parachute");
        assert!(!q.contains_key("prompt"));
        assert!(!q.contains_key("id_token_hint"));
        assert!(u.contains("scope=openid+profile+email") || u.contains("scope=openid%20profile%20email"));
    }

    #[test]
    fn reauth_url_has_hints_no_name() {
        let u = authorize_url(
            super::super::AUTHORIZE_URL,
            &AuthorizeParams {
                client_id: "oaiapp_x",
                redirect_uri: "http://127.0.0.1:5000/auth/callback",
                state: "st",
                nonce: "no",
                code_challenge: "ch",
                host_id: "urn:uuid:1",
                agent_name_hint: None,
                id_token_hint: Some("tok"),
                login_hint: Some("a@b.c"),
                force_consent: true,
            },
        );
        let q: std::collections::HashMap<_, _> =
            url::Url::parse(&u).unwrap().query_pairs().into_owned().collect();
        assert_eq!(q["client_id"], "oaiapp_x");
        assert_eq!(q["login_hint"], "a@b.c");
        assert_eq!(q["id_token_hint"], "tok");
        assert_eq!(q["prompt"], "consent");
        assert!(!q.contains_key("agent_name_hint"));
    }

    #[test]
    fn scopes_split() {
        assert_eq!(
            split_scopes("chatgpt.tokens.use.direct+email offline_access  openid"),
            vec!["chatgpt.tokens.use.direct", "email", "offline_access", "openid"]
        );
    }
}
