//! Port forwarding: a `127.0.0.1` listener on the WebUI's machine whose
//! connections reach a loopback TCP port inside a sandbox over `ForwardTcp`,
//! as the CLI's `openshell forward service` does.

mod conn;
mod registry;
mod replica;
mod ssh;

pub(crate) use conn::InboundGate;
pub use conn::{ConnCtx, ForwardError};
pub use registry::Forwards;

use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::{error::ApiError, workspace::Workspace};

/// At most this many running forwards (ended ones are kept up to the same number).
pub const MAX_FORWARDS: usize = 32;
/// How often a forward checks that its sandbox still exists and is ready.
pub const HEALTH_INTERVAL: Duration = Duration::from_secs(2);
/// Local socket read size, as the CLI.
pub const READ_CHUNK: usize = 64 * 1024;
/// Depth of the outbound frame channel of one connection, as the CLI.
pub const CHANNEL_DEPTH: usize = 16;
/// How long shutdown waits for connection tasks and tracked cleanup.
pub const SHUTDOWN_GRACE: Duration = Duration::from_secs(3);

/// Connection limits (rev 3): live connections per forward and in total,
/// and concurrent stream openings per forward.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub per_forward: usize,
    pub total: usize,
    pub opening: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self { per_forward: 64, total: 256, opening: 8 }
    }
}

/// Every user-visible text of port forwarding. Gateway error messages never
/// reach a response, `ForwardInfo.last_error`, an audit record or a log line.
pub mod texts {
    pub const LOCAL_PORT_IN_USE: &str = "the local port is already in use";
    pub const LOCAL_PORT_UNAVAILABLE: &str = "the local port cannot be opened";
    pub const TARGET_HOST: &str = "target host must be 127.0.0.1, ::1 or localhost";
    pub const TARGET_PORT: &str = "target port must be between 1 and 65535";
    pub const LIMIT: &str = "at most 32 port forwards can be open at once";
    pub const ONE_WORKSPACE: &str = "choose one workspace to forward a port";
    pub const NOT_READY: &str = "the sandbox is not ready";
    pub const SANDBOX_GONE: &str = "the sandbox no longer exists";
    pub const SANDBOX_STOPPED: &str = "the sandbox is no longer ready";
    pub const REFUSED: &str = "the gateway refused the forward in the sandbox's current state";
    pub const OLD_GATEWAY: &str = "this gateway needs an SSH session per forwarded connection, which the WebUI does not create; use `openshell forward service` from the CLI";
    pub const CONNECTION_FAILED: &str = "a forwarded connection failed";
    pub const NOT_AUTHENTICATED: &str = "the gateway did not accept the WebUI's credentials";
    pub const HEALTH_UNKNOWN: &str = "could not check the sandbox";
    pub const NO_SUCH_FORWARD: &str = "no such port forward";
    pub const SHUT_DOWN: &str = "the WebUI is shutting down";
    pub const TOO_MANY_CONNECTIONS: &str = "too many connections; extra ones were closed";
    pub const HOST_KEY_MISMATCH: &str = "the sandbox presented an SSH host key that does not match the fingerprint the gateway published; the connection was closed";
    pub const NO_FINGERPRINT: &str = "this gateway publishes no SSH host key for the sandbox, so the WebUI cannot verify it; use `openshell sandbox connect` from the CLI";
    pub const SESSION_DENIED: &str = "the gateway refused an SSH session for this sandbox";
    pub const DIRECT_DENIED: &str = "the gateway refused direct SSH to this sandbox";
    pub const SESSION_FAILED: &str = "could not open an SSH session to the sandbox";
    pub const BAD_SESSION: &str = "the gateway returned an invalid SSH session";
    pub const BAD_DIRECT_FLAG: &str = "the gateway sent an invalid direct SSH capability";
    pub const REPLACED: &str = "the sandbox was replaced; close this SSH port and open a new one";
    pub const HANDSHAKE_UNCHECKABLE: &str =
        "the sandbox's SSH handshake could not be checked; the connection was closed";
}

fn default_host() -> String {
    "127.0.0.1".to_owned()
}

/// What a forward connects to inside the sandbox. Never holds a secret.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Target {
    /// A loopback TCP port inside the sandbox.
    Tcp {
        #[serde(rename = "target_host", default = "default_host")]
        host: String,
        #[serde(rename = "target_port")]
        port: u16,
    },
    /// The sandbox's SSH server, as `openshell ssh-proxy` reaches it.
    Ssh,
}

impl Target {
    /// Checks the target before any gateway call: loopback hosts only (as the
    /// gateway requires) and a non-zero port.
    pub fn validate(&self) -> Result<(), ApiError> {
        match self {
            Self::Tcp { host, port } => {
                let loopback = host == "127.0.0.1" || host == "::1" || host.eq_ignore_ascii_case("localhost");
                if !loopback {
                    return Err(ApiError::bad_request(texts::TARGET_HOST));
                }
                if *port == 0 {
                    return Err(ApiError::bad_request(texts::TARGET_PORT));
                }
                Ok(())
            }
            Self::Ssh => Ok(()),
        }
    }

    /// The `service_id` sent in the init frame, for the gateway's audit.
    pub fn service_id(&self, sandbox: &str) -> String {
        match self {
            Self::Tcp { host, port } => format!("webui-forward:{sandbox}:{host}:{port}"),
            Self::Ssh => format!("webui-ssh:{sandbox}"),
        }
    }

    /// The target as recorded in the WebUI's audit log.
    pub fn audit_label(&self) -> String {
        match self {
            Self::Tcp { host, port } => format!("tcp:{host}:{port}"),
            Self::Ssh => "ssh".to_owned(),
        }
    }
}

/// A request to start a forward.
#[derive(Debug, Clone)]
pub struct StartForward {
    pub gw: String,
    pub workspace: Workspace,
    pub sandbox: String,
    pub target: Target,
    /// The local port; 0 means any free port.
    pub local_port: u16,
}

/// A forward as the API reports it.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ForwardInfo {
    pub id: String,
    pub gw: String,
    pub workspace: String,
    pub sandbox: String,
    pub target: Target,
    pub local_addr: String,
    pub created_at: String,
    pub connections: u32,
    /// The last error, as a fixed text.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    /// Set when the forward ended on its own; it stays listed until removed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<String>,
}

#[cfg(test)]
mod tests {
    use axum::http::StatusCode;
    use serde_json::json;

    use super::*;

    fn tcp(host: &str, port: u16) -> Target {
        Target::Tcp { host: host.into(), port }
    }

    #[test]
    fn default_limits_are_64_256_8() {
        assert_eq!(Limits::default(), Limits { per_forward: 64, total: 256, opening: 8 });
    }

    #[test]
    fn target_json_shape() {
        let t: Target = serde_json::from_value(json!({"kind":"tcp","target_port":8080})).unwrap();
        assert_eq!(t, Target::Tcp { host: "127.0.0.1".into(), port: 8080 });
        assert_eq!(
            serde_json::to_value(&t).unwrap(),
            json!({"kind":"tcp","target_host":"127.0.0.1","target_port":8080})
        );
        assert!(serde_json::from_value::<Target>(json!({"kind":"tcp","target_port":70000})).is_err());
        assert!(serde_json::from_value::<Target>(json!({"kind":"udp","target_port":1})).is_err());
        assert!(serde_json::from_value::<Target>(json!({"target_port":1})).is_err()); // kind is required
    }

    #[test]
    fn target_validation() {
        for ok in ["127.0.0.1", "::1", "localhost", "LOCALHOST"] {
            assert!(tcp(ok, 80).validate().is_ok(), "{ok}");
        }
        for bad in ["10.0.0.5", "0.0.0.0", "example.com", "[::1]", "", "127.0.0.2"] {
            let e = tcp(bad, 80).validate().unwrap_err();
            assert_eq!((e.status, e.message.as_str()), (StatusCode::BAD_REQUEST, texts::TARGET_HOST), "{bad}");
        }
        assert_eq!(tcp("127.0.0.1", 0).validate().unwrap_err().message, texts::TARGET_PORT);
        assert_eq!(tcp("::1", 5432).service_id("sb"), "webui-forward:sb:::1:5432");
        assert_eq!(tcp("127.0.0.1", 8080).audit_label(), "tcp:127.0.0.1:8080");
    }

    #[test]
    fn forward_info_omits_absent_fields() {
        let mut info = ForwardInfo {
            id: "f1".into(),
            gw: "gw".into(),
            workspace: "default".into(),
            sandbox: "sb".into(),
            target: tcp("127.0.0.1", 8080),
            local_addr: "127.0.0.1:5000".into(),
            created_at: "2026-01-01T00:00:00Z".into(),
            connections: 0,
            last_error: None,
            ended_at: None,
        };
        let v = serde_json::to_value(&info).unwrap();
        assert!(v.get("last_error").is_none() && v.get("ended_at").is_none(), "{v}");
        info.last_error = Some(texts::SANDBOX_GONE.into());
        info.ended_at = Some("2026-01-01T00:00:01Z".into());
        let v = serde_json::to_value(&info).unwrap();
        assert_eq!(v["last_error"], texts::SANDBOX_GONE);
        assert_eq!(v["ended_at"], "2026-01-01T00:00:01Z");
    }
}
