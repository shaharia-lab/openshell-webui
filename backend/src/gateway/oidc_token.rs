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

fn now_secs() -> u64 {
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
