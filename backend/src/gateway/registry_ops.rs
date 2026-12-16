//! Registry writes behind the WebUI's gateway dialogs: `openshell gateway
//! add`, `remove` and `select`. Every change goes through the
//! [`RegistryWriter`](super::registry_write::RegistryWriter) inside one
//! exclusive registry transaction.

use std::time::Duration;

use prost_reflect::DynamicMessage;
use tonic::Code;

use super::{AuthMode, Gateway, GatewayClient};
use crate::reflect;

/// The reachability probe's deadline (one `Health` call).
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// True when the gateway answers one `Health` call within [`PROBE_TIMEOUT`],
/// over a fresh client (never the cached one). For OIDC, a refusal for want of
/// a token also proves the gateway is there.
pub async fn probe(gw: &Gateway) -> bool {
    let target = probe_target(gw);
    let Ok(client) = GatewayClient::connect(&target) else {
        return false;
    };
    let Ok(method) = reflect::method("Health") else {
        return false;
    };
    let request = DynamicMessage::new(method.input());
    match client.unary(&method, request, PROBE_TIMEOUT).await {
        Ok(_) => true,
        Err(s) => gw.auth_mode == AuthMode::Oidc && matches!(s.code(), Code::Unauthenticated | Code::PermissionDenied),
    }
}

/// OIDC gateways are probed without a bearer token (none exists yet): TLS
/// with the native roots, as plaintext mode over `https://` gives.
fn probe_target(gw: &Gateway) -> Gateway {
    let mut target = gw.clone();
    if target.auth_mode == AuthMode::Oidc {
        target.auth_mode = AuthMode::Plaintext;
    }
    target
}
