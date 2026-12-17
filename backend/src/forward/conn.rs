//! One forwarded connection: opening the `ForwardTcp` stream and relaying bytes.

use std::{
    any::Any,
    sync::{Arc, Mutex},
    time::Duration,
};

use futures::{Stream, StreamExt};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::TcpStream,
    sync::{Semaphore, mpsc},
};
use tokio_stream::wrappers::ReceiverStream;
use tokio_util::{sync::CancellationToken, task::TaskTracker};
use tonic::{Code, Status};

use crate::{
    error::ApiError,
    forward::{CHANNEL_DEPTH, READ_CHUNK, Target, texts},
    gateway::GatewayClient,
    proto::api::{TcpForwardFrame, TcpForwardInit, TcpRelayTarget, tcp_forward_frame, tcp_forward_init},
    state::AppState,
    workspace::Workspace,
};

/// Inspects every inbound chunk before it is written to the local socket. An
/// error ends the connection (PR 13: the SSH host key check).
pub(crate) trait InboundGate: Send {
    fn inspect(&mut self, chunk: &[u8]) -> Result<(), ForwardError>;
}

/// An open `ForwardTcp` stream.
pub(crate) struct Opened {
    pub inbound: tonic::Streaming<TcpForwardFrame>,
    pub gate: Option<Box<dyn InboundGate>>,
}

/// What one accepted connection (or one `precheck`) runs with.
pub struct ConnCtx {
    pub gw: String,
    /// Always `Workspace::Named`.
    pub workspace: Workspace,
    pub sandbox: String,
    pub forward_id: String,
    /// Async cleanup spawned here (e.g. from a guard's Drop) is awaited by
    /// `Forwards::shutdown`, up to SHUTDOWN_GRACE (PR 13: RevokeSshSession).
    pub tasks: TaskTracker,
    /// Values an `open_stream` arm parks here drop when the relay has ended.
    pub guards: Mutex<Vec<Box<dyn Any + Send>>>,
}

/// Target-specific checks before the listener is bound.
pub(crate) async fn precheck(state: &AppState, ctx: &ConnCtx, target: &Target) -> Result<(), ApiError> {
    match target {
        Target::Tcp { .. } => Ok(()),
        Target::Ssh => super::ssh::precheck_ssh(state, ctx).await,
    }
}

/// Opens the `ForwardTcp` stream for one connection: the only caller of
/// `forward_tcp`. The init frame goes first, then `outbound`.
pub(crate) async fn open_stream(
    client: &GatewayClient,
    ctx: &ConnCtx,
    target: &Target,
    outbound: ReceiverStream<TcpForwardFrame>,
) -> Result<Opened, ForwardError> {
    match target {
        Target::Tcp { host, port } => {
            let init = TcpForwardInit {
                sandbox: ctx.sandbox.clone(),
                workspace: ctx.workspace.label().to_owned(),
                service_id: target.service_id(&ctx.sandbox),
                target: Some(tcp_forward_init::Target::Tcp(TcpRelayTarget {
                    host: host.clone(),
                    port: (*port).into(),
                })),
                authorization_token: String::new(),
            };
            let first = TcpForwardFrame { payload: Some(tcp_forward_frame::Payload::Init(init)) };
            let frames = futures::stream::once(async move { first }).chain(outbound);
            let req = client.request(frames, None).map_err(|s| from_status(&s, target))?;
            let inbound = client.typed().forward_tcp(req).await.map_err(|s| from_status(&s, target))?.into_inner();
            Ok(Opened { inbound, gate: None })
        }
        Target::Ssh => super::ssh::open(client, ctx, target, outbound).await,
    }
}

/// How long a connection that ended early keeps reading (and discarding) its
/// stream so the gateway can close it.
const DRAIN_GRACE: Duration = Duration::from_secs(1);

/// Aborts the local reader on every return path of `relay`.
struct AbortOnDrop(tokio::task::AbortHandle);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Relays bytes between a local socket and a forward stream, as the CLI's
/// `relay_local_socket`: when the target ends, the local socket is
/// half-closed and client data keeps flowing until the client closes.
/// `cancel` ends both directions at once. A local I/O error ends the
/// connection quietly: a client hanging up is not a forward error.
pub(crate) async fn relay<R, W, S>(
    mut local_read: R,
    mut local_write: W,
    outbound: mpsc::Sender<TcpForwardFrame>,
    mut inbound: S,
    mut gate: Option<Box<dyn InboundGate>>,
    target: &Target,
    cancel: CancellationToken,
) -> Result<(), ForwardError>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin,
    S: Stream<Item = Result<TcpForwardFrame, Status>> + Unpin,
{
    let mut reader = tokio::spawn(async move {
        let mut buf = vec![0u8; READ_CHUNK];
        loop {
            match local_read.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    let frame = TcpForwardFrame { payload: Some(tcp_forward_frame::Payload::Data(buf[..n].to_vec())) };
                    if outbound.send(frame).await.is_err() {
                        break;
                    }
                }
            }
        }
    });
    let abort = AbortOnDrop(reader.abort_handle());

    // `None`: cancelled.
    let ended = async {
        loop {
            let next = tokio::select! {
                biased;
                () = cancel.cancelled() => return None,
                next = inbound.next() => next,
            };
            let frame = match next {
                None => break,
                Some(Err(status)) => return Some(Err(from_status(&status, target))),
                Some(Ok(frame)) => frame,
            };
            let Some(tcp_forward_frame::Payload::Data(data)) = frame.payload else { continue };
            if data.is_empty() {
                continue;
            }
            if let Some(gate) = gate.as_mut()
                && let Err(e) = gate.inspect(&data)
            {
                return Some(Err(e));
            }
            // A client that never reads cannot hold the connection past `cancel`.
            let written = tokio::select! {
                biased;
                () = cancel.cancelled() => return None,
                written = local_write.write_all(&data) => written,
            };
            if written.is_err() {
                return Some(Ok(()));
            }
        }
        tokio::select! {
            biased;
            () = cancel.cancelled() => return None,
            _ = local_write.shutdown() => {}
        }
        tokio::select! {
            biased;
            () = cancel.cancelled() => None,
            _ = &mut reader => Some(Ok(())),
        }
    }
    .await;

    // Close the local socket at once, then let the gateway finish the stream:
    // a stream whose window is full cannot even send its end, so it would
    // stay open on the gateway unless its remaining frames are read.
    drop(local_write);
    drop(abort);
    let _ = tokio::time::timeout(DRAIN_GRACE, async { while let Some(Ok(_)) = inbound.next().await {} }).await;
    ended.unwrap_or(Ok(()))
}

/// Serves one accepted connection: opens its stream (holding one of the
/// forward's `opening` permits), relays, then drops `ctx` so parked guards
/// run after the relay has ended. Every await is raced against `cancel`; a
/// cancelled open returns `Ok(())` and still drops `ctx`.
pub(crate) async fn serve_conn(
    client: GatewayClient,
    ctx: ConnCtx,
    target: Target,
    socket: TcpStream,
    opening: Arc<Semaphore>,
    cancel: CancellationToken,
) -> Result<(), ForwardError> {
    let (tx, rx) = mpsc::channel(CHANNEL_DEPTH);
    let opened = {
        let permit = tokio::select! {
            biased;
            () = cancel.cancelled() => None,
            permit = opening.acquire() => permit.ok(),
        };
        let Some(_permit) = permit else {
            drop(ctx);
            return Ok(());
        };
        tokio::select! {
            biased;
            () = cancel.cancelled() => None,
            opened = open_stream(&client, &ctx, &target, ReceiverStream::new(rx)) => Some(opened),
        }
    };
    let opened = match opened {
        Some(Ok(opened)) => opened,
        Some(Err(e)) => {
            drop(ctx);
            return Err(e);
        }
        None => {
            drop(ctx);
            return Ok(());
        }
    };
    let (local_read, local_write) = socket.into_split();
    let res = relay(local_read, local_write, tx, opened.inbound, opened.gate, &target, cancel).await;
    drop(ctx);
    res
}

/// Why a connection ended badly, as a fixed text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ForwardError {
    /// Ends the whole forward.
    Stop(&'static str),
    /// Ends this connection only; the forward keeps listening.
    Connection(&'static str),
}

impl ForwardError {
    pub fn stop(text: &'static str) -> Self {
        Self::Stop(text)
    }

    pub fn connection(text: &'static str) -> Self {
        Self::Connection(text)
    }

    pub fn text(&self) -> &'static str {
        match self {
            Self::Stop(t) | Self::Connection(t) => t,
        }
    }
}

/// Classifies a gateway status. The message is read only to recognise an
/// old gateway and is never kept.
pub(crate) fn from_status(status: &Status, target: &Target) -> ForwardError {
    match (status.code(), target) {
        (Code::Unauthenticated, Target::Tcp { .. }) if status.message().contains("authorization_token is required") => {
            ForwardError::stop(texts::OLD_GATEWAY)
        }
        (Code::NotFound, _) => ForwardError::stop(texts::SANDBOX_GONE),
        (Code::FailedPrecondition, _) => ForwardError::stop(texts::REFUSED),
        (Code::Unauthenticated, _) => ForwardError::connection(texts::NOT_AUTHENTICATED),
        _ => ForwardError::connection(texts::CONNECTION_FAILED),
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use super::*;

    fn tcp(host: &str, port: u16) -> Target {
        Target::Tcp { host: host.into(), port }
    }

    #[test]
    fn status_classification() {
        let t = tcp("127.0.0.1", 80);
        let c = |s: Status| from_status(&s, &t);
        assert_eq!(
            c(Status::unauthenticated("authorization_token is required")),
            ForwardError::stop(texts::OLD_GATEWAY)
        );
        assert_eq!(c(Status::not_found("sandbox SENTINEL")), ForwardError::stop(texts::SANDBOX_GONE));
        assert_eq!(c(Status::failed_precondition("x")), ForwardError::stop(texts::REFUSED));
        assert_eq!(c(Status::unauthenticated("token expired")), ForwardError::connection(texts::NOT_AUTHENTICATED));
        assert_eq!(c(Status::unavailable("SENTINEL")), ForwardError::connection(texts::CONNECTION_FAILED));
    }

    fn data(b: &[u8]) -> TcpForwardFrame {
        TcpForwardFrame { payload: Some(tcp_forward_frame::Payload::Data(b.to_vec())) }
    }

    async fn drain(mut rx: mpsc::Receiver<TcpForwardFrame>) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        while let Some(f) = rx.recv().await {
            match f.payload {
                Some(tcp_forward_frame::Payload::Data(d)) => out.push(d),
                other => panic!("unexpected frame {other:?}"),
            }
        }
        out
    }

    #[tokio::test]
    async fn relay_half_closes_after_the_target_ends() {
        let (client, server) = tokio::io::duplex(1 << 20);
        let (sr, sw) = tokio::io::split(server);
        let (mut cr, mut cw) = tokio::io::split(client);
        cw.write_all(b"ping").await.unwrap();
        cw.shutdown().await.unwrap();
        let (tx, rx) = mpsc::channel(16);
        let inbound = futures::stream::iter(vec![Ok(data(b"pong"))]);
        let t = tcp("127.0.0.1", 80);
        let res = relay(sr, sw, tx, inbound, None, &t, CancellationToken::new()).await;
        assert_eq!(res, Ok(()));
        let mut got = Vec::new();
        cr.read_to_end(&mut got).await.unwrap();
        assert_eq!(got, b"pong");
        assert_eq!(drain(rx).await, vec![b"ping".to_vec()]);
    }

    struct Recorder(std::sync::Arc<std::sync::Mutex<Vec<Vec<u8>>>>);

    impl InboundGate for Recorder {
        fn inspect(&mut self, chunk: &[u8]) -> Result<(), ForwardError> {
            self.0.lock().unwrap().push(chunk.to_vec());
            if chunk == b"bad" { Err(ForwardError::connection("gate")) } else { Ok(()) }
        }
    }

    async fn relay_three(gate: Option<Box<dyn InboundGate>>) -> (Result<(), ForwardError>, Vec<u8>) {
        let (client, server) = tokio::io::duplex(1 << 20);
        let (sr, sw) = tokio::io::split(server);
        let (mut cr, mut cw) = tokio::io::split(client);
        cw.shutdown().await.unwrap();
        let (tx, _rx) = mpsc::channel(16);
        let inbound = futures::stream::iter(vec![Ok(data(b"ok")), Ok(data(b"bad")), Ok(data(b"late"))]);
        let t = tcp("127.0.0.1", 80);
        let res = relay(sr, sw, tx, inbound, gate, &t, CancellationToken::new()).await;
        let mut got = Vec::new();
        tokio::time::timeout(Duration::from_secs(2), cr.read_to_end(&mut got)).await.unwrap().unwrap();
        (res, got)
    }

    #[tokio::test]
    async fn relay_passes_inbound_bytes_through_the_gate() {
        let seen = std::sync::Arc::default();
        let (res, got) = relay_three(Some(Box::new(Recorder(std::sync::Arc::clone(&seen))))).await;
        assert_eq!(res, Err(ForwardError::connection("gate")));
        assert_eq!(got, b"ok");
        assert_eq!(*seen.lock().unwrap(), vec![b"ok".to_vec(), b"bad".to_vec()]);

        let (res, got) = relay_three(None).await;
        assert_eq!(res, Ok(()));
        assert_eq!(got, b"okbadlate");
    }

    #[tokio::test]
    async fn relay_returns_the_classified_inbound_status() {
        let (client, server) = tokio::io::duplex(1 << 20);
        let (sr, sw) = tokio::io::split(server);
        let (_cr, mut cw) = tokio::io::split(client);
        cw.shutdown().await.unwrap();
        let (tx, _rx) = mpsc::channel(16);
        let inbound = futures::stream::iter(vec![Err(Status::not_found("SENTINEL"))]);
        let t = tcp("127.0.0.1", 80);
        let res = relay(sr, sw, tx, inbound, None, &t, CancellationToken::new()).await;
        assert_eq!(res, Err(ForwardError::stop(texts::SANDBOX_GONE)));
    }
}
