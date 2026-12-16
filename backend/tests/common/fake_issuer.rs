//! A fake OIDC issuer for the OAuth tests: a discovery document and a token
//! endpoint whose answer is set per test. Every value is obviously fake.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{
    Form, Json, Router,
    extract::State,
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde_json::{Value, json};
use tokio::sync::oneshot;

/// How the token endpoint answers.
#[derive(Debug, Clone, Copy)]
pub enum TokenMode {
    /// All five token fields (`expires_in` 300, `Bearer`).
    Ok,
    /// `{access_token}` only.
    Minimal,
    /// `fake-access-for-{code}` / `fake-refresh-for-{code}`.
    PerCodeTokens,
    /// No `refresh_token`.
    MissingRefresh,
    /// `refresh_token: ""`.
    BlankRefresh,
    /// HTTP 500 whose body echoes the code (leak test).
    EchoCodeError,
    Status500,
    NotJson,
    NoAccessToken,
    /// Sleeps, then answers like `Ok`.
    Slow(Duration),
    /// A body over 64 KiB.
    Huge,
}

pub const FAKE_ACCESS: &str = "fake-access-token-not-real-1";
pub const FAKE_REFRESH: &str = "fake-refresh-token-not-real-1";
pub const FAKE_ID: &str = "fake-id-token-not-real-1";

/// The issuer's side of a [`DiscoveryGate`]: `arrived` and `release`.
type GateSide = (oneshot::Sender<()>, oneshot::Receiver<()>);

/// Holds back one discovery answer; see [`FakeIssuer::gate_discovery`].
pub struct DiscoveryGate {
    arrived: oneshot::Receiver<()>,
    release: oneshot::Sender<()>,
}

impl DiscoveryGate {
    /// Waits until the gated request has reached the issuer.
    pub async fn arrived(&mut self) {
        (&mut self.arrived).await.unwrap();
    }

    /// Lets the issuer answer the gated request.
    pub fn release(self) {
        self.release.send(()).unwrap();
    }
}

struct Shared {
    mode: TokenMode,
    discovery: Option<Value>,
    requests: Vec<HashMap<String, String>>,
}

#[derive(Clone)]
pub struct FakeIssuer {
    /// `http://127.0.0.1:<port>`
    pub issuer: String,
    shared: Arc<Mutex<Shared>>,
    discovery_gate: Arc<Mutex<Option<GateSide>>>,
}

impl FakeIssuer {
    /// Serves on `127.0.0.1:0`. Besides the issuer's own discovery document,
    /// `{issuer}/notjson`, `{issuer}/redirect` and `{issuer}/missing` are
    /// issuers whose discovery answers with text, a 302 and a 404.
    pub async fn start() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let issuer = format!("http://{}", listener.local_addr().unwrap());
        let shared = Arc::new(Mutex::new(Shared { mode: TokenMode::Ok, discovery: None, requests: Vec::new() }));
        let me = Self { issuer, shared, discovery_gate: Arc::default() };
        let app = Router::new()
            .route("/.well-known/openid-configuration", get(discovery))
            .route("/notjson/.well-known/openid-configuration", get(|| async { "not json" }))
            .route(
                "/redirect/.well-known/openid-configuration",
                get(|State(me): State<FakeIssuer>| async move {
                    (StatusCode::FOUND, [(header::LOCATION, format!("{}/.well-known/openid-configuration", me.issuer))])
                }),
            )
            .route("/token", post(token))
            .with_state(me.clone());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        me
    }

    pub fn set_mode(&self, mode: TokenMode) {
        self.shared.lock().unwrap().mode = mode;
    }

    /// Overrides the default discovery document.
    pub fn set_discovery(&self, doc: Value) {
        self.shared.lock().unwrap().discovery = Some(doc);
    }

    /// Gates the next discovery request only; later ones are answered at once.
    pub fn gate_discovery(&self) -> DiscoveryGate {
        let (arrived_tx, arrived) = oneshot::channel();
        let (release, release_rx) = oneshot::channel();
        *self.discovery_gate.lock().unwrap() = Some((arrived_tx, release_rx));
        DiscoveryGate { arrived, release }
    }

    /// The forms the token endpoint received, in order.
    pub fn token_requests(&self) -> Vec<HashMap<String, String>> {
        self.shared.lock().unwrap().requests.clone()
    }

    /// The default discovery document.
    pub fn default_discovery(&self) -> Value {
        json!({
            "issuer": self.issuer,
            "authorization_endpoint": format!("{}/authorize?fixed=1", self.issuer),
            "token_endpoint": format!("{}/token", self.issuer),
        })
    }
}

async fn discovery(State(me): State<FakeIssuer>) -> Json<Value> {
    let gate = me.discovery_gate.lock().unwrap().take();
    if let Some((arrived, release)) = gate {
        let _ = arrived.send(());
        let _ = release.await;
    }
    let doc = me.shared.lock().unwrap().discovery.clone();
    Json(doc.unwrap_or_else(|| me.default_discovery()))
}

fn ok_tokens() -> Value {
    json!({
        "access_token": FAKE_ACCESS,
        "refresh_token": FAKE_REFRESH,
        "id_token": FAKE_ID,
        "expires_in": 300,
        "token_type": "Bearer",
    })
}

async fn token(State(me): State<FakeIssuer>, Form(form): Form<HashMap<String, String>>) -> Response {
    let code = form.get("code").cloned().unwrap_or_default();
    let mode = {
        let mut s = me.shared.lock().unwrap();
        s.requests.push(form);
        s.mode
    };
    match mode {
        TokenMode::Ok => Json(ok_tokens()).into_response(),
        TokenMode::Minimal => Json(json!({ "access_token": FAKE_ACCESS })).into_response(),
        TokenMode::PerCodeTokens => Json(json!({
            "access_token": format!("fake-access-for-{code}"),
            "refresh_token": format!("fake-refresh-for-{code}"),
            "token_type": "Bearer",
        }))
        .into_response(),
        TokenMode::MissingRefresh => {
            Json(json!({ "access_token": FAKE_ACCESS, "expires_in": 300, "token_type": "Bearer" })).into_response()
        }
        TokenMode::BlankRefresh => Json(json!({ "access_token": FAKE_ACCESS, "refresh_token": "" })).into_response(),
        TokenMode::EchoCodeError => {
            (StatusCode::INTERNAL_SERVER_ERROR, format!("invalid_grant: code {code} rejected")).into_response()
        }
        TokenMode::Status500 => (StatusCode::INTERNAL_SERVER_ERROR, "server error").into_response(),
        TokenMode::NotJson => "not json".into_response(),
        TokenMode::NoAccessToken => Json(json!({ "token_type": "Bearer" })).into_response(),
        TokenMode::Slow(d) => {
            tokio::time::sleep(d).await;
            Json(ok_tokens()).into_response()
        }
        TokenMode::Huge => Json(json!({ "access_token": "x".repeat(70 * 1024) })).into_response(),
    }
}
