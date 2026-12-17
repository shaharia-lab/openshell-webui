//! Reads the CLI's OIDC token file (`<gateway dir>/oidc_token.json`) and
//! reports its state without exposing the token. Shared by the gateway client,
//! diagnostics and gateway login.
//!
//! The file must be a regular file (a symbolic link is refused) of at most
//! 64 KiB. No `tracing` call here takes the token.

use std::{
    io::Read,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

/// The state of a gateway's OIDC token. Carries no token.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum TokenState {
    Missing,
    Unreadable,
    NoAccessToken,
    Expired { expires_at: u64 },
    Valid { expires_at: Option<u64> },
}

/// Upper bound on the token file size.
pub(crate) const MAX_TOKEN_BYTES: u64 = 64 * 1024;

const TOKEN_FILE: &str = "oidc_token.json";

/// A usable token. `Debug` never prints the token.
pub(crate) struct LoadedToken {
    pub access_token: String,
    pub expires_at: Option<u64>,
}

impl std::fmt::Debug for LoadedToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LoadedToken")
            .field("access_token", &"[redacted]")
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

#[derive(Deserialize)]
struct TokenFile {
    #[serde(default)]
    access_token: String,
    expires_at: Option<u64>,
}

pub(crate) fn now_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Reads the token of the gateway whose CLI directory is `gateway_dir`.
/// `Ok` only for a valid token; every other state is the `Err`.
pub(crate) fn read_token(gateway_dir: &Path) -> Result<LoadedToken, TokenState> {
    let path = gateway_dir.join(TOKEN_FILE);
    let md = match std::fs::symlink_metadata(&path) {
        Ok(md) => md,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(TokenState::Missing),
        Err(_) => return Err(TokenState::Unreadable),
    };
    if !md.file_type().is_file() || md.len() > MAX_TOKEN_BYTES {
        return Err(TokenState::Unreadable);
    }
    let mut raw = Vec::new();
    std::fs::File::open(&path)
        .and_then(|f| f.take(MAX_TOKEN_BYTES + 1).read_to_end(&mut raw))
        .map_err(|_| TokenState::Unreadable)?;
    if raw.len() as u64 > MAX_TOKEN_BYTES {
        return Err(TokenState::Unreadable);
    }
    let token: TokenFile = serde_json::from_slice(&raw).map_err(|_| TokenState::Unreadable)?;
    if token.access_token.is_empty() {
        return Err(TokenState::NoAccessToken);
    }
    if let Some(exp) = token.expires_at
        && now_secs() >= exp
    {
        return Err(TokenState::Expired { expires_at: exp });
    }
    Ok(LoadedToken { access_token: token.access_token, expires_at: token.expires_at })
}

/// The token state of the gateway whose CLI directory is `gateway_dir`,
/// read on a blocking thread.
pub async fn token_state(gateway_dir: &Path) -> TokenState {
    let dir: PathBuf = gateway_dir.to_path_buf();
    match tokio::task::spawn_blocking(move || read_token(&dir)).await {
        Ok(Ok(t)) => TokenState::Valid { expires_at: t.expires_at },
        Ok(Err(state)) => state,
        Err(_) => TokenState::Unreadable,
    }
}

// ---- write side (PR 12) ----

/// The CLI's token bundle (`openshell-bootstrap/src/oidc_token.rs`): the same
/// fields, attributes and order, so the file is byte-for-byte what the CLI
/// writes. `Debug` redacts both tokens.
#[derive(Serialize, Deserialize, Clone, PartialEq)]
pub struct OidcTokenBundle {
    pub access_token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<u64>,
    pub issuer: String,
    pub client_id: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub client_credentials: bool,
}

impl std::fmt::Debug for OidcTokenBundle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OidcTokenBundle")
            .field("access_token", &"[redacted]")
            .field("refresh_token", &self.refresh_token.as_ref().map(|_| "[redacted]"))
            .field("expires_at", &self.expires_at)
            .field("issuer", &self.issuer)
            .field("client_id", &self.client_id)
            .field("client_credentials", &self.client_credentials)
            .finish()
    }
}

/// The bundle the CLI stores after an interactive login
/// (`bundle_from_oauth2_response`): `expires_at = now + expires_in`, the
/// refresh token as returned (even blank), the issuer verbatim, no id token.
pub fn bundle_from_tokens(t: &crate::oauth::Tokens, issuer: &str, client_id: &str, now: u64) -> OidcTokenBundle {
    OidcTokenBundle {
        access_token: t.access_token.clone(),
        refresh_token: t.refresh_token.clone(),
        expires_at: t.expires_in.map(|s| now.saturating_add(s)),
        issuer: issuer.to_owned(),
        client_id: client_id.to_owned(),
        client_credentials: false,
    }
}

/// The file bytes: pretty JSON as `serde_json::to_string_pretty`, no trailing newline.
pub fn to_json(b: &OidcTokenBundle) -> Vec<u8> {
    serde_json::to_vec_pretty(b).expect("a token bundle always serializes")
}

/// What `/api/gateways` reports about a gateway's token: no timestamp, no token.
#[derive(Serialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "snake_case")]
pub enum TokenSummary {
    Valid,
    Expired,
    Missing,
    Unreadable,
}

impl From<&TokenState> for TokenSummary {
    fn from(s: &TokenState) -> Self {
        match s {
            TokenState::Missing => TokenSummary::Missing,
            TokenState::Unreadable | TokenState::NoAccessToken => TokenSummary::Unreadable,
            TokenState::Expired { .. } => TokenSummary::Expired,
            TokenState::Valid { .. } => TokenSummary::Valid,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    const FAKE: &str = "fake-oidc-access-not-real-1";

    #[tokio::test]
    async fn token_state_covers_every_case() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let file = dir.join(TOKEN_FILE);
        assert_eq!(token_state(dir).await, TokenState::Missing);
        fs::write(&file, "not json").unwrap();
        assert_eq!(token_state(dir).await, TokenState::Unreadable);
        fs::write(&file, r#"{"access_token":""}"#).unwrap();
        assert_eq!(token_state(dir).await, TokenState::NoAccessToken);
        fs::write(&file, r#"{"expires_at":5}"#).unwrap();
        assert_eq!(token_state(dir).await, TokenState::NoAccessToken);
        fs::write(&file, format!(r#"{{"access_token":"{FAKE}","expires_at":1}}"#)).unwrap();
        assert_eq!(token_state(dir).await, TokenState::Expired { expires_at: 1 });
        fs::write(&file, format!(r#"{{"access_token":"{FAKE}","expires_at":99999999999}}"#)).unwrap();
        assert_eq!(token_state(dir).await, TokenState::Valid { expires_at: Some(99_999_999_999) });
        assert_eq!(read_token(dir).unwrap().access_token, FAKE);
        fs::write(&file, format!(r#"{{"access_token":"{FAKE}"}}"#)).unwrap();
        assert_eq!(token_state(dir).await, TokenState::Valid { expires_at: None });
        let big = format!(r#"{{"access_token":"{FAKE}","pad":"{}"}}"#, " ".repeat(65 * 1024));
        fs::write(&file, big).unwrap();
        assert_eq!(token_state(dir).await, TokenState::Unreadable);
        // A directory in place of the file.
        fs::remove_file(&file).unwrap();
        fs::create_dir(&file).unwrap();
        assert_eq!(token_state(dir).await, TokenState::Unreadable);
        fs::remove_dir(&file).unwrap();

        #[cfg(unix)]
        {
            let real = tempfile::tempdir().unwrap();
            fs::write(real.path().join(TOKEN_FILE), format!(r#"{{"access_token":"{FAKE}"}}"#)).unwrap();
            std::os::unix::fs::symlink(real.path().join(TOKEN_FILE), &file).unwrap();
            assert_eq!(token_state(dir).await, TokenState::Unreadable);
            assert!(read_token(dir).is_err());
        }
    }

    #[test]
    fn token_state_debug_and_json_never_hold_the_token() {
        let tmp = tempfile::tempdir().unwrap();
        fs::write(tmp.path().join(TOKEN_FILE), format!(r#"{{"access_token":"{FAKE}","expires_at":99999999999}}"#))
            .unwrap();
        let loaded = read_token(tmp.path()).unwrap();
        assert!(!format!("{loaded:?}").contains(FAKE));
        let state = TokenState::Valid { expires_at: loaded.expires_at };
        assert!(!format!("{state:?}").contains(FAKE));
        assert!(!serde_json::to_string(&state).unwrap().contains(FAKE));
        assert_eq!(
            serde_json::to_value(TokenState::Expired { expires_at: 1 }).unwrap(),
            serde_json::json!({"Expired": {"expires_at": 1}})
        );
    }
}

#[cfg(test)]
mod write_side_tests {
    use serde_json::{Value, json};

    use super::*;
    use crate::oauth::Tokens;

    const FIXTURE: &str = include_str!("testdata/oidc-token-bundle.json");

    fn tokens(access: &str, refresh: Option<&str>, expires_in: Option<u64>) -> Tokens {
        Tokens {
            access_token: access.into(),
            refresh_token: refresh.map(str::to_owned),
            id_token: Some("fake-id-token-not-real".into()),
            expires_in,
            token_type: Some("Bearer".into()),
        }
    }

    #[test]
    fn serialization_matches_the_cli_fixture_byte_for_byte() {
        let t = tokens("conformance-access-token", Some("conformance-refresh-token"), Some(4_102_444_800 - 1_000));
        let b = bundle_from_tokens(&t, "https://issuer.example.com", "openshell-cli", 1_000);
        assert_eq!(b.expires_at, Some(4_102_444_800));
        assert_eq!(to_json(&b), FIXTURE.trim_end().as_bytes());
        assert_eq!(serde_json::from_str::<OidcTokenBundle>(FIXTURE).unwrap(), b);
    }

    #[test]
    fn bundle_matches_cli_for_optional_fields() {
        let t = Tokens {
            access_token: "a".into(),
            refresh_token: None,
            id_token: None,
            expires_in: None,
            token_type: None,
        };
        let b = bundle_from_tokens(&t, "https://idp.test/realms/x/", "c", 1_000);
        assert_eq!(
            serde_json::from_slice::<Value>(&to_json(&b)).unwrap(),
            json!({"access_token":"a","issuer":"https://idp.test/realms/x/","client_id":"c"})
        );
        let blank = bundle_from_tokens(&tokens("a", Some(""), None), "i", "c", 5);
        assert_eq!(blank.refresh_token.as_deref(), Some(""));
        assert!(String::from_utf8(to_json(&blank)).unwrap().contains(r#""refresh_token": """#));
        let sat = bundle_from_tokens(&tokens("a", None, Some(u64::MAX)), "i", "c", 5);
        assert_eq!(sat.expires_at, Some(u64::MAX));
        assert!(!to_json(&b).ends_with(b"\n"));
    }

    #[tokio::test]
    async fn the_read_side_parses_what_the_write_side_writes() {
        let tmp = tempfile::tempdir().unwrap();
        let now = now_secs();
        let b = bundle_from_tokens(&tokens("fake-written-access", Some("r"), Some(3600)), "i", "c", now);
        std::fs::write(tmp.path().join(TOKEN_FILE), to_json(&b)).unwrap();
        assert_eq!(token_state(tmp.path()).await, TokenState::Valid { expires_at: Some(now + 3600) });
        let loaded = read_token(tmp.path()).unwrap();
        assert_eq!(loaded.access_token, "fake-written-access");
        assert_eq!(loaded.expires_at, Some(now + 3600));
        std::fs::write(tmp.path().join(TOKEN_FILE), FIXTURE).unwrap();
        assert_eq!(token_state(tmp.path()).await, TokenState::Valid { expires_at: Some(4_102_444_800) });
    }

    #[test]
    fn summary_projection_and_debug_redaction() {
        assert_eq!(TokenSummary::from(&TokenState::Missing), TokenSummary::Missing);
        assert_eq!(TokenSummary::from(&TokenState::Unreadable), TokenSummary::Unreadable);
        assert_eq!(TokenSummary::from(&TokenState::NoAccessToken), TokenSummary::Unreadable);
        assert_eq!(TokenSummary::from(&TokenState::Expired { expires_at: 7 }), TokenSummary::Expired);
        assert_eq!(TokenSummary::from(&TokenState::Valid { expires_at: Some(9) }), TokenSummary::Valid);
        assert_eq!(TokenSummary::from(&TokenState::Valid { expires_at: None }), TokenSummary::Valid);
        let names: Vec<Value> =
            [TokenSummary::Valid, TokenSummary::Expired, TokenSummary::Missing, TokenSummary::Unreadable]
                .iter()
                .map(|s| serde_json::to_value(s).unwrap())
                .collect();
        assert_eq!(names, [json!("valid"), json!("expired"), json!("missing"), json!("unreadable")]);
        let b = bundle_from_tokens(&tokens("fake-acc-secret-1", Some("fake-ref-secret-1"), Some(1)), "i", "c", 1);
        let dbg = format!("{b:?} {b:#?}");
        assert!(!dbg.contains("fake-acc-secret-1") && !dbg.contains("fake-ref-secret-1"), "{dbg}");
    }
}
