//! The WebUI's `openshell doctor check`: Docker, and every registered
//! gateway's health and OIDC token state.
//!
//! Every error is a fixed text: Docker's stderr and gateway error messages can
//! hold hosts, user names and paths, and are neither returned nor logged. The
//! OIDC token file is read only through [`oidc_token::token_state`], which
//! reports its state and never the token.

use std::{
    path::Path,
    time::{Duration, Instant},
};

use prost_reflect::{DynamicMessage, ReflectMessage, Value};
use serde::Serialize;
use tonic::{Code, Status};

use crate::{
    error::ApiError,
    gateway::{
        AuthMode, Gateway, Gateways,
        oidc_token::{self, TokenState},
    },
    local::{command::RunFailure, docker::Docker},
};

/// Each check's own time limit.
pub const TIMEOUT: Duration = Duration::from_secs(5);

const NO_DOCKER: &str = "docker CLI not found on the WebUI's PATH";
const DOCKER_TIMED_OUT: &str = "docker info did not answer within 5 s";
const DOCKER_NOT_STARTED: &str = "docker CLI could not be started";
const TIMED_OUT: &str = "timed out";
const UNREACHABLE: &str = "gateway unreachable";
const UNAUTHENTICATED: &str = "not authenticated";
const CLOUDFLARE: &str = "Cloudflare edge gateways are not supported";
const NO_CLIENT: &str = "the WebUI cannot build a connection for this gateway (check its endpoint and certificates)";
const NOT_HEALTHY: &str = "gateway reports it is not healthy";
const FAILED: &str = "health check failed";

/// The CLI's presence-only marker that a browser login is needed.
const LOGIN_MARKER: &str = "oidc_login_prompt_required";

#[derive(Debug, Serialize)]
pub struct Report {
    pub docker: DockerReport,
    pub gateways: Vec<GatewayReport>,
}

#[derive(Debug, Serialize)]
pub struct DockerReport {
    pub available: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    docker_host: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct GatewayReport {
    pub name: String,
    pub auth_mode: AuthMode,
    pub health: Health,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    latency_ms: Option<u64>,
    /// `null` unless the gateway uses OIDC.
    pub oidc_token: Option<TokenReport>,
    pub login_prompt_required: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TokenStateName {
    Missing,
    Unreadable,
    NoAccessToken,
    Expired,
    Valid,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Health {
    Ok,
    Error,
}

#[derive(Debug, Serialize)]
pub struct TokenReport {
    pub state: TokenStateName,
    #[serde(skip_serializing_if = "Option::is_none")]
    expires_at: Option<String>,
}

/// Checks Docker and every registered gateway at the same time. Each check
/// ends within `timeout`.
pub async fn collect(gateways: &Gateways, docker: Option<&Docker>, timeout: Duration) -> Result<Report, ApiError> {
    let list = gateways.registry().list()?;
    let rows = futures::future::join_all(list.into_iter().map(|gw| gateway_report(gateways, gw, timeout)));
    let (docker, gateways) = tokio::join!(docker_report(docker, timeout), rows);
    Ok(Report { docker, gateways })
}

async fn docker_report(docker: Option<&Docker>, timeout: Duration) -> DockerReport {
    let Some(docker) = docker else {
        return DockerReport { available: false, version: None, docker_host: None, error: Some(NO_DOCKER.into()) };
    };
    let docker_host = docker.display_host();
    match docker.server_version(timeout).await {
        Ok(v) => DockerReport { available: true, version: Some(v).filter(|v| !v.is_empty()), docker_host, error: None },
        Err(e) => DockerReport { available: false, version: None, docker_host, error: Some(docker_error(e)) },
    }
}

fn docker_error(e: RunFailure) -> String {
    match e {
        RunFailure::TimedOut => DOCKER_TIMED_OUT.into(),
        RunFailure::NotStarted => DOCKER_NOT_STARTED.into(),
        RunFailure::Exited(Some(n)) => format!("docker info failed (exit status {n})"),
        RunFailure::Exited(None) => "docker info failed (killed by a signal)".into(),
    }
}

async fn gateway_report(gateways: &Gateways, gw: Gateway, timeout: Duration) -> GatewayReport {
    let oidc = gw.auth_mode == AuthMode::Oidc;
    let health = async {
        let started = Instant::now();
        match tokio::time::timeout(timeout, check_health(gateways, &gw, timeout)).await {
            Ok(Ok(())) => (None, Some(u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX))),
            Ok(Err(text)) => (Some(text), None),
            Err(_) => (Some(TIMED_OUT), None),
        }
    };
    let token = async {
        if oidc {
            let state = oidc_token::token_state(&gw.dir).await;
            (Some(token_report(&state)), marker_present(&gw.dir).await)
        } else {
            (None, false)
        }
    };
    let ((error, latency_ms), (oidc_token, login_prompt_required)) = tokio::join!(health, token);
    GatewayReport {
        name: gw.name,
        auth_mode: gw.auth_mode,
        health: if error.is_none() { Health::Ok } else { Health::Error },
        error,
        latency_ms,
        oidc_token,
        login_prompt_required,
    }
}

async fn check_health(gateways: &Gateways, gw: &Gateway, timeout: Duration) -> Result<(), &'static str> {
    if gw.auth_mode == AuthMode::CloudflareJwt {
        return Err(CLOUDFLARE);
    }
    let client = gateways.client(&gw.name).map_err(|_| NO_CLIENT)?;
    let answer = client.health(timeout).await.map_err(|s| status_error(&s))?;
    if is_healthy(&answer) { Ok(()) } else { Err(NOT_HEALTHY) }
}

fn is_healthy(answer: &DynamicMessage) -> bool {
    let healthy = answer
        .descriptor()
        .get_field_by_name("status")
        .and_then(|f| f.kind().as_enum().and_then(|e| e.get_value_by_name("SERVICE_STATUS_HEALTHY")))
        .map(|v| v.number());
    matches!(
        (answer.get_field_by_name("status").as_deref(), healthy),
        (Some(Value::EnumNumber(n)), Some(h)) if *n == h
    )
}

fn status_error(s: &Status) -> &'static str {
    match s.code() {
        // tonic reports its own request-timeout timer as `Cancelled`.
        Code::DeadlineExceeded | Code::Cancelled => TIMED_OUT,
        Code::Unavailable => UNREACHABLE,
        Code::Unauthenticated => UNAUTHENTICATED,
        _ => FAILED,
    }
}

/// The report form of a token state: its name, and `expires_at` as RFC 3339
/// when known. A value too large for a timestamp is left out.
pub fn token_report(state: &TokenState) -> TokenReport {
    let (state, expires_at) = match *state {
        TokenState::Missing => (TokenStateName::Missing, None),
        TokenState::Unreadable => (TokenStateName::Unreadable, None),
        TokenState::NoAccessToken => (TokenStateName::NoAccessToken, None),
        TokenState::Expired { expires_at } => (TokenStateName::Expired, Some(expires_at)),
        TokenState::Valid { expires_at } => (TokenStateName::Valid, expires_at),
    };
    let expires_at = expires_at
        .and_then(|s| i64::try_from(s).ok())
        .map(|seconds| prost_types::Timestamp { seconds, nanos: 0 }.to_string());
    TokenReport { state, expires_at }
}

/// Whether the CLI left its login marker in `gateway_dir`. Only a regular
/// file counts (no symlink); its content is never read.
pub async fn marker_present(gateway_dir: &Path) -> bool {
    let path = gateway_dir.join(LOGIN_MARKER);
    tokio::task::spawn_blocking(move || std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_file()))
        .await
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use serde_json::json;

    use super::*;
    use crate::{gateway::oidc_token::token_state, local::command::RunFailure};

    fn json_of(state: &TokenState) -> serde_json::Value {
        serde_json::to_value(token_report(state)).unwrap()
    }

    #[test]
    fn token_states_in_the_report() {
        assert_eq!(json_of(&TokenState::Missing), json!({"state": "missing"}));
        assert_eq!(json_of(&TokenState::Unreadable), json!({"state": "unreadable"}));
        assert_eq!(json_of(&TokenState::NoAccessToken), json!({"state": "no_access_token"}));
        assert_eq!(
            json_of(&TokenState::Expired { expires_at: 100 }),
            json!({"state": "expired", "expires_at": "1970-01-01T00:01:40Z"})
        );
        assert_eq!(json_of(&TokenState::Valid { expires_at: None }), json!({"state": "valid"}));
        assert_eq!(json_of(&TokenState::Valid { expires_at: Some(u64::MAX) }), json!({"state": "valid"}));
        // The largest value that fits still formats without panicking.
        let big = json_of(&TokenState::Valid { expires_at: Some(i64::MAX as u64) });
        assert_eq!(big["state"], "valid");
        assert!(big["expires_at"].is_string());
    }

    #[tokio::test]
    async fn token_files_through_the_shared_reader() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let file = dir.join("oidc_token.json");
        let report = || async { token_report(&token_state(dir).await) };

        fs::write(&file, "{}").unwrap();
        assert_eq!(serde_json::to_value(report().await).unwrap(), json!({"state": "no_access_token"}));
        fs::write(&file, r#"{"access_token":""}"#).unwrap();
        assert_eq!(serde_json::to_value(report().await).unwrap(), json!({"state": "no_access_token"}));

        fs::write(&file, r#"{"access_token":"SENTINEL-A","refresh_token":"SENTINEL-R","expires_at":100}"#).unwrap();
        let text = serde_json::to_string(&report().await).unwrap();
        assert!(text.contains(r#""state":"expired""#), "{text}");
        assert!(!text.contains("SENTINEL-A") && !text.contains("SENTINEL-R"));

        fs::write(&file, "not json").unwrap();
        assert_eq!(serde_json::to_value(report().await).unwrap(), json!({"state": "unreadable"}));

        #[cfg(unix)]
        {
            let real = tempfile::tempdir().unwrap();
            fs::write(real.path().join("t.json"), r#"{"access_token":"fake-not-real","expires_at":99999999999}"#)
                .unwrap();
            fs::remove_file(&file).unwrap();
            std::os::unix::fs::symlink(real.path().join("t.json"), &file).unwrap();
            assert_eq!(serde_json::to_value(report().await).unwrap(), json!({"state": "unreadable"}));
        }
    }

    #[tokio::test]
    async fn marker_must_be_a_regular_file() {
        let tmp = tempfile::tempdir().unwrap();
        let marker = tmp.path().join("oidc_login_prompt_required");
        assert!(!marker_present(tmp.path()).await, "absent");
        fs::write(&marker, "").unwrap();
        assert!(marker_present(tmp.path()).await, "empty regular file");
        fs::remove_file(&marker).unwrap();
        fs::create_dir(&marker).unwrap();
        assert!(!marker_present(tmp.path()).await, "directory");
        #[cfg(unix)]
        {
            fs::remove_dir(&marker).unwrap();
            let target = tmp.path().join("target");
            fs::write(&target, "").unwrap();
            std::os::unix::fs::symlink(&target, &marker).unwrap();
            assert!(!marker_present(tmp.path()).await, "symlink");
        }
    }

    #[test]
    fn docker_failures_map_to_fixed_texts() {
        assert_eq!(docker_error(RunFailure::TimedOut), "docker info did not answer within 5 s");
        assert_eq!(docker_error(RunFailure::NotStarted), "docker CLI could not be started");
        assert_eq!(docker_error(RunFailure::Exited(Some(3))), "docker info failed (exit status 3)");
        assert_eq!(docker_error(RunFailure::Exited(None)), "docker info failed (killed by a signal)");
    }

    #[test]
    fn gateway_status_codes_map_to_fixed_texts() {
        use tonic::{Code, Status};
        let t = |c: Code| status_error(&Status::new(c, "SENTINEL detail"));
        assert_eq!(t(Code::DeadlineExceeded), "timed out");
        // tonic's own request-timeout timer fires as `Cancelled("Timeout expired")`
        // when it races the outer timeout; that is still a hang.
        assert_eq!(t(Code::Cancelled), "timed out");
        assert_eq!(t(Code::Unavailable), "gateway unreachable");
        assert_eq!(t(Code::Unauthenticated), "not authenticated");
        assert_eq!(t(Code::Internal), "health check failed");
    }
}
