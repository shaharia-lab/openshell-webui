//! Replica routing for SSH ports, as upstream OpenShell's `replica_routing`:
//! a `GetSandbox` asks for the owner replica, and the `ForwardTcp` open is
//! routed to it, then retried once unrouted when no gateway received it.
//! Written so that a tcp forward can call `open_routed` from its arm too.

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use futures::StreamExt;
use tokio::sync::oneshot;
use tokio_stream::wrappers::ReceiverStream;
use tonic::{
    Code, Status,
    metadata::{AsciiMetadataValue, MetadataMap},
};

use crate::{gateway::GatewayClient, proto::api::TcpForwardFrame};

/// Request metadata asking the gateway to report the owner replica.
const OWNER_REQUEST_HEADER: &str = "x-openshell-want-owner";
/// Response metadata naming the replica that owns the sandbox's supervisor session.
const OWNER_REPLICA_HEADER: &str = "x-openshell-owner";
/// Request metadata asking the edge proxy to route to a specific replica.
const ROUTE_REPLICA_HEADER: &str = "x-openshell-replica";

/// Asks the gateway to name the owner replica in its reply.
pub(crate) fn want_owner<T>(req: &mut tonic::Request<T>) {
    req.metadata_mut().insert(OWNER_REQUEST_HEADER, AsciiMetadataValue::from_static("1"));
}

/// The owner replica a reply names, if any.
pub(crate) fn owner(md: &MetadataMap) -> Option<AsciiMetadataValue> {
    md.get(OWNER_REPLICA_HEADER).cloned()
}

/// A routed call is retried once without routing only when no gateway
/// received it: an edge proxy answers a replica route without ready
/// endpoints with `Unavailable` and no message, while gateway errors and
/// mid-request resets carry one.
pub(crate) fn retry_unrouted(owner: Option<&AsciiMetadataValue>, status: &Status) -> bool {
    let message = status.message();
    owner.is_some()
        && status.code() == Code::Unavailable
        && (message.is_empty() || message.contains("no healthy upstream") || message.contains("connection failure"))
}

/// Opens a `ForwardTcp` stream: `init` first, then `outbound`, which flows
/// only once the open returned (as the CLI sends data only after the open).
/// Routed to `owner` when given; a failed routed open that no gateway
/// received is retried once unrouted, and a failed attempt never consumes
/// `outbound`. `timeout` bounds the whole open. Called only from
/// `open_stream`'s arms, so `open_stream` stays the only path to `forward_tcp`.
pub(crate) async fn open_routed(
    client: &GatewayClient,
    init: TcpForwardFrame,
    outbound: ReceiverStream<TcpForwardFrame>,
    owner: Option<&AsciiMetadataValue>,
    timeout: Duration,
) -> Result<tonic::Streaming<TcpForwardFrame>, Status> {
    let slot = Arc::new(Mutex::new(Some(outbound)));
    let open = async {
        match attempt(client, init.clone(), &slot, owner).await {
            Err(status) if retry_unrouted(owner, &status) => attempt(client, init, &slot, None).await,
            res => res,
        }
    };
    match tokio::time::timeout(timeout, open).await {
        Ok(res) => res,
        Err(_) => Err(Status::deadline_exceeded("gateway did not open the stream in time")),
    }
}

type Slot = Arc<Mutex<Option<ReceiverStream<TcpForwardFrame>>>>;

/// One open. Its body is `init`, then the frames of `slot`, taken only after
/// this attempt's open succeeded.
async fn attempt(
    client: &GatewayClient,
    init: TcpForwardFrame,
    slot: &Slot,
    owner: Option<&AsciiMetadataValue>,
) -> Result<tonic::Streaming<TcpForwardFrame>, Status> {
    let (opened, on_open) = oneshot::channel::<()>();
    let slot = Arc::clone(slot);
    let rest = futures::stream::once(async move {
        match on_open.await {
            Ok(()) => slot.lock().expect("forward slot lock poisoned").take(),
            Err(_) => None,
        }
    })
    .filter_map(std::future::ready)
    .flatten();
    let body = futures::stream::once(std::future::ready(init)).chain(rest);
    let mut req = client.request(body, None)?;
    if let Some(owner) = owner {
        req.metadata_mut().insert(ROUTE_REPLICA_HEADER, owner.clone());
    }
    let inbound = client.typed().forward_tcp(req).await?.into_inner();
    let _ = opened.send(());
    Ok(inbound)
}

#[cfg(test)]
mod tests {
    use tonic::{Status, metadata::AsciiMetadataValue};

    use super::*;

    #[test]
    fn retry_unrouted_follows_upstream() {
        let owner = AsciiMetadataValue::from_static("r1");
        assert!(retry_unrouted(Some(&owner), &Status::unavailable("")));
        assert!(retry_unrouted(Some(&owner), &Status::unavailable("upstream: no healthy upstream")));
        assert!(retry_unrouted(Some(&owner), &Status::unavailable("upstream connection failure")));
        assert!(!retry_unrouted(Some(&owner), &Status::unavailable("x")));
        assert!(!retry_unrouted(Some(&owner), &Status::internal("")));
        assert!(!retry_unrouted(None, &Status::unavailable("")));
    }

    #[test]
    fn owner_headers() {
        let mut req = tonic::Request::new(());
        want_owner(&mut req);
        assert_eq!(req.metadata().get("x-openshell-want-owner").unwrap(), "1");
        let mut md = tonic::metadata::MetadataMap::new();
        assert!(owner(&md).is_none());
        md.insert("x-openshell-owner", "r1".parse().unwrap());
        assert_eq!(owner(&md).unwrap(), "r1");
    }
}
