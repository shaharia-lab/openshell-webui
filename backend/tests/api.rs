//! End-to-end tests of the HTTP API against an in-process fake gateway.

use std::{
    collections::HashSet,
    net::SocketAddr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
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
    forward::{Forwards, Limits, StartForward, Target, texts},
    gateway::{Gateways, Registry},
    http::router,
    local::gateway_log::LogSource,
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
    ssh_host_key::testing::{
        BANNER, FINGERPRINT_A, KEY_A, KEY_B, ed25519_blob, kex_reply, kexinit, newkeys, server_hello,
    },
    state::{self, AppState, Inner},
    workspace::Workspace,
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
/// Like `SENTINEL`, echoed only by a failed `RevokeSshSession`.
const REVOKE_SENTINEL: &str = "REVOKE-not-a-real-secret-8";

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
    /// Port forwarding (PR 7; PR 13 extends these): every `ForwardTcp` init
    /// frame, the echo streams still open, `CreateSshSession` calls, sandboxes
    /// deleted by a test, and `GetSandbox` calls.
    forward_inits: Arc<Mutex<Vec<TcpForwardInit>>>,
    forward_streams: Arc<AtomicUsize>,
    ssh_sessions: Arc<AtomicUsize>,
    deleted: Arc<Mutex<HashSet<String>>>,
    get_sandbox_calls: Arc<AtomicUsize>,
    /// While set, `GetSandbox` never answers.
    hang_get_sandbox: Arc<AtomicBool>,
    /// Sandboxes a test marked as being deleted: `GetSandbox` reports `Deleting`.
    deleting: Arc<Mutex<HashSet<String>>>,
    /// PR 13: every SSH session token issued, and every token revoked.
    ssh_tokens: Arc<Mutex<Vec<String>>>,
    ssh_revokes: Arc<Mutex<Vec<String>>>,
    /// Holds back the `CreateSshSession` answer for `sb-slow`, after its token is issued.
    create_gate: Arc<tokio::sync::Notify>,
}

type FrameStream = std::pin::Pin<Box<dyn futures::Stream<Item = Result<TcpForwardFrame, Status>> + Send>>;

/// Decrements an open-stream counter when the echo task ends.
struct StreamGuard(Arc<AtomicUsize>);

impl Drop for StreamGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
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

    /// By name: deleted names and `gone` are not found, `starting` is
    /// provisioning, every other name is ready.
    async fn get_sandbox(&self, req: tonic::Request<GetSandboxRequest>) -> Result<Response<SandboxResponse>, Status> {
        self.get_sandbox_calls.fetch_add(1, Ordering::SeqCst);
        if self.hang_get_sandbox.load(Ordering::SeqCst) {
            std::future::pending::<()>().await;
        }
        let name = req.into_inner().name;
        if name == "gone" || self.deleted.lock().unwrap().contains(&name) {
            return Err(Status::not_found(format!("sandbox {SENTINEL} not found")));
        }
        let phase = if name == "starting" {
            SandboxPhase::Provisioning
        } else if self.deleting.lock().unwrap().contains(&name) {
            SandboxPhase::Deleting
        } else {
            SandboxPhase::Ready
        };
        let mut sb = sandbox(&name);
        sb.status = Some(SandboxStatus { phase: phase.into(), ..Default::default() });
        // PR 13: an id and a host key; `sb-*` names vary the SSH metadata.
        if let Some(meta) = sb.metadata.as_mut() {
            meta.id = format!("id-{name}");
        }
        if name != "sb-nokey" {
            sb.host_key_fingerprint = FINGERPRINT_A.into();
        }
        let mut res = Response::new(SandboxResponse { sandbox: Some(sb), ..Default::default() });
        let md = res.metadata_mut();
        match name.as_str() {
            "sb-direct" | "sb-direct-denied" | "sb-wrongkey" | "sb-routed" => {
                md.insert("x-openshell-direct-ssh", "1".parse().unwrap());
            }
            "sb-badflag" => {
                md.insert("x-openshell-direct-ssh", "true".parse().unwrap());
            }
            _ => {}
        }
        if name == "sb-routed" {
            md.insert("x-openshell-owner", "r1".parse().unwrap());
        }
        Ok(res)
    }

    /// Counts calls (the WebUI must never create an SSH session for a tcp
    /// forward). PR 13: the `sb-*` session sandboxes get a recorded fake token.
    async fn create_ssh_session(
        &self,
        req: tonic::Request<CreateSshSessionRequest>,
    ) -> Result<Response<CreateSshSessionResponse>, Status> {
        let n = self.ssh_sessions.fetch_add(1, Ordering::SeqCst);
        let name = req.into_inner().sandbox;
        let mut sandbox_id = format!("id-{name}");
        let mut token = format!("SSHTOKEN-not-a-real-secret-{n}");
        match name.as_str() {
            "sb-ssh" | "sb-fwdfail" | "sb-hang" | "sb-slow" => {}
            "sb-denied" => return Err(Status::permission_denied(SENTINEL)),
            "sb-replaced" => sandbox_id = "id-other".into(),
            "sb-badsession" => token = format!("bad token;{n}"),
            "sb-revokefail" => token = format!("SSHTOKEN-not-a-real-secret-revokefail-{n}"),
            _ => return Err(Status::unimplemented("not in the fake")),
        }
        self.ssh_tokens.lock().unwrap().push(token.clone());
        if name == "sb-slow" {
            self.create_gate.notified().await;
        }
        Ok(Response::new(CreateSshSessionResponse {
            sandbox_id,
            token,
            gateway_scheme: "http".into(),
            gateway_host: "127.0.0.1".into(),
            gateway_port: 1,
            host_key_fingerprint: FINGERPRINT_A.into(),
            ..Default::default()
        }))
    }

    /// Records the token; for a token of `sb-revokefail`, then fails with a
    /// message that echoes it.
    async fn revoke_ssh_session(
        &self,
        req: tonic::Request<RevokeSshSessionRequest>,
    ) -> Result<Response<RevokeSshSessionResponse>, Status> {
        let token = req.into_inner().token;
        self.ssh_revokes.lock().unwrap().push(token.clone());
        if token.contains("revokefail") {
            return Err(Status::internal(format!("cannot revoke {token} {REVOKE_SENTINEL}")));
        }
        Ok(Response::new(RevokeSshSessionResponse { outcome: DeletionOutcome::Completed.into() }))
    }

    /// Records the init frame, then behaves by target port: 9000 old gateway,
    /// 9001 not found, 9002 failed precondition, 9003 unavailable, 9004 never
    /// completes establishment; any other
    /// port echoes every data frame until the inbound stream ends.
    async fn forward_tcp(
        &self,
        req: tonic::Request<tonic::Streaming<TcpForwardFrame>>,
    ) -> Result<Response<FrameStream>, Status> {
        use futures::StreamExt;
        let routed = req.metadata().get("x-openshell-replica").is_some();
        let mut input = req.into_inner();
        let Some(Ok(TcpForwardFrame { payload: Some(tcp_forward_frame::Payload::Init(init)) })) = input.next().await
        else {
            return Err(Status::invalid_argument("expected init"));
        };
        let port = match &init.target {
            Some(tcp_forward_init::Target::Tcp(t)) => t.port,
            _ => 0,
        };
        let ssh = matches!(
            init.target,
            Some(tcp_forward_init::Target::Ssh(_) | tcp_forward_init::Target::DirectSshSandboxId(_))
        );
        let name = init.sandbox.clone();
        let session = matches!(init.target, Some(tcp_forward_init::Target::Ssh(_)));
        let token = init.authorization_token.clone();
        self.forward_inits.lock().unwrap().push(init);
        if session {
            let issued = self.ssh_tokens.lock().unwrap().contains(&token);
            let revoked = self.ssh_revokes.lock().unwrap().contains(&token);
            if !issued || revoked {
                return Err(Status::unauthenticated("invalid session token"));
            }
            match name.as_str() {
                "sb-fwdfail" => return Err(Status::internal(format!("bad token {token} {SENTINEL}"))),
                "sb-hang" => std::future::pending::<()>().await,
                _ => {}
            }
        }
        // PR 13: an SSH target sends the server's handshake (in three frames), then echoes.
        let mut prelude = Vec::new();
        if ssh {
            match name.as_str() {
                "sb-direct-denied" => return Err(Status::permission_denied(SENTINEL)),
                "sb-routed" if routed => return Err(Status::unavailable("")),
                _ => {}
            }
            let key = if name == "sb-wrongkey" { KEY_B } else { KEY_A };
            prelude = vec![[BANNER, &kexinit()].concat(), kex_reply(31, &ed25519_blob(key)), newkeys()];
        } else {
            match port {
                9000 => return Err(Status::unauthenticated("authorization_token is required")),
                9001 => return Err(Status::not_found(format!("sandbox {SENTINEL} not found"))),
                9002 => return Err(Status::failed_precondition(SENTINEL)),
                9003 => return Err(Status::unavailable(SENTINEL)),
                9004 => std::future::pending::<()>().await,
                _ => {}
            }
        }
        let (tx, rx) = tokio::sync::mpsc::channel(16);
        self.forward_streams.fetch_add(1, Ordering::SeqCst);
        let guard = StreamGuard(self.forward_streams.clone());
        tokio::spawn(async move {
            let _guard = guard;
            for d in prelude {
                if tx.send(Ok(TcpForwardFrame { payload: Some(tcp_forward_frame::Payload::Data(d)) })).await.is_err() {
                    return;
                }
            }
            while let Some(Ok(frame)) = input.next().await {
                if let Some(tcp_forward_frame::Payload::Data(d)) = frame.payload
                    && tx
                        .send(Ok(TcpForwardFrame { payload: Some(tcp_forward_frame::Payload::Data(d)) }))
                        .await
                        .is_err()
                {
                    break;
                }
            }
        });
        Ok(Response::new(Box::pin(tokio_stream::wrappers::ReceiverStream::new(rx))))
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

    /// Fails with a message, an unknown reason and metadata that all echo a
    /// value, as a gateway error about refresh material could.
    async fn configure_provider_refresh(
        &self,
        _: tonic::Request<ConfigureProviderRefreshRequest>,
    ) -> Result<Response<ConfigureProviderRefreshResponse>, Status> {
        Err(status_with_error_info(
            tonic::Code::InvalidArgument,
            &format!("bad material {SENTINEL}"),
            SENTINEL,
            "openshell.nvidia.com",
            &[("hint", SENTINEL)],
        ))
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
        forwards: Forwards::new(Duration::from_millis(100)),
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
    assert_eq!(body, json!({"csrf_token": CSRF, "read_only": true}));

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
    // PR 4 allowlists these and removes them here:
    "CreateSecret",
    "UpdateSecret",
    "DeleteSecret",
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
}

// ---- Port forwarding ----

fn tcp_req(sandbox: &str, port: u16, local: u16) -> StartForward {
    StartForward {
        gw: "fake".into(),
        workspace: Workspace::Named("default".into()),
        sandbox: sandbox.into(),
        target: Target::Tcp { host: "127.0.0.1".into(), port },
        local_port: local,
    }
}

/// Polls `f` every 20 ms for at most 2 s.
async fn eventually(f: impl Fn() -> bool) {
    eventually_within(Duration::from_secs(2), f).await;
}

/// Polls `f` every 20 ms for at most `within`.
async fn eventually_within(within: Duration, f: impl Fn() -> bool) {
    let deadline = Instant::now() + within;
    while !f() {
        assert!(Instant::now() < deadline, "condition not met within {within:?}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Polls `connect` every 20 ms; the first refusal must come within 1 s.
async fn refused_within_1s(addr: &str) {
    let deadline = Instant::now() + Duration::from_secs(1);
    while !refused(addr).await {
        assert!(Instant::now() < deadline, "{addr} still accepts connections after 1 s");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn refused(addr: &str) -> bool {
    tokio::net::TcpStream::connect(addr).await.is_err()
}

/// Polls until `addr` refuses connections; panics after 2 s.
async fn eventually_refused(addr: &str) {
    let deadline = Instant::now() + Duration::from_secs(2);
    while !refused(addr).await {
        assert!(Instant::now() < deadline, "{addr} still accepts connections");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Writes `data`, half-closes, and reads everything back concurrently.
async fn round_trip(addr: &str, data: Vec<u8>) -> Vec<u8> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let sock = tokio::net::TcpStream::connect(addr).await.unwrap();
    let (mut r, mut w) = sock.into_split();
    let writer = tokio::spawn(async move {
        w.write_all(&data).await.unwrap();
        w.shutdown().await.unwrap();
    });
    let mut got = Vec::new();
    tokio::time::timeout(Duration::from_secs(5), r.read_to_end(&mut got)).await.unwrap().unwrap();
    writer.await.unwrap();
    got
}

/// Sends `msg` on an open connection and reads the same number of bytes back.
async fn echo(sock: &mut tokio::net::TcpStream, msg: &[u8]) -> Vec<u8> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    sock.write_all(msg).await.unwrap();
    let mut buf = vec![0u8; msg.len()];
    tokio::time::timeout(Duration::from_secs(2), sock.read_exact(&mut buf)).await.unwrap().unwrap();
    buf
}

/// Whether the socket reaches EOF (or an error) within `within`.
async fn reads_eof(sock: &mut tokio::net::TcpStream, within: Duration) -> bool {
    use tokio::io::AsyncReadExt;
    let mut buf = [0u8; 1024];
    let deadline = Instant::now() + within;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match tokio::time::timeout(left, sock.read(&mut buf)).await {
            Ok(Ok(0)) | Ok(Err(_)) => return true,
            Ok(Ok(_)) => continue,
            Err(_) => return false,
        }
    }
}

#[tokio::test]
async fn a_forward_relays_bytes_both_ways_and_half_closes() {
    let h = harness(false).await;
    let f = h.state.forwards.start(h.state.clone(), tcp_req("sb", 8080, 0)).await.unwrap();
    let data: Vec<u8> = (0..200 * 1024).map(|i| (i % 251) as u8).collect();
    assert_eq!(round_trip(&f.local_addr, data.clone()).await, data);
    let inits = h.fake.forward_inits.lock().unwrap().clone();
    assert_eq!(
        inits,
        vec![TcpForwardInit {
            sandbox: "sb".into(),
            workspace: "default".into(),
            service_id: "webui-forward:sb:127.0.0.1:8080".into(),
            target: Some(tcp_forward_init::Target::Tcp(TcpRelayTarget { host: "127.0.0.1".into(), port: 8080 })),
            authorization_token: String::new(),
        }]
    );
    round_trip(&f.local_addr, b"x".to_vec()).await;
    assert_eq!(h.fake.forward_inits.lock().unwrap().len(), 2, "one init per connection");
    assert_eq!(h.fake.ssh_sessions.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn forward_info_has_the_contract_shape() {
    let h = harness(false).await;
    let f = h.state.forwards.start(h.state.clone(), tcp_req("sb", 8080, 0)).await.unwrap();
    let v = serde_json::to_value(&f).unwrap();
    let keys: HashSet<&str> = v.as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(keys, ["id", "gw", "workspace", "sandbox", "target", "local_addr", "created_at", "connections"].into());
    assert_eq!(v["target"], json!({"kind":"tcp","target_host":"127.0.0.1","target_port":8080}));
    assert!(f.local_addr.starts_with("127.0.0.1:"), "{}", f.local_addr);
    let mut sock = tokio::net::TcpStream::connect(&f.local_addr).await.unwrap();
    assert_eq!(echo(&mut sock, b"hi").await, b"hi");
    assert_eq!(h.state.forwards.list()[0].connections, 1);
}

#[tokio::test]
async fn local_port_zero_or_absent_binds_a_free_port() {
    let h = harness(false).await;
    let f = h.state.forwards.start(h.state.clone(), tcp_req("sb", 8080, 0)).await.unwrap();
    let addr: SocketAddr = f.local_addr.parse().unwrap();
    assert_eq!(addr.ip(), std::net::Ipv4Addr::LOCALHOST);
    assert_ne!(addr.port(), 0);
    assert!(tokio::net::TcpStream::connect(addr).await.is_ok());
}

#[tokio::test]
async fn a_busy_local_port_is_409() {
    let h = harness(false).await;
    let held = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = held.local_addr().unwrap().port();
    let e = h.state.forwards.start(h.state.clone(), tcp_req("sb", 8080, port)).await.unwrap_err();
    assert_eq!((e.status, e.message.as_str()), (StatusCode::CONFLICT, texts::LOCAL_PORT_IN_USE));
    assert!(h.state.forwards.list().is_empty());
}

#[tokio::test]
async fn the_33rd_forward_is_refused() {
    let h = harness(false).await;
    // A long health interval keeps the GetSandbox count exact.
    let fw = Forwards::new(Duration::from_secs(3600));
    let mut ids = Vec::new();
    for _ in 0..32 {
        ids.push(fw.start(h.state.clone(), tcp_req("sb", 8080, 0)).await.unwrap().id);
    }
    let e = fw.start(h.state.clone(), tcp_req("sb", 8080, 0)).await.unwrap_err();
    assert_eq!((e.status, e.message.as_str()), (StatusCode::TOO_MANY_REQUESTS, texts::LIMIT));
    assert_eq!(fw.list().len(), 32);
    assert_eq!(h.fake.get_sandbox_calls.load(Ordering::SeqCst), 32, "no RPC for the refusal");
    fw.stop(&ids[0]).unwrap();
    assert!(fw.start(h.state.clone(), tcp_req("sb", 8080, 0)).await.is_ok());
}

#[tokio::test]
async fn a_sandbox_that_is_missing_not_ready_or_all_workspaces_is_refused() {
    let h = harness(false).await;
    let fw = &h.state.forwards;
    let e = fw.start(h.state.clone(), tcp_req("gone", 8080, 0)).await.unwrap_err();
    assert_eq!((e.status, e.message.as_str()), (StatusCode::NOT_FOUND, "not found"));
    let e = fw.start(h.state.clone(), tcp_req("starting", 8080, 0)).await.unwrap_err();
    assert_eq!((e.status, e.message.as_str()), (StatusCode::CONFLICT, texts::NOT_READY));
    let mut all = tcp_req("sb", 8080, 0);
    all.workspace = Workspace::All;
    let e = fw.start(h.state.clone(), all).await.unwrap_err();
    assert_eq!((e.status, e.message.as_str()), (StatusCode::BAD_REQUEST, texts::ONE_WORKSPACE));
    assert!(fw.list().is_empty());
}

#[tokio::test]
async fn a_client_closing_mid_transfer_leaks_nothing() {
    use tokio::io::AsyncWriteExt;
    let h = harness(false).await;
    let f = h.state.forwards.start(h.state.clone(), tcp_req("sb", 8080, 0)).await.unwrap();
    let mut sock = tokio::net::TcpStream::connect(&f.local_addr).await.unwrap();
    let big = vec![7u8; 1 << 20];
    let _ = tokio::time::timeout(Duration::from_secs(1), sock.write_all(&big)).await;
    drop(sock);
    let fw = &h.state.forwards;
    let streams = h.fake.forward_streams.clone();
    eventually(|| fw.list()[0].connections == 0 && streams.load(Ordering::SeqCst) == 0).await;
    assert_eq!(round_trip(&f.local_addr, b"again".to_vec()).await, b"again");
    assert_eq!(fw.list()[0].last_error, None);
}

#[tokio::test]
async fn stop_closes_the_listener_and_its_connections() {
    let h = harness(false).await;
    let fw = &h.state.forwards;
    let f = fw.start(h.state.clone(), tcp_req("sb", 8080, 0)).await.unwrap();
    let mut sock = tokio::net::TcpStream::connect(&f.local_addr).await.unwrap();
    assert_eq!(echo(&mut sock, b"a").await, b"a");
    fw.stop(&f.id).unwrap();
    assert!(reads_eof(&mut sock, Duration::from_secs(2)).await);
    eventually_refused(&f.local_addr).await;
    assert!(fw.list().is_empty());
    let streams = h.fake.forward_streams.clone();
    eventually(|| streams.load(Ordering::SeqCst) == 0).await;
    let e = fw.stop(&f.id).unwrap_err();
    assert_eq!((e.status, e.message.as_str()), (StatusCode::NOT_FOUND, texts::NO_SUCH_FORWARD));
}

/// The single forward of `fw`, by id.
fn info(fw: &Forwards, id: &str) -> openshell_webui::forward::ForwardInfo {
    fw.get(id).expect("the forward is listed")
}

#[tokio::test]
async fn deleting_the_sandbox_ends_the_forward_and_its_connections() {
    let h = harness(false).await;
    let fw = &h.state.forwards;
    let f = fw.start(h.state.clone(), tcp_req("sb", 8080, 0)).await.unwrap();
    let mut sock = tokio::net::TcpStream::connect(&f.local_addr).await.unwrap();
    assert_eq!(echo(&mut sock, b"a").await, b"a");
    h.fake.deleted.lock().unwrap().insert("sb".into());
    assert!(reads_eof(&mut sock, Duration::from_secs(2)).await);
    eventually(|| info(fw, &f.id).ended_at.is_some()).await;
    let ended = info(fw, &f.id);
    assert_eq!(ended.last_error.as_deref(), Some(texts::SANDBOX_GONE));
    eventually(|| info(fw, &f.id).connections == 0).await;
    eventually_refused(&f.local_addr).await;
    let streams = h.fake.forward_streams.clone();
    eventually(|| streams.load(Ordering::SeqCst) == 0).await;
}

#[tokio::test]
async fn an_old_gateway_ends_the_forward_with_the_cli_hint() {
    let h = harness(false).await;
    let fw = &h.state.forwards;
    let f = fw.start(h.state.clone(), tcp_req("sb", 9000, 0)).await.unwrap();
    let mut sock = tokio::net::TcpStream::connect(&f.local_addr).await.unwrap();
    assert!(reads_eof(&mut sock, Duration::from_secs(2)).await);
    eventually(|| info(fw, &f.id).ended_at.is_some()).await;
    assert_eq!(info(fw, &f.id).last_error.as_deref(), Some(texts::OLD_GATEWAY));
    assert_eq!(h.fake.forward_inits.lock().unwrap().len(), 1, "no retry");
    assert_eq!(h.fake.ssh_sessions.load(Ordering::SeqCst), 0, "no CreateSshSession");
    eventually_refused(&f.local_addr).await;
}

#[tokio::test]
async fn not_found_and_failed_precondition_from_the_stream_end_the_forward() {
    let h = harness(false).await;
    let fw = &h.state.forwards;
    for (port, text) in [(9001, texts::SANDBOX_GONE), (9002, texts::REFUSED)] {
        let f = fw.start(h.state.clone(), tcp_req("sb", port, 0)).await.unwrap();
        let mut sock = tokio::net::TcpStream::connect(&f.local_addr).await.unwrap();
        assert!(reads_eof(&mut sock, Duration::from_secs(2)).await);
        eventually(|| info(fw, &f.id).ended_at.is_some()).await;
        assert_eq!(info(fw, &f.id).last_error.as_deref(), Some(text), "{port}");
    }
    assert!(!serde_json::to_string(&fw.list()).unwrap().contains(SENTINEL));
}

#[tokio::test]
async fn other_connection_errors_are_recorded_but_the_forward_keeps_running() {
    let h = harness(false).await;
    let fw = &h.state.forwards;
    let f = fw.start(h.state.clone(), tcp_req("sb", 9003, 0)).await.unwrap();
    let mut sock = tokio::net::TcpStream::connect(&f.local_addr).await.unwrap();
    assert!(reads_eof(&mut sock, Duration::from_secs(2)).await);
    eventually(|| info(fw, &f.id).last_error.as_deref() == Some(texts::CONNECTION_FAILED)).await;
    assert_eq!(info(fw, &f.id).ended_at, None);
    let mut sock = tokio::net::TcpStream::connect(&f.local_addr).await.unwrap();
    assert!(reads_eof(&mut sock, Duration::from_secs(2)).await);
    let inits = h.fake.forward_inits.clone();
    eventually(|| inits.lock().unwrap().len() == 2).await;
    assert!(!serde_json::to_string(&fw.list()).unwrap().contains(SENTINEL));
}

#[tokio::test]
async fn an_ended_forward_frees_its_slot_and_can_be_removed() {
    let h = harness(false).await;
    let fw = &h.state.forwards;
    let doomed = fw.start(h.state.clone(), tcp_req("doomed", 8080, 0)).await.unwrap();
    for _ in 0..31 {
        fw.start(h.state.clone(), tcp_req("sb", 8080, 0)).await.unwrap();
    }
    h.fake.deleted.lock().unwrap().insert("doomed".into());
    eventually(|| info(fw, &doomed.id).ended_at.is_some()).await;
    fw.start(h.state.clone(), tcp_req("sb", 8080, 0)).await.expect("an ended forward does not count");
    assert_eq!(fw.list().len(), 33);
    fw.stop(&doomed.id).unwrap();
    assert!(fw.get(&doomed.id).is_none());
    assert_eq!(fw.list().len(), 32);
}

#[tokio::test]
async fn shutdown_closes_every_listener() {
    let h = harness(false).await;
    let fw = &h.state.forwards;
    let a = fw.start(h.state.clone(), tcp_req("sb", 8080, 0)).await.unwrap();
    let b = fw.start(h.state.clone(), tcp_req("sb", 8081, 0)).await.unwrap();
    let mut sock = tokio::net::TcpStream::connect(&a.local_addr).await.unwrap();
    assert_eq!(echo(&mut sock, b"a").await, b"a");
    fw.shutdown().await;
    assert!(refused(&a.local_addr).await && refused(&b.local_addr).await);
    assert!(reads_eof(&mut sock, Duration::from_secs(1)).await);
    assert!(fw.list().is_empty());
    let e = fw.start(h.state.clone(), tcp_req("sb", 8080, 0)).await.unwrap_err();
    assert_eq!((e.status, e.message.as_str()), (StatusCode::SERVICE_UNAVAILABLE, texts::SHUT_DOWN));
}

#[tokio::test]
async fn shutdown_waits_for_tracked_cleanup_at_most_3s() {
    let fw = Forwards::new(Duration::from_millis(100));
    let done = Arc::new(AtomicUsize::new(0));
    let d = done.clone();
    fw.spawn_tracked(async move {
        tokio::time::sleep(Duration::from_millis(300)).await;
        d.store(1, Ordering::SeqCst);
    });
    fw.shutdown().await;
    assert_eq!(done.load(Ordering::SeqCst), 1, "shutdown waited for the cleanup");

    let fw = Forwards::new(Duration::from_millis(100));
    fw.spawn_tracked(tokio::time::sleep(Duration::from_secs(10)));
    let t = Instant::now();
    fw.shutdown().await;
    assert!(t.elapsed() < Duration::from_millis(3500), "{:?}", t.elapsed());
}

#[tokio::test]
async fn stop_is_immediate_while_a_stream_open_hangs() {
    let h = harness(false).await;
    let fw = &h.state.forwards;
    let f = fw.start(h.state.clone(), tcp_req("sb", 9004, 0)).await.unwrap();
    let mut sock = tokio::net::TcpStream::connect(&f.local_addr).await.unwrap();
    let inits = h.fake.forward_inits.clone();
    eventually(|| inits.lock().unwrap().len() == 1).await;
    fw.stop(&f.id).unwrap();
    refused_within_1s(&f.local_addr).await;
    assert!(reads_eof(&mut sock, Duration::from_secs(1)).await);
    eventually(|| fw.live_tasks() == 0).await;
    assert!(fw.list().is_empty());
}

#[tokio::test]
async fn stop_is_immediate_while_get_sandbox_hangs() {
    let h = harness(false).await;
    let fw = &h.state.forwards;
    let f = fw.start(h.state.clone(), tcp_req("sb", 8080, 0)).await.unwrap();
    h.fake.hang_get_sandbox.store(true, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(300)).await;
    fw.stop(&f.id).unwrap();
    refused_within_1s(&f.local_addr).await;
    eventually(|| fw.live_tasks() == 0).await;
}

#[tokio::test]
async fn stop_ends_a_connection_blocked_on_a_local_write() {
    use tokio::io::AsyncWriteExt;
    let h = harness(false).await;
    let fw = &h.state.forwards;
    let f = fw.start(h.state.clone(), tcp_req("sb", 8080, 0)).await.unwrap();
    let sock = tokio::net::TcpStream::connect(&f.local_addr).await.unwrap();
    let (_r, mut w) = sock.into_split();
    let writer = tokio::spawn(async move {
        let _ = w.write_all(&vec![1u8; 8 << 20]).await;
    });
    // The echo fills the client's receive buffer; the relay's local write blocks.
    tokio::time::sleep(Duration::from_millis(500)).await;
    fw.stop(&f.id).unwrap();
    let streams = h.fake.forward_streams.clone();
    eventually_within(Duration::from_secs(1), || fw.live_tasks() == 0 && streams.load(Ordering::SeqCst) == 0).await;
    writer.abort();
}

#[tokio::test]
async fn shutdown_is_immediate_while_gateway_calls_hang() {
    let h = harness(false).await;
    let fw = &h.state.forwards;
    let a = fw.start(h.state.clone(), tcp_req("sb", 9004, 0)).await.unwrap();
    let b = fw.start(h.state.clone(), tcp_req("sb", 8080, 0)).await.unwrap();
    let _sock = tokio::net::TcpStream::connect(&a.local_addr).await.unwrap();
    let inits = h.fake.forward_inits.clone();
    eventually(|| inits.lock().unwrap().len() == 1).await;
    h.fake.hang_get_sandbox.store(true, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(300)).await;
    let t = Instant::now();
    fw.shutdown().await;
    assert!(t.elapsed() < Duration::from_secs(1), "{:?}", t.elapsed());
    assert!(refused(&a.local_addr).await && refused(&b.local_addr).await);
    assert_eq!(fw.live_tasks(), 0);
}

#[tokio::test]
async fn a_start_in_flight_during_shutdown_inserts_nothing() {
    let h = harness(false).await;
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    h.fake.hang_get_sandbox.store(true, Ordering::SeqCst);
    let st = h.state.clone();
    let start = tokio::spawn(async move { st.forwards.start(st.clone(), tcp_req("sb", 8080, port)).await });
    tokio::time::sleep(Duration::from_millis(100)).await;
    h.state.forwards.shutdown().await;
    let e = tokio::time::timeout(Duration::from_secs(1), start).await.unwrap().unwrap().unwrap_err();
    assert_eq!((e.status, e.message.as_str()), (StatusCode::SERVICE_UNAVAILABLE, texts::SHUT_DOWN));
    assert!(h.state.forwards.list().is_empty());
    assert!(refused(&format!("127.0.0.1:{port}")).await);
}

#[tokio::test]
async fn connections_past_the_per_forward_limit_are_closed() {
    let h = harness(false).await;
    let fw = Forwards::with_limits(Duration::from_millis(100), Limits { per_forward: 2, total: 10, opening: 8 });
    let f = fw.start(h.state.clone(), tcp_req("sb", 8080, 0)).await.unwrap();
    let mut one = tokio::net::TcpStream::connect(&f.local_addr).await.unwrap();
    let mut two = tokio::net::TcpStream::connect(&f.local_addr).await.unwrap();
    assert_eq!(echo(&mut one, b"1").await, b"1");
    assert_eq!(echo(&mut two, b"2").await, b"2");
    let mut three = tokio::net::TcpStream::connect(&f.local_addr).await.unwrap();
    assert!(reads_eof(&mut three, Duration::from_millis(500)).await);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(h.fake.forward_inits.lock().unwrap().len(), 2, "no stream for the refused connection");
    assert_eq!(info(&fw, &f.id).last_error.as_deref(), Some(texts::TOO_MANY_CONNECTIONS));
    drop(one);
    eventually(|| info(&fw, &f.id).connections == 1).await;
    let mut four = tokio::net::TcpStream::connect(&f.local_addr).await.unwrap();
    assert_eq!(echo(&mut four, b"4").await, b"4");
}

#[tokio::test]
async fn connections_past_the_total_limit_are_closed() {
    let h = harness(false).await;
    let fw = Forwards::with_limits(Duration::from_millis(100), Limits { per_forward: 10, total: 3, opening: 8 });
    let a = fw.start(h.state.clone(), tcp_req("sb", 8080, 0)).await.unwrap();
    let b = fw.start(h.state.clone(), tcp_req("sb", 8081, 0)).await.unwrap();
    let mut socks = Vec::new();
    for addr in [&a.local_addr, &a.local_addr, &b.local_addr] {
        let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
        assert_eq!(echo(&mut s, b"x").await, b"x");
        socks.push(s);
    }
    let mut extra = tokio::net::TcpStream::connect(&b.local_addr).await.unwrap();
    assert!(reads_eof(&mut extra, Duration::from_millis(500)).await);
    assert_eq!(info(&fw, &b.id).last_error.as_deref(), Some(texts::TOO_MANY_CONNECTIONS));
    assert_eq!(info(&fw, &a.id).last_error, None);
}

#[tokio::test]
async fn stream_openings_are_limited_per_forward() {
    let h = harness(false).await;
    let fw = Forwards::with_limits(Duration::from_millis(100), Limits { per_forward: 10, total: 10, opening: 1 });
    let f = fw.start(h.state.clone(), tcp_req("sb", 9004, 0)).await.unwrap();
    let mut one = tokio::net::TcpStream::connect(&f.local_addr).await.unwrap();
    let mut two = tokio::net::TcpStream::connect(&f.local_addr).await.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(h.fake.forward_inits.lock().unwrap().len(), 1);
    assert_eq!(info(&fw, &f.id).connections, 2, "the second waits; it is not closed");
    fw.stop(&f.id).unwrap();
    assert!(reads_eof(&mut one, Duration::from_secs(1)).await);
    assert!(reads_eof(&mut two, Duration::from_secs(1)).await);
    eventually(|| fw.live_tasks() == 0).await;
}

fn delete(path: &str) -> Request<Body> {
    Request::delete(path)
        .header("host", HOST)
        .header("origin", format!("http://{HOST}"))
        .header("x-csrf-token", CSRF)
        .body(Body::empty())
        .unwrap()
}

const FORWARDS_SB: &str = "/api/gw/fake/sandboxes/sb/forwards";

#[tokio::test]
async fn forward_routes_start_list_and_stop() {
    let h = harness(false).await;
    let (status, body) =
        send(&h.app, post(&format!("{FORWARDS_SB}?workspace=team"), json!({"kind":"tcp","target_port":8080}))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["workspace"], "team");
    assert_eq!(body["target"], json!({"kind":"tcp","target_host":"127.0.0.1","target_port":8080}));
    let addr = body["local_addr"].as_str().unwrap().to_owned();
    assert_eq!(round_trip(&addr, b"hi".to_vec()).await, b"hi");
    let id = body["id"].as_str().unwrap().to_owned();
    let (status, list) = send(&h.app, get("/api/forwards")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list.as_array().unwrap().iter().map(|f| f["id"].clone()).collect::<Vec<_>>(), vec![json!(id)]);
    assert_eq!(send(&h.app, delete(&format!("/api/forwards/{id}"))).await, (StatusCode::OK, json!({})));
    assert_eq!(send(&h.app, get("/api/forwards")).await, (StatusCode::OK, json!([])));
    assert_eq!(
        send(&h.app, delete(&format!("/api/forwards/{id}"))).await,
        (StatusCode::NOT_FOUND, json!({"error": "no such port forward"}))
    );
}

#[tokio::test]
async fn a_non_loopback_target_is_refused_before_any_rpc() {
    let h = harness(false).await;
    let cases = [
        (FORWARDS_SB.to_owned(), json!({"kind":"tcp","target_host":"10.0.0.5","target_port":80}), texts::TARGET_HOST),
        (FORWARDS_SB.to_owned(), json!({"kind":"tcp","target_port":0}), texts::TARGET_PORT),
        (FORWARDS_SB.to_owned(), json!({"kind":"tcp","target_port":70000}), "invalid request body"),
        (FORWARDS_SB.to_owned(), json!({"target_port":80}), "invalid request body"),
        (format!("{FORWARDS_SB}?workspace=*"), json!({"kind":"tcp","target_port":80}), texts::ONE_WORKSPACE),
        (
            "/api/gw/fake/sandboxes/..%2Fx/forwards".to_owned(),
            json!({"kind":"tcp","target_port":80}),
            "invalid sandbox name",
        ),
    ];
    for (path, body, text) in cases {
        let (status, got) = send(&h.app, post(&path, body.clone())).await;
        assert_eq!((status, got), (StatusCode::BAD_REQUEST, json!({ "error": text })), "{path} {body}");
    }
    assert_eq!(h.fake.get_sandbox_calls.load(Ordering::SeqCst), 0);
    assert!(h.fake.forward_inits.lock().unwrap().is_empty());
    assert!(h.audit.tail(1).is_empty());
}

#[tokio::test]
async fn a_busy_local_port_is_409_over_http() {
    let h = harness(false).await;
    let held = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = held.local_addr().unwrap().port();
    let (status, body) =
        send(&h.app, post(FORWARDS_SB, json!({"kind":"tcp","target_port":8080,"local_port":port}))).await;
    assert_eq!((status, body), (StatusCode::CONFLICT, json!({"error": "the local port is already in use"})));
    let entry = &h.audit.tail(1)[0];
    assert_eq!(entry["method"], "ForwardStart");
    assert_eq!(entry["result"], "Error");
    assert_eq!(entry["error"], texts::LOCAL_PORT_IN_USE);
    assert_eq!(entry["target"]["local_port"], port.to_string());
}

#[tokio::test]
async fn read_only_refuses_start_and_stop() {
    let h = harness(true).await;
    let ro = json!({"error": "the WebUI runs in read-only mode"});
    assert_eq!(
        send(&h.app, post(FORWARDS_SB, json!({"kind":"tcp","target_port":8080}))).await,
        (StatusCode::FORBIDDEN, ro.clone())
    );
    assert_eq!(send(&h.app, delete("/api/forwards/x")).await, (StatusCode::FORBIDDEN, ro));
    assert_eq!(send(&h.app, get("/api/forwards")).await, (StatusCode::OK, json!([])));
    assert!(h.state.forwards.list().is_empty());
    assert!(h.audit.tail(1).is_empty());
}

#[tokio::test]
async fn forward_writes_need_origin_and_csrf() {
    let h = harness(false).await;
    let mut no_token = post(FORWARDS_SB, json!({"kind":"tcp","target_port":8080}));
    no_token.headers_mut().remove("x-csrf-token");
    assert_eq!(send(&h.app, no_token).await.0, StatusCode::FORBIDDEN);
    let mut no_origin = delete("/api/forwards/x");
    no_origin.headers_mut().remove("origin");
    assert_eq!(send(&h.app, no_origin).await.0, StatusCode::FORBIDDEN);
    assert!(h.state.forwards.list().is_empty());
}

#[tokio::test]
async fn forward_audit_records_target_only() {
    let h = harness(false).await;
    let body = json!({"kind":"tcp","target_port":8080,"note":SENTINEL,"authorization_token":SENTINEL});
    let (status, f) = send(&h.app, post(FORWARDS_SB, body)).await;
    assert_eq!(status, StatusCode::OK);
    let id = f["id"].as_str().unwrap();
    assert_eq!(send(&h.app, delete(&format!("/api/forwards/{id}"))).await.0, StatusCode::OK);
    assert!(!std::fs::read_to_string(h.audit.path()).unwrap().contains(SENTINEL));
    let entries = h.audit.tail(2);
    let methods: Vec<&str> = entries.iter().map(|e| e["method"].as_str().unwrap()).collect();
    assert_eq!(methods, ["ForwardStart", "ForwardStop"]);
    let allowed: HashSet<&str> = ["time", "gateway", "workspace", "method", "target", "result"].into();
    let port = f["local_addr"].as_str().unwrap().rsplit(':').next().unwrap().to_owned();
    for e in &entries {
        assert!(e.as_object().unwrap().keys().all(|k| allowed.contains(k.as_str())), "{e}");
        let keys: HashSet<&str> = e["target"].as_object().unwrap().keys().map(String::as_str).collect();
        assert_eq!(keys, ["sandbox", "target", "local_port"].into());
        assert_eq!(e["target"]["target"], "tcp:127.0.0.1:8080");
        assert_eq!(e["target"]["sandbox"], "sb");
        assert_eq!(e["target"]["local_port"], port);
    }
}

#[tokio::test]
async fn forward_tcp_is_refused_on_the_call_endpoint() {
    let h = harness(false).await;
    let (status, body) = send(&h.app, post("/api/gw/fake/call/ForwardTcp", json!({}))).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(body["error"].as_str().unwrap().contains("method not available in the WebUI"));
    assert!(h.fake.forward_inits.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_sandbox_being_deleted_ends_the_forward_as_gone() {
    let h = harness(false).await;
    let fw = &h.state.forwards;
    let f = fw.start(h.state.clone(), tcp_req("sb", 8080, 0)).await.unwrap();
    h.fake.deleting.lock().unwrap().insert("sb".into());
    eventually(|| info(fw, &f.id).ended_at.is_some()).await;
    assert_eq!(info(fw, &f.id).last_error.as_deref(), Some(texts::SANDBOX_GONE));
}

// ---- PR 13: SSH ports ----

fn ssh_req(sandbox: &str) -> StartForward {
    StartForward {
        gw: "fake".into(),
        workspace: Workspace::Named("default".into()),
        sandbox: sandbox.into(),
        target: Target::Ssh,
        local_port: 0,
    }
}

fn ssh_path(sandbox: &str) -> String {
    format!("/api/gw/fake/sandboxes/{sandbox}/forwards?workspace=default")
}

/// Reads exactly `n` bytes within 2 s.
async fn read_n(sock: &mut tokio::net::TcpStream, n: usize) -> Vec<u8> {
    use tokio::io::AsyncReadExt;
    let mut buf = vec![0u8; n];
    tokio::time::timeout(Duration::from_secs(2), sock.read_exact(&mut buf)).await.unwrap().unwrap();
    buf
}

/// Reads until EOF within 2 s.
async fn read_to_eof(sock: &mut tokio::net::TcpStream) -> Vec<u8> {
    use tokio::io::AsyncReadExt;
    let mut got = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(2), sock.read_to_end(&mut got)).await.unwrap();
    got
}

/// Connects to an SSH port and reads the (checked) server hello.
async fn ssh_connect(addr: &str) -> tokio::net::TcpStream {
    let mut sock = tokio::net::TcpStream::connect(addr).await.unwrap();
    let hello = server_hello(KEY_A);
    assert_eq!(read_n(&mut sock, hello.len()).await, hello);
    sock
}

fn ssh_inits(f: &FakeGateway, sandbox: &str) -> Vec<TcpForwardInit> {
    f.forward_inits.lock().unwrap().iter().filter(|i| i.sandbox == sandbox).cloned().collect()
}

#[tokio::test]
async fn ssh_forward_relays_after_the_host_key_is_checked() {
    let h = harness(false).await;
    let (status, body) = send(&h.app, post(&ssh_path("sb-direct"), json!({"kind":"ssh"}))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["target"], json!({"kind":"ssh"}));
    let addr = body["local_addr"].as_str().unwrap().to_owned();
    let mut sock = ssh_connect(&addr).await;
    assert_eq!(echo(&mut sock, b"ping").await, b"ping");
    let init = h.fake.forward_inits.lock().unwrap().last().cloned().unwrap();
    assert_eq!(
        init,
        TcpForwardInit {
            sandbox: "sb-direct".into(),
            workspace: "default".into(),
            service_id: "webui-ssh:sb-direct".into(),
            target: Some(tcp_forward_init::Target::DirectSshSandboxId("id-sb-direct".into())),
            authorization_token: String::new(),
        }
    );
    let entry = &h.audit.tail(1)[0];
    assert_eq!(entry["method"], "ForwardStart");
    let port = addr.rsplit(':').next().unwrap();
    assert_eq!(entry["target"], json!({"sandbox":"sb-direct","target":"ssh","local_port":port}));
}

#[tokio::test]
async fn a_denied_direct_connection_is_not_retried_with_a_session() {
    let h = harness(false).await;
    let fw = &h.state.forwards;
    let f = fw.start(h.state.clone(), ssh_req("sb-direct-denied")).await.unwrap();
    let mut sock = tokio::net::TcpStream::connect(&f.local_addr).await.unwrap();
    assert!(reads_eof(&mut sock, Duration::from_secs(2)).await);
    eventually(|| info(fw, &f.id).last_error.as_deref() == Some(texts::DIRECT_DENIED)).await;
    assert!(info(fw, &f.id).ended_at.is_none());
    assert_eq!(ssh_inits(&h.fake, "sb-direct-denied").len(), 1);
    assert_eq!(h.fake.ssh_sessions.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn a_wrong_host_key_never_reaches_the_client() {
    let h = harness(false).await;
    let fw = &h.state.forwards;
    let f = fw.start(h.state.clone(), ssh_req("sb-wrongkey")).await.unwrap();
    let mut sock = tokio::net::TcpStream::connect(&f.local_addr).await.unwrap();
    assert_eq!(read_to_eof(&mut sock).await, [BANNER, &kexinit()].concat());
    eventually(|| info(fw, &f.id).last_error.as_deref() == Some(texts::HOST_KEY_MISMATCH)).await;
}

#[tokio::test]
async fn an_invalid_direct_flag_is_refused() {
    let h = harness(false).await;
    let (status, body) = send(&h.app, post(&ssh_path("sb-badflag"), json!({"kind":"ssh"}))).await;
    assert_eq!((status, body), (StatusCode::BAD_REQUEST, json!({"error": texts::BAD_DIRECT_FLAG})));
    assert!(h.state.forwards.list().is_empty());
}

#[tokio::test]
async fn an_ssh_port_needs_a_published_fingerprint() {
    let h = harness(false).await;
    let (status, body) = send(&h.app, post(&ssh_path("sb-nokey"), json!({"kind":"ssh"}))).await;
    assert_eq!((status, body), (StatusCode::BAD_REQUEST, json!({"error": texts::NO_FINGERPRINT})));
    assert!(h.state.forwards.list().is_empty());
}

#[tokio::test]
async fn a_failed_routed_open_is_retried_once_unrouted_without_losing_bytes() {
    use tokio::io::AsyncWriteExt;
    let h = harness(false).await;
    let f = h.state.forwards.start(h.state.clone(), ssh_req("sb-routed")).await.unwrap();
    let mut sock = tokio::net::TcpStream::connect(&f.local_addr).await.unwrap();
    // Written before the stream is open: the retry must still carry it.
    sock.write_all(b"ping").await.unwrap();
    let hello = server_hello(KEY_A);
    assert_eq!(read_n(&mut sock, hello.len()).await, hello);
    assert_eq!(read_n(&mut sock, 4).await, b"ping");
    assert_eq!(ssh_inits(&h.fake, "sb-routed").len(), 2, "one routed attempt, one unrouted retry");
}

#[tokio::test]
async fn ssh_ports_are_refused_in_read_only_mode() {
    let h = harness(true).await;
    let (status, _) = send(&h.app, post(&ssh_path("sb-direct"), json!({"kind":"ssh"}))).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(h.state.forwards.list().is_empty());
}

#[tokio::test]
async fn ssh_ports_share_the_forward_limit() {
    let h = harness(false).await;
    for _ in 0..32 {
        h.state.forwards.start(h.state.clone(), tcp_req("sb", 8080, 0)).await.unwrap();
    }
    let (status, body) = send(&h.app, post(&ssh_path("sb-direct"), json!({"kind":"ssh"}))).await;
    assert_eq!((status, body), (StatusCode::TOO_MANY_REQUESTS, json!({"error": texts::LIMIT})));
}

#[tokio::test]
async fn ssh_forward_ends_when_the_sandbox_stops() {
    let h = harness(false).await;
    let fw = &h.state.forwards;
    let f = fw.start(h.state.clone(), ssh_req("sb-direct")).await.unwrap();
    let mut sock = ssh_connect(&f.local_addr).await;
    h.fake.deleted.lock().unwrap().insert("sb-direct".into());
    eventually(|| info(fw, &f.id).ended_at.is_some()).await;
    assert_eq!(info(fw, &f.id).last_error.as_deref(), Some(texts::SANDBOX_GONE));
    assert!(reads_eof(&mut sock, Duration::from_secs(2)).await);
    eventually_refused(&f.local_addr).await;
}

#[tokio::test]
async fn shutdown_closes_ssh_ports() {
    let h = harness(false).await;
    let f = h.state.forwards.start(h.state.clone(), ssh_req("sb-direct")).await.unwrap();
    let mut sock = ssh_connect(&f.local_addr).await;
    h.state.forwards.shutdown().await;
    assert!(refused(&f.local_addr).await);
    assert!(reads_eof(&mut sock, Duration::from_secs(2)).await);
}

/// Every issued token was revoked exactly once, and nothing else was revoked.
fn assert_revoked_once_each(f: &FakeGateway) {
    let mut tokens = f.ssh_tokens.lock().unwrap().clone();
    let mut revokes = f.ssh_revokes.lock().unwrap().clone();
    tokens.sort();
    revokes.sort();
    let distinct: HashSet<&String> = revokes.iter().collect();
    assert_eq!(distinct.len(), revokes.len(), "a token was revoked twice: {revokes:?}");
    assert_eq!(tokens, revokes);
}

fn revoked_once_each(f: &FakeGateway) -> bool {
    let mut tokens = f.ssh_tokens.lock().unwrap().clone();
    let mut revokes = f.ssh_revokes.lock().unwrap().clone();
    tokens.sort();
    revokes.sort();
    tokens == revokes
}

fn session_inits(f: &FakeGateway, sandbox: &str) -> Vec<TcpForwardInit> {
    ssh_inits(f, sandbox).into_iter().filter(|i| matches!(i.target, Some(tcp_forward_init::Target::Ssh(_)))).collect()
}

#[tokio::test]
async fn session_tokens_are_used_once_and_revoked_right_after_the_open() {
    let h = harness(false).await;
    let f = h.state.forwards.start(h.state.clone(), ssh_req("sb-ssh")).await.unwrap();
    let mut sock = ssh_connect(&f.local_addr).await;
    assert_eq!(h.fake.ssh_revokes.lock().unwrap().len(), 1, "revoked before the relay starts");
    assert_eq!(echo(&mut sock, b"ping").await, b"ping");
    let inits = session_inits(&h.fake, "sb-ssh");
    assert_eq!(inits.len(), 1);
    assert!(inits[0].authorization_token.starts_with("SSHTOKEN-"));
    assert_eq!(inits[0].service_id, "webui-ssh:sb-ssh");
    assert_eq!(inits[0].target, Some(tcp_forward_init::Target::Ssh(SshRelayTarget {})));
    assert_revoked_once_each(&h.fake);
}

#[tokio::test]
async fn a_failed_forward_after_create_still_revokes() {
    let h = harness(false).await;
    let fw = &h.state.forwards;
    let f = fw.start(h.state.clone(), ssh_req("sb-fwdfail")).await.unwrap();
    let mut sock = tokio::net::TcpStream::connect(&f.local_addr).await.unwrap();
    assert!(reads_eof(&mut sock, Duration::from_secs(2)).await);
    eventually(|| info(fw, &f.id).last_error.as_deref() == Some(texts::CONNECTION_FAILED)).await;
    assert_eq!(h.fake.ssh_tokens.lock().unwrap().len(), 1);
    eventually(|| revoked_once_each(&h.fake)).await;
    assert_revoked_once_each(&h.fake);
}

#[tokio::test]
async fn a_denied_session_sets_a_fixed_error_and_keeps_listening() {
    let h = harness(false).await;
    let fw = &h.state.forwards;
    let f = fw.start(h.state.clone(), ssh_req("sb-denied")).await.unwrap();
    let mut sock = tokio::net::TcpStream::connect(&f.local_addr).await.unwrap();
    assert!(reads_eof(&mut sock, Duration::from_secs(2)).await);
    eventually(|| info(fw, &f.id).last_error.as_deref() == Some(texts::SESSION_DENIED)).await;
    assert!(info(fw, &f.id).ended_at.is_none());
    let mut sock = tokio::net::TcpStream::connect(&f.local_addr).await.unwrap();
    assert!(reads_eof(&mut sock, Duration::from_secs(2)).await);
    eventually(|| h.fake.ssh_sessions.load(Ordering::SeqCst) == 2).await;
    assert!(h.fake.ssh_revokes.lock().unwrap().is_empty());
    assert!(ssh_inits(&h.fake, "sb-denied").is_empty());
}

#[tokio::test]
async fn an_invalid_session_response_is_revoked_and_refused() {
    let h = harness(false).await;
    let fw = &h.state.forwards;
    let f = fw.start(h.state.clone(), ssh_req("sb-badsession")).await.unwrap();
    let mut sock = tokio::net::TcpStream::connect(&f.local_addr).await.unwrap();
    assert!(reads_eof(&mut sock, Duration::from_secs(2)).await);
    eventually(|| info(fw, &f.id).last_error.as_deref() == Some(texts::BAD_SESSION)).await;
    eventually(|| *h.fake.ssh_revokes.lock().unwrap() == ["bad token;0"]).await;
    assert_revoked_once_each(&h.fake);
    assert!(ssh_inits(&h.fake, "sb-badsession").is_empty());
}

#[tokio::test]
async fn a_replaced_sandbox_is_revoked_and_refused() {
    let h = harness(false).await;
    let fw = &h.state.forwards;
    let f = fw.start(h.state.clone(), ssh_req("sb-replaced")).await.unwrap();
    let mut sock = tokio::net::TcpStream::connect(&f.local_addr).await.unwrap();
    assert!(reads_eof(&mut sock, Duration::from_secs(2)).await);
    eventually(|| info(fw, &f.id).last_error.as_deref() == Some(texts::REPLACED)).await;
    eventually(|| h.fake.ssh_revokes.lock().unwrap().len() == 1).await;
    assert_revoked_once_each(&h.fake);
    assert!(ssh_inits(&h.fake, "sb-replaced").is_empty());
}

#[tokio::test]
async fn an_immediate_disconnect_still_revokes() {
    let h = harness(false).await;
    let f = h.state.forwards.start(h.state.clone(), ssh_req("sb-ssh")).await.unwrap();
    drop(tokio::net::TcpStream::connect(&f.local_addr).await.unwrap());
    eventually(|| h.fake.ssh_tokens.lock().unwrap().len() == 1 && h.fake.ssh_revokes.lock().unwrap().len() == 1).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_revoked_once_each(&h.fake);
}

/// Starts an `sb-hang` SSH port and connects until its stream open is in
/// flight, after `CreateSshSession` returned.
async fn hung_mid_handshake(h: &Harness) -> (String, tokio::net::TcpStream) {
    let (status, body) = send(&h.app, post(&ssh_path("sb-hang"), json!({"kind":"ssh"}))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let sock = tokio::net::TcpStream::connect(body["local_addr"].as_str().unwrap()).await.unwrap();
    eventually(|| !session_inits(&h.fake, "sb-hang").is_empty()).await;
    assert!(h.fake.ssh_revokes.lock().unwrap().is_empty(), "still open: not revoked yet");
    (body["id"].as_str().unwrap().to_owned(), sock)
}

/// Cancelled after the token was delivered, before the stream is established.
#[tokio::test]
async fn cancellation_mid_handshake_revokes_exactly_once() {
    let h = harness(false).await;
    let (id, mut sock) = hung_mid_handshake(&h).await;
    assert_eq!(send(&h.app, delete(&format!("/api/forwards/{id}"))).await.0, StatusCode::OK);
    assert!(read_to_eof(&mut sock).await.is_empty(), "nothing was relayed");
    eventually(|| h.fake.ssh_revokes.lock().unwrap().len() == 1).await;
    // Waits for all tracked cleanup, so a second revoke would be recorded by now.
    h.state.forwards.shutdown().await;
    assert_eq!(h.fake.ssh_revokes.lock().unwrap().len(), 1);
    assert_revoked_once_each(&h.fake);
}

#[tokio::test]
async fn shutdown_mid_handshake_revokes_exactly_once() {
    let h = harness(false).await;
    let (_id, _sock) = hung_mid_handshake(&h).await;
    h.state.forwards.shutdown().await;
    assert_eq!(h.fake.ssh_revokes.lock().unwrap().len(), 1, "shutdown waits for the revoke");
    assert_revoked_once_each(&h.fake);
}

/// Cancelled before the `CreateSshSession` answer is delivered. The gateway has
/// issued a token that the WebUI never learned, so nothing can be revoked: a
/// documented limitation, with the gateway's session TTL as the backstop.
/// `cancellation_mid_handshake_revokes_exactly_once` covers the next stage.
#[tokio::test]
async fn a_cancel_before_the_session_answer_opens_no_stream_and_revokes_nothing() {
    let h = harness(false).await;
    let f = h.state.forwards.start(h.state.clone(), ssh_req("sb-slow")).await.unwrap();
    let mut sock = tokio::net::TcpStream::connect(&f.local_addr).await.unwrap();
    eventually(|| h.fake.ssh_tokens.lock().unwrap().len() == 1).await;
    h.state.forwards.stop(&f.id).unwrap();
    // The socket closes only after the call was dropped; then the answer comes too late.
    assert!(read_to_eof(&mut sock).await.is_empty(), "nothing was relayed");
    h.fake.create_gate.notify_one();
    // Waits for the connection task and any tracked revoke.
    h.state.forwards.shutdown().await;
    assert!(ssh_inits(&h.fake, "sb-slow").is_empty(), "no stream was opened");
    assert_eq!(h.fake.ssh_tokens.lock().unwrap().len(), 1);
    assert!(h.fake.ssh_revokes.lock().unwrap().is_empty(), "the WebUI never learned the token");
}

#[tokio::test]
async fn rapid_connections_never_share_a_token() {
    let h = harness(false).await;
    let f = h.state.forwards.start(h.state.clone(), ssh_req("sb-ssh")).await.unwrap();
    let conns: Vec<_> = (0..20)
        .map(|_| {
            let addr = f.local_addr.clone();
            tokio::spawn(async move { ssh_connect(&addr).await })
        })
        .collect();
    let mut socks = Vec::new();
    for c in conns {
        socks.push(c.await.unwrap());
    }
    let tokens: HashSet<String> = session_inits(&h.fake, "sb-ssh").into_iter().map(|i| i.authorization_token).collect();
    assert_eq!(tokens.len(), 20);
    assert_revoked_once_each(&h.fake);
    drop(socks);
}

#[tokio::test]
async fn the_direct_path_never_creates_a_session() {
    let h = harness(false).await;
    let f = h.state.forwards.start(h.state.clone(), ssh_req("sb-direct")).await.unwrap();
    let mut sock = ssh_connect(&f.local_addr).await;
    assert_eq!(echo(&mut sock, b"ping").await, b"ping");
    assert_eq!(h.fake.ssh_sessions.load(Ordering::SeqCst), 0);
    assert!(h.fake.ssh_tokens.lock().unwrap().is_empty());
}

#[tokio::test]
async fn the_call_endpoint_refuses_the_ssh_handoff_rpcs() {
    let h = harness(false).await;
    for name in ["CreateSshSession", "RevokeSshSession", "ForwardTcp"] {
        let (status, body) = send(&h.app, post(&format!("/api/gw/fake/call/{name}"), json!({}))).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{name}");
        assert!(body["error"].as_str().unwrap().contains("method not available in the WebUI"), "{name}: {body}");
    }
    assert_eq!(h.fake.ssh_sessions.load(Ordering::SeqCst), 0);
    assert!(h.fake.ssh_revokes.lock().unwrap().is_empty());
    assert!(h.fake.forward_inits.lock().unwrap().is_empty());
    assert!(h.audit.tail(1).is_empty());
}

thread_local! {
    /// Where this thread's log events go while a test captures them.
    static CAPTURE: std::cell::RefCell<Option<Arc<Mutex<Vec<u8>>>>> = const { std::cell::RefCell::new(None) };
}

/// Writes a log line into the calling thread's capture buffer, if any.
struct ThreadCapture;

impl std::io::Write for ThreadCapture {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        CAPTURE.with(|c| {
            if let Some(out) = c.borrow().as_ref() {
                out.lock().unwrap().extend_from_slice(buf);
            }
        });
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Captures every log event (any level) emitted on this thread from now on.
/// One global subscriber records only on threads that opted in: a scoped
/// `set_default` misses events when other test threads race the callsite
/// cache. With a `current_thread` runtime every task of the test runs here.
fn capture_logs_on_this_thread() -> Arc<Mutex<Vec<u8>>> {
    use tracing_subscriber::{Layer, layer::SubscriberExt, util::SubscriberInitExt};
    static INSTALL: std::sync::Once = std::sync::Once::new();
    INSTALL.call_once(|| {
        // Dynamic: `filter_fn` would cache its first answer per callsite, for every thread.
        let capturing = tracing_subscriber::filter::DynFilterFn::new(|_, _| CAPTURE.with(|c| c.borrow().is_some()))
            .with_callsite_filter(|_| tracing::subscriber::Interest::sometimes());
        let layer =
            tracing_subscriber::fmt::layer().with_ansi(false).with_writer(|| ThreadCapture).with_filter(capturing);
        tracing_subscriber::registry().with(layer).try_init().expect("no other global subscriber in tests");
    });
    let out = Arc::new(Mutex::new(Vec::new()));
    CAPTURE.with(|c| *c.borrow_mut() = Some(Arc::clone(&out)));
    out
}

/// Sends a request and returns the raw body text.
async fn send_text(app: &Router, req: Request<Body>) -> (StatusCode, String) {
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

#[tokio::test(flavor = "current_thread")]
async fn session_tokens_never_reach_responses_logs_or_the_audit_log() {
    let log = capture_logs_on_this_thread();

    let h = harness(false).await;
    let mut bodies = String::new();
    let mut ids = Vec::new();
    for sb in ["sb-ssh", "sb-denied", "sb-fwdfail", "sb-badsession", "sb-revokefail"] {
        let (status, text) = send_text(&h.app, post(&ssh_path(sb), json!({"kind":"ssh"}))).await;
        assert_eq!(status, StatusCode::OK, "{sb}: {text}");
        let v: Value = serde_json::from_str(&text).unwrap();
        bodies.push_str(&text);
        ids.push(v["id"].as_str().unwrap().to_owned());
        let addr = v["local_addr"].as_str().unwrap().to_owned();
        for _ in 0..3 {
            // A failed revoke does not end the connection.
            if matches!(sb, "sb-ssh" | "sb-revokefail") {
                let mut sock = ssh_connect(&addr).await;
                assert_eq!(echo(&mut sock, b"ping").await, b"ping");
            } else {
                let mut sock = tokio::net::TcpStream::connect(&addr).await.unwrap();
                assert!(reads_eof(&mut sock, Duration::from_secs(2)).await, "{sb}");
            }
        }
    }
    eventually(|| h.fake.ssh_tokens.lock().unwrap().len() == 12 && revoked_once_each(&h.fake)).await;
    let (_, text) = send_text(&h.app, get("/api/forwards")).await;
    bodies.push_str(&text);
    for id in &ids {
        let (status, text) = send_text(&h.app, delete(&format!("/api/forwards/{id}"))).await;
        assert_eq!(status, StatusCode::OK);
        bodies.push_str(&text);
    }
    h.state.forwards.shutdown().await;

    CAPTURE.with(|c| c.borrow_mut().take());
    let log = String::from_utf8_lossy(&log.lock().unwrap()).into_owned();
    let audit = std::fs::read_to_string(h.audit.path()).unwrap();
    assert!(!log.is_empty(), "nothing was logged: the capture is not working");
    assert!(log.contains("TRACE"), "trace events were not captured");
    assert!(!h.fake.ssh_tokens.lock().unwrap().is_empty(), "no tokens were issued");
    assert_eq!(log.matches("could not revoke an SSH session token").count(), 3, "each failed revoke is warned about");
    for needle in ["SSHTOKEN-", "bad token;", SENTINEL, REVOKE_SENTINEL] {
        assert!(!bodies.contains(needle), "an HTTP body contains {needle}");
        assert!(!audit.contains(needle), "the audit log contains {needle}");
        assert!(!log.contains(needle), "the log contains {needle}");
    }
    assert_revoked_once_each(&h.fake);
}
