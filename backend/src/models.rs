//! Model discovery for the Providers page: which models a local inference
//! endpoint serves, read from its `/v1/models`, for allowlisted loopback
//! endpoints only.

use std::{
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    time::Duration,
};

/// Parses one `--model-discovery-endpoint` value: a literal loopback
/// `127.0.0.1:port` or `[::1]:port` with a nonzero port. Names such as
/// `localhost` are refused so the WebUI never resolves DNS.
pub fn parse_allowlist_entry(s: &str) -> Result<SocketAddr, String> {
    const FORMS: &str = "expected 127.0.0.1:<port> or [::1]:<port> with a port from 1 to 65535";
    let addr: SocketAddr = s.trim().parse().map_err(|_| format!("invalid model discovery endpoint: {FORMS}"))?;
    let loopback = matches!(addr.ip(), IpAddr::V4(ip) if ip == Ipv4Addr::LOCALHOST)
        || addr.ip() == IpAddr::V6(Ipv6Addr::LOCALHOST);
    if !loopback || addr.port() == 0 {
        return Err(format!("model discovery endpoint {addr} is not allowed: {FORMS}"));
    }
    Ok(addr)
}

/// Bounds of a lookup. Tests shorten them; production uses the defaults.
#[doc(hidden)]
#[derive(Debug, Clone)]
pub struct Limits {
    /// Total time for one endpoint request.
    pub fetch_timeout: Duration,
    /// Time for one whole lookup: both gateway calls and the fetch.
    pub lookup_deadline: Duration,
    /// How long a completed endpoint response is reused.
    pub cache_ttl: Duration,
    /// Most cached endpoints.
    pub cache_cap: usize,
    /// Most lookups running at once.
    pub concurrency: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            fetch_timeout: Duration::from_secs(2),
            lookup_deadline: Duration::from_secs(5),
            cache_ttl: Duration::from_secs(5),
            cache_cap: 256,
            concurrency: 4,
        }
    }
}

/// Model discovery for the endpoints the operator allowlisted. Off when the
/// allowlist is empty.
pub struct ModelDiscovery {
    allow: Vec<SocketAddr>,
    #[allow(dead_code)] // read by the fetch and lookup added below
    limits: Limits,
}

impl ModelDiscovery {
    pub fn new(allow: Vec<SocketAddr>) -> Self {
        Self::with_limits(allow, Limits::default())
    }

    #[doc(hidden)]
    pub fn with_limits(allow: Vec<SocketAddr>, limits: Limits) -> Self {
        Self { allow, limits }
    }

    /// Whether any endpoint is allowlisted.
    pub fn enabled(&self) -> bool {
        !self.allow.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::*;
    use crate::config::Config;

    #[test]
    fn allowlist_entries() {
        assert_eq!(parse_allowlist_entry("127.0.0.1:8080"), Ok("127.0.0.1:8080".parse().unwrap()));
        assert_eq!(parse_allowlist_entry(" [::1]:11434 "), Ok("[::1]:11434".parse().unwrap()));
        for bad in [
            "localhost:8080",
            "127.0.0.2:8080",
            "0.0.0.0:8080",
            "10.0.0.5:8080",
            "[::2]:80",
            "127.0.0.1",
            "127.0.0.1:0",
            "127.0.0.1:70000",
            "host.openshell.internal:8080",
            "",
        ] {
            assert!(parse_allowlist_entry(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn flag_parses_into_the_allowlist() {
        let c = Config::try_parse_from([
            "x",
            "--model-discovery-endpoint",
            "127.0.0.1:8080",
            "--model-discovery-endpoint",
            "[::1]:11434",
        ])
        .unwrap();
        assert_eq!(c.model_discovery_endpoint.len(), 2);
        assert!(Config::try_parse_from(["x", "--model-discovery-endpoint", "localhost:8080"]).is_err());
        assert!(Config::try_parse_from(["x"]).unwrap().model_discovery_endpoint.is_empty());
    }
}
