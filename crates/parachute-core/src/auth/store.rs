//! Sealed on-disk credential records (one per issued client id).

use crate::platform::SecretProtector;
use crate::Result;
use anyhow::Context;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// One ChatGPT registration on this host. Tokens are empty when signed out.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct CredentialRecord {
    pub email: String,
    pub issuer: String,
    pub subject: String,
    pub client_id: String,
    pub ext_agent_host_id: String,
    pub id_token: String,
    pub access_token: String,
    pub refresh_token: String,
    pub token_type: String,
    pub expires_in: u64,
    pub scopes: Vec<String>,
    /// RFC 3339-ish UTC timestamp string of when the token response was received (informational).
    pub saved_at: String,
    /// Unix seconds when the access token expires.
    pub expires_at: u64,
    /// Unix seconds before which a refresh should not be attempted (from `earliest_refresh_at`), 0 if unknown.
    pub earliest_refresh_at: u64,
}

impl CredentialRecord {
    pub fn signed_in(&self) -> bool {
        !self.access_token.is_empty() && !self.refresh_token.is_empty()
    }
    pub fn plan_usage(&self) -> bool {
        self.scopes.iter().any(|s| s == super::PLAN_SCOPE)
    }
    pub fn clear_tokens(&mut self) {
        self.access_token.clear();
        self.refresh_token.clear();
        self.expires_at = 0;
        self.expires_in = 0;
        self.earliest_refresh_at = 0;
        // The ID token is retained as a hint for later re-authorization.
    }
}

pub fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Minimal UTC timestamp without a date-time dependency.
pub fn utc_timestamp(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    // Civil-from-days (Howard Hinnant).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

/// File-name-safe form of an issued client id.
pub fn safe_name(client_id: &str) -> String {
    client_id
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' { c } else { '_' })
        .collect()
}

/// Write bytes atomically (temp file + rename) with owner-only permissions where supported.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension(format!("tmp{}", std::process::id()));
    {
        use std::io::Write;
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts.open(&tmp).with_context(|| format!("writing {}", tmp.display()))?;
        f.write_all(bytes)?;
        f.sync_all().ok();
    }
    std::fs::rename(&tmp, path).with_context(|| format!("replacing {}", path.display()))?;
    Ok(())
}

pub struct Store {
    pub dir: PathBuf,
}

impl Store {
    pub fn accounts_dir(&self) -> PathBuf {
        self.dir.join("accounts")
    }
    fn record_path(&self, client_id: &str) -> PathBuf {
        self.accounts_dir().join(format!("{}.bin", safe_name(client_id)))
    }
    pub fn save(&self, secrets: &dyn SecretProtector, rec: &CredentialRecord) -> Result<()> {
        let plain = serde_json::to_vec(rec)?;
        let sealed = secrets.protect(&plain)?;
        write_atomic(&self.record_path(&rec.client_id), &sealed)
    }
    pub fn load_all(&self, secrets: &dyn SecretProtector) -> Vec<CredentialRecord> {
        let Ok(rd) = std::fs::read_dir(self.accounts_dir()) else { return vec![] };
        let mut out = Vec::new();
        for entry in rd.flatten() {
            let p = entry.path();
            if p.extension().and_then(|e| e.to_str()) != Some("bin") {
                continue;
            }
            let rec = std::fs::read(&p)
                .ok()
                .and_then(|b| secrets.unprotect(&b).ok())
                .and_then(|plain| serde_json::from_slice::<CredentialRecord>(&plain).ok());
            match rec {
                Some(r) if !r.client_id.is_empty() => out.push(r),
                _ => tracing::warn!("ignoring unreadable credential file {}", p.display()),
            }
        }
        out.sort_by(|a, b| a.email.cmp(&b.email).then(a.client_id.cmp(&b.client_id)));
        out
    }
    pub fn read_active(&self) -> Option<String> {
        std::fs::read_to_string(self.accounts_dir().join("active"))
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
    }
    pub fn write_active(&self, client_id: Option<&str>) -> Result<()> {
        let p = self.accounts_dir().join("active");
        match client_id {
            Some(id) => write_atomic(&p, id.as_bytes()),
            None => {
                let _ = std::fs::remove_file(p);
                Ok(())
            }
        }
    }
    /// Stable host id, created on first use: `urn:uuid:<v4>`.
    pub fn host_id(&self) -> Result<String> {
        let p = self.dir.join("host_id");
        if let Ok(s) = std::fs::read_to_string(&p) {
            let s = s.trim();
            if s.starts_with("urn:uuid:")
                || s.starts_with("urn:ietf:params:oauth:jwk-thumbprint:")
                || s.starts_with("did:key:")
            {
                return Ok(s.to_owned());
            }
        }
        let id = format!("urn:uuid:{}", uuid::Uuid::new_v4().hyphenated());
        write_atomic(&p, id.as_bytes())?;
        Ok(id)
    }
    pub fn save_api_key(&self, secrets: &dyn SecretProtector, key: Option<&str>) -> Result<()> {
        let p = self.dir.join("api_key.bin");
        match key {
            Some(k) => write_atomic(&p, &secrets.protect(k.as_bytes())?),
            None => {
                let _ = std::fs::remove_file(p);
                Ok(())
            }
        }
    }
    pub fn load_api_key(&self, secrets: &dyn SecretProtector) -> Option<String> {
        let sealed = std::fs::read(self.dir.join("api_key.bin")).ok()?;
        let plain = secrets.unprotect(&sealed).ok()?;
        String::from_utf8(plain).ok().map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::null::PlainSecrets;

    #[test]
    fn timestamp_format() {
        assert_eq!(utc_timestamp(0), "1970-01-01T00:00:00Z");
        assert_eq!(utc_timestamp(1_790_032_532), "2026-09-22T23:15:32Z");
    }

    #[test]
    fn roundtrip_records_and_host_id() {
        let dir = std::env::temp_dir().join(format!("parachute-store-{}", uuid::Uuid::new_v4()));
        let store = Store { dir: dir.clone() };
        let h1 = store.host_id().unwrap();
        assert!(h1.starts_with("urn:uuid:"));
        assert_eq!(h1, store.host_id().unwrap());
        let rec = CredentialRecord {
            client_id: "oaiapp_abc/../x".into(),
            email: "a@b.c".into(),
            access_token: "at".into(),
            refresh_token: "rt".into(),
            scopes: vec![crate::auth::PLAN_SCOPE.into()],
            ..Default::default()
        };
        store.save(&PlainSecrets, &rec).unwrap();
        let all = store.load_all(&PlainSecrets);
        assert_eq!(all.len(), 1);
        assert!(all[0].signed_in() && all[0].plan_usage());
        store.write_active(Some(&rec.client_id)).unwrap();
        assert_eq!(store.read_active().as_deref(), Some("oaiapp_abc/../x"));
        store.save_api_key(&PlainSecrets, Some("sk-test")).unwrap();
        assert_eq!(store.load_api_key(&PlainSecrets).as_deref(), Some("sk-test"));
        let _ = std::fs::remove_dir_all(dir);
    }
}
