//! OIDC gateway login and logout, as `openshell gateway login|logout <name>`
//! does them (CLI `commands/gateway.rs`, `oidc_auth.rs`): the same browser
//! flow, the same `oidc_token.json` and the same `oidc_login_prompt_required`
//! marker.
//!
//! - **Start** captures a [`LoginTicket`]: the registration fingerprint, the
//!   logout epoch and a start number, read inside a registry transaction.
//!   After discovery, [`register`] re-checks all three in a second transaction
//!   and registers the flow while holding it, so a start that was overtaken
//!   never replaces a newer login.
//! - **Completion** runs inside `registry_writer.transaction(name)`: it
//!   re-checks the fingerprint, the epoch and whether the flow was cancelled
//!   (`oauth::flow_cancelled`), then writes the token and removes the marker.
//! - **Logout** cancels any login flow for the gateway, then, in one
//!   transaction, bumps the epoch, cancels again (a flow may have been
//!   registered in between), removes the token and writes the marker.
//!
//! No token, code or verifier is logged, audited or returned; errors are the
//! fixed texts below.

use std::{
    collections::{BTreeMap, HashMap},
    sync::Mutex,
};

use axum::http::StatusCode;

use super::{
    oidc_token::{self, TokenSummary, token_state},
    registry::{AuthMode, Gateway, is_gateway_name},
    registry_write::{GatewayFile, RegistryWriteError},
};
use crate::{
    audit::Entry,
    error::ApiError,
    oauth::{self, Discovery, FlowError, FlowSpec, OAuthError, StartedFlow, Tokens},
    state::AppState,
};

pub const NOT_OIDC: &str = "this gateway does not use OIDC sign-in";
pub const CLOUDFLARE_USE_CLI: &str = "Cloudflare edge gateways sign in with the OpenShell CLI: openshell gateway login";
pub const NO_ISSUER: &str = "this gateway's metadata has no OIDC issuer; register it again with openshell gateway add";
pub const GATEWAY_GONE: &str = "the gateway was removed during sign-in";
pub const GATEWAY_CHANGED: &str = "the gateway's registration changed during sign-in; try again";
pub const LOGGED_OUT_DURING_SIGN_IN: &str = "you logged out of this gateway during sign-in; log in again";
pub const STORE_FAILED: &str = "could not save the token to the CLI registry";

/// The client id the CLI uses when the gateway names none.
const DEFAULT_CLIENT_ID: &str = "openshell-cli";
const MARKER: &[u8] = b"1\n";

/// A gateway's OIDC settings from `metadata.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OidcSettings {
    pub issuer: String,
    pub client_id: String,
    pub audience: Option<String>,
    pub scopes: Option<String>,
}

/// The OIDC settings of `gw`, or a 400 with a fixed text when it cannot sign
/// in from the WebUI.
pub fn oidc_settings(gw: &Gateway) -> Result<OidcSettings, ApiError> {
    match gw.auth_mode {
        AuthMode::CloudflareJwt => return Err(ApiError::bad_request(CLOUDFLARE_USE_CLI)),
        AuthMode::Mtls | AuthMode::Plaintext => return Err(ApiError::bad_request(NOT_OIDC)),
        AuthMode::Oidc => {}
    }
    let issuer =
        gw.oidc_issuer.clone().filter(|i| !i.trim().is_empty()).ok_or_else(|| ApiError::bad_request(NO_ISSUER))?;
    Ok(OidcSettings {
        issuer,
        client_id: gw.oidc_client_id.clone().unwrap_or_else(|| DEFAULT_CLIENT_ID.to_owned()),
        audience: gw.oidc_audience.clone(),
        scopes: gw.oidc_scopes.clone(),
    })
}

/// The CLI's `build_scopes`: `openid` first, then the configured scopes
/// without `openid`.
pub fn scopes(configured: Option<&str>) -> Vec<String> {
    let mut out = vec!["openid".to_owned()];
    out.extend(configured.unwrap_or_default().split_whitespace().filter(|s| *s != "openid").map(str::to_owned));
    out
}

/// The CLI's `interactive_authorization_params`: `prompt=login` first when a
/// fresh login is required, then `audience` when one is configured.
pub fn authorize_params(audience: Option<&str>, prompt_login: bool) -> Vec<(String, String)> {
    let mut out = Vec::new();
    if prompt_login {
        out.push(("prompt".to_owned(), "login".to_owned()));
    }
    if let Some(aud) = audience {
        out.push(("audience".to_owned(), aud.to_owned()));
    }
    out
}

/// The OAuth flow key of a gateway's login: one login at a time per gateway.
pub fn flow_key(name: &str) -> String {
    format!("gateway-login:{name}")
}

#[derive(Default)]
struct Counters {
    /// Logouts so far.
    epoch: u64,
    /// The last start number handed out.
    started: u64,
    /// The highest start number whose flow was registered.
    registered: u64,
}

/// Per-gateway login counters. A start or completion that was already running
/// when a logout happened sees a newer epoch and does not register or commit;
/// start numbers order the logins between logouts. Read and changed only
/// while holding a registry transaction for that gateway.
#[derive(Default)]
pub struct LoginEpochs(Mutex<HashMap<String, Counters>>);

impl LoginEpochs {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Counters>> {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub fn current(&self, name: &str) -> u64 {
        self.lock().get(name).map_or(0, |c| c.epoch)
    }

    pub fn bump(&self, name: &str) {
        self.lock().entry(name.to_owned()).or_default().epoch += 1;
    }

    /// The number of a new login start, higher than every earlier one.
    fn next_start(&self, name: &str) -> u64 {
        let mut map = self.lock();
        let c = map.entry(name.to_owned()).or_default();
        c.started += 1;
        c.started
    }

    /// True when a login that started after `start` already has its flow.
    fn overtaken(&self, name: &str, start: u64) -> bool {
        self.lock().get(name).is_some_and(|c| c.registered > start)
    }

    fn set_registered(&self, name: &str, start: u64) {
        self.lock().entry(name.to_owned()).or_default().registered = start;
    }
}

/// What a login start captured; the flow is registered, and completion
/// commits, only if it still holds.
#[derive(Debug, Clone)]
pub struct LoginTicket {
    pub name: String,
    pub fingerprint: String,
    pub epoch: u64,
    /// Orders this start among the gateway's logins; checked by [`register`] only.
    pub start: u64,
    pub issuer: String,
    pub client_id: String,
}

fn not_found() -> ApiError {
    ApiError::from(RegistryWriteError::NotFound)
}

/// The registry entry `name` as the writer sees it: its directory must be
/// `gateways/<name>`, the one the writer changes.
fn entry_for_writer(state: &AppState, name: &str) -> Result<Gateway, ApiError> {
    let gw = state.gateways.registry().get(name)?;
    if gw.dir.file_name().and_then(|f| f.to_str()) != Some(name) {
        return Err(not_found());
    }
    Ok(gw)
}

/// Captures the ticket for a login on `name`: the fingerprint and counters
/// first, under a transaction, then the settings. A change in between makes
/// the completion refuse, never commit for another registration.
pub async fn ticket(state: &AppState, name: &str) -> Result<(LoginTicket, OidcSettings), ApiError> {
    if !is_gateway_name(name) {
        return Err(ApiError::bad_request(format!("invalid gateway name {name:?}")));
    }
    let (fingerprint, epoch, start) = {
        let tx = state.registry_writer.transaction(name).await;
        let fingerprint = tx.fingerprint().ok_or_else(not_found)?;
        (fingerprint, state.login_epochs.current(name), state.login_epochs.next_start(name))
    };
    let gw = entry_for_writer(state, name)?;
    let settings = oidc_settings(&gw)?;
    let t = LoginTicket {
        name: name.to_owned(),
        fingerprint,
        epoch,
        start,
        issuer: settings.issuer.clone(),
        client_id: settings.client_id.clone(),
    };
    Ok((t, settings))
}

/// Registers the flow of a login whose discovery is done. Inside the
/// gateway's transaction, re-checks the registration, the logout epoch and
/// that no newer login has registered its flow; a stale start is refused and
/// leaves the newer flow alone. A newer start that failed before it got a flow
/// does not count.
///
/// `Flows::start` runs `on_failure` hooks while the transaction is held, so
/// no hook may take one.
pub async fn register(
    state: &AppState,
    t: LoginTicket,
    settings: &OidcSettings,
    discovery: Discovery,
) -> Result<StartedFlow, ApiError> {
    let conflict = |text| Err(ApiError::new(StatusCode::CONFLICT, text));
    let tx = state.registry_writer.transaction(&t.name).await;
    match tx.fingerprint() {
        None => return Err(ApiError::new(StatusCode::NOT_FOUND, GATEWAY_GONE)),
        Some(fp) if fp != t.fingerprint => return conflict(GATEWAY_CHANGED),
        Some(_) => {}
    }
    if state.login_epochs.current(&t.name) != t.epoch {
        return conflict(LOGGED_OUT_DURING_SIGN_IN);
    }
    if state.login_epochs.overtaken(&t.name, t.start) {
        return conflict(oauth::CANCELLED_TEXT);
    }
    let start = t.start;
    let prompt = tx.exists(GatewayFile::LoginPromptMarker);
    let started = state.oauth.start(flow_spec(state.clone(), t, settings, discovery, prompt))?;
    state.login_epochs.set_registered(tx.name(), start);
    Ok(started)
}

/// The flow for a login: on success [`complete`] commits the token, and
/// exactly one `GatewayLogin` audit entry is written per flow.
pub fn flow_spec(
    state: AppState,
    ticket: LoginTicket,
    settings: &OidcSettings,
    discovery: Discovery,
    prompt_login: bool,
) -> FlowSpec {
    let name = ticket.name.clone();
    let failure_state = state.clone();
    FlowSpec {
        discovery,
        client_id: settings.client_id.clone(),
        scopes: scopes(settings.scopes.as_deref()),
        extra_params: authorize_params(settings.audience.as_deref(), prompt_login),
        key: Some(flow_key(&ticket.name)),
        on_tokens: Box::new(move |tokens: Tokens| {
            Box::pin(async move {
                let result = complete(&state, &ticket, tokens, oidc_token::now_secs()).await;
                audit_login(&state, &ticket.name, result.map_err(|e| e.0));
                result
            })
        }),
        // Runs synchronously inside the flow store's callers: one short append.
        on_failure: Some(Box::new(move |text: &'static str| audit_login(&failure_state, &name, Err(text)))),
    }
}

/// Commits a login: inside the gateway's transaction, re-checks the
/// registration, the logout epoch and the flow's cancellation, then writes
/// the CLI bundle and removes the login-prompt marker.
pub async fn complete(state: &AppState, t: &LoginTicket, tokens: Tokens, now: u64) -> Result<(), FlowError> {
    if tokens.access_token.trim().is_empty() {
        return Err(OAuthError::NoAccessToken.into());
    }
    let tx = state.registry_writer.transaction(&t.name).await;
    match tx.fingerprint() {
        None => return Err(FlowError(GATEWAY_GONE)),
        Some(fp) if fp != t.fingerprint => return Err(FlowError(GATEWAY_CHANGED)),
        Some(_) => {}
    }
    if state.login_epochs.current(&t.name) != t.epoch {
        return Err(FlowError(LOGGED_OUT_DURING_SIGN_IN));
    }
    if oauth::flow_cancelled() {
        return Err(FlowError(oauth::CANCELLED_TEXT));
    }
    let bundle = oidc_token::bundle_from_tokens(&tokens, &t.issuer, &t.client_id, now);
    if tx.write(GatewayFile::OidcToken, &oidc_token::to_json(&bundle)).is_err() {
        return Err(FlowError(STORE_FAILED));
    }
    if tx.remove(GatewayFile::LoginPromptMarker).is_err() {
        tracing::warn!(gateway = %t.name, "could not clear the login prompt marker");
    }
    Ok(())
}

/// Logs out of `gw` as the CLI does: cancels any login in progress, then
/// removes the token and writes the login-prompt marker.
pub async fn logout(state: &AppState, gw: &Gateway) -> Result<(), ApiError> {
    match gw.auth_mode {
        AuthMode::CloudflareJwt => return Err(ApiError::bad_request(CLOUDFLARE_USE_CLI)),
        AuthMode::Mtls | AuthMode::Plaintext => return Err(ApiError::bad_request(NOT_OIDC)),
        AuthMode::Oidc => {}
    }
    if gw.dir.file_name().and_then(|f| f.to_str()) != Some(gw.name.as_str()) {
        return Err(not_found());
    }
    let key = flow_key(&gw.name);
    // Before the transaction: a completion that waits for it sees the cancel.
    state.oauth.cancel_key(&key);
    let tx = state.registry_writer.transaction(&gw.name).await;
    state.login_epochs.bump(&gw.name);
    // Again inside it: a login may have registered its flow while this waited.
    state.oauth.cancel_key(&key);
    tx.remove(GatewayFile::OidcToken)?;
    tx.write(GatewayFile::LoginPromptMarker, MARKER)
}

/// Sets `oidc_token` on every OIDC entry; other entries keep `None`.
pub async fn annotate_token_states(gws: &mut [Gateway]) {
    for gw in gws.iter_mut().filter(|g| g.auth_mode == AuthMode::Oidc) {
        gw.oidc_token = Some(TokenSummary::from(&token_state(&gw.dir).await));
    }
}

fn audit_login(state: &AppState, name: &str, outcome: Result<(), &'static str>) {
    let err = outcome.err().map(|text| ApiError::new(StatusCode::BAD_GATEWAY, text));
    state.audit.record(&Entry::with_target(
        name,
        "",
        "GatewayLogin",
        BTreeMap::new(),
        err.as_ref().map_or(Ok(()), Err),
    ));
}

#[cfg(test)]
mod tests {
    use std::{os::unix::fs::PermissionsExt, path::Path, time::Duration};

    use axum::http::StatusCode;
    use serde_json::json;

    use super::*;
    use crate::gateway::registry_write::RegistryWriter;
    use crate::{
        about::Updates,
        audit::AuditLog,
        gateway::{Gateways, Registry, oidc_token},
        local::gateway_log::LogSource,
        oauth::{FlowState, OAuthError, Tokens},
        state::Inner,
    };

    fn state_for(root: &Path) -> AppState {
        AppState::new(Inner {
            gateways: Gateways::new(Registry::new(root), Duration::from_secs(5)),
            audit: AuditLog::new(root.join("audit.jsonl")),
            docker: None,
            gateway_logs: LogSource::Files(root.join("logs")),
            read_only: false,
            csrf_token: "test".into(),
            allowed_hosts: Default::default(),
            write_timeout: Duration::from_secs(5),
            updates: Updates::new(None),
            oauth: crate::oauth::Flows::new(Some("http://127.0.0.1:8787/callback".into())),
            registry_writer: RegistryWriter::new(root.to_path_buf()),
            login_epochs: LoginEpochs::default(),
        })
    }

    fn add(root: &Path, name: &str, meta: serde_json::Value) {
        let dir = root.join("gateways").join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("metadata.json"), meta.to_string()).unwrap();
    }

    fn oidc_meta(endpoint: &str) -> serde_json::Value {
        json!({"gateway_endpoint": endpoint, "auth_mode": "oidc", "oidc_issuer": "https://idp.test/"})
    }

    fn tokens(access: &str, expires_in: Option<u64>) -> Tokens {
        Tokens {
            access_token: access.into(),
            refresh_token: Some("fake-refresh-not-real".into()),
            id_token: None,
            expires_in,
            token_type: Some("Bearer".into()),
        }
    }

    fn gw(state: &AppState, name: &str) -> Gateway {
        state.gateways.registry().get(name).unwrap()
    }

    fn token_path(root: &Path, name: &str) -> std::path::PathBuf {
        root.join("gateways").join(name).join("oidc_token.json")
    }

    fn marker_path(root: &Path, name: &str) -> std::path::PathBuf {
        root.join("gateways").join(name).join("oidc_login_prompt_required")
    }

    /// A temp registry with one OIDC gateway `a`.
    fn setup() -> (tempfile::TempDir, AppState) {
        let tmp = tempfile::tempdir().unwrap();
        add(tmp.path(), "a", oidc_meta("https://gw.test"));
        let state = state_for(tmp.path());
        (tmp, state)
    }

    fn err_text(r: Result<(), FlowError>) -> &'static str {
        r.unwrap_err().0
    }

    #[test]
    fn settings_scopes_and_params_match_the_cli() {
        let tmp = tempfile::tempdir().unwrap();
        add(tmp.path(), "plain", json!({"gateway_endpoint": "http://127.0.0.1:1"}));
        add(tmp.path(), "mtls", json!({"gateway_endpoint": "https://127.0.0.1:1"}));
        add(tmp.path(), "cf", json!({"gateway_endpoint": "https://gw.test", "auth_mode": "cloudflare_jwt"}));
        add(tmp.path(), "noiss", json!({"gateway_endpoint": "https://gw.test", "auth_mode": "oidc"}));
        add(tmp.path(), "a", oidc_meta("https://gw.test"));
        add(
            tmp.path(),
            "b",
            json!({"gateway_endpoint": "https://gw.test", "auth_mode": "oidc", "oidc_issuer": "https://idp.test",
                   "oidc_client_id": "webui-test", "oidc_audience": "api://gw", "oidc_scopes": "profile"}),
        );
        let reg = Registry::new(tmp.path());
        let msg = |n: &str| {
            let e = oidc_settings(&reg.get(n).unwrap()).err().unwrap();
            assert_eq!(e.status, StatusCode::BAD_REQUEST);
            e.message
        };
        assert_eq!(msg("plain"), NOT_OIDC);
        assert_eq!(msg("mtls"), NOT_OIDC);
        assert_eq!(msg("cf"), CLOUDFLARE_USE_CLI);
        assert_eq!(msg("noiss"), NO_ISSUER);
        let a = oidc_settings(&reg.get("a").unwrap()).unwrap();
        assert_eq!((a.issuer.as_str(), a.client_id.as_str()), ("https://idp.test/", "openshell-cli"));
        assert_eq!((a.audience, a.scopes), (None, None));
        let b = oidc_settings(&reg.get("b").unwrap()).unwrap();
        assert_eq!(b.client_id, "webui-test");
        assert_eq!(b.audience.as_deref(), Some("api://gw"));
        assert_eq!(b.scopes.as_deref(), Some("profile"));

        assert_eq!(scopes(Some("profile openid  sandbox:write")), ["openid", "profile", "sandbox:write"]);
        assert_eq!(scopes(None), ["openid"]);
        assert_eq!(
            authorize_params(Some("api://gw"), true),
            [("prompt".to_string(), "login".to_string()), ("audience".to_string(), "api://gw".to_string())]
        );
        assert!(authorize_params(None, false).is_empty());
        assert_eq!(flow_key("team.gw-1_a"), "gateway-login:team.gw-1_a");
    }

    #[tokio::test]
    async fn completion_writes_the_bundle_and_clears_the_marker() {
        let (tmp, state) = setup();
        std::fs::write(marker_path(tmp.path(), "a"), "1\n").unwrap();
        let (t, settings) = ticket(&state, "a").await.unwrap();
        assert_eq!(t.issuer, "https://idp.test/");
        assert_eq!(settings.client_id, "openshell-cli");
        complete(&state, &t, tokens("fake-access-not-real", Some(60)), 1000).await.unwrap();
        let expected = oidc_token::to_json(&oidc_token::bundle_from_tokens(
            &tokens("fake-access-not-real", Some(60)),
            "https://idp.test/",
            "openshell-cli",
            1000,
        ));
        let path = token_path(tmp.path(), "a");
        assert_eq!(std::fs::read(&path).unwrap(), expected);
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        assert!(!marker_path(tmp.path(), "a").exists());
    }

    #[tokio::test]
    async fn blank_access_token_is_refused() {
        let (tmp, state) = setup();
        let (t, _) = ticket(&state, "a").await.unwrap();
        assert_eq!(err_text(complete(&state, &t, tokens("  ", None), 1).await), OAuthError::NoAccessToken.text());
        assert!(!token_path(tmp.path(), "a").exists());
    }

    #[tokio::test]
    async fn completion_refuses_a_changed_fingerprint() {
        let (tmp, state) = setup();
        let (t, _) = ticket(&state, "a").await.unwrap();
        add(tmp.path(), "a", oidc_meta("https://other.test"));
        assert_eq!(err_text(complete(&state, &t, tokens("fake-x", None), 1).await), GATEWAY_CHANGED);
        assert!(!token_path(tmp.path(), "a").exists());
    }

    #[tokio::test]
    async fn completion_after_remove_fails_and_does_not_recreate_dir() {
        let (tmp, state) = setup();
        let (t, _) = ticket(&state, "a").await.unwrap();
        std::fs::remove_dir_all(tmp.path().join("gateways/a")).unwrap();
        assert_eq!(err_text(complete(&state, &t, tokens("fake-x", None), 1).await), GATEWAY_GONE);
        assert!(!tmp.path().join("gateways/a").exists());
    }

    #[tokio::test]
    async fn ticket_refuses_unknown_and_invalid_names() {
        let (_tmp, state) = setup();
        assert_eq!(ticket(&state, "nope").await.err().unwrap().status, StatusCode::NOT_FOUND);
        assert_eq!(ticket(&state, "..").await.err().unwrap().status, StatusCode::BAD_REQUEST);
        assert_eq!(ticket(&state, "a b").await.err().unwrap().status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn logout_epoch_blocks_a_completion_that_started_before_it() {
        let (tmp, state) = setup();
        let (t, _) = ticket(&state, "a").await.unwrap();
        assert_eq!(t.epoch, 0);
        logout(&state, &gw(&state, "a")).await.unwrap();
        assert_eq!(state.login_epochs.current("a"), 1);
        assert!(marker_path(tmp.path(), "a").exists());
        assert_eq!(err_text(complete(&state, &t, tokens("fake-x", None), 1).await), LOGGED_OUT_DURING_SIGN_IN);
        assert!(!token_path(tmp.path(), "a").exists());
        assert!(marker_path(tmp.path(), "a").exists());
    }

    #[tokio::test]
    async fn completion_and_logout_serialize_on_the_transaction() {
        let (tmp, state) = setup();
        let (t, _) = ticket(&state, "a").await.unwrap();
        let held = state.registry_writer.transaction("a").await;
        let c = {
            let state = state.clone();
            tokio::spawn(async move { complete(&state, &t, tokens("fake-x", None), 1).await })
        };
        tokio::time::sleep(Duration::from_millis(20)).await;
        let l = {
            let state = state.clone();
            let g = gw(&state, "a");
            tokio::spawn(async move { logout(&state, &g).await })
        };
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(!c.is_finished() && !l.is_finished());
        drop(held);
        let _ = c.await.unwrap();
        l.await.unwrap().unwrap();
        assert!(!token_path(tmp.path(), "a").exists());
        assert_eq!(std::fs::read(marker_path(tmp.path(), "a")).unwrap(), b"1\n");
    }

    fn discovery() -> Discovery {
        Discovery {
            authorization_endpoint: "https://idp.test/authorize".parse().unwrap(),
            token_endpoint: "https://idp.test/token".parse().unwrap(),
        }
    }

    fn flow_state(state: &AppState, f: &StartedFlow) -> FlowState {
        state.oauth.status(&f.flow_id).unwrap().status
    }

    /// The logout's first cancel finds no flow; the login ahead of it in the
    /// lock's queue then registers one.
    #[tokio::test]
    async fn logout_cancels_a_flow_registered_while_it_waited() {
        let (_tmp, state) = setup();
        let (t, settings) = ticket(&state, "a").await.unwrap();
        let g = gw(&state, "a");
        let held = state.registry_writer.transaction("a").await;
        let mut reg = std::pin::pin!(register(&state, t, &settings, discovery()));
        assert!(futures::poll!(&mut reg).is_pending());
        let mut out = std::pin::pin!(logout(&state, &g));
        assert!(futures::poll!(&mut out).is_pending());
        drop(held);
        let flow = reg.await.unwrap();
        assert_eq!(flow_state(&state, &flow), FlowState::Pending);
        out.await.unwrap();
        assert_eq!(flow_state(&state, &flow), FlowState::Cancelled);
    }

    #[tokio::test]
    async fn register_refuses_a_changed_or_removed_gateway() {
        let (tmp, state) = setup();
        let (t, settings) = ticket(&state, "a").await.unwrap();
        add(tmp.path(), "a", oidc_meta("https://other.test"));
        let e = register(&state, t.clone(), &settings, discovery()).await.unwrap_err();
        assert_eq!((e.status, e.message.as_str()), (StatusCode::CONFLICT, GATEWAY_CHANGED));
        std::fs::remove_dir_all(tmp.path().join("gateways/a")).unwrap();
        let e = register(&state, t, &settings, discovery()).await.unwrap_err();
        assert_eq!((e.status, e.message.as_str()), (StatusCode::NOT_FOUND, GATEWAY_GONE));
    }

    #[tokio::test]
    async fn only_a_registered_newer_start_overtakes_an_older_one() {
        let (_tmp, state) = setup();
        let (old, settings) = ticket(&state, "a").await.unwrap();
        // A newer start that has no flow (its discovery failed or still runs).
        let (new, _) = ticket(&state, "a").await.unwrap();
        let first = register(&state, old.clone(), &settings, discovery()).await.unwrap();
        let second = register(&state, new, &settings, discovery()).await.unwrap();
        assert_eq!(flow_state(&state, &first), FlowState::Cancelled);
        let e = register(&state, old, &settings, discovery()).await.unwrap_err();
        assert_eq!((e.status, e.message.as_str()), (StatusCode::CONFLICT, oauth::CANCELLED_TEXT));
        assert_eq!(flow_state(&state, &second), FlowState::Pending);
    }

    #[tokio::test]
    async fn logout_removes_token_then_writes_marker() {
        let (tmp, state) = setup();
        std::fs::write(token_path(tmp.path(), "a"), r#"{"access_token":"fake-x"}"#).unwrap();
        logout(&state, &gw(&state, "a")).await.unwrap();
        assert!(!token_path(tmp.path(), "a").exists());
        let marker = marker_path(tmp.path(), "a");
        assert_eq!(std::fs::read(&marker).unwrap(), b"1\n");
        assert_eq!(std::fs::metadata(&marker).unwrap().permissions().mode() & 0o777, 0o600);
        logout(&state, &gw(&state, "a")).await.unwrap();
        assert_eq!(std::fs::read(&marker).unwrap(), b"1\n");

        add(tmp.path(), "m", json!({"gateway_endpoint": "https://127.0.0.1:1"}));
        let e = logout(&state, &gw(&state, "m")).await.unwrap_err();
        assert_eq!((e.status, e.message.as_str()), (StatusCode::BAD_REQUEST, NOT_OIDC));
        assert!(!marker_path(tmp.path(), "m").exists());
    }

    #[tokio::test]
    async fn annotate_sets_summaries_for_oidc_gateways_only() {
        let (tmp, state) = setup();
        add(tmp.path(), "m", json!({"gateway_endpoint": "https://127.0.0.1:1"}));
        let mut list = state.gateways.registry().list().unwrap();
        annotate_token_states(&mut list).await;
        let by = |n: &str| list.iter().find(|g| g.name == n).unwrap().oidc_token;
        assert_eq!(by("a"), Some(TokenSummary::Missing));
        assert_eq!(by("m"), None);
    }
}
