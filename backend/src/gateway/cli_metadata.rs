//! The CLI's `metadata.json` format (`openshell-bootstrap/src/metadata.rs`
//! `GatewayMetadata` at OpenShell `6fbfad10`): same fields, same order, same
//! `skip_serializing_if`, written with `to_string_pretty` and no trailing
//! newline. Fields the WebUI does not set keep the CLI's defaults.

use std::path::PathBuf;

use serde::Serialize;

use super::endpoint::Endpoint;

/// The OIDC client ID the CLI uses when none is given.
pub const DEFAULT_OIDC_CLIENT_ID: &str = "openshell-cli";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct CliMetadata {
    pub name: String,
    pub gateway_endpoint: String,
    pub is_remote: bool,
    pub gateway_port: u16,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remote_host: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resolved_host: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auth_mode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub edge_team_domain: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub edge_auth_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub oidc_issuer: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub oidc_client_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub oidc_audience: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub oidc_scopes: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vm_driver_state_dir: Option<PathBuf>,
}

/// The OIDC settings of a registration, already validated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OidcFields {
    pub issuer: String,
    pub client_id: String,
    pub audience: Option<String>,
    pub scopes: Option<String>,
}

/// As the CLI's `plaintext_gateway_metadata` without `--remote`/`--local`.
pub fn plaintext(name: &str, ep: &Endpoint) -> CliMetadata {
    base(name, ep, !ep.loopback, "plaintext")
}

/// As CLI `gateway add --local https://…`.
pub fn mtls_local(name: &str, ep: &Endpoint) -> CliMetadata {
    base(name, ep, false, "mtls")
}

/// As CLI `gateway add --oidc-issuer …` (with `--local` for a loopback endpoint).
pub fn oidc(name: &str, ep: &Endpoint, o: &OidcFields) -> CliMetadata {
    let non_empty = |v: &Option<String>| v.clone().filter(|s| !s.is_empty());
    let client_id = if o.client_id.is_empty() { DEFAULT_OIDC_CLIENT_ID.to_owned() } else { o.client_id.clone() };
    CliMetadata {
        oidc_issuer: Some(o.issuer.clone()),
        oidc_client_id: Some(client_id),
        oidc_audience: non_empty(&o.audience),
        oidc_scopes: non_empty(&o.scopes),
        ..base(name, ep, !ep.loopback, "oidc")
    }
}

fn base(name: &str, ep: &Endpoint, is_remote: bool, auth_mode: &str) -> CliMetadata {
    CliMetadata {
        name: name.to_owned(),
        gateway_endpoint: ep.canonical.clone(),
        is_remote,
        gateway_port: 0,
        auth_mode: Some(auth_mode.to_owned()),
        ..Default::default()
    }
}

/// The file bytes, exactly as the CLI's `store_gateway_metadata` writes them.
pub fn to_bytes(m: &CliMetadata) -> Vec<u8> {
    serde_json::to_vec_pretty(m).expect("gateway metadata always serializes")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gateway::{AuthMode, Registry, endpoint::normalize_endpoint};

    const PLAINTEXT_LOCAL: &[u8] = include_bytes!("testdata/metadata-plaintext-local.json");
    const PLAINTEXT_REMOTE: &[u8] = include_bytes!("testdata/metadata-plaintext-remote.json");
    const MTLS_LOCAL: &[u8] = include_bytes!("testdata/metadata-mtls-local.json");
    const OIDC: &[u8] = include_bytes!("testdata/metadata-oidc.json");

    fn ep(raw: &str) -> Endpoint {
        normalize_endpoint(raw).unwrap()
    }

    fn oidc_fields() -> OidcFields {
        OidcFields {
            issuer: "https://idp.example.test/realms/openshell".into(),
            client_id: "openshell-cli".into(),
            audience: Some("openshell-api".into()),
            scopes: Some("sandbox:read sandbox:write".into()),
        }
    }

    #[test]
    fn plaintext_loopback_matches_cli_bytes() {
        assert_eq!(to_bytes(&plaintext("openshell", &ep("http://127.0.0.1:8080"))), PLAINTEXT_LOCAL);
    }

    #[test]
    fn plaintext_remote_matches_cli_bytes() {
        assert_eq!(to_bytes(&plaintext("gw.example.test", &ep("http://gw.example.test:8080"))), PLAINTEXT_REMOTE);
    }

    #[test]
    fn mtls_local_matches_cli_bytes() {
        assert_eq!(to_bytes(&mtls_local("openshell", &ep("https://127.0.0.1:17670"))), MTLS_LOCAL);
    }

    #[test]
    fn oidc_matches_cli_bytes() {
        let m = oidc("gw.example.test", &ep("https://gw.example.test:8443"), &oidc_fields());
        assert_eq!(to_bytes(&m), OIDC);
        assert!(!to_bytes(&m).ends_with(b"\n"));
    }

    #[test]
    fn oidc_without_audience_or_scopes_omits_them() {
        let o = OidcFields { audience: None, scopes: None, ..oidc_fields() };
        let v: serde_json::Value =
            serde_json::from_slice(&to_bytes(&oidc("gw", &ep("https://gw.example.test"), &o))).unwrap();
        let keys: Vec<_> = v.as_object().unwrap().keys().cloned().collect();
        let mut want =
            ["name", "gateway_endpoint", "is_remote", "gateway_port", "auth_mode", "oidc_issuer", "oidc_client_id"]
                .map(String::from)
                .to_vec();
        want.sort();
        let mut got = keys;
        got.sort();
        assert_eq!(got, want);
        // An empty audience or scope is the same as none.
        let empty = OidcFields { audience: Some(String::new()), scopes: Some(String::new()), ..oidc_fields() };
        assert_eq!(oidc("gw", &ep("https://gw.example.test"), &empty), oidc("gw", &ep("https://gw.example.test"), &o));
        // A loopback OIDC gateway is local, as `--local` makes it.
        assert!(!oidc("openshell", &ep("https://127.0.0.1:8443"), &o).is_remote);
    }

    #[test]
    fn the_registry_reader_loads_what_we_write() {
        let tmp = tempfile::tempdir().unwrap();
        for (name, bytes) in [("pl", PLAINTEXT_LOCAL), ("pr", PLAINTEXT_REMOTE), ("ml", MTLS_LOCAL), ("oi", OIDC)] {
            let dir = tmp.path().join("gateways").join(name);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("metadata.json"), bytes).unwrap();
        }
        let reg = Registry::new(tmp.path());
        // The reader takes the name from the file; fixtures name `openshell` and `gw.example.test`.
        let all = reg.list().unwrap();
        let find = |endpoint: &str| all.iter().find(|g| g.endpoint == endpoint).unwrap().clone();
        let pl = find("http://127.0.0.1:8080");
        assert_eq!((pl.auth_mode, pl.local), (AuthMode::Plaintext, true));
        let pr = find("http://gw.example.test:8080");
        assert_eq!((pr.auth_mode, pr.local), (AuthMode::Plaintext, false));
        let ml = find("https://127.0.0.1:17670");
        assert_eq!((ml.auth_mode, ml.local), (AuthMode::Mtls, true));
        let oi = find("https://gw.example.test:8443");
        assert_eq!(oi.auth_mode, AuthMode::Oidc);
        assert_eq!(oi.oidc_issuer.as_deref(), Some("https://idp.example.test/realms/openshell"));
    }
}
