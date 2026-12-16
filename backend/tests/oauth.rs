//! OAuth tests against the shared fake issuer: discovery, the code exchange,
//! the flow lifecycle and the HTTP routes.

mod common;

use std::{
    collections::HashMap,
    future::Future,
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::http::StatusCode;
use common::fake_issuer::{FAKE_ACCESS, FAKE_ID, FAKE_REFRESH, FakeIssuer, TokenMode};
use openshell_webui::oauth::{
    self, CallbackOutcome, Discovery, FlowError, FlowSpec, FlowState, FlowTimeouts, Flows, OAuthError, OnTokens,
    StartedFlow, Tokens,
};
use serde_json::json;
use tokio::sync::watch;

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
