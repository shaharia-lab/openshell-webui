//! The registry of port forwards: start, list and stop. Each forward is one
//! accept task holding its `127.0.0.1` listener; each accepted connection is
//! one task running `conn::serve_conn`.

use std::{
    collections::HashMap,
    net::Ipv4Addr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU32, Ordering},
    },
    time::Duration,
};

use axum::http::StatusCode;
use serde_json::json;
use tokio::net::{TcpListener, TcpStream};
use tokio_util::{sync::CancellationToken, task::TaskTracker};

use super::{
    ForwardInfo, MAX_FORWARDS, StartForward, Target,
    conn::{self, ConnCtx, ForwardError},
    texts,
};
use crate::{
    audit,
    error::ApiError,
    gateway::Gateways,
    proto::api::{SandboxPhase, SandboxResponse},
    sensitive,
    state::{self, AppState},
    workspace::Workspace,
};

/// The parts of a forward that change while it runs, shared with its tasks.
#[derive(Default)]
struct Live {
    connections: AtomicU32,
    last_error: Mutex<Option<&'static str>>,
    ended_at: Mutex<Option<String>>,
}

impl Live {
    fn set_error(&self, text: &'static str) {
        *self.last_error.lock().expect("forward lock poisoned") = Some(text);
    }

    fn ended(&self) -> bool {
        self.ended_at.lock().expect("forward lock poisoned").is_some()
    }
}

/// Counts one live connection for as long as it exists.
struct ConnGuard(Arc<Live>);

impl ConnGuard {
    fn new(live: &Arc<Live>) -> Self {
        live.connections.fetch_add(1, Ordering::SeqCst);
        Self(Arc::clone(live))
    }
}

impl Drop for ConnGuard {
    fn drop(&mut self) {
        self.0.connections.fetch_sub(1, Ordering::SeqCst);
    }
}

/// What a forward's tasks need. Holds `Gateways`, never `AppState`, so the
/// state cannot own itself through a task.
struct Fwd {
    id: String,
    gw: String,
    workspace: Workspace,
    sandbox: String,
    target: Target,
    gateways: Gateways,
    tracker: TaskTracker,
    live: Arc<Live>,
}

struct Slot {
    info: ForwardInfo,
    live: Arc<Live>,
    token: CancellationToken,
}

impl Slot {
    fn snapshot(&self) -> ForwardInfo {
        ForwardInfo {
            connections: self.live.connections.load(Ordering::SeqCst),
            last_error: self.live.last_error.lock().expect("forward lock poisoned").map(str::to_owned),
            ended_at: self.live.ended_at.lock().expect("forward lock poisoned").clone(),
            ..self.info.clone()
        }
    }
}

/// Every port forward of this WebUI process.
pub struct Forwards {
    slots: Mutex<HashMap<String, Slot>>,
    /// Parent of every forward's token; cancelled at shutdown.
    root: CancellationToken,
    /// Accept, health and connection tasks plus tracked cleanup.
    tracker: TaskTracker,
    #[allow(dead_code)] // read by the health loop (next change)
    health_interval: Duration,
}

impl Forwards {
    pub fn new(health_interval: Duration) -> Self {
        Self { slots: Mutex::default(), root: CancellationToken::new(), tracker: TaskTracker::new(), health_interval }
    }

    /// Starts a forward after checking the request, the limit and the
    /// sandbox, and binding `127.0.0.1:<local_port>`.
    pub async fn start(&self, state: AppState, req: StartForward) -> Result<ForwardInfo, ApiError> {
        if self.root.is_cancelled() {
            return Err(ApiError::new(StatusCode::SERVICE_UNAVAILABLE, texts::SHUT_DOWN));
        }
        if req.workspace == Workspace::All {
            return Err(ApiError::bad_request(texts::ONE_WORKSPACE));
        }
        req.target.validate()?;
        if self.running() >= MAX_FORWARDS {
            return Err(limit());
        }
        let phase = sandbox_phase(&state.gateways, &req.gw, &req.workspace, &req.sandbox)
            .await
            .map_err(|e| sensitive::sanitize("GetSandbox", e))?;
        if phase != SandboxPhase::Ready {
            return Err(ApiError::new(StatusCode::CONFLICT, texts::NOT_READY));
        }

        let id = state::random_token()[..16].to_owned();
        let ctx = ConnCtx {
            gw: req.gw.clone(),
            workspace: req.workspace.clone(),
            sandbox: req.sandbox.clone(),
            forward_id: id.clone(),
            tasks: self.tracker.clone(),
            guards: Mutex::default(),
        };
        conn::precheck(&state, &ctx, &req.target).await?;
        drop(ctx);

        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, req.local_port)).await.map_err(|e| {
            if e.kind() == std::io::ErrorKind::AddrInUse {
                ApiError::new(StatusCode::CONFLICT, texts::LOCAL_PORT_IN_USE)
            } else {
                ApiError::bad_request(texts::LOCAL_PORT_UNAVAILABLE)
            }
        })?;
        let local_addr = listener.local_addr().map_err(|_| ApiError::bad_request(texts::LOCAL_PORT_UNAVAILABLE))?;

        let info = ForwardInfo {
            id: id.clone(),
            gw: req.gw.clone(),
            workspace: req.workspace.label().to_owned(),
            sandbox: req.sandbox.clone(),
            target: req.target.clone(),
            local_addr: local_addr.to_string(),
            created_at: audit::now_rfc3339(),
            connections: 0,
            last_error: None,
            ended_at: None,
        };
        let live = Arc::new(Live::default());
        let fwd = Arc::new(Fwd {
            id: id.clone(),
            gw: req.gw,
            workspace: req.workspace,
            sandbox: req.sandbox,
            target: req.target,
            gateways: state.gateways.clone(),
            tracker: self.tracker.clone(),
            live: Arc::clone(&live),
        });

        let mut slots = self.slots.lock().expect("forwards lock poisoned");
        if running(&slots) >= MAX_FORWARDS {
            return Err(limit());
        }
        let token = self.root.child_token();
        self.tracker.spawn(accept_loop(listener, fwd, token.clone()));
        slots.insert(id, Slot { info: info.clone(), live, token });
        Ok(info)
    }

    /// Every forward, oldest first.
    pub fn list(&self) -> Vec<ForwardInfo> {
        let slots = self.slots.lock().expect("forwards lock poisoned");
        let mut all: Vec<ForwardInfo> = slots.values().map(Slot::snapshot).collect();
        all.sort_by(|a, b| a.created_at.cmp(&b.created_at).then_with(|| a.id.cmp(&b.id)));
        all
    }

    /// One forward.
    pub fn get(&self, id: &str) -> Option<ForwardInfo> {
        self.slots.lock().expect("forwards lock poisoned").get(id).map(Slot::snapshot)
    }

    /// Stops a forward (or removes an ended one).
    pub fn stop(&self, id: &str) -> Result<(), ApiError> {
        let slot = self.slots.lock().expect("forwards lock poisoned").remove(id);
        let slot = slot.ok_or_else(|| ApiError::not_found(texts::NO_SUCH_FORWARD))?;
        slot.token.cancel();
        Ok(())
    }

    fn running(&self) -> usize {
        running(&self.slots.lock().expect("forwards lock poisoned"))
    }
}

fn running(slots: &HashMap<String, Slot>) -> usize {
    slots.values().filter(|s| !s.live.ended()).count()
}

fn limit() -> ApiError {
    ApiError::new(StatusCode::TOO_MANY_REQUESTS, texts::LIMIT)
}

/// The sandbox's phase from `GetSandbox`.
async fn sandbox_phase(
    gateways: &Gateways,
    gw: &str,
    workspace: &Workspace,
    sandbox: &str,
) -> Result<SandboxPhase, ApiError> {
    let msg = gateways
        .call_json(gw, "GetSandbox", json!({ "name": sandbox, "workspace_scope": workspace.selector() }))
        .await?;
    let resp: SandboxResponse =
        msg.transcode_to().map_err(|_| ApiError::internal("GetSandbox answered an unreadable sandbox"))?;
    Ok(resp.sandbox.and_then(|s| s.status).map_or(SandboxPhase::Unspecified, |s| s.phase()))
}

/// Accepts connections until the forward's token is cancelled.
async fn accept_loop(listener: TcpListener, fwd: Arc<Fwd>, token: CancellationToken) {
    loop {
        let accepted = tokio::select! {
            biased;
            () = token.cancelled() => break,
            accepted = listener.accept() => accepted,
        };
        match accepted {
            Ok((socket, _)) => spawn_conn(&fwd, socket, &token),
            Err(_) => {
                // Out of descriptors, for example: back off instead of spinning.
                tokio::select! {
                    () = token.cancelled() => break,
                    () = tokio::time::sleep(Duration::from_millis(50)) => {}
                }
            }
        }
    }
}

fn spawn_conn(fwd: &Arc<Fwd>, socket: TcpStream, token: &CancellationToken) {
    let Ok(client) = fwd.gateways.client(&fwd.gw) else {
        fwd.live.set_error(texts::CONNECTION_FAILED);
        return;
    };
    let guard = ConnGuard::new(&fwd.live);
    let ctx = ConnCtx {
        gw: fwd.gw.clone(),
        workspace: fwd.workspace.clone(),
        sandbox: fwd.sandbox.clone(),
        forward_id: fwd.id.clone(),
        tasks: fwd.tracker.clone(),
        guards: Mutex::default(),
    };
    let fwd2 = Arc::clone(fwd);
    let cancel = token.child_token();
    fwd.tracker.spawn(async move {
        let _guard = guard;
        match conn::serve_conn(client, ctx, fwd2.target.clone(), socket, cancel).await {
            Ok(()) => {}
            Err(ForwardError::Connection(text) | ForwardError::Stop(text)) => fwd2.live.set_error(text),
        }
    });
}
