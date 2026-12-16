//! The SSH arm of a forward, as the CLI's `openshell ssh-proxy`: per
//! connection, a `GetSandbox` lookup, then `ForwardTcp` with the sandbox's
//! direct SSH target when the gateway advertises it (Task 3: otherwise a
//! session token). Every connection's inbound side passes a `HostKeyGate`.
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

use std::time::Duration;

use tokio_stream::wrappers::ReceiverStream;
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
    proto::api::{GetSandboxRequest, TcpForwardFrame, TcpForwardInit, tcp_forward_frame, tcp_forward_init},
    sensitive,
    ssh_host_key::{Fingerprint, HostKeyGate},
    state::AppState,
};

/// `GetSandbox` reply metadata advertising tokenless SSH.
const DIRECT_SSH_HEADER: &str = "x-openshell-direct-ssh";
/// The lookup `GetSandbox` (and, Task 3, `CreateSshSession`).
const CALL_TIMEOUT: Duration = Duration::from_secs(10);
/// The `ForwardTcp` open.
const OPEN_TIMEOUT: Duration = Duration::from_secs(10);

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
    if !sb.direct {
        return Err(ForwardError::connection(texts::SESSION_FAILED));
    }
    // A denied direct connection is never retried with a session token.
    let init = init_frame(ctx, target, tcp_forward_init::Target::DirectSshSandboxId(sb.id), String::new());
    let inbound =
        replica::open_routed(client, init, outbound, sb.owner.as_ref(), OPEN_TIMEOUT).await.map_err(|status| {
            match status.code() {
                Code::PermissionDenied => ForwardError::connection(texts::DIRECT_DENIED),
                _ => from_status(&status, target),
            }
        })?;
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
