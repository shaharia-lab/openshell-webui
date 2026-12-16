//! End-to-end tests of the HTTP API against an in-process fake gateway.

mod common;

use std::{
    net::SocketAddr,
    sync::{Arc, Mutex},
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
    error::{status_with_error_info, status_with_reason},
    gateway::{Gateways, Registry, registry_write::RegistryWriter},
    http::router,
    local::gateway_log::LogSource,
    oauth,
    proto::{POOL, SERVICES},
    proto::{
        api::{
            open_shell_server::{OpenShell, OpenShellServer},
            sandbox_updates_server::{SandboxUpdates, SandboxUpdatesServer},
            service_discovery_server::{ServiceDiscovery, ServiceDiscoveryServer},
            *,
        },
        openshell::datamodel::v1::{ObjectMeta, Provider, workspace_selector},
    },
    reflect, rpcs,
    state::{self, AppState, Inner},
};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio_stream::wrappers::TcpListenerStream;
use tonic::{Response, Status};
use tower::ServiceExt;

const HOST: &str = "127.0.0.1:8787";
const CSRF: &str = "test-csrf-token";
/// A fake value the fake gateway echoes in errors; it must never reach the browser or the audit log.
const SENTINEL: &str = "SENTINEL-not-a-real-secret-7";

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
    /// `ListSecrets` requests received.
    secret_lists: Arc<Mutex<Vec<ListSecretsRequest>>>,
    secret_creates: Arc<Mutex<Vec<CreateSecretRequest>>>,
    secret_updates: Arc<Mutex<Vec<UpdateSecretRequest>>>,
    secret_deletes: Arc<Mutex<Vec<DeleteSecretRequest>>>,
    refresh_configs: Arc<Mutex<Vec<ConfigureProviderRefreshRequest>>>,
}

fn secret(name: &str) -> Secret {
    Secret { metadata: Some(ObjectMeta { name: name.into(), ..Default::default() }), ..Default::default() }
}

fn is_workspace(scope: &Option<openshell_webui::proto::openshell::datamodel::v1::WorkspaceSelector>, ws: &str) -> bool {
    matches!(scope.as_ref().and_then(|w| w.selection.as_ref()), Some(workspace_selector::Selection::Workspace(w)) if w == ws)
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

    /// Two pages (`db`, then `api`); `legacy` is a gateway without secrets.
    async fn list_secrets(
        &self,
        req: tonic::Request<ListSecretsRequest>,
    ) -> Result<Response<ListSecretsResponse>, Status> {
        let req = req.into_inner();
        self.secret_lists.lock().unwrap().push(req.clone());
        if is_workspace(&req.workspace_scope, "legacy") {
            return Err(Status::unimplemented("secrets"));
        }
        let page = match req.page_token.as_str() {
            "" => ListSecretsResponse { secrets: vec![secret("db")], next_page_token: "p2".into() },
            "p2" => ListSecretsResponse { secrets: vec![secret("api")], next_page_token: String::new() },
            other => return Err(Status::invalid_argument(format!("bad token {other}"))),
        };
        Ok(Response::new(page))
    }

    async fn get_secret(&self, req: tonic::Request<GetSecretRequest>) -> Result<Response<SecretResponse>, Status> {
        let req = req.into_inner();
        let mut s = secret(&req.name);
        s.metadata.as_mut().unwrap().resource_version = 4;
        s.refresh_use = Some(SecretRefreshUse { allowed_endpoints: vec!["https://auth.example.test/token".into()] });
        Ok(Response::new(SecretResponse { secret: Some(s) }))
    }

    async fn get_provider(&self, _: tonic::Request<GetProviderRequest>) -> Result<Response<ProviderResponse>, Status> {
        let provider = Provider {
            r#type: "anthropic".into(),
            credentials: [("API_KEY".to_owned(), "sk-not-a-real-key".to_owned())].into(),
            ..Default::default()
        };
        Ok(Response::new(ProviderResponse { provider: Some(provider), ..Default::default() }))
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
        match req.name.as_str() {
            "forbidden" => return Err(Status::permission_denied("not yours")),
            "conflicted" => {
                return Err(status_with_reason(
                    tonic::Code::Aborted,
                    "concurrent modification",
                    "RESOURCE_VERSION_CONFLICT",
                    "openshell.nvidia.com",
                ));
            }
            "sentinel" => {
                return Err(status_with_error_info(
                    tonic::Code::Aborted,
                    "concurrent modification",
                    SENTINEL,
                    "openshell.nvidia.com",
                    &[("hint", SENTINEL)],
                ));
            }
            _ => {}
        }
        self.deletes.lock().unwrap().push(req);
        Ok(Response::new(DeleteSandboxResponse::default()))
    }

    /// Provider `p` fails with a message, an unknown reason and metadata that
    /// all echo a value, as a gateway error about refresh material could;
    /// `echo` fails with the material in the message; others succeed.
    async fn configure_provider_refresh(
        &self,
        req: tonic::Request<ConfigureProviderRefreshRequest>,
    ) -> Result<Response<ConfigureProviderRefreshResponse>, Status> {
        let req = req.into_inner();
        match req.provider.as_str() {
            "p" => {
                return Err(status_with_error_info(
                    tonic::Code::InvalidArgument,
                    &format!("bad material {SENTINEL}"),
                    SENTINEL,
                    "openshell.nvidia.com",
                    &[("hint", SENTINEL)],
                ));
            }
            "echo" => return Err(Status::invalid_argument(format!("bad material {:?}", req.material))),
            _ => {}
        }
        self.refresh_configs.lock().unwrap().push(req);
        Ok(Response::new(ConfigureProviderRefreshResponse::default()))
    }

    async fn create_secret(
        &self,
        req: tonic::Request<CreateSecretRequest>,
    ) -> Result<Response<SecretResponse>, Status> {
        let req = req.into_inner();
        if req.name == "echo" {
            return Err(Status::invalid_argument(format!("bad value {}", req.value)));
        }
        let res = SecretResponse { secret: Some(secret(&req.name)) };
        self.secret_creates.lock().unwrap().push(req);
        Ok(Response::new(res))
    }

    async fn update_secret(
        &self,
        req: tonic::Request<UpdateSecretRequest>,
    ) -> Result<Response<SecretResponse>, Status> {
        let req = req.into_inner();
        match req.name.as_str() {
            "echo" => return Err(Status::invalid_argument(format!("bad value {}", req.value.unwrap_or_default()))),
            "stale" => return Err(Status::failed_precondition("secret resource version is 5, not 4")),
            _ => {}
        }
        let res = SecretResponse { secret: Some(secret(&req.name)) };
        self.secret_updates.lock().unwrap().push(req);
        Ok(Response::new(res))
    }

    async fn delete_secret(
        &self,
        req: tonic::Request<DeleteSecretRequest>,
    ) -> Result<Response<DeleteSecretResponse>, Status> {
        let req = req.into_inner();
        match req.name.as_str() {
            "in-use" => {
                return Err(Status::failed_precondition(
                    "secret 'in-use' is referenced by provider refresh configuration: gh/TOKEN",
                ));
            }
            "forbidden" => return Err(Status::permission_denied("not yours")),
            _ => {}
        }
        self.secret_deletes.lock().unwrap().push(req);
        Ok(Response::new(DeleteSecretResponse::default()))
    }

    async fn delete_provider_profile(
        &self,
        req: tonic::Request<DeleteProviderProfileRequest>,
    ) -> Result<Response<DeleteProviderProfileResponse>, Status> {
        self.profile_deletes.lock().unwrap().push(req.into_inner());
        Ok(Response::new(DeleteProviderProfileResponse::default()))
    }
}

/// The only fake of the `SandboxUpdates` service; later changes extend
/// `update_sandbox` by request name (other names keep this echo).
#[tonic::async_trait]
impl SandboxUpdates for FakeGateway {
    async fn update_sandbox(
        &self,
        req: tonic::Request<UpdateSandboxRequest>,
    ) -> Result<Response<SandboxResponse>, Status> {
        let req = req.into_inner();
        Ok(Response::new(SandboxResponse { sandbox: Some(sandbox(&req.name)), ..Default::default() }))
    }
}

type RouteStream = std::pin::Pin<Box<dyn futures::Stream<Item = Result<WatchServiceRoutesResponse, Status>> + Send>>;

/// The only fake of the `ServiceDiscovery` service; `get_service_route_snapshot`
/// keeps its default `UNIMPLEMENTED` stub.
#[tonic::async_trait]
impl ServiceDiscovery for FakeGateway {
    async fn watch_service_routes(
        &self,
        _: tonic::Request<WatchServiceRoutesRequest>,
    ) -> Result<Response<RouteStream>, Status> {
        let snapshot = |rev: &str| WatchServiceRoutesResponse {
            snapshot: Some(ServiceRouteSnapshot { revision: rev.into(), ..Default::default() }),
        };
        Ok(Response::new(Box::pin(futures::stream::iter([Ok(snapshot("r1")), Ok(snapshot("r2"))]))))
    }
}

struct Harness {
    app: Router,
    fake: FakeGateway,
    audit: AuditLog,
    dir: TempDir,
    state: AppState,
}

async fn harness(read_only: bool) -> Harness {
    harness_with(read_only, Updates::new(None)).await
}

async fn harness_with(read_only: bool, updates: Updates) -> Harness {
    harness_with_oauth(read_only, updates, Some("http://127.0.0.1:8787/callback")).await
}

async fn harness_with_oauth(read_only: bool, updates: Updates, oauth_redirect: Option<&str>) -> Harness {
    let fake = FakeGateway::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = OpenShellServer::new(fake.clone());
    let updates_server = SandboxUpdatesServer::new(fake.clone());
    let discovery_server = ServiceDiscoveryServer::new(fake.clone());
    tokio::spawn(async move {
        tonic::transport::Server::builder()
            .add_service(server)
            .add_service(updates_server)
            .add_service(discovery_server)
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
    let state = AppState::new(Inner {
        gateways: Gateways::new(Registry::new(dir.path()), Duration::from_secs(5)),
        audit: audit.clone(),
        docker: None,
        gateway_logs: LogSource::Files(dir.path().join("logs")),
        read_only,
        csrf_token: CSRF.into(),
        allowed_hosts: state::allowed_hosts(HOST.parse::<SocketAddr>().unwrap(), &[]),
        write_timeout: Duration::from_secs(5),
        updates,
        oauth: oauth::Flows::new(oauth_redirect.map(str::to_owned)),
        registry_writer: RegistryWriter::new(dir.path().to_path_buf()),
        login_epochs: Default::default(),
    });
    let app = router(state.clone());
    Harness { app, fake, audit, dir, state }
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
    assert_eq!(
        body,
        json!({
            "csrf_token": CSRF,
            "read_only": true,
            "registry_writable": true,
            "oauth_redirect_uri": "http://127.0.0.1:8787/callback",
        })
    );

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
async fn session_reports_oauth_unavailable() {
    let h = harness_with_oauth(false, Updates::new(None), None).await;
    let (_, body) = send(&h.app, get("/api/session")).await;
    assert_eq!(body["oauth_redirect_uri"], Value::Null);
    assert_eq!(body["registry_writable"], true);
    assert!(h.state.oauth.redirect_uri().is_none());
}

#[cfg(unix)]
#[tokio::test]
async fn session_reports_a_read_only_registry() {
    use std::os::unix::fs::PermissionsExt;
    let h = harness(false).await;
    let gws = h.dir.path().join("gateways");
    std::fs::set_permissions(&gws, std::fs::Permissions::from_mode(0o555)).unwrap();
    let root = std::fs::write(gws.join(".root-probe"), b"x").is_ok();
    let (_, body) = send(&h.app, get("/api/session")).await;
    std::fs::set_permissions(&gws, std::fs::Permissions::from_mode(0o755)).unwrap();
    if root {
        eprintln!("skipped: running with permission overrides (root)");
        return;
    }
    assert_eq!(body["registry_writable"], false);
    let (_, body) = send(&h.app, get("/api/session")).await;
    assert_eq!(body["registry_writable"], true, "checked on every call");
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

#[tokio::test]
async fn methods_of_other_services_reach_their_own_service() {
    let h = harness(false).await;
    let gws = Gateways::new(Registry::new(h.dir.path()), Duration::from_secs(5));
    let res = gws
        .call_json(
            "fake",
            "UpdateSandbox",
            json!({"workspace_scope": {"workspace": "default"}, "name": "box", "expected_resource_version": 1}),
        )
        .await
        .unwrap();
    assert_eq!(reflect::to_json(&res)["sandbox"]["metadata"]["name"], "box");
}

#[tokio::test]
async fn server_streaming_methods_of_other_services_stream() {
    // PR 5 bridges WatchServiceRoutes to SSE through this path.
    let h = harness(false).await;
    let gws = Gateways::new(Registry::new(h.dir.path()), Duration::from_secs(5));
    let m = reflect::method("WatchServiceRoutes").unwrap();
    let req = reflect::from_json(&m.input(), json!({"workspace_scope": {"workspace": "default"}})).unwrap();
    let mut stream = gws.client("fake").unwrap().server_streaming(&m, req, Duration::from_secs(5)).await.unwrap();
    let mut revisions = vec![];
    while let Some(ev) = stream.message().await.unwrap() {
        revisions.push(reflect::to_json(&ev)["snapshot"]["revision"].clone());
    }
    assert_eq!(revisions, [json!("r1"), json!("r2")]);
}

/// RPCs added between d22394370 and a1efbb38 that PR 1 does not allowlist
/// (from `git diff d22394370 a1efbb38 -- proto/openshell.proto`).
/// One name per line, grouped by the branch that may remove it, so PRs 3 and 4 merge cleanly.
const NEW_AT_A1EFBB38_NOT_ALLOWLISTED: &[&str] = &[
    // PR 3 allowlists these and removes them here:
    "UpdateSandbox",
    "SuspendSandbox",
    "ResumeSandbox",
    // Never allowlisted (operator-only or secret-revealing):
    "RevealSecret",
    "GetSandboxProviderAccessToken",
    "InlineProviderRefreshSecrets",
    "SetSecretRefreshUse",
    // Read through dedicated GET routes only (PR 5 service routes, PR 4 secret reads):
    "GetServiceRouteSnapshot",
    "WatchServiceRoutes",
    "GetSecret",
    "ListSecrets",
];

#[tokio::test]
async fn the_generic_endpoint_refuses_every_method_off_the_allowlist() {
    let h = harness(false).await;
    // Derived: every method of every resolvable service that is not allowlisted.
    let blocked: Vec<String> = SERVICES
        .iter()
        .flat_map(|s| POOL.get_service_by_name(s).unwrap().methods().map(|m| m.name().to_owned()).collect::<Vec<_>>())
        .filter(|n| rpcs::lookup(n).is_none())
        .collect();
    for n in NEW_AT_A1EFBB38_NOT_ALLOWLISTED {
        assert!(blocked.iter().any(|b| b == n), "{n} must exist and be off the allowlist");
    }
    for n in &blocked {
        let (status, body) = send(&h.app, post(&format!("/api/gw/fake/call/{n}"), json!({}))).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{n}");
        assert!(body["error"].as_str().unwrap().contains("method not available in the WebUI"), "{n}");
    }
    assert!(h.audit.tail(1).is_empty(), "refused before the gateway call, so nothing is audited");
}

#[tokio::test]
async fn error_reasons_reach_the_browser_and_the_audit_log() {
    let h = harness(false).await;
    // DeleteSandbox is not in sensitive::SANITIZED, so its message is unchanged.
    let (status, body) = send(&h.app, post("/api/gw/fake/call/DeleteSandbox", json!({"name": "conflicted"}))).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(
        body,
        json!({"error": "concurrent modification", "code": "Aborted", "reason": "RESOURCE_VERSION_CONFLICT"})
    );
    let entry = &h.audit.tail(1)[0];
    assert_eq!(entry["result"], "Aborted");
    assert_eq!(entry["error"], "concurrent modification");
    assert_eq!(entry["reason"], "RESOURCE_VERSION_CONFLICT");

    let (_, body) = send(&h.app, post("/api/gw/fake/call/DeleteSandbox", json!({"name": "forbidden"}))).await;
    assert!(body.get("reason").is_none());
    assert!(h.audit.tail(1)[0].get("reason").is_none());
}

#[tokio::test]
async fn untrusted_error_details_never_reach_the_browser_or_the_audit_log() {
    let h = harness(false).await;
    // Sanitized method: message, unknown reason and metadata all withheld.
    let (status, body) = send(
        &h.app,
        post(
            "/api/gw/fake/call/ConfigureProviderRefresh?workspace=default",
            json!({"provider": "p", "credential_key": "k"}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body, json!({"error": "gateway rejected a field", "code": "InvalidArgument"}));
    // Unsanitized method: message passes through as today, but the unknown reason and metadata do not.
    let (_, body2) =
        send(&h.app, post("/api/gw/fake/call/DeleteSandbox?workspace=default", json!({"name": "sentinel"}))).await;
    assert!(body2.get("reason").is_none());
    for b in [&body, &body2] {
        assert!(!b.to_string().contains(SENTINEL), "{b}");
    }
    let audit = std::fs::read_to_string(h.audit.path()).unwrap();
    assert!(!audit.contains(SENTINEL), "audit file leaks the sentinel");
    assert!(audit.contains("gateway rejected a field"), "the sanitized call is audited with the fixed text");
}

#[tokio::test]
async fn malformed_bodies_of_sanitized_methods_get_a_fixed_message() {
    let h = harness(false).await;
    let (status, body) = send(
        &h.app,
        post(
            "/api/gw/fake/call/ConfigureProviderRefresh",
            json!({"provider": "p", "material": {"token": 7}, "unknown_field": SENTINEL}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body, json!({"error": "invalid request body"}));

    // The secret writes (PR 4): a wrong type, an unknown field, not JSON at all.
    for raw in
        [r#"{"name":"db","value":12345678}"#, r#"{"name":"db","valu":"x"}"#, "not json not-a-real-secret-value-7f3a"]
    {
        let req = Request::post("/api/gw/fake/call/CreateSecret?workspace=team")
            .header("host", HOST)
            .header("origin", format!("http://{HOST}"))
            .header("x-csrf-token", CSRF)
            .body(Body::from(raw))
            .unwrap();
        let (s, b) = send(&h.app, req).await;
        assert_eq!((s, b["error"].as_str()), (StatusCode::BAD_REQUEST, Some("invalid request body")), "{raw}");
        assert!(!b.to_string().contains("12345678") && !b.to_string().contains("not-a-real"));
    }
    assert!(h.fake.secret_creates.lock().unwrap().is_empty());
}

#[tokio::test]
async fn secret_reads_need_a_named_workspace() {
    let h = harness(false).await;
    let (s, b) = send(&h.app, get("/api/gw/fake/secrets?workspace=*")).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    assert_eq!(b["error"], "pick one workspace: secrets are per workspace");
    assert!(h.fake.secret_lists.lock().unwrap().is_empty());
    let (s, b) = send(&h.app, get("/api/gw/fake/secrets?workspace=team")).await;
    assert_eq!(s, StatusCode::OK);
    let names: Vec<_> = b["secrets"].as_array().unwrap().iter().map(|s| s["metadata"]["name"].clone()).collect();
    assert_eq!(names, [json!("db"), json!("api")]);
    assert_eq!(
        h.fake.secret_lists.lock().unwrap()[0].workspace_scope.clone().and_then(|w| w.selection),
        Some(workspace_selector::Selection::Workspace("team".into()))
    );
    let (s, b) = send(&h.app, get("/api/gw/fake/secrets/db?workspace=team")).await;
    assert_eq!((s, b["secret"]["metadata"]["resource_version"].clone()), (StatusCode::OK, json!("4")));
    assert_eq!(send(&h.app, get("/api/gw/fake/secrets/db?workspace=*")).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(send(&h.app, get("/api/gw/fake/secrets/bad%20name")).await.0, StatusCode::BAD_REQUEST);
    let (s, b) = send(&h.app, get("/api/gw/fake/secrets?workspace=legacy")).await;
    assert_eq!((s, b["code"].as_str()), (StatusCode::NOT_IMPLEMENTED, Some("Unimplemented")));
}

/// A fake secret value; it must never reach a response or the audit log.
const VALUE: &str = "not-a-real-secret-value-7f3a";

#[tokio::test]
async fn secret_writes_reach_the_gateway_and_are_audited_without_values() {
    let h = harness(false).await;
    let body = json!({"name": "db", "value": VALUE, "description": "d", "labels": {"k": "v"},
                      "refresh_use": {"allowed_endpoints": ["https://auth.example.test/token"]}});
    let (s, b) = send(&h.app, post("/api/gw/fake/call/CreateSecret?workspace=team", body)).await;
    assert_eq!(s, StatusCode::OK);
    assert!(!b.to_string().contains(VALUE));
    let req = h.fake.secret_creates.lock().unwrap().pop().unwrap();
    assert_eq!(req.value, VALUE);
    assert_eq!(
        req.workspace_scope.and_then(|w| w.selection),
        Some(workspace_selector::Selection::Workspace("team".into()))
    );
    let audit = std::fs::read_to_string(h.audit.path()).unwrap();
    assert!(!audit.contains(VALUE));
    let entry = &h.audit.tail(1)[0];
    assert_eq!((entry["method"].as_str(), entry["result"].as_str()), (Some("CreateSecret"), Some("ok")));
    assert_eq!(entry["target"], json!({"name": "db"}));
}

#[tokio::test]
async fn gateway_errors_echoing_values_are_sanitized() {
    let h = harness(false).await;
    for (method, body) in [
        ("CreateSecret", json!({"name": "echo", "value": VALUE})),
        ("UpdateSecret", json!({"name": "echo", "value": VALUE, "expected_resource_version": "4"})),
        (
            "ConfigureProviderRefresh",
            json!({"provider": "echo", "credential_key": "T", "material": {"client_secret": VALUE}, "secret_material_keys": ["client_secret"]}),
        ),
    ] {
        let (s, b) = send(&h.app, post(&format!("/api/gw/fake/call/{method}?workspace=team"), body)).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{method}");
        assert_eq!(b, json!({"error": "gateway rejected a field", "code": "InvalidArgument"}), "{method}");
    }
    let audit = std::fs::read_to_string(h.audit.path()).unwrap();
    assert!(!audit.contains(VALUE));
    assert!(audit.contains("gateway rejected a field"));
}

#[tokio::test]
async fn secret_writes_need_a_named_workspace() {
    let h = harness(false).await;
    for (m, b) in [
        ("CreateSecret", json!({"name": "db", "value": VALUE})),
        ("UpdateSecret", json!({"name": "db", "description": "x"})),
        ("DeleteSecret", json!({"name": "db"})),
    ] {
        let (s, body) = send(&h.app, post(&format!("/api/gw/fake/call/{m}?workspace=*"), b)).await;
        assert_eq!(
            (s, body["error"].as_str()),
            (StatusCode::BAD_REQUEST, Some("pick one workspace: secrets are per workspace")),
            "{m}"
        );
    }
    assert!(
        h.fake.secret_creates.lock().unwrap().is_empty()
            && h.fake.secret_updates.lock().unwrap().is_empty()
            && h.fake.secret_deletes.lock().unwrap().is_empty()
    );
    assert!(h.audit.tail(1).is_empty(), "refused before the gateway call");
}

#[tokio::test]
async fn update_secret_keeps_field_presence() {
    let h = harness(false).await;
    let body = json!({"name": "db", "description": "", "labels": {"labels": {}}, "expected_resource_version": "4"});
    let (s, _) = send(&h.app, post("/api/gw/fake/call/UpdateSecret?workspace=team", body)).await;
    assert_eq!(s, StatusCode::OK);
    let req = h.fake.secret_updates.lock().unwrap().pop().unwrap();
    assert_eq!(req.value, None);
    assert_eq!(req.description.as_deref(), Some(""));
    assert_eq!(req.labels.map(|l| l.labels.len()), Some(0));
    assert_eq!(req.expected_resource_version, Some(4));

    // Absent fields stay absent.
    let (s, _) = send(&h.app, post("/api/gw/fake/call/UpdateSecret?workspace=team", json!({"name": "db"}))).await;
    assert_eq!(s, StatusCode::OK);
    let req = h.fake.secret_updates.lock().unwrap().pop().unwrap();
    assert_eq!((req.description, req.labels, req.expected_resource_version), (None, None, None));
}

#[tokio::test]
async fn secret_write_categories() {
    let h = harness(false).await;
    let call = |m: &str, b: Value| post(&format!("/api/gw/fake/call/{m}?workspace=team"), b);
    let (s, b) = send(
        &h.app,
        call("UpdateSecret", json!({"name": "stale", "description": "x", "expected_resource_version": "4"})),
    )
    .await;
    assert_eq!(
        (s, b),
        (StatusCode::BAD_REQUEST, json!({"error": "secret changed since it was read", "code": "FailedPrecondition"}))
    );
    let (s, b) = send(&h.app, call("DeleteSecret", json!({"name": "in-use"}))).await;
    assert_eq!(
        (s, b),
        (
            StatusCode::BAD_REQUEST,
            json!({"error": "secret is referenced by a provider refresh configuration", "code": "FailedPrecondition"})
        )
    );
    let (s, b) = send(&h.app, call("DeleteSecret", json!({"name": "forbidden"}))).await;
    assert_eq!((s, b), (StatusCode::FORBIDDEN, json!({"error": "permission denied", "code": "PermissionDenied"})));
    let (s, _) = send(&h.app, call("CreateSecret", json!({"name": "db", "value": "[redacted]"}))).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    assert!(h.fake.secret_creates.lock().unwrap().is_empty(), "a masked value never reaches the gateway");
    for m in ["RevealSecret", "SetSecretRefreshUse"] {
        assert_eq!(send(&h.app, call(m, json!({"name": "db"}))).await.0, StatusCode::NOT_FOUND, "{m}");
    }
}

#[tokio::test]
async fn secret_writes_are_refused_in_read_only_mode() {
    let h = harness(true).await;
    for (m, b) in [
        ("CreateSecret", json!({"name": "db", "value": VALUE})),
        ("UpdateSecret", json!({"name": "db", "description": "x"})),
        ("DeleteSecret", json!({"name": "db"})),
    ] {
        assert_eq!(
            send(&h.app, post(&format!("/api/gw/fake/call/{m}?workspace=team"), b)).await.0,
            StatusCode::FORBIDDEN,
            "{m}"
        );
    }
    assert!(
        h.fake.secret_creates.lock().unwrap().is_empty()
            && h.fake.secret_updates.lock().unwrap().is_empty()
            && h.fake.secret_deletes.lock().unwrap().is_empty()
    );
    assert_eq!(send(&h.app, get("/api/gw/fake/secrets?workspace=team")).await.0, StatusCode::OK);
}

#[tokio::test]
async fn refresh_material_from_a_secret_reaches_the_gateway() {
    let h = harness(false).await;
    let body = json!({"provider": "gh", "credential_key": "T", "material": {"client_id": "abc"},
                      "material_secrets": {"client_secret": "oauth-client"},
                      "secret_material_keys": ["client_id", "client_secret"]});
    let (s, _) = send(&h.app, post("/api/gw/fake/call/ConfigureProviderRefresh?workspace=team", body)).await;
    assert_eq!(s, StatusCode::OK);
    let req = h.fake.refresh_configs.lock().unwrap().pop().unwrap();
    assert_eq!(req.material, [("client_id".to_owned(), "abc".to_owned())].into());
    assert_eq!(req.material_secrets, [("client_secret".to_owned(), "oauth-client".to_owned())].into());
    assert_eq!(req.secret_material_keys, ["client_id", "client_secret"]);
}

// --- gateway login and logout (PR 12) ----------------------------------------

mod gateway_auth {
    use std::{collections::HashMap, os::unix::fs::PermissionsExt, path::PathBuf};

    use common::fake_issuer::{FAKE_ACCESS, FakeIssuer, TokenMode};
    use openshell_webui::{gateway::login, oauth::OAuthError};

    use super::*;

    fn tok(c: &str) -> String {
        format!("fake-access-for-{c}")
    }

    fn rtok(c: &str) -> String {
        format!("fake-refresh-for-{c}")
    }

    fn gw_dir(h: &Harness, name: &str) -> PathBuf {
        h.dir.path().join("gateways").join(name)
    }

    fn add_oidc_gateway(h: &Harness, name: &str, issuer: &str, extra: Value) {
        let mut meta = json!({"gateway_endpoint": "https://127.0.0.1:1", "auth_mode": "oidc", "oidc_issuer": issuer});
        for (k, v) in extra.as_object().cloned().unwrap_or_default() {
            meta[k] = v;
        }
        std::fs::create_dir_all(gw_dir(h, name)).unwrap();
        std::fs::write(gw_dir(h, name).join("metadata.json"), meta.to_string()).unwrap();
    }

    async fn login_req(h: &Harness, name: &str) -> (StatusCode, Value) {
        send(&h.app, post(&format!("/api/gateways/{name}/login"), json!({}))).await
    }

    async fn logout_req(h: &Harness, name: &str) -> (StatusCode, Value) {
        send(&h.app, post(&format!("/api/gateways/{name}/logout"), json!({}))).await
    }

    fn query(url: &str) -> HashMap<String, String> {
        url::Url::parse(url).unwrap().query_pairs().into_owned().collect()
    }

    /// Starts a login; returns `(flow_id, state)`.
    async fn start_login(h: &Harness, name: &str) -> (String, String) {
        let (status, body) = login_req(h, name).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let state = query(body["authorize_url"].as_str().unwrap())["state"].clone();
        (body["flow_id"].as_str().unwrap().to_owned(), state)
    }

    async fn fetch_text(app: &Router, req: Request<Body>) -> (StatusCode, String) {
        let res = app.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        (status, String::from_utf8_lossy(&bytes).into_owned())
    }

    async fn callback(app: &Router, state: &str, code: &str) -> StatusCode {
        fetch_text(app, get(&format!("/callback?state={state}&code={code}"))).await.0
    }

    async fn flow(h: &Harness, id: &str) -> Value {
        send(&h.app, get(&format!("/api/oauth/flows/{id}"))).await.1
    }

    async fn wait_flow(h: &Harness, id: &str, status: &str) {
        for _ in 0..300 {
            if flow(h, id).await["status"] == status {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("flow {id} never reached {status}: {}", flow(h, id).await);
    }

    fn token_json(h: &Harness, name: &str) -> Option<Value> {
        std::fs::read(gw_dir(h, name).join("oidc_token.json")).ok().map(|b| serde_json::from_slice(&b).unwrap())
    }

    fn marker(h: &Harness, name: &str) -> bool {
        gw_dir(h, name).join("oidc_login_prompt_required").exists()
    }

    fn mode(path: &std::path::Path) -> u32 {
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    fn audits(h: &Harness, method: &str) -> Vec<Value> {
        h.audit.tail(100).into_iter().filter(|e| e["method"] == method).collect()
    }

    async fn summary(h: &Harness, name: &str) -> Value {
        let (_, body) = send(&h.app, get("/api/gateways")).await;
        body.as_array().unwrap().iter().find(|g| g["name"] == name).unwrap()["oidc_token"].clone()
    }

    #[tokio::test]
    async fn login_round_trip_writes_the_cli_bundle() {
        let h = harness(false).await;
        let iss = FakeIssuer::start().await;
        iss.set_mode(TokenMode::PerCodeTokens);
        add_oidc_gateway(
            &h,
            "corp",
            &iss.issuer,
            json!({"oidc_client_id":"webui-test","oidc_audience":"api://gw","oidc_scopes":"profile"}),
        );
        assert_eq!(summary(&h, "corp").await, "missing");
        let (status, body) = login_req(&h, "corp").await;
        assert_eq!(status, StatusCode::OK);
        let mut keys: Vec<_> = body.as_object().unwrap().keys().cloned().collect();
        keys.sort();
        assert_eq!(keys, ["authorize_url", "flow_id"]);
        let url = body["authorize_url"].as_str().unwrap();
        assert!(url.starts_with(&format!("{}/authorize?", iss.issuer)), "{url}");
        let q = query(url);
        assert_eq!(q["fixed"], "1");
        assert_eq!(q["client_id"], "webui-test");
        assert_eq!(q["scope"], "openid profile");
        assert_eq!(q["audience"], "api://gw");
        assert_eq!(q["code_challenge_method"], "S256");
        assert!(!q.contains_key("prompt"));
        let id = body["flow_id"].as_str().unwrap();

        assert_eq!(callback(&h.app, &q["state"], "c1").await, StatusCode::OK);
        assert_eq!(flow(&h, id).await["status"], "succeeded");
        let file = gw_dir(&h, "corp").join("oidc_token.json");
        assert_eq!(
            token_json(&h, "corp").unwrap(),
            json!({"access_token": tok("c1"), "refresh_token": rtok("c1"), "issuer": iss.issuer, "client_id": "webui-test"})
        );
        assert_eq!(mode(&file), 0o600);
        assert_eq!(summary(&h, "corp").await, "valid");
        let entries = audits(&h, "GatewayLogin");
        assert_eq!(entries.len(), 1);
        assert_eq!((entries[0]["gateway"].as_str(), entries[0]["result"].as_str()), (Some("corp"), Some("ok")));
        // A plaintext gateway carries no summary.
        let (_, list) = send(&h.app, get("/api/gateways")).await;
        assert!(list.as_array().unwrap().iter().find(|g| g["name"] == "fake").unwrap().get("oidc_token").is_none());
    }

    #[tokio::test]
    async fn logout_then_login_prompts_again() {
        let h = harness(false).await;
        let iss = FakeIssuer::start().await;
        iss.set_mode(TokenMode::PerCodeTokens);
        add_oidc_gateway(&h, "corp", &iss.issuer, json!({}));
        let (_, state) = start_login(&h, "corp").await;
        assert_eq!(callback(&h.app, &state, "c1").await, StatusCode::OK);
        assert_eq!(logout_req(&h, "corp").await, (StatusCode::OK, json!({})));
        assert!(token_json(&h, "corp").is_none());
        assert!(marker(&h, "corp"));
        assert_eq!(audits(&h, "GatewayLogout").last().unwrap()["result"], "ok");
        assert_eq!(summary(&h, "corp").await, "missing");

        let (status, body) = login_req(&h, "corp").await;
        assert_eq!(status, StatusCode::OK);
        let q = query(body["authorize_url"].as_str().unwrap());
        assert_eq!(q["prompt"], "login");
        assert_eq!(callback(&h.app, &q["state"], "c2").await, StatusCode::OK);
        assert!(!marker(&h, "corp"));
        assert_eq!(token_json(&h, "corp").unwrap()["access_token"], tok("c2"));
    }

    #[tokio::test]
    async fn logout_without_token_succeeds_and_sets_marker() {
        let h = harness(false).await;
        add_oidc_gateway(&h, "corp", "https://idp.test", json!({}));
        assert_eq!(logout_req(&h, "corp").await, (StatusCode::OK, json!({})));
        assert_eq!(std::fs::read(gw_dir(&h, "corp").join("oidc_login_prompt_required")).unwrap(), b"1\n");
        assert_eq!(mode(&gw_dir(&h, "corp").join("oidc_login_prompt_required")), 0o600);
        assert!(token_json(&h, "corp").is_none());
        assert_eq!(audits(&h, "GatewayLogout").len(), 1);
    }

    #[tokio::test]
    async fn logout_cancels_a_pending_login() {
        let h = harness(false).await;
        let iss = FakeIssuer::start().await;
        iss.set_mode(TokenMode::PerCodeTokens);
        add_oidc_gateway(&h, "corp", &iss.issuer, json!({}));
        let (id, state) = start_login(&h, "corp").await;
        assert_eq!(logout_req(&h, "corp").await.0, StatusCode::OK);
        assert_eq!(flow(&h, &id).await["status"], "cancelled");
        assert_eq!(callback(&h.app, &state, "c1").await, StatusCode::FORBIDDEN);
        assert!(iss.token_requests().is_empty());
        assert!(token_json(&h, "corp").is_none());
        assert!(marker(&h, "corp"));
        let logins = audits(&h, "GatewayLogin");
        assert_eq!(logins.len(), 1);
        assert_eq!(logins[0]["error"], oauth::CANCELLED_TEXT);
        assert_eq!(audits(&h, "GatewayLogout").len(), 1);
        assert_eq!(audits(&h, "GatewayLogout")[0]["result"], "ok");
    }

    #[tokio::test]
    async fn logout_during_token_exchange_wins() {
        let h = harness(false).await;
        let iss = FakeIssuer::start().await;
        iss.set_mode(TokenMode::Slow(Duration::from_millis(500)));
        add_oidc_gateway(&h, "corp", &iss.issuer, json!({}));
        let (id, state) = start_login(&h, "corp").await;
        let app = h.app.clone();
        let cb = tokio::spawn(async move { callback(&app, &state, "c1").await });
        wait_flow(&h, &id, "completing").await;
        assert_eq!(logout_req(&h, "corp").await.0, StatusCode::OK);
        assert_eq!(cb.await.unwrap(), StatusCode::CONFLICT);
        assert_eq!(flow(&h, &id).await["status"], "cancelled");
        assert!(token_json(&h, "corp").is_none());
        assert!(marker(&h, "corp"));
        let logins = audits(&h, "GatewayLogin");
        assert_eq!(logins.len(), 1);
        assert_eq!(logins[0]["error"], oauth::CANCELLED_TEXT);
    }

    /// The narrower window: the exchange is done and `on_tokens` waits for
    /// the registry transaction when the logout lands. The completion sees
    /// the cancellation inside the transaction and does not commit.
    #[tokio::test]
    async fn logout_while_completion_waits_for_the_lock_wins() {
        let h = harness(false).await;
        let iss = FakeIssuer::start().await;
        iss.set_mode(TokenMode::PerCodeTokens);
        add_oidc_gateway(&h, "corp", &iss.issuer, json!({}));
        let (id, state) = start_login(&h, "corp").await;
        let held = h.state.registry_writer.transaction("corp").await;
        let app = h.app.clone();
        let cb = tokio::spawn(async move { callback(&app, &state, "c1").await });
        for _ in 0..300 {
            if !iss.token_requests().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(flow(&h, &id).await["status"], "completing");
        let app = h.app.clone();
        let lo = tokio::spawn(async move { send(&app, post("/api/gateways/corp/logout", json!({}))).await });
        tokio::time::sleep(Duration::from_millis(50)).await;
        drop(held);
        assert_eq!(cb.await.unwrap(), StatusCode::CONFLICT);
        assert_eq!(lo.await.unwrap().0, StatusCode::OK);
        assert_eq!(flow(&h, &id).await["status"], "cancelled");
        assert!(token_json(&h, "corp").is_none());
        assert!(marker(&h, "corp"));
        let logins = audits(&h, "GatewayLogin");
        assert_eq!(logins.len(), 1);
        assert_eq!(logins[0]["error"], oauth::CANCELLED_TEXT);
    }

    #[tokio::test]
    async fn endpoint_change_during_authorization_is_refused() {
        let h = harness(false).await;
        let iss = FakeIssuer::start().await;
        iss.set_mode(TokenMode::PerCodeTokens);
        add_oidc_gateway(&h, "corp", &iss.issuer, json!({}));
        let (id, state) = start_login(&h, "corp").await;
        add_oidc_gateway(&h, "corp", &iss.issuer, json!({"gateway_endpoint": "https://127.0.0.1:2"}));
        assert_eq!(callback(&h.app, &state, "c1").await, StatusCode::BAD_REQUEST);
        let f = flow(&h, &id).await;
        assert_eq!((f["status"].as_str(), f["error"].as_str()), (Some("failed"), Some(login::GATEWAY_CHANGED)));
        assert!(token_json(&h, "corp").is_none());
        assert_eq!(audits(&h, "GatewayLogin")[0]["error"], login::GATEWAY_CHANGED);
    }

    #[tokio::test]
    async fn gateway_deleted_and_recreated_is_refused() {
        let h = harness(false).await;
        let iss = FakeIssuer::start().await;
        iss.set_mode(TokenMode::PerCodeTokens);
        add_oidc_gateway(&h, "corp", &iss.issuer, json!({}));
        let (id, state) = start_login(&h, "corp").await;
        std::fs::remove_dir_all(gw_dir(&h, "corp")).unwrap();
        callback(&h.app, &state, "c1").await;
        let f = flow(&h, &id).await;
        assert_eq!((f["status"].as_str(), f["error"].as_str()), (Some("failed"), Some(login::GATEWAY_GONE)));
        assert!(!gw_dir(&h, "corp").exists());

        add_oidc_gateway(&h, "corp", &iss.issuer, json!({}));
        let (id, state) = start_login(&h, "corp").await;
        std::fs::remove_dir_all(gw_dir(&h, "corp")).unwrap();
        add_oidc_gateway(&h, "corp", &iss.issuer, json!({"oidc_client_id": "someone-else"}));
        callback(&h.app, &state, "c2").await;
        let f = flow(&h, &id).await;
        assert_eq!((f["status"].as_str(), f["error"].as_str()), (Some("failed"), Some(login::GATEWAY_CHANGED)));
        assert!(token_json(&h, "corp").is_none());
    }

    #[tokio::test]
    async fn two_logins_only_the_newest_commits() {
        let h = harness(false).await;
        let iss = FakeIssuer::start().await;
        iss.set_mode(TokenMode::PerCodeTokens);
        add_oidc_gateway(&h, "corp", &iss.issuer, json!({}));
        // (a) The older one is still pending: the newer start cancels it.
        let (id1, s1) = start_login(&h, "corp").await;
        let (_id2, s2) = start_login(&h, "corp").await;
        assert_eq!(flow(&h, &id1).await["status"], "cancelled");
        assert_eq!(audits(&h, "GatewayLogin").len(), 1);
        assert_eq!(callback(&h.app, &s2, "c2").await, StatusCode::OK);
        assert_eq!(callback(&h.app, &s1, "c1").await, StatusCode::FORBIDDEN);
        let reqs = iss.token_requests();
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0]["code"], "c2");
        assert_eq!(token_json(&h, "corp").unwrap()["access_token"], tok("c2"));

        // (b) The older one is exchanging: the newer start is refused.
        iss.set_mode(TokenMode::Slow(Duration::from_millis(500)));
        let (id1, s1) = start_login(&h, "corp").await;
        let app = h.app.clone();
        let cb = tokio::spawn(async move { callback(&app, &s1, "c1").await });
        wait_flow(&h, &id1, "completing").await;
        assert_eq!(
            login_req(&h, "corp").await,
            (StatusCode::CONFLICT, json!({"error": "a sign-in for this is already completing; wait for it to finish"}))
        );
        assert_eq!(cb.await.unwrap(), StatusCode::OK);
        // Slow answers with the fixed token set, not per code.
        assert_eq!(token_json(&h, "corp").unwrap()["access_token"], FAKE_ACCESS);

        let mut names: Vec<String> = std::fs::read_dir(gw_dir(&h, "corp"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(names, ["metadata.json", "oidc_token.json"]);
        assert_eq!(mode(&gw_dir(&h, "corp").join("oidc_token.json")), 0o600);
    }

    /// Login A waits in discovery while, optionally, a logout runs and login B starts;
    /// then A's discovery answers. A is refused with `refusal` and B, still
    /// pending, completes and stores its token.
    async fn overtaken_start(logout_between: bool, refusal: &str) {
        let h = harness(false).await;
        let iss = FakeIssuer::start().await;
        iss.set_mode(TokenMode::PerCodeTokens);
        add_oidc_gateway(&h, "corp", &iss.issuer, json!({}));
        let mut gate = iss.gate_discovery();
        let app = h.app.clone();
        let a = tokio::spawn(async move { send(&app, post("/api/gateways/corp/login", json!({}))).await });
        gate.arrived().await;
        if logout_between {
            assert_eq!(logout_req(&h, "corp").await.0, StatusCode::OK);
        }
        let (id, state) = start_login(&h, "corp").await;
        gate.release();
        assert_eq!(a.await.unwrap(), (StatusCode::CONFLICT, json!({ "error": refusal })));

        assert_eq!(flow(&h, &id).await["status"], "pending");
        assert!(audits(&h, "GatewayLogin").is_empty());
        assert_eq!(callback(&h.app, &state, "b1").await, StatusCode::OK);
        assert_eq!(flow(&h, &id).await["status"], "succeeded");
        assert_eq!(token_json(&h, "corp").unwrap()["access_token"], tok("b1"));
        assert_eq!(audits(&h, "GatewayLogin").len(), 1);
    }

    #[tokio::test]
    async fn start_overtaken_by_a_logout_does_not_replace_a_newer_login() {
        overtaken_start(true, login::LOGGED_OUT_DURING_SIGN_IN).await;
    }

    #[tokio::test]
    async fn start_overtaken_by_a_newer_start_does_not_replace_it() {
        overtaken_start(false, oauth::CANCELLED_TEXT).await;
    }

    #[tokio::test]
    async fn idp_refresh_and_expiry_variants_are_stored_like_the_cli() {
        let h = harness(false).await;
        let iss = FakeIssuer::start().await;
        add_oidc_gateway(&h, "corp", &iss.issuer, json!({}));
        for (m, check) in [
            (TokenMode::Minimal, "minimal"),
            (TokenMode::MissingRefresh, "missing"),
            (TokenMode::BlankRefresh, "blank"),
        ] {
            iss.set_mode(m);
            let (_, state) = start_login(&h, "corp").await;
            assert_eq!(callback(&h.app, &state, "c1").await, StatusCode::OK, "{check}");
            let t = token_json(&h, "corp").unwrap();
            let mut keys: Vec<_> = t.as_object().unwrap().keys().cloned().collect();
            keys.sort();
            match check {
                "minimal" => assert_eq!(keys, ["access_token", "client_id", "issuer"]),
                "missing" => assert_eq!(keys, ["access_token", "client_id", "expires_at", "issuer"]),
                _ => assert_eq!(t["refresh_token"], ""),
            }
            assert_eq!(summary(&h, "corp").await, "valid", "{check}");
        }
    }

    #[tokio::test]
    async fn issuer_with_trailing_slash_signs_in_and_is_stored_verbatim() {
        let h = harness(false).await;
        let iss = FakeIssuer::start().await;
        let issuer = format!("{}/", iss.issuer);
        add_oidc_gateway(&h, "corp", &issuer, json!({}));
        let (_, state) = start_login(&h, "corp").await;
        assert_eq!(callback(&h.app, &state, "c1").await, StatusCode::OK);
        assert_eq!(token_json(&h, "corp").unwrap()["issuer"], issuer);
    }

    #[tokio::test]
    async fn login_refusals_use_fixed_texts() {
        let h = harness(false).await;
        let iss = FakeIssuer::start().await;
        let err = |m: &str| json!({ "error": m });
        assert_eq!(login_req(&h, "fake").await, (StatusCode::BAD_REQUEST, err(login::NOT_OIDC)));
        add_oidc_gateway(&h, "cf", &iss.issuer, json!({"auth_mode": "cloudflare_jwt"}));
        assert_eq!(login_req(&h, "cf").await, (StatusCode::BAD_REQUEST, err(login::CLOUDFLARE_USE_CLI)));
        add_oidc_gateway(&h, "noiss", &iss.issuer, json!({"oidc_issuer": null}));
        assert_eq!(login_req(&h, "noiss").await, (StatusCode::BAD_REQUEST, err(login::NO_ISSUER)));

        let closed = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            format!("http://{}", l.local_addr().unwrap())
        };
        add_oidc_gateway(&h, "closed", &closed, json!({}));
        assert_eq!(login_req(&h, "closed").await, (StatusCode::BAD_GATEWAY, err(OAuthError::Unreachable.text())));
        add_oidc_gateway(&h, "corp", &iss.issuer, json!({}));
        iss.set_discovery(
            json!({"issuer": "http://other.test", "authorization_endpoint": format!("{}/authorize", iss.issuer),
                                  "token_endpoint": format!("{}/token", iss.issuer)}),
        );
        assert_eq!(login_req(&h, "corp").await, (StatusCode::BAD_GATEWAY, err(OAuthError::IssuerMismatch.text())));
        iss.set_discovery(iss.default_discovery());

        let gws = h.dir.path().join("gateways");
        std::fs::set_permissions(&gws, std::fs::Permissions::from_mode(0o555)).unwrap();
        let probe_ok = std::fs::write(gws.join(".root-probe"), b"").is_ok();
        if !probe_ok {
            assert_eq!(
                login_req(&h, "corp").await,
                (
                    StatusCode::FORBIDDEN,
                    err(openshell_webui::gateway::registry_write::RegistryWriteError::NotWritable.text())
                )
            );
        }
        let _ = std::fs::remove_file(gws.join(".root-probe"));
        std::fs::set_permissions(&gws, std::fs::Permissions::from_mode(0o755)).unwrap();

        // No redirect URI: 503 before any network call (a closed issuer would give 502).
        let off = harness_with_oauth(false, Updates::new(None), None).await;
        add_oidc_gateway(&off, "closed", &closed, json!({}));
        assert_eq!(login_req(&off, "closed").await, (StatusCode::SERVICE_UNAVAILABLE, err(oauth::NO_REDIRECT_TEXT)));
        assert!(iss.token_requests().is_empty());

        assert_eq!(logout_req(&h, "fake").await, (StatusCode::BAD_REQUEST, err(login::NOT_OIDC)));

        let ro = harness(true).await;
        add_oidc_gateway(&ro, "corp", &iss.issuer, json!({}));
        assert_eq!(login_req(&ro, "corp").await.0, StatusCode::FORBIDDEN);
        assert_eq!(logout_req(&ro, "corp").await.0, StatusCode::FORBIDDEN);
        assert!(!marker(&ro, "corp"));
        assert!(ro.audit.tail(10).is_empty());
    }

    #[tokio::test]
    async fn gateway_auth_routes_validate_names() {
        let h = harness(false).await;
        for name in ["a%20b", "a%2Fb", "..%2Fx", "%2E%2E"] {
            for action in ["login", "logout"] {
                let (status, _) = send(&h.app, post(&format!("/api/gateways/{name}/{action}"), json!({}))).await;
                assert_eq!(status, StatusCode::BAD_REQUEST, "{name} {action}");
            }
        }
        let mut top: Vec<String> = std::fs::read_dir(h.dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        top.sort();
        assert!(top.iter().all(|n| ["gateways", "audit.jsonl"].contains(&n.as_str())), "{top:?}");
        assert_eq!(login_req(&h, "nope").await.0, StatusCode::NOT_FOUND);
        assert_eq!(logout_req(&h, "nope").await.0, StatusCode::NOT_FOUND);
        add_oidc_gateway(&h, "team.gw-1_a", "https://idp.test", json!({}));
        assert_eq!(logout_req(&h, "team.gw-1_a").await.0, StatusCode::OK);
        let no_csrf = Request::post("/api/gateways/team.gw-1_a/logout")
            .header("host", HOST)
            .header("origin", format!("http://{HOST}"))
            .body(Body::empty())
            .unwrap();
        assert_eq!(send(&h.app, no_csrf).await.0, StatusCode::FORBIDDEN);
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
    async fn login_never_leaks_tokens_code_or_verifier() {
        let logs = LogBuf::default();
        let subscriber = tracing_subscriber::fmt()
            .with_env_filter(tracing_subscriber::EnvFilter::new("openshell_webui=trace,tower_http=trace"))
            .with_max_level(tracing::Level::TRACE)
            .with_writer(logs.clone())
            .with_ansi(false)
            .finish();
        // Global: see the same test in tests/oauth.rs.
        tracing::subscriber::set_global_default(subscriber).expect("the only test in api.rs that installs one");

        let h = harness(false).await;
        let iss = FakeIssuer::start().await;
        iss.set_mode(TokenMode::PerCodeTokens);
        add_oidc_gateway(&h, "corp", &iss.issuer, json!({}));
        let mut bodies = Vec::new();
        let (c1, c2) = ("c1-fake-code-not-real", "c2-fake-code-not-real");

        let (s, body) = fetch_text(&h.app, post("/api/gateways/corp/login", json!({}))).await;
        assert_eq!(s, StatusCode::OK);
        let v: Value = serde_json::from_str(&body).unwrap();
        let state = query(v["authorize_url"].as_str().unwrap())["state"].clone();
        bodies.push(body);
        bodies.push(fetch_text(&h.app, get(&format!("/callback?state={state}&code={c1}"))).await.1);
        bodies.push(fetch_text(&h.app, get(&format!("/api/oauth/flows/{}", v["flow_id"].as_str().unwrap()))).await.1);
        bodies.push(fetch_text(&h.app, get("/api/gateways")).await.1);
        bodies.push(fetch_text(&h.app, post("/api/gateways/corp/logout", json!({}))).await.1);

        iss.set_mode(TokenMode::EchoCodeError);
        let (_, body) = fetch_text(&h.app, post("/api/gateways/corp/login", json!({}))).await;
        let v: Value = serde_json::from_str(&body).unwrap();
        let state = query(v["authorize_url"].as_str().unwrap())["state"].clone();
        bodies.push(body);
        bodies.push(fetch_text(&h.app, get(&format!("/callback?state={state}&code={c2}"))).await.1);
        bodies.push(fetch_text(&h.app, get(&format!("/api/oauth/flows/{}", v["flow_id"].as_str().unwrap()))).await.1);

        let mut secrets = vec![tok(c1), rtok(c1), c1.to_owned(), c2.to_owned()];
        for r in iss.token_requests() {
            secrets.push(r["code_verifier"].clone());
        }
        assert_eq!(iss.token_requests().len(), 2);
        let audit = std::fs::read_to_string(h.audit.path()).unwrap();
        assert!(audit.contains("GatewayLogin") && audit.contains("GatewayLogout"));
        let logs = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
        assert!(logs.contains("/callback"), "the capture works");
        for secret in &secrets {
            for b in &bodies {
                assert!(!b.contains(secret.as_str()), "{secret} in a response");
            }
            assert!(!audit.contains(secret.as_str()), "{secret} in the audit log");
            assert!(!logs.contains(secret.as_str()), "{secret} in the log");
        }
    }
}
