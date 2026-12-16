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
use tokio::{
    net::{TcpListener, TcpStream},
    sync::mpsc,
};
use tokio_util::{sync::CancellationToken, task::TaskTracker};

use super::{
    ForwardInfo, MAX_FORWARDS, SHUTDOWN_GRACE, StartForward, Target,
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
    /// Records a per-connection or health error; an ended forward keeps the
    /// reason it ended with.
    fn set_error(&self, text: &'static str) {
        let ended = self.ended_at.lock().expect("forward lock poisoned");
        if ended.is_none() {
            *self.last_error.lock().expect("forward lock poisoned") = Some(text);
        }
    }

    /// Marks the forward ended with `text` as its reason.
    fn end(&self, text: &'static str) {
        let mut ended = self.ended_at.lock().expect("forward lock poisoned");
        *self.last_error.lock().expect("forward lock poisoned") = Some(text);
        *ended = Some(audit::now_rfc3339());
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
    /// Where a connection or the health loop sends the reason the forward ends.
    end: mpsc::Sender<&'static str>,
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
        let (end, end_rx) = mpsc::channel(1);
        let fwd = Arc::new(Fwd {
            id: id.clone(),
            gw: req.gw,
            workspace: req.workspace,
            sandbox: req.sandbox,
            target: req.target,
            gateways: state.gateways.clone(),
            tracker: self.tracker.clone(),
            live: Arc::clone(&live),
            end,
        });

        let mut slots = self.slots.lock().expect("forwards lock poisoned");
        if running(&slots) >= MAX_FORWARDS {
            return Err(limit());
        }
        prune(&mut slots);
        let token = self.root.child_token();
        self.tracker.spawn(health_loop(Arc::clone(&fwd), token.clone(), self.health_interval));
        self.tracker.spawn(accept_loop(listener, fwd, end_rx, token.clone()));
        slots.insert(id, Slot { info: info.clone(), live, token });
        Ok(info)
    }

    /// Every forward, oldest first.
    pub fn list(&self) -> Vec<ForwardInfo> {
        let mut slots = self.slots.lock().expect("forwards lock poisoned");
        prune(&mut slots);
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

    /// Ends every forward without recording `ended_at`, then waits at most
    /// `SHUTDOWN_GRACE` for connection tasks and tracked cleanup.
    pub async fn shutdown(&self) {
        self.root.cancel();
        self.slots.lock().expect("forwards lock poisoned").clear();
        self.tracker.close();
        let _ = tokio::time::timeout(SHUTDOWN_GRACE, self.tracker.wait()).await;
    }

    /// Runs `fut` as tracked cleanup, which `shutdown` waits for (a test seam).
    #[doc(hidden)]
    pub fn spawn_tracked(&self, fut: impl std::future::Future<Output = ()> + Send + 'static) {
        self.tracker.spawn(fut);
    }

    fn running(&self) -> usize {
        running(&self.slots.lock().expect("forwards lock poisoned"))
    }
}

fn running(slots: &HashMap<String, Slot>) -> usize {
    slots.values().filter(|s| !s.live.ended()).count()
}

/// Keeps at most `MAX_FORWARDS` ended forwards, dropping the oldest ended first.
fn prune(slots: &mut HashMap<String, Slot>) {
    let mut ended: Vec<(String, String)> = slots
        .iter()
        .filter_map(|(id, s)| s.live.ended_at.lock().expect("forward lock poisoned").clone().map(|t| (t, id.clone())))
        .collect();
    if ended.len() <= MAX_FORWARDS {
        return;
    }
    ended.sort();
    for (_, id) in ended.iter().take(ended.len() - MAX_FORWARDS) {
        slots.remove(id);
    }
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

/// Checks the sandbox every `every` (first check after one interval). It
/// never ends the forward itself: it sends the reason to the accept task.
async fn health_loop(fwd: Arc<Fwd>, token: CancellationToken, every: Duration) {
    let mut ticks = tokio::time::interval_at(tokio::time::Instant::now() + every, every);
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            biased;
            () = token.cancelled() => return,
            _ = ticks.tick() => {}
        }
        let phase = tokio::select! {
            biased;
            () = token.cancelled() => return,
            phase = sandbox_phase(&fwd.gateways, &fwd.gw, &fwd.workspace, &fwd.sandbox) => phase,
        };
        let reason = match phase {
            Ok(SandboxPhase::Ready) => continue,
            Ok(_) => texts::SANDBOX_STOPPED,
            Err(e) if e.grpc_code == Some("NotFound") => texts::SANDBOX_GONE,
            Err(_) => {
                fwd.live.set_error(texts::HEALTH_UNKNOWN);
                continue;
            }
        };
        let _ = fwd.end.try_send(reason);
        return;
    }
}

/// Accepts connections until the forward's token is cancelled or a reason to
/// end arrives. It never awaits a gateway call, so the listener closes at once.
async fn accept_loop(
    listener: TcpListener,
    fwd: Arc<Fwd>,
    mut end: mpsc::Receiver<&'static str>,
    token: CancellationToken,
) {
    loop {
        let accepted = tokio::select! {
            biased;
            () = token.cancelled() => break,
            reason = end.recv() => {
                if let Some(reason) = reason {
                    fwd.live.end(reason);
                    tracing::info!(forward = %fwd.id, reason, "port forward ended");
                }
                token.cancel();
                break;
            }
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
            Err(ForwardError::Connection(text)) => fwd2.live.set_error(text),
            Err(ForwardError::Stop(text)) => {
                let _ = fwd2.end.try_send(text);
            }
        }
    });
}
