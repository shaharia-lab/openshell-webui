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
    gateway::{
        Gateways, Registry, endpoint, registry_ops,
        registry_write::{RegistryWriteError, RegistryWriter},
    },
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
    /// The version `Health` reports.
    version: String,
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
        Ok(Response::new(HealthResponse { status: ServiceStatus::Healthy.into(), version: self.version.clone() }))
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

/// Serves `fake` on an ephemeral loopback port.
async fn serve_fake(fake: FakeGateway) -> SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = OpenShellServer::new(fake.clone());
    let updates_server = SandboxUpdatesServer::new(fake.clone());
    let discovery_server = ServiceDiscoveryServer::new(fake);
    tokio::spawn(async move {
        tonic::transport::Server::builder()
            .add_service(server)
            .add_service(updates_server)
            .add_service(discovery_server)
            .serve_with_incoming(TcpListenerStream::new(listener))
            .await
            .unwrap();
    });
    addr
}

/// A second fake gateway whose `Health` reports `version`.
async fn spawn_fake(version: &str) -> SocketAddr {
    serve_fake(FakeGateway { version: version.into(), ..Default::default() }).await
}

async fn harness_with_oauth(read_only: bool, updates: Updates, oauth_redirect: Option<&str>) -> Harness {
    let fake = FakeGateway { version: "test".into(), ..Default::default() };
    let addr = serve_fake(fake.clone()).await;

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
        local_tls_dirs: vec![dir.path().join("local-tls")],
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

fn delete(path: &str) -> Request<Body> {
    Request::delete(path)
        .header("host", HOST)
        .header("origin", format!("http://{HOST}"))
        .header("x-csrf-token", CSRF)
        .body(Body::empty())
        .unwrap()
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

// ---- Gateway registry (add, remove, set as CLI default) ----

fn audit_text(h: &Harness) -> String {
    std::fs::read_to_string(h.dir.path().join("audit.jsonl")).unwrap_or_default()
}

fn audit_lines(h: &Harness) -> Vec<Value> {
    audit_text(h).lines().map(|l| serde_json::from_str(l).unwrap()).collect()
}

/// Every file under `dir`, concatenated (lossy), for leak checks.
fn all_file_text(dir: &std::path::Path) -> String {
    let mut out = String::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else {
                out.push_str(&p.display().to_string());
                out.push_str(&String::from_utf8_lossy(&std::fs::read(&p).unwrap_or_default()));
            }
        }
    }
    out
}

fn gw_path(h: &Harness, name: &str) -> std::path::PathBuf {
    h.dir.path().join("gateways").join(name)
}

fn active(h: &Harness) -> Option<String> {
    std::fs::read_to_string(h.dir.path().join("active_gateway")).ok().map(|s| s.trim().to_owned())
}

const UNREACHABLE: &str = registry_ops::UNREACHABLE;

#[tokio::test]
async fn add_plaintext_gateway_lists_it_and_is_reachable() {
    let h = harness(false).await;
    let second = spawn_fake("second").await;
    let (status, body) = send(
        &h.app,
        post("/api/gateways", json!({"mode": "plaintext", "endpoint": format!("http://{second}"), "name": "second"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["reachable"], true);
    assert!(body.get("warning").is_none());
    assert_eq!(body["gateway"]["name"], "second");
    assert_eq!(body["gateway"]["auth_mode"], "plaintext");
    let (_, list) = send(&h.app, get("/api/gateways")).await;
    assert!(list.as_array().unwrap().iter().any(|g| g["name"] == "second"));
    let (status, health) = send(&h.app, get("/api/gw/second/health")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(health["version"], "second");
    assert_eq!(active(&h).as_deref(), Some("second"));
}

#[tokio::test]
async fn unreachable_gateway_is_added_with_a_warning() {
    let h = harness(false).await;
    let (status, body) = send(
        &h.app,
        post("/api/gateways", json!({"mode": "plaintext", "endpoint": "http://127.0.0.1:1", "name": "down"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["reachable"], false);
    assert_eq!(body["warning"], UNREACHABLE);
    let (_, list) = send(&h.app, get("/api/gateways")).await;
    assert!(list.as_array().unwrap().iter().any(|g| g["name"] == "down"));
    let line = audit_lines(&h).pop().unwrap();
    assert_eq!(line["method"], "GatewayAdd");
    assert_eq!(line["result"], "ok");
}

#[tokio::test]
async fn add_existing_name_is_conflict() {
    let h = harness(false).await;
    let before = std::fs::read(gw_path(&h, "fake").join("metadata.json")).unwrap();
    let (status, body) = send(
        &h.app,
        post("/api/gateways", json!({"mode": "plaintext", "endpoint": "http://127.0.0.1:1", "name": "fake"})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["error"], RegistryWriteError::Exists.text());
    assert_eq!(std::fs::read(gw_path(&h, "fake").join("metadata.json")).unwrap(), before);
}

#[tokio::test]
async fn ssh_and_edge_are_refused_with_cli_text() {
    let h = harness(false).await;
    let (status, body) = send(&h.app, post("/api/gateways", json!({"mode": "mtls", "endpoint": "ssh://u@h:22"}))).await;
    assert_eq!((status, body["error"].as_str()), (StatusCode::BAD_REQUEST, Some(endpoint::SSH_UNSUPPORTED)));
    let (status, body) =
        send(&h.app, post("/api/gateways", json!({"mode": "cloudflare_jwt", "endpoint": "https://gw.test"}))).await;
    assert_eq!((status, body["error"].as_str()), (StatusCode::BAD_REQUEST, Some(registry_ops::EDGE_UNSUPPORTED)));
    let (status, body) = send(&h.app, post("/api/gateways", json!({"mode": "plaintext", "endpoint": 7}))).await;
    assert_eq!((status, body["error"].as_str()), (StatusCode::BAD_REQUEST, Some(registry_ops::INVALID_BODY)));
}

#[tokio::test]
async fn endpoint_credentials_never_reach_response_disk_or_audit() {
    let h = harness(false).await;
    for endpoint in ["https://alice:hunter2@gw.test", "alice:hunter2@gw.test"] {
        let (status, body) = send(&h.app, post("/api/gateways", json!({"mode": "mtls", "endpoint": endpoint}))).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"], endpoint::CREDENTIALS_IN_URL);
        let text = body.to_string();
        assert!(!text.contains("hunter2") && !text.contains("alice"), "{text}");
    }
    let disk = all_file_text(h.dir.path());
    assert!(!disk.contains("hunter2") && !disk.contains("alice"));
    assert!(!gw_path(&h, "gw.test").exists());
}

#[tokio::test]
async fn endpoint_with_path_or_query_is_refused() {
    let h = harness(false).await;
    for endpoint in ["https://gw.test/x", "https://gw.test?token=SENTINEL"] {
        let (status, body) = send(&h.app, post("/api/gateways", json!({"mode": "mtls", "endpoint": endpoint}))).await;
        assert_eq!((status, body["error"].as_str()), (StatusCode::BAD_REQUEST, Some(endpoint::PATH_IN_URL)));
        assert!(!body.to_string().contains("SENTINEL"));
    }
    assert!(!audit_text(&h).contains("SENTINEL"));
    assert!(!gw_path(&h, "gw.test").exists());
}

#[tokio::test]
async fn ipv6_loopback_is_named_openshell() {
    let h = harness(false).await;
    let (status, body) =
        send(&h.app, post("/api/gateways", json!({"mode": "plaintext", "endpoint": "http://[::1]:1"}))).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["gateway"]["name"], "openshell");
    assert_eq!(body["gateway"]["local"], true);
    assert_eq!(body["gateway"]["endpoint"], "http://[::1]:1");
}

#[tokio::test]
async fn traversal_names_are_refused_before_io() {
    let h = harness(false).await;
    std::fs::write(h.dir.path().join("root.txt"), "sentinel").unwrap();
    for name in ["../evil", "a/b", "..", "."] {
        let (status, body) = send(
            &h.app,
            post("/api/gateways", json!({"mode": "plaintext", "endpoint": "http://127.0.0.1:1", "name": name})),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{name}");
        assert_eq!(body["error"], RegistryWriteError::InvalidName.text(), "{name}");
    }
    for path in ["/api/gateways/%2E%2E", "/api/gateways/..%2Fx", "/api/gateways/..%2F..%2Froot.txt"] {
        let (status, body) = send(&h.app, delete(path)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{path}");
        assert_eq!(body["error"], RegistryWriteError::InvalidName.text(), "{path}");
        let (status, _) = send(&h.app, post(&format!("{path}/default"), json!({}))).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{path}/default");
    }
    assert!(h.dir.path().join("root.txt").is_file());
    assert!(gw_path(&h, "fake").join("metadata.json").is_file());
    assert!(!h.dir.path().join("evil").exists());
    assert!(audit_text(&h).is_empty(), "refused requests are not audited");
}

#[tokio::test]
async fn mtls_local_bundle_missing_key_leaves_no_entry() {
    let h = harness(false).await;
    let local = h.dir.path().join("local-tls");
    std::fs::create_dir_all(local.join("client")).unwrap();
    std::fs::write(local.join("ca.crt"), "fake-ca").unwrap();
    std::fs::write(local.join("client/tls.crt"), "fake-cert").unwrap();
    let (status, body) =
        send(&h.app, post("/api/gateways", json!({"mode": "mtls", "endpoint": "https://127.0.0.1:17670"}))).await;
    assert_eq!((status, body["error"].as_str()), (StatusCode::BAD_REQUEST, Some(registry_ops::NO_TLS)));
    assert!(!gw_path(&h, "openshell").exists());
    assert_eq!(active(&h), None);
}

#[tokio::test]
async fn remove_and_set_default_round_trip() {
    let h = harness(false).await;
    let (status, body) = send(&h.app, post("/api/gateways/fake/default", json!({}))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["active"], "fake");
    assert_eq!(active(&h).as_deref(), Some("fake"));
    let (status, _) = send(&h.app, delete("/api/gateways/fake")).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(active(&h), None);
    assert!(!gw_path(&h, "fake").exists());
    let (_, list) = send(&h.app, get("/api/gateways")).await;
    assert_eq!(list, json!([]));
    let (status, body) = send(&h.app, delete("/api/gateways/fake")).await;
    assert_eq!((status, body["error"].as_str()), (StatusCode::NOT_FOUND, Some(RegistryWriteError::NotFound.text())));
    let (status, _) = send(&h.app, post("/api/gateways/fake/default", json!({}))).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn remove_then_readd_redials() {
    let h = harness(false).await;
    let (_, health) = send(&h.app, get("/api/gw/fake/health")).await;
    assert_eq!(health["version"], "test");
    let (status, _) = send(&h.app, delete("/api/gateways/fake")).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let second = spawn_fake("v2").await;
    let (status, _) = send(
        &h.app,
        post("/api/gateways", json!({"mode": "plaintext", "endpoint": format!("http://{second}"), "name": "fake"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let (_, health) = send(&h.app, get("/api/gw/fake/health")).await;
    assert_eq!(health["version"], "v2");
}

#[tokio::test]
async fn concurrent_add_and_remove_leave_no_half_entry() {
    let h = harness(false).await;
    for _ in 0..20 {
        let add = send(
            &h.app,
            post("/api/gateways", json!({"mode": "plaintext", "endpoint": "http://127.0.0.1:1", "name": "race"})),
        );
        let remove = send(&h.app, delete("/api/gateways/race"));
        let ((a, _), (r, _)) = tokio::join!(add, remove);
        assert!(matches!(a, StatusCode::CREATED | StatusCode::CONFLICT), "{a}");
        assert!(matches!(r, StatusCode::NO_CONTENT | StatusCode::NOT_FOUND), "{r}");
        let dir = gw_path(&h, "race");
        assert!(!dir.exists() || dir.join("metadata.json").is_file(), "half entry");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn read_only_registry_mount_is_refused() {
    use std::os::unix::fs::PermissionsExt;
    let h = harness(false).await;
    let (root, gws) = (h.dir.path().to_path_buf(), h.dir.path().join("gateways"));
    let set = |mode| {
        std::fs::set_permissions(&gws, std::fs::Permissions::from_mode(mode)).unwrap();
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(mode)).unwrap();
    };
    set(0o555);
    if std::fs::write(gws.join(".root-probe"), b"x").is_ok() {
        set(0o755);
        eprintln!("skipped: running with permission overrides (root)");
        return;
    }
    let add = send(
        &h.app,
        post("/api/gateways", json!({"mode": "plaintext", "endpoint": "http://127.0.0.1:1", "name": "new"})),
    )
    .await;
    let remove = send(&h.app, delete("/api/gateways/fake")).await;
    let select = send(&h.app, post("/api/gateways/fake/default", json!({}))).await;
    let (_, session) = send(&h.app, get("/api/session")).await;
    set(0o755);
    for (status, body) in [add, remove, select] {
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(body["error"], RegistryWriteError::NotWritable.text());
    }
    assert_eq!(session["registry_writable"], false);
    assert!(gw_path(&h, "fake").join("metadata.json").is_file());
    assert!(!gw_path(&h, "new").exists());
}

#[tokio::test]
async fn registry_writes_are_refused_in_read_only_mode() {
    let h = harness(true).await;
    let before = all_file_text(h.dir.path());
    let add = send(
        &h.app,
        post("/api/gateways", json!({"mode": "plaintext", "endpoint": "http://127.0.0.1:1", "name": "new"})),
    )
    .await;
    let remove = send(&h.app, delete("/api/gateways/fake")).await;
    let select = send(&h.app, post("/api/gateways/fake/default", json!({}))).await;
    for (status, body) in [add, remove, select] {
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(body["error"], openshell_webui::error::ApiError::read_only().message);
    }
    assert_eq!(all_file_text(h.dir.path()), before);
}

#[tokio::test]
async fn removing_a_gateway_cancels_its_pending_login() {
    let h = harness(false).await;
    let issuer = common::fake_issuer::FakeIssuer::start().await;
    let discovery = oauth::discover(h.state.oauth.http(), &issuer.issuer).await.unwrap();
    let started = h
        .state
        .oauth
        .start(oauth::FlowSpec {
            discovery,
            client_id: "webui-client".into(),
            scopes: vec!["openid".into()],
            extra_params: vec![],
            key: Some("gateway-login:fake".into()),
            on_tokens: Box::new(|_| Box::pin(async { Ok(()) })),
            on_failure: None,
        })
        .unwrap();
    let (_, body) = send(&h.app, get(&format!("/api/oauth/flows/{}", started.flow_id))).await;
    assert_eq!(body["status"], "pending");
    let (status, _) = send(&h.app, delete("/api/gateways/fake")).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, body) = send(&h.app, get(&format!("/api/oauth/flows/{}", started.flow_id))).await;
    assert_eq!(body["status"], "cancelled");
}

#[tokio::test]
async fn registry_writes_need_origin_and_csrf() {
    let h = harness(false).await;
    let body = json!({"mode": "plaintext", "endpoint": "http://127.0.0.1:1", "name": "new"}).to_string();
    let no_csrf = Request::post("/api/gateways")
        .header("host", HOST)
        .header("origin", format!("http://{HOST}"))
        .body(Body::from(body.clone()))
        .unwrap();
    assert_eq!(send(&h.app, no_csrf).await.0, StatusCode::FORBIDDEN);
    let cross = Request::delete("/api/gateways/fake")
        .header("host", HOST)
        .header("origin", "http://evil.example")
        .header("x-csrf-token", CSRF)
        .body(Body::empty())
        .unwrap();
    assert_eq!(send(&h.app, cross).await.0, StatusCode::FORBIDDEN);
    assert!(!gw_path(&h, "new").exists());
    assert!(gw_path(&h, "fake").exists());
}

#[tokio::test]
async fn registry_writes_are_audited_without_credentials() {
    let h = harness(false).await;
    send(&h.app, post("/api/gateways", json!({"mode": "plaintext", "endpoint": "http://127.0.0.1:1", "name": "p"})))
        .await;
    let (status, _) = send(
        &h.app,
        post(
            "/api/gateways",
            json!({"mode": "oidc", "endpoint": "https://127.0.0.1:1", "name": "o", "issuer": "https://idp.example.test/r",
                "client_id": "fake-client-SENTINEL", "audience": "fake-aud", "scopes": "fake:scope"}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    send(&h.app, post("/api/gateways/p/default", json!({}))).await;
    send(&h.app, delete("/api/gateways/p")).await;
    let lines = audit_lines(&h);
    let methods: Vec<_> = lines.iter().map(|l| l["method"].as_str().unwrap().to_owned()).collect();
    assert_eq!(methods, ["GatewayAdd", "GatewayAdd", "GatewaySelect", "GatewayRemove"]);
    assert_eq!(lines[0]["gateway"], "p");
    assert_eq!(lines[0]["target"], json!({"auth_mode": "plaintext", "endpoint": "http://127.0.0.1:1"}));
    assert_eq!(lines[1]["target"], json!({"auth_mode": "oidc", "endpoint": "https://127.0.0.1:1"}));
    assert!(lines[2].get("target").is_none() && lines[3].get("target").is_none());
    let text = audit_text(&h);
    for leak in ["issuer", "client_id", "scopes", "SENTINEL", "idp.example.test", "fake-aud"] {
        assert!(!text.contains(leak), "{leak}");
    }
    // A failed add is audited with the fixed text.
    send(&h.app, post("/api/gateways", json!({"mode": "plaintext", "endpoint": "http://127.0.0.1:1", "name": "fake"})))
        .await;
    let last = audit_lines(&h).pop().unwrap();
    assert_eq!(last["error"], RegistryWriteError::Exists.text());
}
