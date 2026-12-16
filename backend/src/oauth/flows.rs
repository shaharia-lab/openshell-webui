//! The in-memory flow store and each flow's lifecycle:
//! `Pending → Exchanging → Completing → Succeeded | Failed` and
//! `Pending → Expired | Cancelled`.
//!
//! - The authorization deadline applies to `Pending` only; a callback that
//!   arrives in time is never expired afterwards. The exchange has the HTTP
//!   timeout and `on_tokens` the completion deadline.
//! - Every non-terminal flow counts toward [`MAX_ACTIVE`]; at most one
//!   non-terminal flow exists per key.
//! - Completion runs at most once: the callback removes `state` from the
//!   store before anything else happens.
//! - `on_failure` fires exactly once when a flow ends without `on_tokens`
//!   running to completion. Hooks never run under the store lock.
//! - Terminal flows are kept for polling for the retention time.

use std::{
    collections::HashMap,
    panic::AssertUnwindSafe,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use axum::http::StatusCode;
use futures::FutureExt;
use serde::Serialize;
use tokio::time::Instant;

use super::{
    Discovery, FlowError, OnFailure, OnTokens, pkce,
    token::{authorize_url, exchange_code, http_client},
};
use crate::{error::ApiError, state::random_token};

/// Most non-terminal flows at once.
pub const MAX_ACTIVE: usize = 8;
/// How often the background sweep expires flows nobody polls.
pub const SWEEP_EVERY: Duration = Duration::from_secs(5);

pub const NO_REDIRECT_TEXT: &str = "browser sign-in needs the WebUI to listen on 127.0.0.1";
pub const LIMIT_TEXT: &str = "too many sign-ins in progress; finish one or wait two minutes";
pub const KEY_BUSY_TEXT: &str = "a sign-in for this is already completing; wait for it to finish";
/// Shown with `": {code}"` only for a code in [`REGISTERED_IDP_ERRORS`].
pub const IDP_REJECTED: &str = "the identity provider rejected the authorization";
pub const NO_CODE: &str = "the identity provider returned no authorization code";
pub const EXPIRED_TEXT: &str = "the sign-in expired";
pub const CANCELLED_TEXT: &str = "the sign-in was cancelled";
pub const COMPLETION_TIMEOUT_TEXT: &str = "the sign-in could not be completed in time";
/// When the feature's completion handler panics.
pub const COMPLETION_FAILED_TEXT: &str = "the sign-in could not be completed";

tokio::task_local! {
    static CANCELLED: Arc<AtomicBool>;
}

/// Inside a flow's `on_tokens`: true once the flow was cancelled
/// (`cancel_key`) while completing. A feature checks it inside its registry
/// transaction, right before committing, so a logout that lands during a
/// login is not undone. False outside a completion handler.
pub fn flow_cancelled() -> bool {
    CANCELLED.try_with(|c| c.load(Ordering::SeqCst)).unwrap_or(false)
}

/// The `error=` codes shown to the user: RFC 6749 §4.1.2.1 and OIDC Core §3.1.2.6.
pub const REGISTERED_IDP_ERRORS: [&str; 16] = [
    "invalid_request",
    "unauthorized_client",
    "access_denied",
    "unsupported_response_type",
    "invalid_scope",
    "server_error",
    "temporarily_unavailable",
    "interaction_required",
    "login_required",
    "account_selection_required",
    "consent_required",
    "invalid_request_uri",
    "invalid_request_object",
    "request_not_supported",
    "request_uri_not_supported",
    "registration_not_supported",
];

/// What a feature supplies to start a flow.
pub struct FlowSpec {
    pub discovery: Discovery,
    pub client_id: String,
    pub scopes: Vec<String>,
    /// Appended after the standard parameters; reserved names are refused.
    pub extra_params: Vec<(String, String)>,
    /// At most one non-terminal flow per key; see [`Flows::start`].
    pub key: Option<String>,
    pub on_tokens: OnTokens,
    pub on_failure: Option<OnFailure>,
}

/// What the browser gets: the flow id to poll and the URL to open.
#[derive(Debug, Clone, Serialize)]
pub struct StartedFlow {
    pub flow_id: String,
    pub authorize_url: String,
}

#[derive(Debug, Clone, Copy)]
pub struct FlowTimeouts {
    /// How long a flow may stay `Pending`.
    pub authorization: Duration,
    /// Every request to the identity provider.
    pub http: Duration,
    /// How long `on_tokens` may run.
    pub completion: Duration,
    /// How long a finished flow stays visible to polling.
    pub retention: Duration,
}

impl Default for FlowTimeouts {
    fn default() -> Self {
        Self {
            authorization: Duration::from_secs(120),
            http: super::token::HTTP_TIMEOUT,
            completion: Duration::from_secs(60),
            retention: Duration::from_secs(60),
        }
    }
}

/// A flow as the status route reports it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FlowStatus {
    pub status: FlowState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum FlowState {
    Pending,
    /// Exchanging the code or running `on_tokens`.
    Completing,
    Succeeded,
    Failed,
    Expired,
    Cancelled,
}

/// How a callback ended; the route picks its page from it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallbackOutcome {
    /// Unknown, already used, expired or cancelled `state`.
    Unknown,
    Succeeded,
    Failed,
    Cancelled,
}

/// The secrets of a pending flow. No `Debug`.
struct PendingData {
    client_id: String,
    discovery: Discovery,
    verifier: String,
    on_tokens: OnTokens,
}

enum Phase {
    Pending(Box<PendingData>),
    Exchanging,
    Completing,
    Succeeded,
    Failed(String),
    Expired,
    Cancelled,
}

impl Phase {
    fn is_terminal(&self) -> bool {
        matches!(self, Phase::Succeeded | Phase::Failed(_) | Phase::Expired | Phase::Cancelled)
    }
}

struct Flow {
    phase: Phase,
    key: Option<String>,
    state: String,
    /// When the flow entered its current phase (for terminal flows: when it ended).
    since: Instant,
    cancel_requested: bool,
    /// Mirrors `cancel_requested` for the running `on_tokens` ([`flow_cancelled`]).
    cancel_flag: Arc<AtomicBool>,
    on_failure: Option<OnFailure>,
}

/// Hooks collected under the lock, run after it is released.
#[derive(Default)]
#[must_use]
struct Hooks(Vec<(OnFailure, &'static str)>);

impl Hooks {
    fn push(&mut self, flow: &mut Flow, text: &'static str) {
        if let Some(f) = flow.on_failure.take() {
            self.0.push((f, text));
        }
    }

    fn run(self) {
        for (f, text) in self.0 {
            f(text);
        }
    }
}

#[derive(Default)]
struct Store {
    flows: HashMap<String, Flow>,
    by_state: HashMap<String, String>,
}

impl Store {
    /// Expires pending flows past the authorization deadline and drops
    /// terminal flows past the retention time.
    fn prune(&mut self, now: Instant, t: &FlowTimeouts, hooks: &mut Hooks) {
        for flow in self.flows.values_mut() {
            if matches!(flow.phase, Phase::Pending(_)) && now.duration_since(flow.since) >= t.authorization {
                flow.phase = Phase::Expired;
                // Retention counts from the deadline, not from when it was noticed.
                flow.since += t.authorization;
                self.by_state.remove(&flow.state);
                hooks.push(flow, EXPIRED_TEXT);
            }
        }
        self.flows.retain(|_, f| !(f.phase.is_terminal() && now.duration_since(f.since) >= t.retention));
    }

    fn cancel_pending(&mut self, id: &str, now: Instant, hooks: &mut Hooks) {
        if let Some(flow) = self.flows.get_mut(id)
            && matches!(flow.phase, Phase::Pending(_))
        {
            flow.phase = Phase::Cancelled;
            flow.since = now;
            self.by_state.remove(&flow.state);
            hooks.push(flow, CANCELLED_TEXT);
        }
    }

    fn active_with_key(&self, key: &str) -> Vec<String> {
        self.flows
            .iter()
            .filter(|(_, f)| !f.phase.is_terminal() && f.key.as_deref() == Some(key))
            .map(|(id, _)| id.clone())
            .collect()
    }
}

/// The OAuth flow store. Cheap to clone; clones share the store.
#[derive(Clone)]
pub struct Flows {
    store: Arc<Mutex<Store>>,
    http: reqwest::Client,
    redirect_uri: Option<String>,
    timeouts: FlowTimeouts,
}

impl Flows {
    /// A store for a WebUI whose OAuth redirect URI is `redirect_uri`
    /// (`None`: browser sign-in is unavailable).
    pub fn new(redirect_uri: Option<String>) -> Self {
        Self::with_timeouts(redirect_uri, FlowTimeouts::default())
    }

    #[doc(hidden)]
    pub fn with_timeouts(redirect_uri: Option<String>, t: FlowTimeouts) -> Self {
        Self { store: Arc::default(), http: http_client(t.http), redirect_uri, timeouts: t }
    }

    /// The client for the identity provider (no redirects, HTTP timeout).
    pub fn http(&self) -> &reqwest::Client {
        &self.http
    }

    pub fn redirect_uri(&self) -> Option<&str> {
        self.redirect_uri.as_deref()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Store> {
        self.store.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Starts a flow. A `Pending` flow with the same key is cancelled; an
    /// `Exchanging` or `Completing` one refuses the start (409). At
    /// [`MAX_ACTIVE`] non-terminal flows the start fails (429).
    pub fn start(&self, spec: FlowSpec) -> Result<StartedFlow, ApiError> {
        let redirect_uri = self
            .redirect_uri
            .as_deref()
            .ok_or_else(|| ApiError::new(StatusCode::SERVICE_UNAVAILABLE, NO_REDIRECT_TEXT))?;
        let pkce = pkce::pkce();
        let state = random_token();
        let flow_id = random_token();
        let url = authorize_url(
            &spec.discovery,
            &spec.client_id,
            redirect_uri,
            &spec.scopes,
            &state,
            &pkce.challenge,
            &spec.extra_params,
        )?;

        let mut hooks = Hooks::default();
        let result = {
            let mut store = self.lock();
            let now = Instant::now();
            store.prune(now, &self.timeouts, &mut hooks);
            (|| {
                if let Some(key) = &spec.key {
                    for id in store.active_with_key(key) {
                        if !matches!(store.flows[&id].phase, Phase::Pending(_)) {
                            return Err(ApiError::new(StatusCode::CONFLICT, KEY_BUSY_TEXT));
                        }
                    }
                    for id in store.active_with_key(key) {
                        store.cancel_pending(&id, now, &mut hooks);
                    }
                }
                if store.flows.values().filter(|f| !f.phase.is_terminal()).count() >= MAX_ACTIVE {
                    return Err(ApiError::new(StatusCode::TOO_MANY_REQUESTS, LIMIT_TEXT));
                }
                store.by_state.insert(state.clone(), flow_id.clone());
                store.flows.insert(
                    flow_id.clone(),
                    Flow {
                        phase: Phase::Pending(Box::new(PendingData {
                            client_id: spec.client_id,
                            discovery: spec.discovery,
                            verifier: pkce.verifier,
                            on_tokens: spec.on_tokens,
                        })),
                        key: spec.key,
                        state,
                        since: now,
                        cancel_requested: false,
                        cancel_flag: Arc::default(),
                        on_failure: spec.on_failure,
                    },
                );
                Ok(StartedFlow { flow_id, authorize_url: url })
            })()
        };
        hooks.run();
        result
    }

    /// Cancels the flow with `key`: a `Pending` one at once (`on_failure`
    /// fires); an `Exchanging` or `Completing` one is recorded as `Cancelled`
    /// when it ends.
    pub fn cancel_key(&self, key: &str) {
        let mut hooks = Hooks::default();
        {
            let mut store = self.lock();
            let now = Instant::now();
            store.prune(now, &self.timeouts, &mut hooks);
            for id in store.active_with_key(key) {
                store.cancel_pending(&id, now, &mut hooks);
                if let Some(flow) = store.flows.get_mut(&id)
                    && matches!(flow.phase, Phase::Exchanging | Phase::Completing)
                {
                    flow.cancel_requested = true;
                    flow.cancel_flag.store(true, Ordering::SeqCst);
                }
            }
        }
        hooks.run();
    }

    /// The flow's status, or `None` for an unknown (or forgotten) id.
    pub fn status(&self, flow_id: &str) -> Option<FlowStatus> {
        let mut hooks = Hooks::default();
        let status = {
            let mut store = self.lock();
            store.prune(Instant::now(), &self.timeouts, &mut hooks);
            store.flows.get(flow_id).map(|f| match &f.phase {
                Phase::Pending(_) => FlowStatus { status: FlowState::Pending, error: None },
                Phase::Exchanging | Phase::Completing => FlowStatus { status: FlowState::Completing, error: None },
                Phase::Succeeded => FlowStatus { status: FlowState::Succeeded, error: None },
                Phase::Failed(e) => FlowStatus { status: FlowState::Failed, error: Some(e.clone()) },
                Phase::Expired => FlowStatus { status: FlowState::Expired, error: None },
                Phase::Cancelled => FlowStatus { status: FlowState::Cancelled, error: None },
            })
        };
        hooks.run();
        status
    }

    /// Handles the redirect from the identity provider. Only a `Pending`
    /// flow within its deadline proceeds; its `state` is consumed first. The
    /// rest runs in a spawned task, so a dropped request still finishes it.
    pub async fn callback(&self, params: &[(String, String)]) -> CallbackOutcome {
        let param = |k: &str| params.iter().find(|(key, _)| key == k).map(|(_, v)| v.clone());
        let Some(state) = param("state") else { return CallbackOutcome::Unknown };
        let mut hooks = Hooks::default();
        let taken = {
            let mut store = self.lock();
            store.prune(Instant::now(), &self.timeouts, &mut hooks);
            store.by_state.remove(&state).and_then(|id| {
                let flow = store.flows.get_mut(&id)?;
                if !matches!(flow.phase, Phase::Pending(_)) {
                    return None;
                }
                let Phase::Pending(data) = std::mem::replace(&mut flow.phase, Phase::Exchanging) else {
                    unreachable!("checked above")
                };
                flow.since = Instant::now();
                Some((id, data))
            })
        };
        hooks.run();
        let Some((id, data)) = taken else { return CallbackOutcome::Unknown };
        let me = self.clone();
        let (error, code) = (param("error"), param("code"));
        let task = tokio::spawn(async move { me.complete(id, *data, error, code).await });
        task.await.unwrap_or(CallbackOutcome::Failed)
    }

    async fn complete(
        &self,
        id: String,
        data: PendingData,
        error: Option<String>,
        code: Option<String>,
    ) -> CallbackOutcome {
        let redirect_uri = self.redirect_uri.clone().unwrap_or_default();
        if let Some(e) = error {
            return self.fail_before_tokens(&id, idp_error_text(&e), IDP_REJECTED);
        }
        let Some(code) = code.filter(|c| !c.is_empty()) else {
            return self.fail_before_tokens(&id, NO_CODE.to_owned(), NO_CODE);
        };
        let tokens =
            match exchange_code(&self.http, &data.discovery, &data.client_id, &redirect_uri, &code, &data.verifier)
                .await
            {
                Ok(t) => t,
                Err(e) => return self.fail_before_tokens(&id, e.text().to_owned(), e.text()),
            };
        let cancel_flag = {
            let mut store = self.lock();
            let Some(flow) = store.flows.get_mut(&id) else { return CallbackOutcome::Failed };
            if flow.cancel_requested {
                drop(store);
                return self.fail_before_tokens(&id, CANCELLED_TEXT.to_owned(), CANCELLED_TEXT);
            }
            flow.phase = Phase::Completing;
            flow.since = Instant::now();
            flow.cancel_flag.clone()
        };
        // The handler is called inside the async block, so a panic while it
        // builds its future is caught too, and inside the scope that
        // `flow_cancelled` reads.
        let on_tokens = data.on_tokens;
        let run = CANCELLED.scope(cancel_flag, AssertUnwindSafe(async move { on_tokens(tokens).await }).catch_unwind());
        let (phase, failure, outcome) = match tokio::time::timeout(self.timeouts.completion, run).await {
            Ok(Ok(Ok(()))) => (Phase::Succeeded, None, CallbackOutcome::Succeeded),
            Ok(Ok(Err(FlowError(e)))) => (Phase::Failed(e.to_owned()), None, CallbackOutcome::Failed),
            Ok(Err(_panic)) => (
                Phase::Failed(COMPLETION_FAILED_TEXT.to_owned()),
                Some(COMPLETION_FAILED_TEXT),
                CallbackOutcome::Failed,
            ),
            Err(_elapsed) => (
                Phase::Failed(COMPLETION_TIMEOUT_TEXT.to_owned()),
                Some(COMPLETION_TIMEOUT_TEXT),
                CallbackOutcome::Failed,
            ),
        };
        self.finish(&id, phase, failure, outcome)
    }

    /// Ends a flow before `on_tokens` ran: `Failed(shown)` with
    /// `on_failure(hook_text)`, or `Cancelled` if a cancel was requested.
    fn fail_before_tokens(&self, id: &str, shown: String, hook_text: &'static str) -> CallbackOutcome {
        let cancelled = self.lock().flows.get(id).is_some_and(|f| f.cancel_requested);
        if cancelled {
            self.finish(id, Phase::Cancelled, Some(CANCELLED_TEXT), CallbackOutcome::Cancelled)
        } else {
            self.finish(id, Phase::Failed(shown), Some(hook_text), CallbackOutcome::Failed)
        }
    }

    /// Records the end of a flow; a flow marked for cancellation is recorded
    /// as `Cancelled` whatever the result.
    fn finish(
        &self,
        id: &str,
        phase: Phase,
        failure: Option<&'static str>,
        outcome: CallbackOutcome,
    ) -> CallbackOutcome {
        let mut hooks = Hooks::default();
        let outcome = {
            let mut store = self.lock();
            let Some(flow) = store.flows.get_mut(id) else { return outcome };
            let (phase, outcome) =
                if flow.cancel_requested { (Phase::Cancelled, CallbackOutcome::Cancelled) } else { (phase, outcome) };
            flow.phase = phase;
            flow.since = Instant::now();
            if let Some(text) = failure {
                hooks.push(flow, text);
            } else {
                // on_tokens ran to completion: on_failure never fires.
                flow.on_failure = None;
            }
            outcome
        };
        hooks.run();
        outcome
    }

    /// Expires flows nobody polls, every [`SWEEP_EVERY`], so their
    /// `on_failure` fires.
    pub fn spawn_expiry_sweep(&self) -> tokio::task::JoinHandle<()> {
        let me = self.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(SWEEP_EVERY);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tick.tick().await;
                let mut hooks = Hooks::default();
                me.lock().prune(Instant::now(), &me.timeouts, &mut hooks);
                hooks.run();
            }
        })
    }
}

/// The text for an IdP `error=`: the code is shown only when registered.
fn idp_error_text(code: &str) -> String {
    if REGISTERED_IDP_ERRORS.contains(&code) { format!("{IDP_REJECTED}: {code}") } else { IDP_REJECTED.to_owned() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::oauth::Tokens;

    const REDIRECT: &str = "http://127.0.0.1:8787/callback";

    #[derive(Clone, Default)]
    struct Calls {
        tokens: Arc<Mutex<usize>>,
        failures: Arc<Mutex<Vec<&'static str>>>,
    }

    impl Calls {
        fn failures(&self) -> Vec<&'static str> {
            self.failures.lock().unwrap().clone()
        }
        fn tokens(&self) -> usize {
            *self.tokens.lock().unwrap()
        }
    }

    fn discovery() -> Discovery {
        Discovery {
            authorization_endpoint: "https://idp.example.com/authorize".parse().unwrap(),
            token_endpoint: "https://idp.example.com/token".parse().unwrap(),
        }
    }

    fn spec(key: Option<&str>, calls: &Calls) -> FlowSpec {
        let (tokens, failures) = (calls.tokens.clone(), calls.failures.clone());
        FlowSpec {
            discovery: discovery(),
            client_id: "webui-client".into(),
            scopes: vec!["openid".into()],
            extra_params: vec![],
            key: key.map(str::to_owned),
            on_tokens: Box::new(move |_: Tokens| {
                *tokens.lock().unwrap() += 1;
                Box::pin(async { Ok(()) })
            }),
            on_failure: Some(Box::new(move |t| failures.lock().unwrap().push(t))),
        }
    }

    fn flows() -> Flows {
        Flows::new(Some(REDIRECT.into()))
    }

    fn state_of(s: &StartedFlow) -> String {
        url::Url::parse(&s.authorize_url).unwrap().query_pairs().find(|(k, _)| k == "state").unwrap().1.into_owned()
    }

    fn st(f: &Flows, id: &str) -> Option<FlowState> {
        f.status(id).map(|s| s.status)
    }

    fn cb_params(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect()
    }

    #[tokio::test]
    async fn start_requires_a_redirect_uri() {
        let f = Flows::new(None);
        assert_eq!(f.redirect_uri(), None);
        let e = f.start(spec(None, &Calls::default())).unwrap_err();
        assert_eq!(e.status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(e.message, NO_REDIRECT_TEXT);
    }

    #[tokio::test]
    async fn start_returns_an_authorize_url_and_a_separate_flow_id() {
        let f = flows();
        let s = f.start(spec(None, &Calls::default())).unwrap();
        let state = state_of(&s);
        assert_ne!(s.flow_id, state);
        assert_eq!(s.flow_id.len(), 64);
        assert!(s.flow_id.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()));
        assert!(
            s.authorize_url.starts_with("https://idp.example.com/authorize?response_type=code&client_id=webui-client")
        );
        assert!(!s.authorize_url.contains(&s.flow_id));
        assert_eq!(st(&f, &s.flow_id), Some(FlowState::Pending));
        let json = serde_json::to_value(&s).unwrap();
        assert_eq!(json.as_object().unwrap().len(), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn at_most_eight_flows_are_active() {
        let f = flows();
        let calls = Calls::default();
        let ids: Vec<_> = (0..MAX_ACTIVE).map(|_| f.start(spec(None, &calls)).unwrap().flow_id).collect();
        let e = f.start(spec(None, &calls)).unwrap_err();
        assert_eq!((e.status, e.message.as_str()), (StatusCode::TOO_MANY_REQUESTS, LIMIT_TEXT));
        tokio::time::advance(Duration::from_secs(121)).await;
        f.start(spec(None, &calls)).unwrap();
        assert_eq!(calls.failures(), [EXPIRED_TEXT; MAX_ACTIVE]);
        for id in ids {
            assert_eq!(st(&f, &id), Some(FlowState::Expired));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn flows_expire_after_120_s_and_are_forgotten_60_s_later() {
        let f = flows();
        let calls = Calls::default();
        let s = f.start(spec(None, &calls)).unwrap();
        tokio::time::advance(Duration::from_secs(119)).await;
        assert_eq!(st(&f, &s.flow_id), Some(FlowState::Pending));
        tokio::time::advance(Duration::from_secs(1)).await;
        let status = f.status(&s.flow_id).unwrap();
        assert_eq!((status.status, status.error), (FlowState::Expired, None));
        assert_eq!(calls.failures(), [EXPIRED_TEXT]);
        // An expired state is refused and exchanges nothing.
        assert_eq!(f.callback(&cb_params(&[("state", &state_of(&s)), ("code", "c")])).await, CallbackOutcome::Unknown);
        tokio::time::advance(Duration::from_secs(59)).await;
        assert_eq!(st(&f, &s.flow_id), Some(FlowState::Expired));
        tokio::time::advance(Duration::from_secs(1)).await;
        assert_eq!(st(&f, &s.flow_id), None);
        assert_eq!(calls.failures(), [EXPIRED_TEXT], "fired once");
        assert_eq!(calls.tokens(), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn the_sweep_expires_unpolled_flows() {
        let f = flows();
        let calls = Calls::default();
        f.start(spec(None, &calls)).unwrap();
        let sweep = f.spawn_expiry_sweep();
        tokio::time::sleep(Duration::from_secs(119)).await;
        assert!(calls.failures().is_empty());
        tokio::time::sleep(Duration::from_secs(6)).await;
        assert_eq!(calls.failures(), [EXPIRED_TEXT]);
        sweep.abort();
    }

    #[tokio::test]
    async fn a_new_start_cancels_an_older_pending_flow_with_the_same_key() {
        let f = flows();
        let (a_calls, b_calls, other_calls) = (Calls::default(), Calls::default(), Calls::default());
        let a = f.start(spec(Some("k"), &a_calls)).unwrap();
        let other = f.start(spec(Some("other"), &other_calls)).unwrap();
        let b = f.start(spec(Some("k"), &b_calls)).unwrap();
        assert_eq!(st(&f, &a.flow_id), Some(FlowState::Cancelled));
        assert_eq!(f.status(&a.flow_id).unwrap().error, None);
        assert_eq!(a_calls.failures(), [CANCELLED_TEXT]);
        assert_eq!(f.callback(&cb_params(&[("state", &state_of(&a)), ("code", "c")])).await, CallbackOutcome::Unknown);
        assert_eq!(st(&f, &b.flow_id), Some(FlowState::Pending));
        assert_eq!(st(&f, &other.flow_id), Some(FlowState::Pending));
        assert!(b_calls.failures().is_empty() && other_calls.failures().is_empty());
    }

    #[tokio::test]
    async fn cancel_key_cancels_a_pending_flow() {
        let f = flows();
        let calls = Calls::default();
        let a = f.start(spec(Some("gateway-login:gw-1"), &calls)).unwrap();
        f.cancel_key("gateway-login:gw-2");
        assert_eq!(st(&f, &a.flow_id), Some(FlowState::Pending));
        f.cancel_key("gateway-login:gw-1");
        assert_eq!(st(&f, &a.flow_id), Some(FlowState::Cancelled));
        f.cancel_key("gateway-login:gw-1");
        assert_eq!(calls.failures(), [CANCELLED_TEXT]);
        assert_eq!(f.callback(&cb_params(&[("state", &state_of(&a)), ("code", "c")])).await, CallbackOutcome::Unknown);
    }

    #[tokio::test]
    async fn unknown_states_are_refused() {
        let f = flows();
        let calls = Calls::default();
        let s = f.start(spec(None, &calls)).unwrap();
        for p in [
            cb_params(&[("code", "c")]),
            cb_params(&[("state", ""), ("code", "c")]),
            cb_params(&[("state", "fake-unknown-state"), ("code", "c")]),
            cb_params(&[("state", &s.flow_id), ("code", "c")]),
        ] {
            assert_eq!(f.callback(&p).await, CallbackOutcome::Unknown);
        }
        assert_eq!(st(&f, &s.flow_id), Some(FlowState::Pending), "untouched");
        assert!(calls.failures().is_empty());
    }

    #[tokio::test]
    async fn only_registered_idp_error_codes_are_shown() {
        let f = flows();
        let long = "a".repeat(129);
        for (code, shown) in [
            ("access_denied", format!("{IDP_REJECTED}: access_denied")),
            ("login_required", format!("{IDP_REJECTED}: login_required")),
            ("<script>", IDP_REJECTED.to_owned()),
            ("bad\ncode", IDP_REJECTED.to_owned()),
            (long.as_str(), IDP_REJECTED.to_owned()),
            ("foo_bar", IDP_REJECTED.to_owned()),
            ("", IDP_REJECTED.to_owned()),
        ] {
            let calls = Calls::default();
            let s = f.start(spec(None, &calls)).unwrap();
            let p = cb_params(&[("state", &state_of(&s)), ("error", code), ("error_description", "fake-detail")]);
            assert_eq!(f.callback(&p).await, CallbackOutcome::Failed, "{code:?}");
            let status = f.status(&s.flow_id).unwrap();
            assert_eq!(status.status, FlowState::Failed);
            assert_eq!(status.error.as_deref(), Some(shown.as_str()), "{code:?}");
            assert_eq!(calls.failures(), [IDP_REJECTED]);
            assert_eq!(calls.tokens(), 0);
        }
        for code in REGISTERED_IDP_ERRORS {
            assert!(code.len() <= 128 && code.bytes().all(|b| b.is_ascii_graphic()));
        }
    }

    #[tokio::test]
    async fn a_missing_code_fails_with_the_fixed_text() {
        let f = flows();
        let calls = Calls::default();
        let s = f.start(spec(None, &calls)).unwrap();
        assert_eq!(f.callback(&cb_params(&[("state", &state_of(&s))])).await, CallbackOutcome::Failed);
        assert_eq!(f.status(&s.flow_id).unwrap().error.as_deref(), Some(NO_CODE));
        assert_eq!(calls.failures(), [NO_CODE]);
    }
}
