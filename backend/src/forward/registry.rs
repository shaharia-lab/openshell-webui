//! The registry of port forwards: start, list and stop. Each forward is one
//! accept task holding its `127.0.0.1` listener; each accepted connection is
//! one task running `conn::serve_conn`.

use std::{
    collections::HashMap,
    net::Ipv4Addr,
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicU32, AtomicUsize, Ordering},
    },
    time::Duration,
};

use axum::http::StatusCode;
use serde_json::json;
use tokio::{
    net::{TcpListener, TcpStream},
    sync::{Semaphore, mpsc},
    task::AbortHandle,
};
use tokio_util::{sync::CancellationToken, task::TaskTracker};

use super::{
    ForwardInfo, Limits, MAX_FORWARDS, SHUTDOWN_GRACE, StartForward, Target,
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
    /// One lock for both, so no reader sees a reason without its `ended_at`.
    outcome: Mutex<Outcome>,
}

#[derive(Default, Clone)]
struct Outcome {
    last_error: Option<&'static str>,
    ended_at: Option<String>,
}

impl Live {
    fn outcome(&self) -> MutexGuard<'_, Outcome> {
        self.outcome.lock().expect("forward lock poisoned")
    }

    /// Records a per-connection or health error; an ended forward keeps the
    /// reason it ended with.
    fn set_error(&self, text: &'static str) {
        let mut outcome = self.outcome();
        if outcome.ended_at.is_none() {
            outcome.last_error = Some(text);
        }
    }

    /// Marks the forward ended with `text` as its reason.
    fn end(&self, text: &'static str) {
        *self.outcome() = Outcome { last_error: Some(text), ended_at: Some(audit::now_rfc3339()) };
    }

    fn ended(&self) -> bool {
        self.outcome().ended_at.is_some()
    }
}

/// Counts one live connection, in its forward and in the total, for as long
/// as it exists.
struct ConnGuard {
    live: Arc<Live>,
    total: Arc<AtomicUsize>,
}

impl ConnGuard {
    /// Admits a connection, or `None` when its forward or all forwards
    /// together are at their limit.
    fn admit(fwd: &Fwd) -> Option<Self> {
        if fwd.live.connections.load(Ordering::SeqCst) as usize >= fwd.limits.per_forward {
            return None;
        }
        let mut total = fwd.total.load(Ordering::SeqCst);
        loop {
            if total >= fwd.limits.total {
                return None;
            }
            match fwd.total.compare_exchange(total, total + 1, Ordering::SeqCst, Ordering::SeqCst) {
                Ok(_) => break,
                Err(now) => total = now,
            }
        }
        fwd.live.connections.fetch_add(1, Ordering::SeqCst);
        Some(Self { live: Arc::clone(&fwd.live), total: Arc::clone(&fwd.total) })
    }
}

impl Drop for ConnGuard {
    fn drop(&mut self) {
        self.live.connections.fetch_sub(1, Ordering::SeqCst);
        self.total.fetch_sub(1, Ordering::SeqCst);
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
    limits: Limits,
    /// Live connections of every forward.
    total: Arc<AtomicUsize>,
    /// Permits for concurrent stream openings of this forward.
    opening: Arc<Semaphore>,
}

struct Slot {
    info: ForwardInfo,
    live: Arc<Live>,
    token: CancellationToken,
    /// The accept task, which owns the listener.
    accept: AbortHandle,
}

impl Slot {
    /// Ends the forward's tasks and closes its listener at once.
    fn cancel(&self) {
        self.token.cancel();
        self.accept.abort();
    }

    fn snapshot(&self) -> ForwardInfo {
        let Outcome { last_error, ended_at } = self.live.outcome().clone();
        ForwardInfo {
            connections: self.live.connections.load(Ordering::SeqCst),
            last_error: last_error.map(str::to_owned),
            ended_at,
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
    limits: Limits,
    total: Arc<AtomicUsize>,
}

impl Forwards {
    pub fn new(health_interval: Duration) -> Self {
        Self::with_limits(health_interval, Limits::default())
    }

    pub fn with_limits(health_interval: Duration, limits: Limits) -> Self {
        Self {
            slots: Mutex::default(),
            root: CancellationToken::new(),
            tracker: TaskTracker::new(),
            health_interval,
            limits,
            total: Arc::default(),
        }
    }

    /// Accept, health and connection tasks plus tracked cleanup still running (a test seam).
    #[doc(hidden)]
    pub fn live_tasks(&self) -> usize {
        self.tracker.len()
    }

    /// Starts a forward after checking the request, the limit and the
    /// sandbox, and binding `127.0.0.1:<local_port>`.
    pub async fn start(&self, state: AppState, req: StartForward) -> Result<ForwardInfo, ApiError> {
        if self.root.is_cancelled() {
            return Err(shut_down());
        }
        if req.workspace == Workspace::All {
            return Err(ApiError::bad_request(texts::ONE_WORKSPACE));
        }
        req.target.validate()?;
        if self.running() >= MAX_FORWARDS {
            return Err(limit());
        }
        let phase = tokio::select! {
            biased;
            () = self.root.cancelled() => return Err(shut_down()),
            phase = sandbox_phase(&state.gateways, &req.gw, &req.workspace, &req.sandbox) => phase,
        };
        let phase = phase.map_err(|e| sensitive::sanitize("GetSandbox", e))?;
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
        let checked = tokio::select! {
            biased;
            () = self.root.cancelled() => Err(shut_down()),
            checked = conn::precheck(&state, &ctx, &req.target) => checked,
        };
        drop(ctx);
        checked?;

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
            limits: self.limits,
            total: Arc::clone(&self.total),
            opening: Arc::new(Semaphore::new(self.limits.opening)),
        });

        let mut slots = self.slots.lock().expect("forwards lock poisoned");
        // Shutdown may have started while this start awaited the gateway.
        if self.root.is_cancelled() {
            return Err(shut_down());
        }
        if running(&slots) >= MAX_FORWARDS {
            return Err(limit());
        }
        prune(&mut slots);
        let token = self.root.child_token();
        self.tracker.spawn(health_loop(Arc::clone(&fwd), token.clone(), self.health_interval));
        let accept = self.tracker.spawn(accept_loop(listener, fwd, end_rx, token.clone())).abort_handle();
        slots.insert(id, Slot { info: info.clone(), live, token, accept });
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

    /// Stops a forward (or removes an ended one) and returns what was removed.
    /// Of concurrent calls for one id, only one succeeds.
    pub fn stop(&self, id: &str) -> Result<ForwardInfo, ApiError> {
        let slot = self.slots.lock().expect("forwards lock poisoned").remove(id);
        let slot = slot.ok_or_else(|| ApiError::not_found(texts::NO_SUCH_FORWARD))?;
        slot.cancel();
        Ok(slot.snapshot())
    }

    /// Ends every forward without recording `ended_at`, then waits at most
    /// `SHUTDOWN_GRACE` for connection tasks and tracked cleanup.
    pub async fn shutdown(&self) {
        self.root.cancel();
        for (_, slot) in self.slots.lock().expect("forwards lock poisoned").drain() {
            slot.cancel();
        }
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
    let mut ended: Vec<(String, String)> =
        slots.iter().filter_map(|(id, s)| s.live.outcome().ended_at.clone().map(|t| (t, id.clone()))).collect();
    if ended.len() <= MAX_FORWARDS {
        return;
    }
    ended.sort();
    for (_, id) in ended.iter().take(ended.len() - MAX_FORWARDS) {
        slots.remove(id);
    }
}

fn shut_down() -> ApiError {
    ApiError::new(StatusCode::SERVICE_UNAVAILABLE, texts::SHUT_DOWN)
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
            // A deleted sandbox usually passes through Deleting before NotFound.
            Ok(SandboxPhase::Deleting) => texts::SANDBOX_GONE,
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
    let Some(guard) = ConnGuard::admit(fwd) else {
        // Closed at once, before any gateway call.
        drop(socket);
        fwd.live.set_error(texts::TOO_MANY_CONNECTIONS);
        return;
    };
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
        let opening = Arc::clone(&fwd2.opening);
        match conn::serve_conn(client, ctx, fwd2.target.clone(), socket, opening, cancel).await {
            Ok(()) => {}
            Err(ForwardError::Connection(text)) => fwd2.live.set_error(text),
            Err(ForwardError::Stop(text)) => {
                let _ = fwd2.end.try_send(text);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use std::{sync::Barrier, thread};

    use super::*;

    /// Lists forwards while their tasks record an error and end them. A lock
    /// order inversion would hang the lister, and a snapshot must never split
    /// a reason from its `ended_at`.
    #[tokio::test]
    async fn listing_races_errors_and_ends_without_deadlock() {
        const ROUNDS: usize = 25_000;
        let fw = Forwards::new(Duration::from_secs(3600));
        let live = Arc::new(Mutex::new(Arc::new(Live::default())));
        let start = Arc::new(Barrier::new(3));
        let finish = Arc::new(Barrier::new(3));
        let accept = tokio::spawn(async {}).abort_handle();

        for write in [|l: &Live| l.set_error(texts::HEALTH_UNKNOWN), |l: &Live| l.end(texts::SANDBOX_GONE)] {
            let (live, start, finish) = (Arc::clone(&live), Arc::clone(&start), Arc::clone(&finish));
            thread::spawn(move || {
                for _ in 0..ROUNDS {
                    start.wait();
                    let current = Arc::clone(&live.lock().unwrap());
                    write(&current);
                    finish.wait();
                }
            });
        }
        let (done, wait) = std::sync::mpsc::channel();
        thread::spawn(move || {
            let info = ForwardInfo {
                id: "f".into(),
                gw: "gw".into(),
                workspace: "default".into(),
                sandbox: "sb".into(),
                target: Target::Tcp { host: "127.0.0.1".into(), port: 8080 },
                local_addr: "127.0.0.1:1".into(),
                created_at: "2026-01-01T00:00:00Z".into(),
                connections: 0,
                last_error: None,
                ended_at: None,
            };
            let mut mixed = 0;
            for _ in 0..ROUNDS {
                let fresh = Arc::new(Live::default());
                *live.lock().unwrap() = Arc::clone(&fresh);
                let slot =
                    Slot { info: info.clone(), live: fresh, token: CancellationToken::new(), accept: accept.clone() };
                fw.slots.lock().unwrap().insert("f".into(), slot);
                start.wait();
                for _ in 0..4 {
                    let seen = &fw.list()[0];
                    let gone = seen.last_error.as_deref() == Some(texts::SANDBOX_GONE);
                    mixed += usize::from(gone != seen.ended_at.is_some());
                }
                finish.wait();
                let last = &fw.list()[0];
                mixed += usize::from(last.last_error.as_deref() != Some(texts::SANDBOX_GONE));
            }
            let _ = done.send(mixed);
        });
        let mixed = wait.recv_timeout(Duration::from_secs(60)).expect("listing deadlocked with a forward task");
        assert_eq!(mixed, 0, "a snapshot split a reason from its ended_at");
    }
}
