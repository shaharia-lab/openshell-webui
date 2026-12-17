//! OAuth tests against the shared fake issuer: discovery, the code exchange,
//! the flow lifecycle and the HTTP routes.

mod common;

use std::{
    collections::HashMap,
    future::Future,
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode, header},
};
use common::fake_issuer::{FAKE_ACCESS, FAKE_ID, FAKE_REFRESH, FakeIssuer, TokenMode};
use http_body_util::BodyExt;
use openshell_webui::oauth::{
    self, CallbackOutcome, Discovery, FlowError, FlowSpec, FlowState, FlowTimeouts, Flows, OAuthError, OnTokens,
    StartedFlow, Tokens,
};
use openshell_webui::{
    about::Updates,
    audit::AuditLog,
    gateway::{Gateways, Registry, registry_write::RegistryWriter},
    http::router,
    local::gateway_log::LogSource,
    state::{self, AppState, Inner},
};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::sync::watch;
use tower::ServiceExt;

fn http() -> reqwest::Client {
    oauth::__test_http_client(oauth::__TEST_HTTP_TIMEOUT)
}

async fn discovered(fake: &FakeIssuer) -> Discovery {
    oauth::discover(&http(), &fake.issuer).await.unwrap()
}

// --- discovery -------------------------------------------------------------

#[tokio::test]
async fn discovery_reads_endpoints_as_published() {
    let fake = FakeIssuer::start().await;
    let d = discovered(&fake).await;
    assert_eq!(d.authorization_endpoint.as_str(), format!("{}/authorize?fixed=1", fake.issuer));
    assert_eq!(d.token_endpoint.as_str(), format!("{}/token", fake.issuer));
    let stripped = d.without_authorization_query();
    assert_eq!(stripped.authorization_endpoint.as_str(), format!("{}/authorize", fake.issuer));
    assert_eq!(stripped.token_endpoint.as_str(), format!("{}/token", fake.issuer));
}

#[tokio::test]
async fn discovery_compares_issuers_after_trimming_slashes() {
    let fake = FakeIssuer::start().await;
    // The requested issuer has a trailing slash.
    oauth::discover(&http(), &format!("{}/", fake.issuer)).await.unwrap();
    oauth::discover(&http(), &format!("{}//", fake.issuer)).await.unwrap();
    // The published issuer has one.
    let mut doc = fake.default_discovery();
    doc["issuer"] = json!(format!("{}/", fake.issuer));
    fake.set_discovery(doc);
    oauth::discover(&http(), &fake.issuer).await.unwrap();
}

#[tokio::test]
async fn discovery_refuses_bad_issuers_and_documents() {
    let fake = FakeIssuer::start().await;
    let err = |issuer: String| async move { oauth::discover(&http(), &issuer).await.unwrap_err() };
    for bad in ["ftp://idp.example.com", "not a url", "http://idp.example.com", ""] {
        assert_eq!(err(bad.to_owned()).await, OAuthError::InvalidIssuer, "{bad:?}");
    }
    assert_eq!(err(format!("{}/notjson", fake.issuer)).await, OAuthError::InvalidResponse);
    assert_eq!(err(format!("{}/missing", fake.issuer)).await, OAuthError::HttpStatus);
    assert_eq!(err(format!("{}/redirect", fake.issuer)).await, OAuthError::HttpStatus, "a 302 is not followed");

    let mut doc = fake.default_discovery();
    doc["issuer"] = json!("https://other.example.com");
    fake.set_discovery(doc);
    assert_eq!(err(fake.issuer.clone()).await, OAuthError::IssuerMismatch);

    let mut doc = fake.default_discovery();
    doc["token_endpoint"] = json!("http://idp.example.com/token");
    fake.set_discovery(doc);
    assert_eq!(err(fake.issuer.clone()).await, OAuthError::InsecureEndpoint);

    let mut doc = fake.default_discovery();
    doc["authorization_endpoint"] = json!("http://idp.example.com/authorize");
    fake.set_discovery(doc);
    assert_eq!(err(fake.issuer.clone()).await, OAuthError::InsecureEndpoint);

    let mut doc = fake.default_discovery();
    doc.as_object_mut().unwrap().remove("token_endpoint");
    fake.set_discovery(doc);
    assert_eq!(err(fake.issuer.clone()).await, OAuthError::InvalidResponse);

    // An unreachable issuer (nothing listens on port 9 of loopback).
    assert_eq!(err("http://127.0.0.1:9".to_owned()).await, OAuthError::Unreachable);
}

// --- token exchange --------------------------------------------------------

const CODE: &str = "fake-code-not-real-1";
const VERIFIER: &str = "fake-verifier-not-real-1";
const REDIRECT: &str = "http://127.0.0.1:8787/callback";

async fn exchange(fake: &FakeIssuer, client: &reqwest::Client) -> Result<oauth::Tokens, OAuthError> {
    let d = discovered(fake).await;
    oauth::__test_exchange_code(client, &d, "webui-client", REDIRECT, CODE, VERIFIER).await
}

#[tokio::test]
async fn token_exchange_posts_the_pkce_form() {
    let fake = FakeIssuer::start().await;
    let t = exchange(&fake, &http()).await.unwrap();
    assert_eq!(t.access_token, FAKE_ACCESS);
    assert_eq!(t.refresh_token.as_deref(), Some(FAKE_REFRESH));
    assert_eq!(t.id_token.as_deref(), Some(FAKE_ID));
    assert_eq!(t.expires_in, Some(300));
    assert_eq!(t.token_type.as_deref(), Some("Bearer"));
    let reqs = fake.token_requests();
    assert_eq!(reqs.len(), 1);
    let mut keys: Vec<_> = reqs[0].keys().cloned().collect();
    keys.sort();
    assert_eq!(keys, ["client_id", "code", "code_verifier", "grant_type", "redirect_uri"]);
    assert_eq!(reqs[0]["grant_type"], "authorization_code");
    assert_eq!(reqs[0]["code"], CODE);
    assert_eq!(reqs[0]["code_verifier"], VERIFIER);
    assert_eq!(reqs[0]["redirect_uri"], REDIRECT);
    assert_eq!(reqs[0]["client_id"], "webui-client");
}

#[tokio::test]
async fn token_exchange_failures_map_to_fixed_texts() {
    let fake = FakeIssuer::start().await;
    for (mode, want) in [
        (TokenMode::Status500, OAuthError::HttpStatus),
        (TokenMode::EchoCodeError, OAuthError::HttpStatus),
        (TokenMode::NotJson, OAuthError::InvalidResponse),
        (TokenMode::Huge, OAuthError::InvalidResponse),
        (TokenMode::NoAccessToken, OAuthError::NoAccessToken),
    ] {
        fake.set_mode(mode);
        let e = exchange(&fake, &http()).await.unwrap_err();
        assert_eq!(e, want, "{mode:?}");
        assert!(!e.text().contains(CODE) && !e.to_string().contains(CODE));
    }
    fake.set_mode(TokenMode::Slow(Duration::from_secs(2)));
    let short = oauth::__test_http_client(Duration::from_millis(200));
    assert_eq!(exchange(&fake, &short).await.unwrap_err(), OAuthError::Timeout);

    fake.set_mode(TokenMode::Minimal);
    let t = exchange(&fake, &http()).await.unwrap();
    assert_eq!((t.access_token.as_str(), t.refresh_token, t.expires_in), (FAKE_ACCESS, None, None));
    fake.set_mode(TokenMode::MissingRefresh);
    assert_eq!(exchange(&fake, &http()).await.unwrap().refresh_token, None);
    fake.set_mode(TokenMode::BlankRefresh);
    assert_eq!(exchange(&fake, &http()).await.unwrap().refresh_token.as_deref(), Some(""));
}

// --- flow lifecycle --------------------------------------------------------

const REDIRECT_URI: &str = "http://127.0.0.1:8787/callback";

/// What the hooks of one flow saw.
#[derive(Clone, Default)]
struct Calls {
    tokens: Arc<Mutex<Vec<String>>>,
    failures: Arc<Mutex<Vec<&'static str>>>,
}

impl Calls {
    fn tokens(&self) -> Vec<String> {
        self.tokens.lock().unwrap().clone()
    }
    fn failures(&self) -> Vec<&'static str> {
        self.failures.lock().unwrap().clone()
    }
}

/// A completion handler that records the access token, then runs `then`.
fn on_tokens_then<F, Fut>(calls: &Calls, then: F) -> OnTokens
where
    F: FnOnce() -> Fut + Send + 'static,
    Fut: Future<Output = Result<(), FlowError>> + Send + 'static,
{
    let seen = calls.tokens.clone();
    Box::new(move |t: Tokens| {
        seen.lock().unwrap().push(t.access_token.clone());
        Box::pin(then())
    })
}

fn spec(d: &Discovery, key: Option<&str>, calls: &Calls, on_tokens: OnTokens) -> FlowSpec {
    let failures = calls.failures.clone();
    FlowSpec {
        discovery: d.clone(),
        client_id: "webui-client".into(),
        scopes: vec!["openid".into()],
        extra_params: vec![],
        key: key.map(str::to_owned),
        on_tokens,
        on_failure: Some(Box::new(move |text| failures.lock().unwrap().push(text))),
    }
}

fn ok_spec(d: &Discovery, calls: &Calls) -> FlowSpec {
    spec(d, None, calls, on_tokens_then(calls, || async { Ok(()) }))
}

/// A handler that waits until `gate` turns true.
fn gated(calls: &Calls, gate: &watch::Receiver<bool>) -> OnTokens {
    let mut gate = gate.clone();
    on_tokens_then(calls, move || async move {
        let _ = gate.wait_for(|open| *open).await;
        Ok(())
    })
}

fn flows(t: FlowTimeouts) -> Flows {
    Flows::with_timeouts(Some(REDIRECT_URI.into()), t)
}

fn quick() -> FlowTimeouts {
    FlowTimeouts {
        authorization: Duration::from_secs(120),
        http: Duration::from_secs(5),
        completion: Duration::from_secs(5),
        retention: Duration::from_secs(60),
    }
}

fn query(url: &str) -> HashMap<String, String> {
    url::Url::parse(url).unwrap().query_pairs().into_owned().collect()
}

fn state_of(started: &StartedFlow) -> String {
    query(&started.authorize_url)["state"].clone()
}

fn params(state: &str, code: &str) -> Vec<(String, String)> {
    vec![("state".into(), state.into()), ("code".into(), code.into())]
}

fn status(f: &Flows, id: &str) -> FlowState {
    f.status(id).expect("flow known").status
}

async fn wait_for_status(f: &Flows, id: &str, want: FlowState) {
    for _ in 0..200 {
        if status(f, id) == want {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("flow never reached {want:?}; is {:?}", status(f, id));
}

#[tokio::test]
async fn callback_exchanges_the_code_and_runs_on_tokens_once() {
    let fake = FakeIssuer::start().await;
    let d = discovered(&fake).await;
    let f = flows(quick());
    let calls = Calls::default();
    let started = f.start(ok_spec(&d, &calls)).unwrap();
    let q = query(&started.authorize_url);
    assert_eq!(status(&f, &started.flow_id), FlowState::Pending);
    assert_eq!(f.callback(&params(&q["state"], "fake-code-1")).await, CallbackOutcome::Succeeded);
    assert_eq!(calls.tokens(), [FAKE_ACCESS]);
    assert!(calls.failures().is_empty());
    let reqs = fake.token_requests();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0]["code"], "fake-code-1");
    assert_eq!(reqs[0]["redirect_uri"], REDIRECT_URI);
    assert_eq!(
        oauth::__test_challenge_for(&reqs[0]["code_verifier"]),
        q["code_challenge"],
        "verifier hashes to the challenge"
    );
    let st = f.status(&started.flow_id).unwrap();
    assert_eq!((st.status, st.error), (FlowState::Succeeded, None));
}

#[tokio::test]
async fn callback_is_single_use() {
    let fake = FakeIssuer::start().await;
    let d = discovered(&fake).await;
    let f = flows(quick());
    let calls = Calls::default();
    let started = f.start(ok_spec(&d, &calls)).unwrap();
    let s = state_of(&started);
    assert_eq!(f.callback(&params(&s, "fake-code-1")).await, CallbackOutcome::Succeeded);
    assert_eq!(f.callback(&params(&s, "fake-code-1")).await, CallbackOutcome::Unknown);
    assert_eq!(fake.token_requests().len(), 1);
    assert_eq!(calls.tokens().len(), 1);
}

#[tokio::test]
async fn completion_cannot_run_twice() {
    let fake = FakeIssuer::start().await;
    let d = discovered(&fake).await;
    let f = flows(quick());
    let calls = Calls::default();
    let s = state_of(&f.start(ok_spec(&d, &calls)).unwrap());
    let p = params(&s, "fake-code-1");
    let (a, b) = tokio::join!(f.callback(&p), f.callback(&p));
    let mut outcomes = [a, b];
    outcomes.sort_by_key(|o| format!("{o:?}"));
    assert_eq!(outcomes, [CallbackOutcome::Succeeded, CallbackOutcome::Unknown]);
    assert_eq!(fake.token_requests().len(), 1);
    assert_eq!(calls.tokens().len(), 1);
}

#[tokio::test]
async fn a_callback_just_before_expiry_completes() {
    let fake = FakeIssuer::start().await;
    fake.set_mode(TokenMode::Slow(Duration::from_millis(400)));
    let d = discovered(&fake).await;
    let f = flows(FlowTimeouts { authorization: Duration::from_millis(500), ..quick() });
    let calls = Calls::default();
    let started = f.start(ok_spec(&d, &calls)).unwrap();
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(f.callback(&params(&state_of(&started), "fake-code-1")).await, CallbackOutcome::Succeeded);
    tokio::time::sleep(Duration::from_millis(200)).await; // about 1 s after the start
    assert_eq!(status(&f, &started.flow_id), FlowState::Succeeded, "never expired");
    assert!(calls.failures().is_empty());
}

#[tokio::test]
async fn a_slow_completion_is_never_reported_expired() {
    let fake = FakeIssuer::start().await;
    let d = discovered(&fake).await;
    let f = flows(FlowTimeouts { authorization: Duration::from_millis(300), ..quick() });
    let calls = Calls::default();
    let slow = on_tokens_then(&calls, || async {
        tokio::time::sleep(Duration::from_millis(600)).await;
        Ok(())
    });
    let started = f.start(spec(&d, None, &calls, slow)).unwrap();
    let f2 = f.clone();
    let s = state_of(&started);
    let cb = tokio::spawn(async move { f2.callback(&params(&s, "fake-code-1")).await });
    wait_for_status(&f, &started.flow_id, FlowState::Completing).await;
    for _ in 0..4 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(status(&f, &started.flow_id), FlowState::Completing);
    }
    assert_eq!(cb.await.unwrap(), CallbackOutcome::Succeeded);
    assert_eq!(status(&f, &started.flow_id), FlowState::Succeeded);
    assert!(calls.failures().is_empty());
}

#[tokio::test]
async fn eight_completing_flows_block_a_ninth_start() {
    let fake = FakeIssuer::start().await;
    let d = discovered(&fake).await;
    let f = flows(quick());
    let calls = Calls::default();
    let (open, gate) = watch::channel(false);
    let mut ids = Vec::new();
    let mut callbacks = Vec::new();
    for _ in 0..oauth::MAX_ACTIVE {
        let started = f.start(spec(&d, None, &calls, gated(&calls, &gate))).unwrap();
        let f2 = f.clone();
        let s = state_of(&started);
        callbacks.push(tokio::spawn(async move { f2.callback(&params(&s, "fake-code-1")).await }));
        ids.push(started.flow_id);
    }
    for id in &ids {
        wait_for_status(&f, id, FlowState::Completing).await;
    }
    let e = f.start(ok_spec(&d, &calls)).unwrap_err();
    assert_eq!(e.status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(e.message, "too many sign-ins in progress; finish one or wait two minutes");
    open.send(true).unwrap();
    for cb in callbacks {
        assert_eq!(cb.await.unwrap(), CallbackOutcome::Succeeded);
    }
    f.start(ok_spec(&d, &calls)).unwrap();
}

#[tokio::test]
async fn the_completion_deadline_fails_the_flow() {
    let fake = FakeIssuer::start().await;
    let d = discovered(&fake).await;
    let f = flows(FlowTimeouts { completion: Duration::from_millis(200), ..quick() });
    let calls = Calls::default();
    let never = on_tokens_then(&calls, std::future::pending::<Result<(), FlowError>>);
    let started = f.start(spec(&d, None, &calls, never)).unwrap();
    assert_eq!(f.callback(&params(&state_of(&started), "fake-code-1")).await, CallbackOutcome::Failed);
    let st = f.status(&started.flow_id).unwrap();
    assert_eq!(st.status, FlowState::Failed);
    assert_eq!(st.error.as_deref(), Some(oauth::COMPLETION_TIMEOUT_TEXT));
    assert_eq!(calls.failures(), [oauth::COMPLETION_TIMEOUT_TEXT]);
}

#[tokio::test]
async fn a_new_start_is_refused_while_the_key_is_completing() {
    let fake = FakeIssuer::start().await;
    let d = discovered(&fake).await;
    let f = flows(quick());
    let calls = Calls::default();
    let (open, gate) = watch::channel(false);
    let started = f.start(spec(&d, Some("gateway-login:gw-1"), &calls, gated(&calls, &gate))).unwrap();
    let f2 = f.clone();
    let s = state_of(&started);
    let cb = tokio::spawn(async move { f2.callback(&params(&s, "fake-code-1")).await });
    wait_for_status(&f, &started.flow_id, FlowState::Completing).await;
    let e = f.start(spec(&d, Some("gateway-login:gw-1"), &calls, on_tokens_then(&calls, || async { Ok(()) })));
    let e = e.unwrap_err();
    assert_eq!(e.status, StatusCode::CONFLICT);
    assert_eq!(e.message, "a sign-in for this is already completing; wait for it to finish");
    // Another key is not affected.
    f.start(spec(&d, Some("gateway-login:gw-2"), &calls, on_tokens_then(&calls, || async { Ok(()) }))).unwrap();
    open.send(true).unwrap();
    assert_eq!(cb.await.unwrap(), CallbackOutcome::Succeeded);
    f.start(spec(&d, Some("gateway-login:gw-1"), &calls, on_tokens_then(&calls, || async { Ok(()) }))).unwrap();
}

#[tokio::test]
async fn cancel_key_marks_a_completing_flow_cancelled() {
    let fake = FakeIssuer::start().await;
    let d = discovered(&fake).await;
    let f = flows(quick());
    let calls = Calls::default();
    let (open, gate) = watch::channel(false);
    let started = f.start(spec(&d, Some("gateway-login:gw-1"), &calls, gated(&calls, &gate))).unwrap();
    let f2 = f.clone();
    let s = state_of(&started);
    let cb = tokio::spawn(async move { f2.callback(&params(&s, "fake-code-1")).await });
    wait_for_status(&f, &started.flow_id, FlowState::Completing).await;
    f.cancel_key("gateway-login:gw-1");
    assert_eq!(status(&f, &started.flow_id), FlowState::Completing, "still running");
    open.send(true).unwrap();
    assert_eq!(cb.await.unwrap(), CallbackOutcome::Cancelled);
    let st = f.status(&started.flow_id).unwrap();
    assert_eq!((st.status, st.error), (FlowState::Cancelled, None));
    assert!(calls.failures().is_empty(), "on_tokens ran to completion");
}

#[tokio::test]
async fn a_failed_exchange_calls_on_failure_with_the_fixed_text() {
    let fake = FakeIssuer::start().await;
    fake.set_mode(TokenMode::EchoCodeError);
    let d = discovered(&fake).await;
    let f = flows(quick());
    let calls = Calls::default();
    let started = f.start(ok_spec(&d, &calls)).unwrap();
    assert_eq!(f.callback(&params(&state_of(&started), "fake-code-1")).await, CallbackOutcome::Failed);
    let st = f.status(&started.flow_id).unwrap();
    assert_eq!(st.status, FlowState::Failed);
    assert_eq!(st.error.as_deref(), Some(OAuthError::HttpStatus.text()));
    assert_eq!(calls.failures(), [OAuthError::HttpStatus.text()]);
    assert!(calls.tokens().is_empty());
}

#[tokio::test]
async fn a_failing_handler_fails_the_flow_without_on_failure() {
    let fake = FakeIssuer::start().await;
    let d = discovered(&fake).await;
    let f = flows(quick());
    let calls = Calls::default();
    let failing = on_tokens_then(&calls, || async { Err(FlowError("fake handler failure")) });
    let started = f.start(spec(&d, None, &calls, failing)).unwrap();
    assert_eq!(f.callback(&params(&state_of(&started), "fake-code-1")).await, CallbackOutcome::Failed);
    let st = f.status(&started.flow_id).unwrap();
    assert_eq!((st.status, st.error.as_deref()), (FlowState::Failed, Some("fake handler failure")));
    assert!(calls.failures().is_empty());
}

#[tokio::test]
async fn a_dropped_callback_request_still_finishes_the_flow() {
    let fake = FakeIssuer::start().await;
    fake.set_mode(TokenMode::Slow(Duration::from_millis(200)));
    let d = discovered(&fake).await;
    let f = flows(quick());
    let calls = Calls::default();
    let started = f.start(ok_spec(&d, &calls)).unwrap();
    let f2 = f.clone();
    let s = state_of(&started);
    let cb = tokio::spawn(async move { f2.callback(&params(&s, "fake-code-1")).await });
    tokio::time::sleep(Duration::from_millis(50)).await;
    cb.abort();
    wait_for_status(&f, &started.flow_id, FlowState::Succeeded).await;
    assert_eq!(calls.tokens(), [FAKE_ACCESS]);
}

// --- HTTP routes -----------------------------------------------------------

const HOST: &str = "127.0.0.1:8787";
const OK_PAGE: &str = "Authorization complete. You can close this tab.";
const UNKNOWN_PAGE: &str =
    "This sign-in is unknown, already used, cancelled or expired. Start again from the OpenShell WebUI.";
const FAILED_PAGE: &str = "Authorization failed. Return to the OpenShell WebUI for details.";
const CANCELLED_PAGE: &str = "This sign-in was cancelled in the OpenShell WebUI.";

struct Web {
    app: Router,
    state: AppState,
    dir: TempDir,
}

fn web(t: FlowTimeouts) -> Web {
    let dir = tempfile::tempdir().unwrap();
    let state = AppState::new(Inner {
        gateways: Gateways::new(Registry::new(dir.path()), Duration::from_secs(5)),
        audit: AuditLog::new(dir.path().join("audit.jsonl")),
        docker: None,
        gateway_logs: LogSource::Files(dir.path().join("logs")),
        read_only: false,
        csrf_token: "test-csrf-token".into(),
        allowed_hosts: state::allowed_hosts(HOST.parse().unwrap(), &[]),
        write_timeout: Duration::from_secs(5),
        updates: Updates::new(None),
        oauth: flows(t),
        registry_writer: RegistryWriter::new(dir.path().to_path_buf()),
        local_tls_dirs: vec![dir.path().join("local-tls")],
    });
    Web { app: router(state.clone()), state, dir }
}

struct Page {
    status: StatusCode,
    headers: axum::http::HeaderMap,
    body: String,
}

async fn fetch(app: &Router, req: Request<Body>) -> Page {
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let headers = res.headers().clone();
    let body = String::from_utf8(res.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap();
    Page { status, headers, body }
}

fn get_req(path: &str) -> Request<Body> {
    Request::get(path).header("host", HOST).body(Body::empty()).unwrap()
}

/// A top-level navigation from the identity provider's site.
fn cross_site(path: &str) -> Request<Body> {
    Request::get(path).header("host", HOST).header("sec-fetch-site", "cross-site").body(Body::empty()).unwrap()
}

fn callback_path(state: &str, code: &str) -> String {
    format!("/callback?state={state}&code={code}")
}

async fn flow_json(w: &Web, id: &str) -> (StatusCode, Value) {
    let page = fetch(&w.app, get_req(&format!("/api/oauth/flows/{id}"))).await;
    (page.status, serde_json::from_str(&page.body).unwrap_or(Value::Null))
}

#[tokio::test]
async fn a_successful_callback_renders_the_static_page() {
    let fake = FakeIssuer::start().await;
    let d = discovered(&fake).await;
    let w = web(quick());
    let calls = Calls::default();
    let started = w.state.oauth.start(ok_spec(&d, &calls)).unwrap();
    let page = fetch(&w.app, cross_site(&callback_path(&state_of(&started), "fake-code-1"))).await;
    assert_eq!(page.status, StatusCode::OK);
    assert!(page.body.contains(OK_PAGE), "{}", page.body);
    assert!(!page.body.to_lowercase().contains("<script"));
    assert_eq!(page.headers[header::CONTENT_TYPE], "text/html; charset=utf-8");
    assert!(page.headers[header::CONTENT_SECURITY_POLICY].to_str().unwrap().contains("script-src 'self'"));
    assert_eq!(page.headers[header::REFERRER_POLICY], "no-referrer");
    assert_eq!(page.headers[header::CACHE_CONTROL], "no-store");
    assert_eq!(flow_json(&w, &started.flow_id).await, (StatusCode::OK, json!({"status": "succeeded"})));
    assert_eq!(calls.tokens(), [FAKE_ACCESS]);
}

#[tokio::test]
async fn a_replayed_callback_is_refused_and_exchanges_once() {
    let fake = FakeIssuer::start().await;
    let d = discovered(&fake).await;
    let w = web(quick());
    let calls = Calls::default();
    let started = w.state.oauth.start(ok_spec(&d, &calls)).unwrap();
    let path = callback_path(&state_of(&started), "fake-code-1");
    assert_eq!(fetch(&w.app, cross_site(&path)).await.status, StatusCode::OK);
    let again = fetch(&w.app, cross_site(&path)).await;
    assert_eq!(again.status, StatusCode::FORBIDDEN);
    assert!(again.body.contains(UNKNOWN_PAGE));
    assert_eq!(fake.token_requests().len(), 1);
    assert_eq!(calls.tokens().len(), 1);
}

#[tokio::test]
async fn unknown_and_expired_states_get_the_403_page() {
    let fake = FakeIssuer::start().await;
    let d = discovered(&fake).await;
    let w = web(FlowTimeouts { authorization: Duration::from_millis(100), ..quick() });
    for path in ["/callback", "/callback?code=fake-code-1", "/callback?state=fake-unknown-state&code=fake-code-1"] {
        let page = fetch(&w.app, cross_site(path)).await;
        assert_eq!(page.status, StatusCode::FORBIDDEN, "{path}");
        assert!(page.body.contains(UNKNOWN_PAGE));
    }
    let calls = Calls::default();
    let started = w.state.oauth.start(ok_spec(&d, &calls)).unwrap();
    tokio::time::sleep(Duration::from_millis(150)).await;
    let page = fetch(&w.app, cross_site(&callback_path(&state_of(&started), "fake-code-1"))).await;
    assert_eq!(page.status, StatusCode::FORBIDDEN);
    assert_eq!(flow_json(&w, &started.flow_id).await.1, json!({"status": "expired"}));
    assert!(fake.token_requests().is_empty());
    assert_eq!(calls.failures(), [oauth::EXPIRED_TEXT]);
}

#[tokio::test]
async fn a_cancelled_flow_gets_the_cancelled_page_or_403() {
    let fake = FakeIssuer::start().await;
    let d = discovered(&fake).await;
    let w = web(quick());
    let calls = Calls::default();
    // Cancelled while pending: the state is gone.
    let pending =
        w.state.oauth.start(spec(&d, Some("gateway-login:gw-1"), &calls, gated(&calls, &watch::channel(true).1)));
    let pending = pending.unwrap();
    w.state.oauth.cancel_key("gateway-login:gw-1");
    let page = fetch(&w.app, cross_site(&callback_path(&state_of(&pending), "fake-code-1"))).await;
    assert_eq!(page.status, StatusCode::FORBIDDEN);
    assert_eq!(flow_json(&w, &pending.flow_id).await.1, json!({"status": "cancelled"}));

    // Cancelled while completing: the callback reports it.
    let (open, gate) = watch::channel(false);
    let started = w.state.oauth.start(spec(&d, Some("gateway-login:gw-1"), &calls, gated(&calls, &gate))).unwrap();
    let app = w.app.clone();
    let path = callback_path(&state_of(&started), "fake-code-1");
    let cb = tokio::spawn(async move { fetch(&app, cross_site(&path)).await });
    wait_for_status(&w.state.oauth, &started.flow_id, FlowState::Completing).await;
    w.state.oauth.cancel_key("gateway-login:gw-1");
    open.send(true).unwrap();
    let page = cb.await.unwrap();
    assert_eq!(page.status, StatusCode::CONFLICT);
    assert!(page.body.contains(CANCELLED_PAGE));
    assert_eq!(flow_json(&w, &started.flow_id).await.1, json!({"status": "cancelled"}));
}

#[tokio::test]
async fn idp_errors_fail_the_flow_without_echoing_input() {
    let fake = FakeIssuer::start().await;
    let d = discovered(&fake).await;
    let w = web(quick());
    let calls = Calls::default();
    let started = w.state.oauth.start(ok_spec(&d, &calls)).unwrap();
    let path =
        format!("/callback?state={}&error=%3Cscript%3E&error_description=fake-private-detail", state_of(&started));
    let page = fetch(&w.app, cross_site(&path)).await;
    assert_eq!(page.status, StatusCode::BAD_REQUEST);
    assert!(page.body.contains(FAILED_PAGE));
    for leak in ["<script>", "%3Cscript", "fake-private-detail"] {
        assert!(!page.body.contains(leak), "{leak}");
    }
    let (_, flow) = flow_json(&w, &started.flow_id).await;
    assert_eq!(flow, json!({"status": "failed", "error": oauth::IDP_REJECTED}));
    assert!(fake.token_requests().is_empty());

    let started = w.state.oauth.start(ok_spec(&d, &calls)).unwrap();
    let path = format!("/callback?state={}&error=access_denied", state_of(&started));
    assert_eq!(fetch(&w.app, cross_site(&path)).await.status, StatusCode::BAD_REQUEST);
    assert_eq!(flow_json(&w, &started.flow_id).await.1["error"], format!("{}: access_denied", oauth::IDP_REJECTED));
}

#[tokio::test]
async fn token_endpoint_failures_never_leak_the_code() {
    let fake = FakeIssuer::start().await;
    let d = discovered(&fake).await;
    let w = web(FlowTimeouts { http: Duration::from_millis(200), ..quick() });
    let calls = Calls::default();
    for mode in
        [TokenMode::EchoCodeError, TokenMode::Status500, TokenMode::NotJson, TokenMode::Slow(Duration::from_secs(1))]
    {
        fake.set_mode(mode);
        let started = w.state.oauth.start(ok_spec(&d, &calls)).unwrap();
        let state = state_of(&started);
        let code = format!("fake-code-leak-{}", fake.token_requests().len());
        let page = fetch(&w.app, cross_site(&callback_path(&state, &code))).await;
        assert_eq!(page.status, StatusCode::BAD_REQUEST, "{mode:?}");
        let (_, flow) = flow_json(&w, &started.flow_id).await;
        let flow = flow.to_string();
        let verifier = fake.token_requests().last().unwrap()["code_verifier"].clone();
        for secret in [code.as_str(), state.as_str(), verifier.as_str(), FAKE_ACCESS, FAKE_REFRESH, FAKE_ID] {
            assert!(!page.body.contains(secret), "{mode:?} page leaks");
            assert!(!flow.contains(secret), "{mode:?} flow JSON leaks");
        }
    }
    assert!(calls.tokens().is_empty());
}

#[tokio::test]
async fn a_foreign_host_callback_is_refused_and_keeps_the_flow() {
    let fake = FakeIssuer::start().await;
    let d = discovered(&fake).await;
    let w = web(quick());
    let calls = Calls::default();
    let started = w.state.oauth.start(ok_spec(&d, &calls)).unwrap();
    let path = callback_path(&state_of(&started), "fake-code-1");
    let foreign = Request::get(&path).header("host", "evil.example.com").body(Body::empty()).unwrap();
    assert_eq!(fetch(&w.app, foreign).await.status, StatusCode::MISDIRECTED_REQUEST);
    assert_eq!(flow_json(&w, &started.flow_id).await.1, json!({"status": "pending"}));
    assert!(fake.token_requests().is_empty());
    assert_eq!(fetch(&w.app, cross_site(&path)).await.status, StatusCode::OK);
}

#[tokio::test]
async fn head_callback_does_not_consume_the_state() {
    let fake = FakeIssuer::start().await;
    let d = discovered(&fake).await;
    let w = web(quick());
    let calls = Calls::default();
    let started = w.state.oauth.start(ok_spec(&d, &calls)).unwrap();
    let path = callback_path(&state_of(&started), "fake-code-1");
    let head = Request::head(&path).header("host", HOST).body(Body::empty()).unwrap();
    assert_eq!(fetch(&w.app, head).await.status, StatusCode::OK);
    assert_eq!(flow_json(&w, &started.flow_id).await.1, json!({"status": "pending"}));
    assert!(fake.token_requests().is_empty());
    assert_eq!(fetch(&w.app, cross_site(&path)).await.status, StatusCode::OK);
}

#[tokio::test]
async fn flow_status_reports_completing_and_404s_unknown_ids() {
    let fake = FakeIssuer::start().await;
    let d = discovered(&fake).await;
    let w = web(quick());
    let calls = Calls::default();
    let (open, gate) = watch::channel(false);
    let started = w.state.oauth.start(spec(&d, None, &calls, gated(&calls, &gate))).unwrap();
    assert_eq!(flow_json(&w, &started.flow_id).await, (StatusCode::OK, json!({"status": "pending"})));
    let app = w.app.clone();
    let path = callback_path(&state_of(&started), "fake-code-1");
    let cb = tokio::spawn(async move { fetch(&app, cross_site(&path)).await });
    wait_for_status(&w.state.oauth, &started.flow_id, FlowState::Completing).await;
    assert_eq!(flow_json(&w, &started.flow_id).await, (StatusCode::OK, json!({"status": "completing"})));
    let cross = fetch(&w.app, cross_site(&format!("/api/oauth/flows/{}", started.flow_id))).await;
    assert_eq!(cross.status, StatusCode::FORBIDDEN);
    for id in ["x".to_owned(), "0".repeat(64), started.flow_id.to_uppercase(), state_of(&started)] {
        assert_eq!(flow_json(&w, &id).await, (StatusCode::NOT_FOUND, json!({"error": "unknown sign-in"})), "{id}");
    }
    open.send(true).unwrap();
    assert_eq!(cb.await.unwrap().status, StatusCode::OK);
    let _ = &w.dir;
}

/// Collects everything the fmt subscriber writes.
#[derive(Clone, Default)]
struct LogBuf(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for LogBuf {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for LogBuf {
    type Writer = LogBuf;
    fn make_writer(&'a self) -> LogBuf {
        self.clone()
    }
}

#[tokio::test(flavor = "current_thread")]
async fn no_secret_reaches_logs_or_audit() {
    let logs = LogBuf::default();
    let subscriber = tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::new("openshell_webui=trace,tower_http=trace"))
        .with_writer(logs.clone())
        .with_ansi(false)
        .finish();
    // Global, not thread-scoped: with other tests running on other threads, a
    // scoped subscriber can miss callsites whose interest was cached without it.
    // Other tests' lines land in the buffer too, which only widens the check.
    tracing::subscriber::set_global_default(subscriber).expect("the only test that installs a subscriber");

    let fake = FakeIssuer::start().await;
    let d = discovered(&fake).await;
    let w = web(quick());
    let calls = Calls::default();
    let mut secrets = Vec::new();
    for (mode, code) in [(TokenMode::Ok, "fake-code-log-ok"), (TokenMode::EchoCodeError, "fake-code-log-echo")] {
        fake.set_mode(mode);
        let started = w.state.oauth.start(ok_spec(&d, &calls)).unwrap();
        let state = state_of(&started);
        fetch(&w.app, cross_site(&callback_path(&state, code))).await;
        flow_json(&w, &started.flow_id).await;
        secrets.push(code.to_owned());
        secrets.push(state);
        secrets.push(fake.token_requests().last().unwrap()["code_verifier"].clone());
    }
    secrets.push(FAKE_ACCESS.to_owned());
    secrets.push(FAKE_REFRESH.to_owned());
    let logs = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
    assert!(logs.contains("/callback"), "request logs are on: {logs}");
    let audit = std::fs::read_to_string(w.dir.path().join("audit.jsonl")).unwrap_or_default();
    for s in &secrets {
        assert!(!logs.contains(s.as_str()), "log leaks {s}");
        assert!(!audit.contains(s.as_str()), "audit leaks {s}");
    }
}

// --- final review fixes ----------------------------------------------------

#[tokio::test]
async fn a_panicking_handler_fails_the_flow_and_frees_its_key() {
    let fake = FakeIssuer::start().await;
    let d = discovered(&fake).await;
    let f = flows(quick());
    let sync_panic: OnTokens = Box::new(|_t: Tokens| panic!("fake synchronous handler panic"));
    let async_panic: OnTokens = Box::new(|_t: Tokens| Box::pin(async { panic!("fake async handler panic") }));
    for on_tokens in [sync_panic, async_panic] {
        let calls = Calls::default();
        let started = f.start(spec(&d, Some("gateway-login:gw-1"), &calls, on_tokens)).unwrap();
        assert_eq!(f.callback(&params(&state_of(&started), "fake-code-1")).await, CallbackOutcome::Failed);
        let st = f.status(&started.flow_id).unwrap();
        assert_eq!((st.status, st.error.as_deref()), (FlowState::Failed, Some(oauth::COMPLETION_FAILED_TEXT)));
        assert_eq!(calls.failures(), [oauth::COMPLETION_FAILED_TEXT]);
    }
    // The key is free again.
    let calls = Calls::default();
    f.start(spec(&d, Some("gateway-login:gw-1"), &calls, on_tokens_then(&calls, || async { Ok(()) }))).unwrap();
}

#[tokio::test]
async fn on_tokens_sees_a_cancel_that_lands_during_completion() {
    let fake = FakeIssuer::start().await;
    let d = discovered(&fake).await;
    let f = flows(quick());
    let calls = Calls::default();
    let (open, gate) = watch::channel(false);
    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen2 = seen.clone();
    let mut gate2 = gate.clone();
    let handler = on_tokens_then(&calls, move || async move {
        seen2.lock().unwrap().push(oauth::flow_cancelled());
        let _ = gate2.wait_for(|o| *o).await;
        // A feature re-checks inside its transaction, just before committing.
        seen2.lock().unwrap().push(oauth::flow_cancelled());
        Ok(())
    });
    let started = f.start(spec(&d, Some("gateway-login:gw-1"), &calls, handler)).unwrap();
    let f2 = f.clone();
    let s = state_of(&started);
    let cb = tokio::spawn(async move { f2.callback(&params(&s, "fake-code-1")).await });
    wait_for_status(&f, &started.flow_id, FlowState::Completing).await;
    f.cancel_key("gateway-login:gw-1");
    open.send(true).unwrap();
    assert_eq!(cb.await.unwrap(), CallbackOutcome::Cancelled);
    assert_eq!(*seen.lock().unwrap(), [false, true]);
    assert!(!oauth::flow_cancelled(), "false outside a completion handler");
}
