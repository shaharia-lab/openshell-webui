//! Rules for the endpoint, name and OIDC fields of a gateway registration
//! (`openshell gateway add`). Pure functions; every error is a fixed text
//! that never contains the input.

use url::{Host, Url};

use super::registry::is_gateway_name;
use super::registry_write::RegistryWriteError;
use crate::error::ApiError;

pub const SSH_UNSUPPORTED: &str =
    "ssh:// gateways are registered with the CLI: openshell gateway add ssh://<user>@<host>:<port>";
pub const BAD_SCHEME: &str = "the endpoint must start with http:// or https://";
pub const CREDENTIALS_IN_URL: &str = "the endpoint must not contain a user name or password";
pub const PATH_IN_URL: &str = "the endpoint must be scheme://host[:port] without a path, query or fragment";
pub const BAD_ENDPOINT: &str = "the endpoint is not a valid URL";
pub const NAME_REQUIRED: &str = "no gateway name can be derived from this endpoint; enter a name";
pub const BAD_ISSUER: &str = "the OIDC issuer must be an https:// URL without a user name, password, query or fragment";
pub const BAD_OIDC_FIELD: &str = "OIDC client ID, audience and scopes must be printable ASCII (at most 256 characters)";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scheme {
    Http,
    Https,
}

/// A validated gateway endpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoint {
    /// `scheme://host[:port]`, no trailing `/`; IPv6 hosts keep their brackets.
    pub canonical: String,
    pub scheme: Scheme,
    pub loopback: bool,
    /// The host as the URL spells it (IPv6 in brackets).
    pub host: String,
}

/// Normalizes an endpoint as `openshell gateway add` does (no scheme means
/// `https://`) and refuses what the WebUI does not register.
pub fn normalize_endpoint(raw: &str) -> Result<Endpoint, ApiError> {
    let raw = raw.trim();
    let with_scheme = if raw.contains("://") { raw.to_owned() } else { format!("https://{raw}") };
    let scheme_text = with_scheme.split_once("://").map(|(s, _)| s.to_ascii_lowercase()).unwrap_or_default();
    let scheme = match scheme_text.as_str() {
        "http" => Scheme::Http,
        "https" => Scheme::Https,
        "ssh" => return Err(ApiError::bad_request(SSH_UNSUPPORTED)),
        _ => return Err(ApiError::bad_request(BAD_SCHEME)),
    };
    let url = Url::parse(&with_scheme).map_err(|_| ApiError::bad_request(BAD_ENDPOINT))?;
    if !url.username().is_empty() || url.password().is_some() {
        return Err(ApiError::bad_request(CREDENTIALS_IN_URL));
    }
    if !matches!(url.path(), "" | "/") || url.query().is_some() || url.fragment().is_some() {
        return Err(ApiError::bad_request(PATH_IN_URL));
    }
    let (Some(host), Some(host_str)) = (url.host(), url.host_str()) else {
        return Err(ApiError::bad_request(BAD_ENDPOINT));
    };
    if host_str.is_empty() {
        return Err(ApiError::bad_request(BAD_ENDPOINT));
    }
    let port = url.port().map(|p| format!(":{p}")).unwrap_or_default();
    Ok(Endpoint {
        canonical: format!("{}://{host_str}{port}", url.scheme()),
        scheme,
        loopback: is_loopback(&host),
        host: host_str.to_owned(),
    })
}

/// The CLI's loopback test: an IPv4/IPv6 loopback address or `localhost`.
pub fn is_loopback(host: &Host<&str>) -> bool {
    match host {
        Host::Ipv4(a) => a.is_loopback(),
        Host::Ipv6(a) => a.is_loopback(),
        Host::Domain(d) => d.eq_ignore_ascii_case("localhost"),
    }
}

/// The CLI's default name: `openshell` for a loopback endpoint, else the host.
pub fn derive_name(ep: &Endpoint) -> Result<String, ApiError> {
    let name = if ep.loopback { "openshell" } else { ep.host.as_str() };
    if is_gateway_name(name) { Ok(name.to_owned()) } else { Err(ApiError::bad_request(NAME_REQUIRED)) }
}

/// The registry's name rule, checked before any I/O.
pub fn check_name(name: &str) -> Result<(), ApiError> {
    if is_gateway_name(name) { Ok(()) } else { Err(RegistryWriteError::InvalidName.into()) }
}

/// An OIDC issuer: https, or http to a loopback host; no user info, query or
/// fragment. Returns it trimmed, without a trailing `/`.
pub fn check_issuer(raw: &str) -> Result<String, ApiError> {
    let bad = || ApiError::bad_request(BAD_ISSUER);
    let issuer = raw.trim().trim_end_matches('/');
    // The URL parser silently drops tabs and newlines; the stored text must not carry them.
    if issuer.is_empty() || issuer.len() > 2048 || !issuer.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(bad());
    }
    let url = Url::parse(issuer).map_err(|_| bad())?;
    let host = url.host().ok_or_else(bad)?;
    let scheme_ok = match url.scheme() {
        "https" => true,
        "http" => is_loopback(&host),
        _ => false,
    };
    if !scheme_ok
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(bad());
    }
    Ok(issuer.to_owned())
}

/// 1 to 256 printable ASCII characters; spaces only when `allow_spaces`.
pub fn check_oidc_text(v: &str, allow_spaces: bool) -> Result<(), ApiError> {
    let ok = !v.is_empty() && v.len() <= 256 && v.bytes().all(|b| b.is_ascii_graphic() || (allow_spaces && b == b' '));
    if ok { Ok(()) } else { Err(ApiError::bad_request(BAD_OIDC_FIELD)) }
}

#[cfg(test)]
mod tests {
    use axum::http::StatusCode;

    use super::*;

    fn ep(raw: &str) -> Endpoint {
        normalize_endpoint(raw).unwrap()
    }

    fn err(raw: &str) -> ApiError {
        normalize_endpoint(raw).unwrap_err()
    }

    #[test]
    fn adds_https_when_no_scheme() {
        let e = ep("gw.example.test:8443");
        assert_eq!(e.canonical, "https://gw.example.test:8443");
        assert_eq!(e.scheme, Scheme::Https);
        assert!(!e.loopback);
        assert_eq!(ep("  http://gw.example.test  ").canonical, "http://gw.example.test");
    }

    #[test]
    fn canonical_drops_trailing_slash_and_keeps_ipv6_brackets() {
        let e = ep("http://[::1]:8080/");
        assert_eq!(e.canonical, "http://[::1]:8080");
        assert!(e.loopback);
        assert_eq!(e.scheme, Scheme::Http);
        assert!(ep("http://127.0.0.2:1").loopback);
        let l = ep("https://LOCALHOST");
        assert!(l.loopback);
        assert_eq!(l.canonical, "https://localhost");
    }

    #[test]
    fn ssh_endpoints_point_to_the_cli() {
        let e = err("ssh://u@host:22");
        assert_eq!(e.message, SSH_UNSUPPORTED);
        assert_eq!(e.status, StatusCode::BAD_REQUEST);
        assert_eq!(err("ftp://gw.test").message, BAD_SCHEME);
    }

    #[test]
    fn refuses_userinfo_without_echoing_it() {
        for raw in ["https://alice:hunter2@gw.test", "alice:hunter2@gw.test", "https://alice@gw.test"] {
            let e = err(raw);
            assert_eq!(e.message, CREDENTIALS_IN_URL, "{raw}");
            assert_eq!(e.status, StatusCode::BAD_REQUEST);
            assert!(!e.message.contains("hunter2") && !e.message.contains("alice"));
        }
    }

    #[test]
    fn refuses_path_query_fragment() {
        for raw in ["https://gw.test/api", "https://gw.test?token=x", "https://gw.test#f", "https://gw.test/?a"] {
            assert_eq!(err(raw).message, PATH_IN_URL, "{raw}");
        }
        assert_eq!(err("https://").message, BAD_ENDPOINT);
        assert_eq!(err("").message, BAD_ENDPOINT);
    }

    #[test]
    fn derive_name_loopback_is_openshell() {
        for raw in ["http://127.0.0.1:8080", "http://[::1]:8080", "https://localhost"] {
            assert_eq!(derive_name(&ep(raw)).unwrap(), "openshell", "{raw}");
        }
    }

    #[test]
    fn derive_name_uses_the_host() {
        assert_eq!(derive_name(&ep("https://gw.example.test:8443")).unwrap(), "gw.example.test");
        assert_eq!(derive_name(&ep("https://10.0.0.5")).unwrap(), "10.0.0.5");
    }

    #[test]
    fn derive_name_ipv6_non_loopback_needs_a_name() {
        let e = derive_name(&ep("https://[fd00::1]:8080")).unwrap_err();
        assert_eq!(e.message, NAME_REQUIRED);
        assert_eq!(e.status, StatusCode::BAD_REQUEST);
    }

    #[test]
    fn names_follow_the_registry_rule() {
        for ok in ["dev", "a.b_c-1"] {
            assert!(check_name(ok).is_ok(), "{ok}");
        }
        let long = "a".repeat(65);
        for bad in ["", ".", "..", "../evil", "a/b", "a b", long.as_str()] {
            let e = check_name(bad).unwrap_err();
            assert_eq!(e.message, RegistryWriteError::InvalidName.text(), "{bad}");
            assert_eq!(e.status, StatusCode::BAD_REQUEST);
        }
    }

    #[test]
    fn issuer_rules() {
        assert_eq!(check_issuer("https://idp.test/realms/x/").unwrap(), "https://idp.test/realms/x");
        assert_eq!(check_issuer(" http://127.0.0.1:8080 ").unwrap(), "http://127.0.0.1:8080");
        for bad in ["http://idp.test", "https://u:p@idp.test", "https://idp.test?x=1", "https://idp.test#f", "idp"] {
            let e = check_issuer(bad).unwrap_err();
            assert_eq!(e.message, BAD_ISSUER, "{bad}");
        }
    }

    #[test]
    fn oidc_text_rules() {
        assert!(check_oidc_text("openshell-cli", false).is_ok());
        assert!(check_oidc_text("sandbox:read sandbox:write", true).is_ok());
        for (bad, spaces) in [("", true), ("a b", false), ("é", true), ("a\nb", true)] {
            assert_eq!(check_oidc_text(bad, spaces).unwrap_err().message, BAD_OIDC_FIELD, "{bad:?}");
        }
        assert!(check_oidc_text(&"a".repeat(257), false).is_err());
        assert!(check_oidc_text(&"a".repeat(256), false).is_ok());
    }
}
