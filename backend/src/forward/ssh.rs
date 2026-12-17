//! The SSH arm of a forward, as the CLI's `openshell ssh-proxy`: per
//! connection, a `GetSandbox` lookup, then `ForwardTcp` with the sandbox's
//! direct SSH target when the gateway advertises it, otherwise with a
//! single-use session token from `CreateSshSession`, revoked right after the
//! open. Every connection's inbound side passes a `HostKeyGate`.
//!
//! The session token lives only in a `Grant`, which derives nothing. It is
//! moved out of the response in the statement that receives it, and the
//! grant is parked in `ctx.guards` before the next `.await`, so a connection
//! cancelled at any later point still revokes it (from `Grant::drop`, on
//! `ctx.tasks`). No session response, init frame or revoke request is ever
//! logged, formatted, stored or put into an error.
//!
//! `GetSandbox` here, like `CreateSshSession` and `RevokeSshSession`, uses
//! the typed client (`client.typed()` with `client.request`), not
//! `GatewayClient::unary`: the direct SSH flag and the owner replica are
//! response metadata, which `unary` drops, and a typed session response lets
//! the token be moved out at once. `ForwardTcp` goes only through
//! `open_stream`, which calls `replica::open_routed`.
//!
//! The forward uses its registry gateway's client only: no address that a
//! gateway response names is ever dialled.

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use tokio_stream::wrappers::ReceiverStream;
use tokio_util::task::TaskTracker;
use tonic::{
    Code, Status,
    metadata::{AsciiMetadataValue, MetadataMap},
};

use super::{
    Target,
    conn::{ConnCtx, ForwardError, InboundGate, Opened, from_status},
    replica, texts,
};
use crate::{
    error::ApiError,
    gateway::GatewayClient,
    proto::api::{
        CreateSshSessionRequest, CreateSshSessionResponse, GetSandboxRequest, RevokeSshSessionRequest, SshRelayTarget,
        TcpForwardFrame, TcpForwardInit, tcp_forward_frame, tcp_forward_init,
    },
    sensitive,
    ssh_host_key::{Fingerprint, HostKeyGate},
    state::AppState,
};

/// `GetSandbox` reply metadata advertising tokenless SSH.
const DIRECT_SSH_HEADER: &str = "x-openshell-direct-ssh";
/// The lookup `GetSandbox` and `CreateSshSession`.
const CALL_TIMEOUT: Duration = Duration::from_secs(10);
/// The `ForwardTcp` open.
const OPEN_TIMEOUT: Duration = Duration::from_secs(10);
/// `RevokeSshSession`, as the CLI.
const REVOKE_TIMEOUT: Duration = Duration::from_secs(2);

/// One SSH session token, revoked exactly once: by `revoke_spawned` right
/// after the stream open, or by `Drop` when the last holder goes while the
/// token is still held. Derives nothing, so it cannot be logged, cloned,
/// printed or serialized.
pub(crate) struct Grant {
    token: Mutex<Option<String>>,
    client: GatewayClient,
    tasks: TaskTracker,
}

impl Grant {
    /// Takes the token, if still held, and revokes it on `tasks`, so that
    /// cancelling whoever awaits the handle does not cancel the revoke.
    fn revoke_spawned(&self) -> Option<tokio::task::JoinHandle<()>> {
        let token = self.token.lock().expect("grant lock poisoned").take()?;
        // Without a runtime (process teardown) the gateway's TTL is the backstop.
        let runtime = tokio::runtime::Handle::try_current().ok()?;
        Some(self.tasks.spawn_on(revoke_token(self.client.clone(), token), &runtime))
    }

    /// A copy of the token for the init frame; it lives no longer than the open.
    fn token(&self) -> String {
        self.token.lock().expect("grant lock poisoned").clone().unwrap_or_default()
    }
}

impl Drop for Grant {
    fn drop(&mut self) {
        let _ = self.revoke_spawned();
    }
}

/// `RevokeSshSession {token, allow_missing: true}` with a 2 s timeout, as the
/// CLI's `revoke_grant`. A failure is only warned about, with no fields.
async fn revoke_token(client: GatewayClient, token: String) {
    let revoked = match client.request(RevokeSshSessionRequest { token, allow_missing: true }, Some(REVOKE_TIMEOUT)) {
        Ok(req) => {
            matches!(tokio::time::timeout(REVOKE_TIMEOUT, client.typed().revoke_ssh_session(req)).await, Ok(Ok(_)))
        }
        Err(_) => false,
    };
    if !revoked {
        tracing::warn!("could not revoke an SSH session token");
    }
}

/// `[A-Za-z0-9._~+/=-]{1,4096}`, as upstream's `validate_ssh_session_response`.
fn valid_token(token: &str) -> bool {
    (1..=4096).contains(&token.len())
        && token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'~' | b'+' | b'/' | b'=' | b'-'))
}

/// `CreateSshSession` for the connection's sandbox. The grant is parked in
/// `ctx.guards` with no `.await` between the response and the parking, then
/// the session is validated; a refused session is revoked when `ctx` drops.
async fn create(client: &GatewayClient, ctx: &ConnCtx) -> Result<(Arc<Grant>, String), ForwardError> {
    let msg =
        CreateSshSessionRequest { sandbox: ctx.sandbox.clone(), workspace_scope: Some(ctx.workspace.selector_proto()) };
    let req = client.request(msg, Some(CALL_TIMEOUT)).map_err(|_| ForwardError::connection(texts::SESSION_FAILED))?;
    let res = tokio::time::timeout(CALL_TIMEOUT, client.typed().create_ssh_session(req)).await;
    // From here to the parking below there is no `.await`.
    let CreateSshSessionResponse { token, sandbox_id, .. } = match res {
        Ok(Ok(res)) => res.into_inner(),
        Ok(Err(status)) if status.code() == Code::PermissionDenied => {
            return Err(ForwardError::connection(texts::SESSION_DENIED));
        }
        Ok(Err(_)) | Err(_) => return Err(ForwardError::connection(texts::SESSION_FAILED)),
    };
    let held = (!token.is_empty()).then_some(token);
    let grant = Arc::new(Grant { token: Mutex::new(held), client: client.clone(), tasks: ctx.tasks.clone() });
    ctx.guards.lock().expect("guards lock poisoned").push(Box::new(Arc::clone(&grant)));
    let valid = grant.token.lock().expect("grant lock poisoned").as_deref().is_some_and(valid_token);
    if !valid || !valid_sandbox_id(&sandbox_id) {
        return Err(ForwardError::connection(texts::BAD_SESSION));
    }
    Ok((grant, sandbox_id))
}

/// What a connection needs from `GetSandbox`.
pub(crate) struct SshSandbox {
    pub id: String,
    pub fingerprint: Fingerprint,
    pub direct: bool,
    pub owner: Option<AsciiMetadataValue>,
}

/// Why a lookup failed. Deliberately not `Debug`: a status may echo a request.
pub(crate) enum LookupError {
    Rpc(Status),
    Invalid(&'static str),
}

/// `[A-Za-z0-9._-]{1,128}`, as upstream's `validate_ssh_sandbox_id`.
pub(crate) fn valid_sandbox_id(id: &str) -> bool {
    (1..=128).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// The direct SSH flag: no value is `false`, exactly one `"1"` is `true`,
/// anything else is invalid.
pub(crate) fn direct_ssh_flag(md: &MetadataMap) -> Result<bool, LookupError> {
    let mut values = md.get_all(DIRECT_SSH_HEADER).iter();
    match (values.next(), values.next()) {
        (None, None) => Ok(false),
        (Some(value), None) if value == "1" => Ok(true),
        _ => Err(LookupError::Invalid(texts::BAD_DIRECT_FLAG)),
    }
}

/// `GetSandbox` with the owner hint: the sandbox's id, published host key,
/// direct SSH flag and owner replica.
pub(crate) async fn lookup(client: &GatewayClient, ctx: &ConnCtx) -> Result<SshSandbox, LookupError> {
    let msg = GetSandboxRequest { name: ctx.sandbox.clone(), workspace_scope: Some(ctx.workspace.selector_proto()) };
    let mut req = client.request(msg, Some(CALL_TIMEOUT)).map_err(LookupError::Rpc)?;
    replica::want_owner(&mut req);
    let res = match tokio::time::timeout(CALL_TIMEOUT, client.typed().get_sandbox(req)).await {
        Ok(res) => res.map_err(LookupError::Rpc)?,
        Err(_) => return Err(LookupError::Rpc(Status::deadline_exceeded("gateway did not answer in time"))),
    };
    let owner = replica::owner(res.metadata());
    let direct = direct_ssh_flag(res.metadata())?;
    let sandbox = res.into_inner().sandbox.ok_or_else(|| LookupError::Rpc(Status::not_found("no sandbox")))?;
    if sandbox.host_key_fingerprint.is_empty() {
        return Err(LookupError::Invalid(texts::NO_FINGERPRINT));
    }
    let fingerprint = sandbox.host_key_fingerprint.parse().map_err(|_| LookupError::Invalid(texts::BAD_SESSION))?;
    let id = sandbox.metadata.map(|m| m.id).unwrap_or_default();
    if !valid_sandbox_id(&id) {
        return Err(LookupError::Invalid(texts::BAD_SESSION));
    }
    Ok(SshSandbox { id, fingerprint, direct, owner })
}

/// Before the bind: the sandbox can be reached over SSH and publishes a host key.
pub(crate) async fn precheck_ssh(state: &AppState, ctx: &ConnCtx) -> Result<(), ApiError> {
    let client = state.gateways.client(&ctx.gw)?;
    match lookup(&client, ctx).await {
        Ok(_) => Ok(()),
        Err(LookupError::Rpc(status)) => Err(sensitive::sanitize("GetSandbox", ApiError::from(status))),
        Err(LookupError::Invalid(text)) => Err(ApiError::bad_request(text)),
    }
}

/// The init frame of an SSH stream.
fn init_frame(ctx: &ConnCtx, target: &Target, relay: tcp_forward_init::Target, token: String) -> TcpForwardFrame {
    let init = TcpForwardInit {
        sandbox: ctx.sandbox.clone(),
        workspace: ctx.workspace.label().to_owned(),
        service_id: target.service_id(&ctx.sandbox),
        target: Some(relay),
        authorization_token: token,
    };
    TcpForwardFrame { payload: Some(tcp_forward_frame::Payload::Init(init)) }
}

/// Opens one SSH connection's stream, gated by the published host key.
pub(crate) async fn open(
    client: &GatewayClient,
    ctx: &ConnCtx,
    target: &Target,
    outbound: ReceiverStream<TcpForwardFrame>,
) -> Result<Opened, ForwardError> {
    let sb = match lookup(client, ctx).await {
        Ok(sb) => sb,
        Err(LookupError::Rpc(status)) => return Err(from_status(&status, target)),
        Err(LookupError::Invalid(text)) => return Err(ForwardError::connection(text)),
    };
    let gate: Box<dyn InboundGate> = Box::new(HostKeyGate::new(sb.fingerprint));
    if sb.direct {
        // A denied direct connection is never retried with a session token.
        let init = init_frame(ctx, target, tcp_forward_init::Target::DirectSshSandboxId(sb.id), String::new());
        let inbound =
            replica::open_routed(client, init, outbound, sb.owner.as_ref(), OPEN_TIMEOUT).await.map_err(|status| {
                match status.code() {
                    Code::PermissionDenied => ForwardError::connection(texts::DIRECT_DENIED),
                    _ => from_status(&status, target),
                }
            })?;
        return Ok(Opened { inbound, gate: Some(gate) });
    }

    let (grant, sandbox_id) = create(client, ctx).await?;
    if sandbox_id != sb.id {
        return Err(ForwardError::connection(texts::REPLACED));
    }
    let init = init_frame(ctx, target, tcp_forward_init::Target::Ssh(SshRelayTarget {}), grant.token());
    let opened = replica::open_routed(client, init, outbound, sb.owner.as_ref(), OPEN_TIMEOUT).await;
    // Revoke right after the open, also when it failed, as the CLI. If this
    // wait is cancelled the spawned revoke still runs, and the parked grant
    // finds no token left.
    if let Some(revoke) = grant.revoke_spawned() {
        let _ = revoke.await;
    }
    let inbound = opened.map_err(|status| from_status(&status, target))?;
    Ok(Opened { inbound, gate: Some(gate) })
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use tonic::metadata::MetadataMap;

    use super::*;
    use crate::forward::{Target, texts};

    #[test]
    fn direct_ssh_flag_reads_exactly_one_value_of_one() {
        let md = |values: &[&str]| {
            let mut md = MetadataMap::new();
            for v in values {
                md.append("x-openshell-direct-ssh", v.parse().unwrap());
            }
            md
        };
        assert!(matches!(direct_ssh_flag(&md(&[])), Ok(false)));
        assert!(matches!(direct_ssh_flag(&md(&["1"])), Ok(true)));
        for bad in [&["0"][..], &["true"], &["1", "1"], &[""]] {
            assert!(
                matches!(direct_ssh_flag(&md(bad)), Err(LookupError::Invalid(t)) if t == texts::BAD_DIRECT_FLAG),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn ssh_target_json_and_labels() {
        let t: Target = serde_json::from_value(json!({"kind":"ssh"})).unwrap();
        assert_eq!(t, Target::Ssh);
        assert_eq!(serde_json::to_value(&t).unwrap(), json!({"kind":"ssh"}));
        assert_eq!(t.service_id("sb"), "webui-ssh:sb");
        assert_eq!(t.audit_label(), "ssh");
        assert!(t.validate().is_ok());
    }
}
