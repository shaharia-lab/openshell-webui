//! End-to-end tests of the HTTP API against an in-process fake gateway.

use std::{
    collections::HashMap,
    net::SocketAddr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering::SeqCst},
    },
    time::Duration,
};

use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode},
};
use http_body_util::BodyExt;
use openshell_webui::{
    about::Updates,
    audit::AuditLog,
    gateway::{Gateways, Registry},
    http::router,
    local::gateway_log::LogSource,
    models::{Limits, ModelDiscovery},
    proto::{
        api::{
            open_shell_server::{OpenShell, OpenShellServer},
            *,
        },
        openshell::{
            datamodel::v1::{ObjectMeta, Provider, WorkspaceSelector, workspace_selector},
            sandbox::v1::{NetworkAccessPreset, NetworkEndpoint},
        },
    },
    state::{self, AppState, Inner},
};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::sync::Notify;
use tokio_stream::wrappers::TcpListenerStream;
use tonic::{Response, Status};
use tower::ServiceExt;

const HOST: &str = "127.0.0.1:8787";
const CSRF: &str = "test-csrf-token";

/// A gateway that implements just enough methods for the tests and records
/// the write requests it receives.
#[derive(Default, Clone)]
struct FakeGateway {
    deletes: Arc<Mutex<Vec<DeleteSandboxRequest>>>,
    profile_deletes: Arc<Mutex<Vec<DeleteProviderProfileRequest>>>,
    /// Files written through the fake `cat > "$1"`, by path, plus the size of
    /// every stdin chunk received.
    files: Arc<Mutex<std::collections::HashMap<String, Vec<u8>>>>,
    stdin_chunks: Arc<Mutex<Vec<usize>>>,
    /// Providers by (workspace, name) and profiles by (profile workspace or
    /// "", id), for the model lookup.
    providers: Arc<Mutex<HashMap<(String, String), Provider>>>,
    profiles: Arc<Mutex<HashMap<(String, String), ProviderProfile>>>,
    /// `GetProvider` requests received.
    provider_calls: Arc<AtomicUsize>,
    /// When set, `GetProvider` waits for it.
    provider_gate: Option<Arc<Notify>>,
}

/// The named workspace of a request's scope, or "" without one.
fn scope_name(scope: Option<WorkspaceSelector>) -> String {
    match scope.and_then(|w| w.selection) {
        Some(workspace_selector::Selection::Workspace(ws)) => ws,
        _ => String::new(),
    }
}

type EventStream = std::pin::Pin<Box<dyn futures::Stream<Item = Result<ExecSandboxEvent, Status>> + Send>>;

fn stdout(data: &[u8]) -> ExecSandboxEvent {
    ExecSandboxEvent { payload: Some(exec_sandbox_event::Payload::Stdout(ExecSandboxStdout { data: data.to_vec() })) }
}

fn stderr(data: &str) -> ExecSandboxEvent {
    ExecSandboxEvent {
        payload: Some(exec_sandbox_event::Payload::Stderr(ExecSandboxStderr { data: data.as_bytes().to_vec() })),
    }
}

fn exit(code: i32) -> ExecSandboxEvent {
    ExecSandboxEvent { payload: Some(exec_sandbox_event::Payload::Exit(ExecSandboxExit { exit_code: code })) }
}

fn sandbox(name: &str) -> Sandbox {
    Sandbox { metadata: Some(ObjectMeta { name: name.into(), ..Default::default() }), ..Default::default() }
}

#[tonic::async_trait]
impl OpenShell for FakeGateway {
    async fn health(&self, _: tonic::Request<HealthRequest>) -> Result<Response<HealthResponse>, Status> {
        Ok(Response::new(HealthResponse { status: ServiceStatus::Healthy.into(), version: "test".into() }))
    }

    async fn list_sandboxes(
        &self,
        req: tonic::Request<ListSandboxesRequest>,
    ) -> Result<Response<ListSandboxesResponse>, Status> {
        let page = match req.into_inner().page_token.as_str() {
            "" => ListSandboxesResponse { sandboxes: vec![sandbox("one")], next_page_token: "p2".into() },
            "p2" => ListSandboxesResponse { sandboxes: vec![sandbox("two")], next_page_token: String::new() },
            other => return Err(Status::invalid_argument(format!("bad token {other}"))),
        };
        Ok(Response::new(page))
    }

    async fn get_provider(
        &self,
        req: tonic::Request<GetProviderRequest>,
    ) -> Result<Response<ProviderResponse>, Status> {
        self.provider_calls.fetch_add(1, SeqCst);
        if let Some(gate) = &self.provider_gate {
            gate.notified().await;
        }
        let req = req.into_inner();
        let key = (scope_name(req.workspace_scope), req.name.clone());
        if let Some(provider) = self.providers.lock().unwrap().get(&key).cloned() {
            return Ok(Response::new(ProviderResponse { provider: Some(provider), ..Default::default() }));
        }
        match req.name.as_str() {
            "leaky" => Err(Status::internal("token sk-not-a-real-key")),
            "p" => {
                let provider = Provider {
                    r#type: "anthropic".into(),
                    credentials: [("API_KEY".to_owned(), "sk-not-a-real-key".to_owned())].into(),
                    ..Default::default()
                };
                Ok(Response::new(ProviderResponse { provider: Some(provider), ..Default::default() }))
            }
            name => Err(Status::not_found(format!("no provider {name:?} in workspace {:?}", key.0))),
        }
    }

    async fn get_provider_profile(
        &self,
        req: tonic::Request<GetProviderProfileRequest>,
    ) -> Result<Response<ProviderProfileResponse>, Status> {
        let req = req.into_inner();
        if req.id == "old-gw" {
            return Err(Status::unimplemented("GetProviderProfile"));
        }
        let key = (scope_name(req.workspace_scope), req.id.clone());
        match self.profiles.lock().unwrap().get(&key).cloned() {
            Some(profile) => Ok(Response::new(ProviderProfileResponse { profile: Some(profile) })),
            None => Err(Status::not_found(format!("no profile {:?}", req.id))),
        }
    }

    /// Emulates the few shell scripts the file browser runs.
    async fn exec_sandbox_interactive(
        &self,
        req: tonic::Request<tonic::Streaming<ExecSandboxInput>>,
    ) -> Result<Response<EventStream>, Status> {
        use futures::StreamExt;
        let mut input = req.into_inner();
        let Some(Ok(ExecSandboxInput { payload: Some(exec_sandbox_input::Payload::Start(start)) })) =
            input.next().await
        else {
            return Err(Status::invalid_argument("expected start"));
        };
        let mut stdin = Vec::new();
        while let Some(Ok(msg)) = input.next().await {
            if let Some(exec_sandbox_input::Payload::Stdin(chunk)) = msg.payload {
                self.stdin_chunks.lock().unwrap().push(chunk.len());
                stdin.extend(chunk);
            }
        }
        let (script, path) = (start.command[2].as_str(), start.command[4].clone());
        let mut files = self.files.lock().unwrap();
        let events = if script.starts_with("cat >") {
            files.insert(path, stdin);
            vec![exit(0)]
        } else if script.starts_with("test -f") {
            match files.get(&path) {
                Some(data) => vec![stdout(data), exit(0)],
                None => vec![stderr(&format!("not a regular file: {path}")), exit(1)],
            }
        } else if script.starts_with("find") {
            vec![
                stdout(b"f\t3\t1700000000.0\t644\tsandbox\t\tb.txt\0d\t4096\t1700000000.0\t755\tsandbox\t\ta\0"),
                exit(0),
            ]
        } else {
            vec![stderr("unsupported"), exit(2)]
        };
        Ok(Response::new(Box::pin(futures::stream::iter(events.into_iter().map(Ok)))))
    }

    async fn delete_sandbox(
        &self,
        req: tonic::Request<DeleteSandboxRequest>,
    ) -> Result<Response<DeleteSandboxResponse>, Status> {
        let req = req.into_inner();
        if req.name == "forbidden" {
            return Err(Status::permission_denied("not yours"));
        }
        self.deletes.lock().unwrap().push(req);
        Ok(Response::new(DeleteSandboxResponse::default()))
    }

    async fn delete_provider_profile(
        &self,
        req: tonic::Request<DeleteProviderProfileRequest>,
    ) -> Result<Response<DeleteProviderProfileResponse>, Status> {
        self.profile_deletes.lock().unwrap().push(req.into_inner());
        Ok(Response::new(DeleteProviderProfileResponse::default()))
    }
}

struct Harness {
    app: Router,
    fake: FakeGateway,
    audit: AuditLog,
    _dir: TempDir,
}

async fn harness(read_only: bool) -> Harness {
    harness_with(read_only, Updates::new(None)).await
}

async fn harness_with(read_only: bool, updates: Updates) -> Harness {
    harness_full(read_only, updates, FakeGateway::default(), ModelDiscovery::new(vec![])).await
}

async fn harness_full(read_only: bool, updates: Updates, fake: FakeGateway, models: ModelDiscovery) -> Harness {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = OpenShellServer::new(fake.clone());
    tokio::spawn(async move {
        tonic::transport::Server::builder()
            .add_service(server)
            .serve_with_incoming(TcpListenerStream::new(listener))
            .await
            .unwrap();
    });

    let dir = tempfile::tempdir().unwrap();
    let gw_dir = dir.path().join("gateways/fake");
    std::fs::create_dir_all(&gw_dir).unwrap();
    std::fs::write(gw_dir.join("metadata.json"), json!({ "gateway_endpoint": format!("http://{addr}") }).to_string())
        .unwrap();

    let audit = AuditLog::new(dir.path().join("audit.jsonl"));
    let app = router(AppState::new(Inner {
        gateways: Gateways::new(Registry::new(dir.path()), Duration::from_secs(5)),
        audit: audit.clone(),
        docker: None,
        gateway_logs: LogSource::Files(dir.path().join("logs")),
        read_only,
        csrf_token: CSRF.into(),
        allowed_hosts: state::allowed_hosts(HOST.parse::<SocketAddr>().unwrap(), &[]),
        write_timeout: Duration::from_secs(5),
        updates,
        models,
    }));
    Harness { app, fake, audit, _dir: dir }
}

async fn send(app: &Router, req: Request<Body>) -> (StatusCode, Value) {
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

fn get(path: &str) -> Request<Body> {
    Request::get(path).header("host", HOST).body(Body::empty()).unwrap()
}

fn post(path: &str, body: Value) -> Request<Body> {
    Request::post(path)
        .header("host", HOST)
        .header("origin", format!("http://{HOST}"))
        .header("x-csrf-token", CSRF)
        .body(Body::from(body.to_string()))
        .unwrap()
}

#[tokio::test]
async fn reads_pass_through_and_lists_are_paginated() {
    let h = harness(false).await;
    let (status, body) = send(&h.app, get("/api/gw/fake/health")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({"status": "SERVICE_STATUS_HEALTHY", "version": "test"}));

    let (status, body) = send(&h.app, get("/api/gw/fake/sandboxes")).await;
    assert_eq!(status, StatusCode::OK);
    let names: Vec<_> = body["sandboxes"].as_array().unwrap().iter().map(|s| s["metadata"]["name"].clone()).collect();
    assert_eq!(names, [json!("one"), json!("two")]);
    assert!(body.get("next_page_token").is_none());

    let (status, body) = send(&h.app, get("/api/gateways")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body[0]["name"], "fake");
    assert_eq!(body[0]["auth_mode"], "plaintext");
}

#[tokio::test]
async fn secrets_are_redacted() {
    let h = harness(false).await;
    let (status, body) = send(&h.app, post("/api/gw/fake/call/GetProvider", json!({"name": "p"}))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["provider"]["credentials"]["API_KEY"], "[redacted]");
    assert_eq!(body["provider"]["type"], "anthropic");
}

#[tokio::test]
async fn writes_fill_workspace_drop_request_id_and_are_audited() {
    let h = harness(false).await;
    let body = json!({"name": "sb", "request_id": "3f1c6c2e-0000-4000-8000-000000000000"});
    let (status, _) = send(&h.app, post("/api/gw/fake/call/DeleteSandbox?workspace=team", body)).await;
    assert_eq!(status, StatusCode::OK);

    let req = h.fake.deletes.lock().unwrap().pop().unwrap();
    assert_eq!(
        req.workspace_scope.and_then(|w| w.selection),
        Some(workspace_selector::Selection::Workspace("team".into()))
    );
    assert!(req.request_id.is_empty());
    let entries = h.audit.tail(10);
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["method"], "DeleteSandbox");
    assert_eq!(entries[0]["workspace"], "team");
    assert_eq!(entries[0]["target"]["name"], "sb");
    assert_eq!(entries[0]["result"], "ok");
}

#[tokio::test]
async fn platform_scope_drops_the_workspace_for_profile_methods_only() {
    let h = harness(false).await;
    // A scope in the body is dropped as well.
    let body = json!({"id": "corp-sso", "workspace_scope": {"workspace": "team"}});
    let (status, _) =
        send(&h.app, post("/api/gw/fake/call/DeleteProviderProfile?workspace=team&scope=platform", body)).await;
    assert_eq!(status, StatusCode::OK);
    let req = h.fake.profile_deletes.lock().unwrap().pop().unwrap();
    assert_eq!(req.id, "corp-sso");
    assert!(req.workspace_scope.is_none());
    assert_eq!(h.audit.tail(1)[0]["workspace"], "platform");

    let (status, _) = send(&h.app, post("/api/gw/fake/call/DeleteSandbox?scope=platform", json!({"name": "sb"}))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) =
        send(&h.app, post("/api/gw/fake/call/DeleteProviderProfile?scope=nope", json!({"id": "x"}))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(h.fake.deletes.lock().unwrap().is_empty());
}

#[tokio::test]
async fn gateway_errors_map_to_http_and_are_audited() {
    let h = harness(false).await;
    let (status, body) = send(&h.app, post("/api/gw/fake/call/DeleteSandbox", json!({"name": "forbidden"}))).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body, json!({"error": "not yours", "code": "PermissionDenied"}));
    assert_eq!(h.audit.tail(1)[0]["result"], "PermissionDenied");

    let (status, body) = send(&h.app, post("/api/gw/fake/call/StartSandbox", json!({"name": "x"}))).await;
    assert_eq!(status, StatusCode::NOT_IMPLEMENTED);
    assert_eq!(body["code"], "Unimplemented");
}

#[tokio::test]
async fn read_only_mode_refuses_writes_but_allows_reads() {
    let h = harness(true).await;
    let (status, _) = send(&h.app, post("/api/gw/fake/call/DeleteSandbox", json!({"name": "sb"}))).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(h.fake.deletes.lock().unwrap().is_empty());
    let (status, _) = send(&h.app, post("/api/gw/fake/call/GetProvider", json!({"name": "p"}))).await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn request_guards() {
    let h = harness(false).await;
    let wrong_host = Request::get("/api/session").header("host", "evil.example:8787").body(Body::empty()).unwrap();
    assert_eq!(send(&h.app, wrong_host).await.0, StatusCode::MISDIRECTED_REQUEST);

    let cross_site = Request::get("/api/session")
        .header("host", HOST)
        .header("sec-fetch-site", "cross-site")
        .body(Body::empty())
        .unwrap();
    assert_eq!(send(&h.app, cross_site).await.0, StatusCode::FORBIDDEN);

    let mut no_token = post("/api/gw/fake/call/DeleteSandbox", json!({"name": "sb"}));
    no_token.headers_mut().remove("x-csrf-token");
    assert_eq!(send(&h.app, no_token).await.0, StatusCode::FORBIDDEN);

    let mut foreign = post("/api/gw/fake/call/DeleteSandbox", json!({"name": "sb"}));
    foreign.headers_mut().insert("origin", "http://evil.example".parse().unwrap());
    assert_eq!(send(&h.app, foreign).await.0, StatusCode::FORBIDDEN);
    let mut foreign_tls = post("/api/gw/fake/call/DeleteSandbox", json!({"name": "sb"}));
    foreign_tls.headers_mut().insert("origin", "https://evil.example".parse().unwrap());
    assert_eq!(send(&h.app, foreign_tls).await.0, StatusCode::FORBIDDEN);
    assert!(h.fake.deletes.lock().unwrap().is_empty());

    // Behind a TLS-terminating proxy the same host arrives with an https Origin.
    let mut tls = post("/api/gw/fake/call/DeleteSandbox", json!({"name": "sb"}));
    tls.headers_mut().insert("origin", format!("https://{HOST}").parse().unwrap());
    assert_eq!(send(&h.app, tls).await.0, StatusCode::OK);
    assert_eq!(h.fake.deletes.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn invalid_requests_are_rejected_before_the_gateway() {
    let h = harness(false).await;
    let cases = [
        (post("/api/gw/fake/call/IssueSandboxToken", json!({})), StatusCode::NOT_FOUND),
        (post("/api/gw/fake/call/DeleteSandbox", json!({"bogus": 1})), StatusCode::BAD_REQUEST),
        (post("/api/gw/fake/call/DeleteSandbox?workspace=bad%20name", json!({"name": "x"})), StatusCode::BAD_REQUEST),
        (
            post("/api/gw/fake/call/UpdateProvider", json!({"provider": {"credentials": {"K": "[redacted]"}}})),
            StatusCode::BAD_REQUEST,
        ),
        (get("/api/gw/missing/health"), StatusCode::NOT_FOUND),
        (get("/api/gw/fake/sandboxes/bad%20name"), StatusCode::BAD_REQUEST),
        (get("/api/gw/fake/sandboxes/x/logs?level=loud"), StatusCode::BAD_REQUEST),
        (get("/api/nope"), StatusCode::NOT_FOUND),
    ];
    for (req, want) in cases {
        let uri = req.uri().clone();
        assert_eq!(send(&h.app, req).await.0, want, "{uri}");
    }
    assert!(h.fake.deletes.lock().unwrap().is_empty());
}

#[tokio::test]
async fn session_and_convert() {
    let h = harness(true).await;
    let (_, body) = send(&h.app, get("/api/session")).await;
    assert_eq!(body, json!({"csrf_token": CSRF, "read_only": true, "model_discovery": false}));

    let req = Request::post("/api/convert/profile")
        .header("host", HOST)
        .header("origin", format!("http://{HOST}"))
        .header("x-csrf-token", CSRF)
        .body(Body::from("id: x\ncategory: agent\n"))
        .unwrap();
    let (status, body) = send(&h.app, req).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["category"], "PROVIDER_PROFILE_CATEGORY_AGENT");
}

#[tokio::test]
async fn session_reports_model_discovery_when_allowlisted() {
    let models = ModelDiscovery::new(vec!["127.0.0.1:9".parse().unwrap()]);
    let h = harness_full(false, Updates::new(None), FakeGateway::default(), models).await;
    let (status, body) = send(&h.app, get("/api/session")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["model_discovery"], true);
}

#[tokio::test]
async fn file_browser_round_trip() {
    let h = harness(false).await;
    let big: Vec<u8> = (0..1_300_000u32).map(|i| (i % 251) as u8).collect();
    let upload = Request::put("/api/gw/fake/sandboxes/sb/files/content?path=/sandbox/big.bin")
        .header("host", HOST)
        .header("origin", format!("http://{HOST}"))
        .header("x-csrf-token", CSRF)
        .body(Body::from(big.clone()))
        .unwrap();
    assert_eq!(send(&h.app, upload).await.0, StatusCode::OK);
    // Stdin is chunked below the gateway's 1 MiB message limit.
    assert!(h.fake.stdin_chunks.lock().unwrap().iter().all(|&n| n <= 512 * 1024));
    assert_eq!(h.fake.files.lock().unwrap()["/sandbox/big.bin"], big);

    let res =
        h.app.clone().oneshot(get("/api/gw/fake/sandboxes/sb/files/content?path=/sandbox/big.bin")).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert!(res.headers()["content-disposition"].to_str().unwrap().starts_with("attachment; filename=\"big.bin\""));
    assert_eq!(res.into_body().collect().await.unwrap().to_bytes().to_vec(), big);

    let (status, body) = send(&h.app, get("/api/gw/fake/sandboxes/sb/files?path=/sandbox")).await;
    assert_eq!(status, StatusCode::OK);
    let names: Vec<_> = body["entries"].as_array().unwrap().iter().map(|e| e["name"].clone()).collect();
    assert_eq!(names, [json!("a"), json!("b.txt")], "directories first");

    let (status, body) = send(&h.app, get("/api/gw/fake/sandboxes/sb/files/content?path=/missing")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "not a regular file: /missing");

    let (status, _) = send(&h.app, get("/api/gw/fake/sandboxes/sb/files?path=/sandbox/../etc")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(h.audit.tail(10)[0]["method"], "UploadFile");
}

#[tokio::test]
async fn file_writes_are_refused_in_read_only_mode() {
    let h = harness(true).await;
    let req = Request::post("/api/gw/fake/sandboxes/sb/files/mkdir?path=/sandbox/x")
        .header("host", HOST)
        .header("origin", format!("http://{HOST}"))
        .header("x-csrf-token", CSRF)
        .body(Body::empty())
        .unwrap();
    assert_eq!(send(&h.app, req).await.0, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn about_reports_versions_without_an_update_check() {
    let h = harness(false).await;
    let (status, body) = send(&h.app, get("/api/about")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(body["repository"], "https://github.com/shaharia-lab/openshell-webui");
    assert_eq!(body["update_check"], false);
    assert_eq!(body["latest_release"], Value::Null);
    assert_eq!(body["update_available"], false);
}

/// Serves `tag` as GitHub's latest release and counts the requests.
async fn fake_releases(tag: &'static str) -> (String, Arc<Mutex<usize>>) {
    let hits = Arc::new(Mutex::new(0));
    let counter = hits.clone();
    let app =
        Router::new().route(
            "/latest",
            axum::routing::get(move || {
                *counter.lock().unwrap() += 1;
                async move {
                    axum::Json(json!({ "tag_name": tag, "html_url": format!("https://example.test/releases/{tag}") }))
                }
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{addr}/latest"), hits)
}

#[tokio::test]
async fn about_reports_a_newer_release_and_caches_the_lookup() {
    let (url, hits) = fake_releases("v99.0.0").await;
    let h = harness_with(false, Updates::new(Some(url))).await;
    let (_, body) = send(&h.app, get("/api/about")).await;
    assert_eq!(body["update_check"], true);
    assert_eq!(body["latest_release"], json!({ "version": "99.0.0", "url": "https://example.test/releases/v99.0.0" }));
    assert_eq!(body["update_available"], true);
    send(&h.app, get("/api/about")).await;
    assert_eq!(*hits.lock().unwrap(), 1);
}

#[tokio::test]
async fn about_does_not_offer_an_older_or_unreachable_release() {
    let (url, _) = fake_releases("v0.0.1").await;
    let h = harness_with(false, Updates::new(Some(url))).await;
    let (_, body) = send(&h.app, get("/api/about")).await;
    assert_eq!(body["latest_release"]["version"], "0.0.1");
    assert_eq!(body["update_available"], false);

    let h = harness_with(false, Updates::new(Some("http://127.0.0.1:1/latest".into()))).await;
    let (status, body) = send(&h.app, get("/api/about")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["latest_release"], Value::Null);
    assert_eq!(body["update_available"], false);
}

// ---------- provider models ----------

/// Serves `body` as `/v1/models` and counts the requests.
async fn fake_models(body: Value) -> (SocketAddr, Arc<Mutex<usize>>) {
    fake_models_after(body, Duration::ZERO).await
}

async fn fake_models_after(body: Value, delay: Duration) -> (SocketAddr, Arc<Mutex<usize>>) {
    let hits = Arc::new(Mutex::new(0));
    let counter = hits.clone();
    let app = Router::new().route(
        "/v1/models",
        axum::routing::get(move || {
            *counter.lock().unwrap() += 1;
            let body = body.clone();
            async move {
                tokio::time::sleep(delay).await;
                axum::Json(body)
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (addr, hits)
}

/// A llama.cpp `/v1/models` body with one model.
fn llama_body(model_id: &str) -> Value {
    json!({"object": "list", "data": [{"id": model_id, "owned_by": "llamacpp", "meta": {"n_ctx": 32768}}]})
}

fn local_endpoint(port: u16) -> NetworkEndpoint {
    NetworkEndpoint {
        host: "host.openshell.internal".into(),
        port: port.into(),
        protocol: "rest".into(),
        access: NetworkAccessPreset::ReadWrite.into(),
        ..Default::default()
    }
}

fn provider(ws: &str, name: &str, kind: &str) -> Provider {
    Provider {
        metadata: Some(ObjectMeta { name: name.into(), ..Default::default() }),
        r#type: kind.into(),
        profile_workspace: ws.into(),
        credentials: [("API_KEY".to_owned(), "sk-not-a-real-key".to_owned())].into(),
        ..Default::default()
    }
}

fn inference_profile(endpoints: Vec<NetworkEndpoint>) -> ProviderProfile {
    ProviderProfile { id: "llamacpp-openai".into(), inference_capable: true, endpoints, ..Default::default() }
}

/// A `llamacpp-openai` provider in `ws` whose profile (also in `ws`) points
/// at `host.openshell.internal:{port}`.
fn llama(fake: &FakeGateway, ws: &str, name: &str, port: u16, model_id: &str) {
    let mut p = provider(ws, name, "llamacpp-openai");
    p.config = [("model".to_owned(), model_id.to_owned())].into();
    fake.providers.lock().unwrap().insert((ws.into(), name.into()), p);
    fake.profiles
        .lock()
        .unwrap()
        .insert((ws.into(), "llamacpp-openai".into()), inference_profile(vec![local_endpoint(port)]));
}

async fn models_harness(fake: FakeGateway, allow: Vec<SocketAddr>) -> Harness {
    harness_full(false, Updates::new(None), fake, ModelDiscovery::new(allow)).await
}

fn models_url(name: &str, ws: &str) -> String {
    format!("/api/gw/fake/providers/{name}/models?workspace={ws}")
}

fn unsupported(reason: &str) -> Value {
    json!({"source": "unsupported", "reason": reason})
}

/// A loopback port with nothing listening.
fn closed_port() -> SocketAddr {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap()
}

#[tokio::test]
async fn provider_models_reads_a_loopback_endpoint_per_workspace() {
    let (a, _) = fake_models(llama_body("model-a")).await;
    let (b, _) = fake_models(llama_body("model-b")).await;
    let fake = FakeGateway::default();
    llama(&fake, "a", "llama", a.port(), "model-a");
    llama(&fake, "b", "llama", b.port(), "model-b");
    let h = models_harness(fake, vec![a, b]).await;

    let (status, body) = send(&h.app, get(&models_url("llama", "a"))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body,
        json!({"source": "endpoint", "server": "llamacpp",
               "models": [{"id": "model-a", "status": "loaded", "context": 32768}]})
    );
    let (status, body) = send(&h.app, get(&models_url("llama", "b"))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["models"][0]["id"], "model-b");
    assert!(body.get("error").is_none());
}

#[tokio::test]
async fn provider_models_rejects_bad_scope_and_unknown_providers() {
    let (a, _) = fake_models(llama_body("m")).await;
    let fake = FakeGateway::default();
    llama(&fake, "a", "llama", a.port(), "m");
    let h = models_harness(fake.clone(), vec![a]).await;
    for path in [
        "/api/gw/fake/providers/llama/models",
        "/api/gw/fake/providers/llama/models?workspace=",
        "/api/gw/fake/providers/llama/models?workspace=%2A",
        "/api/gw/fake/providers/bad%20name/models?workspace=a",
    ] {
        let (status, body) = send(&h.app, get(path)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{path}");
        assert!(body["error"].is_string(), "{path}");
    }
    assert_eq!(fake.provider_calls.load(SeqCst), 0);

    let (status, body) = send(&h.app, get(&models_url("missing", "a"))).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body, json!({"error": "provider not found", "code": "NotFound"}));
}

#[tokio::test]
async fn provider_models_never_leak_gateway_error_text() {
    let h = models_harness(FakeGateway::default(), vec!["127.0.0.1:9".parse().unwrap()]).await;
    let res = h.app.clone().oneshot(get(&models_url("leaky", "a"))).await.unwrap();
    assert_eq!(res.status(), StatusCode::BAD_GATEWAY);
    let text = String::from_utf8(res.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap();
    let body: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(body["error"], "provider lookup failed");
    assert!(!text.contains("sk-not-a-real-key"), "{text}");
}

#[tokio::test]
async fn provider_models_is_off_without_an_allowlist() {
    let (a, hits) = fake_models(llama_body("m")).await;
    let fake = FakeGateway::default();
    llama(&fake, "a", "llama", a.port(), "m");
    let h = harness_full(false, Updates::new(None), fake.clone(), ModelDiscovery::new(vec![])).await;
    let (status, body) = send(&h.app, get(&models_url("llama", "a"))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, unsupported("discovery-disabled"));
    assert_eq!(fake.provider_calls.load(SeqCst), 0);
    assert_eq!(*hits.lock().unwrap(), 0);
}

#[tokio::test]
async fn provider_models_skips_remote_gateways() {
    let (a, hits) = fake_models(llama_body("m")).await;
    let fake = FakeGateway::default();
    llama(&fake, "a", "llama", a.port(), "m");
    let h = models_harness(fake.clone(), vec![a]).await;
    let fake_meta: Value =
        serde_json::from_str(&std::fs::read_to_string(h._dir.path().join("gateways/fake/metadata.json")).unwrap())
            .unwrap();
    let far = h._dir.path().join("gateways/far");
    std::fs::create_dir_all(&far).unwrap();
    let meta = json!({ "gateway_endpoint": fake_meta["gateway_endpoint"], "is_remote": true });
    std::fs::write(far.join("metadata.json"), meta.to_string()).unwrap();

    let (status, body) = send(&h.app, get("/api/gw/far/providers/llama/models?workspace=a")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, unsupported("remote-gateway"));
    assert_eq!(fake.provider_calls.load(SeqCst), 0);
    assert_eq!(*hits.lock().unwrap(), 0);
}

#[tokio::test]
async fn provider_models_treats_a_missing_profile_as_not_inference() {
    let (a, _) = fake_models(llama_body("m")).await;
    let fake = FakeGateway::default();
    for (name, kind) in [("nope", "nope"), ("old", "old-gw"), ("chat", "chat-only")] {
        fake.providers.lock().unwrap().insert(("a".into(), name.into()), provider("a", name, kind));
    }
    let not_inference =
        ProviderProfile { inference_capable: false, ..inference_profile(vec![local_endpoint(a.port())]) };
    fake.profiles.lock().unwrap().insert(("a".into(), "chat-only".into()), not_inference);
    let h = models_harness(fake, vec![a]).await;
    for name in ["nope", "old", "chat"] {
        let (status, body) = send(&h.app, get(&models_url(name, "a"))).await;
        assert_eq!(status, StatusCode::OK, "{name}");
        assert_eq!(body, unsupported("not-inference"), "{name}");
    }
}

#[tokio::test]
async fn provider_models_reports_selection_reasons() {
    let allowed: SocketAddr = "127.0.0.1:9".parse().unwrap();
    let fake = FakeGateway::default();
    llama(&fake, "a", "llama", 9999, "m");
    fake.providers.lock().unwrap().insert(("b".into(), "cloud".into()), provider("b", "cloud", "llamacpp-openai"));
    let cloud = NetworkEndpoint { host: "api.openai.com".into(), port: 443, ..local_endpoint(443) };
    fake.profiles.lock().unwrap().insert(("b".into(), "llamacpp-openai".into()), inference_profile(vec![cloud]));
    let h = models_harness(fake, vec![allowed]).await;
    assert_eq!(send(&h.app, get(&models_url("llama", "a"))).await.1, unsupported("endpoint-not-allowed"));
    assert_eq!(send(&h.app, get(&models_url("cloud", "b"))).await.1, unsupported("no-local-endpoint"));
}

#[tokio::test]
async fn provider_models_reports_unreachable_without_detail() {
    let addr = closed_port();
    let fake = FakeGateway::default();
    llama(&fake, "a", "llama", addr.port(), "m");
    let h = models_harness(fake, vec![addr]).await;
    let (status, body) = send(&h.app, get(&models_url("llama", "a"))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({"source": "unreachable", "reason": "refused"}));
}

#[tokio::test]
async fn provider_models_coalesce_distinct_providers_on_one_endpoint() {
    let (a, hits) = fake_models_after(llama_body("m"), Duration::from_millis(100)).await;
    let fake = FakeGateway::default();
    for i in 0..20 {
        llama(&fake, "a", &format!("p{i}"), a.port(), "m");
    }
    let h = models_harness(fake, vec![a]).await;
    let urls: Vec<String> = (0..20).map(|i| models_url(&format!("p{i}"), "a")).collect();
    let results = futures::future::join_all(urls.iter().map(|u| send(&h.app, get(u)))).await;
    for (status, body) in results {
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["source"], "endpoint", "{body}");
    }
    assert_eq!(*hits.lock().unwrap(), 1);
}

#[tokio::test]
async fn provider_models_revalidate_within_the_ttl() {
    let (a, hits) = fake_models(llama_body("m")).await;
    let fake = FakeGateway::default();
    llama(&fake, "a", "llama", a.port(), "m");
    let h = models_harness(fake.clone(), vec![a]).await;
    assert_eq!(send(&h.app, get(&models_url("llama", "a"))).await.1["source"], "endpoint");
    assert_eq!(*hits.lock().unwrap(), 1);

    fake.profiles
        .lock()
        .unwrap()
        .insert(("a".into(), "llamacpp-openai".into()), inference_profile(vec![local_endpoint(9999)]));
    assert_eq!(send(&h.app, get(&models_url("llama", "a"))).await.1, unsupported("endpoint-not-allowed"));

    fake.providers.lock().unwrap().clear();
    let (status, body) = send(&h.app, get(&models_url("llama", "a"))).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"], "provider not found");
    assert_eq!(fake.provider_calls.load(SeqCst), 3);
    assert_eq!(*hits.lock().unwrap(), 1);
}

#[tokio::test]
async fn provider_models_bound_concurrency_and_time() {
    let (a, _) = fake_models(llama_body("m")).await;
    let fake = FakeGateway { provider_gate: Some(Arc::new(Notify::new())), ..FakeGateway::default() };
    llama(&fake, "a", "llama", a.port(), "m");
    let limits = Limits { lookup_deadline: Duration::from_millis(300), concurrency: 4, ..Limits::default() };
    let h = harness_full(false, Updates::new(None), fake.clone(), ModelDiscovery::with_limits(vec![a], limits)).await;
    let url = models_url("llama", "a");
    let lookups = futures::future::join_all((0..5).map(|_| send(&h.app, get(&url))));
    // Measured while all four permits are held: once the first four time
    // out, the fifth may get a permit just before its own deadline.
    let while_held = async {
        tokio::time::sleep(Duration::from_millis(150)).await;
        fake.provider_calls.load(SeqCst)
    };
    let (results, calls) = tokio::join!(lookups, while_held);
    assert_eq!(calls, 4, "the fifth lookup must wait for a permit");
    for (status, body) in results {
        assert_eq!(status, StatusCode::GATEWAY_TIMEOUT);
        assert_eq!(body, json!({"error": "provider lookup timed out"}));
    }
}

#[tokio::test]
async fn provider_models_recover_after_a_cancelled_lookup() {
    let (a, hits) = fake_models_after(llama_body("m"), Duration::from_millis(600)).await;
    let fake = FakeGateway::default();
    llama(&fake, "a", "llama", a.port(), "m");
    let limits = Limits {
        lookup_deadline: Duration::from_millis(300),
        fetch_timeout: Duration::from_secs(2),
        ..Limits::default()
    };
    let h = harness_full(false, Updates::new(None), fake, ModelDiscovery::with_limits(vec![a], limits)).await;
    let (status, body) = send(&h.app, get(&models_url("llama", "a"))).await;
    assert_eq!(status, StatusCode::GATEWAY_TIMEOUT);
    assert_eq!(body["error"], "provider lookup timed out");
    tokio::time::sleep(Duration::from_millis(700)).await;
    let (status, body) = send(&h.app, get(&models_url("llama", "a"))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["source"], "endpoint");
    assert_eq!(*hits.lock().unwrap(), 1);
}

#[tokio::test]
async fn provider_models_work_in_read_only_mode_without_writes() {
    let (a, _) = fake_models(llama_body("m")).await;
    let fake = FakeGateway::default();
    llama(&fake, "a", "llama", a.port(), "m");
    let h = harness_full(true, Updates::new(None), fake.clone(), ModelDiscovery::new(vec![a])).await;
    let (status, body) = send(&h.app, get(&models_url("llama", "a"))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["source"], "endpoint");
    assert!(fake.deletes.lock().unwrap().is_empty());
    assert!(fake.profile_deletes.lock().unwrap().is_empty());
    assert!(h.audit.tail(10).is_empty());
}

#[tokio::test]
async fn provider_models_route_is_behind_the_host_guard() {
    let (a, _) = fake_models(llama_body("m")).await;
    let fake = FakeGateway::default();
    llama(&fake, "a", "llama", a.port(), "m");
    let h = models_harness(fake.clone(), vec![a]).await;
    let req = Request::get(models_url("llama", "a")).header("host", "evil.example:8787").body(Body::empty()).unwrap();
    assert_eq!(send(&h.app, req).await.0, StatusCode::MISDIRECTED_REQUEST);
    assert_eq!(fake.provider_calls.load(SeqCst), 0);
}
