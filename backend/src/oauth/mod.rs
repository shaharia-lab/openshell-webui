//! Browser sign-in for features that need OAuth tokens (provider refresh,
//! gateway login): OIDC discovery, the authorization-code flow with PKCE S256
//! and the in-memory flow store. Modelled on the CLI's `oidc_auth.rs`.
//!
//! Codes, verifiers, tokens and `state` never leave the backend: not in an
//! HTTP response (except `state` inside the authorization URL), a log line,
//! an audit record or an error text. Errors are fixed texts.

mod discovery;
mod flows;
mod pkce;
mod token;

use std::{future::Future, net::SocketAddr, pin::Pin};

use axum::http::StatusCode;
use serde::Deserialize;

use crate::error::ApiError;
pub use discovery::discover;
pub use flows::{
    CANCELLED_TEXT, COMPLETION_FAILED_TEXT, COMPLETION_TIMEOUT_TEXT, CallbackOutcome, EXPIRED_TEXT, FlowSpec,
    FlowState, FlowStatus, FlowTimeouts, Flows, IDP_REJECTED, KEY_BUSY_TEXT, LIMIT_TEXT, MAX_ACTIVE, NO_CODE,
    NO_REDIRECT_TEXT, REGISTERED_IDP_ERRORS, SWEEP_EVERY, StartedFlow, flow_cancelled,
};

/// The endpoints the issuer publishes.
#[derive(Debug, Clone)]
pub struct Discovery {
    pub authorization_endpoint: url::Url,
    pub token_endpoint: url::Url,
}

impl Discovery {
    /// Drops the authorization endpoint's fixed query, as the CLI does for
    /// provider authorization.
    pub fn without_authorization_query(mut self) -> Self {
        self.authorization_endpoint.set_query(None);
        self
    }
}

/// The token endpoint's answer. `Debug` redacts every value; there is no
/// `Serialize`.
#[derive(Deserialize)]
pub struct Tokens {
    pub access_token: String,
    #[serde(default)]
    pub refresh_token: Option<String>,
    #[serde(default)]
    pub id_token: Option<String>,
    #[serde(default)]
    pub expires_in: Option<u64>,
    #[serde(default)]
    pub token_type: Option<String>,
}

impl std::fmt::Debug for Tokens {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let redact = |o: &Option<String>| o.as_ref().map(|_| "[redacted]");
        f.debug_struct("Tokens")
            .field("access_token", &"[redacted]")
            .field("refresh_token", &redact(&self.refresh_token))
            .field("id_token", &redact(&self.id_token))
            .field("expires_in", &self.expires_in.map(|_| "[redacted]"))
            .field("token_type", &redact(&self.token_type))
            .finish()
    }
}

/// The feature's completion handler, run once inside the backend with the
/// tokens of a successful exchange.
pub type OnTokens = Box<dyn FnOnce(Tokens) -> Pin<Box<dyn Future<Output = Result<(), FlowError>> + Send>> + Send>;

/// Runs once, with a fixed text, when a flow ends without `on_tokens`
/// running to completion.
pub type OnFailure = Box<dyn FnOnce(&'static str) + Send>;

/// A fixed failure text a completion handler reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FlowError(pub &'static str);

/// Why talking to the identity provider failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OAuthError {
    InvalidIssuer,
    Unreachable,
    Timeout,
    HttpStatus,
    InvalidResponse,
    InsecureEndpoint,
    IssuerMismatch,
    NoAccessToken,
}

impl OAuthError {
    pub fn text(self) -> &'static str {
        match self {
            OAuthError::InvalidIssuer => "the issuer must be an https URL",
            OAuthError::Unreachable => "the identity provider could not be reached",
            OAuthError::Timeout => "the identity provider did not answer in time",
            OAuthError::HttpStatus => "the identity provider refused the request",
            OAuthError::InvalidResponse => "the identity provider sent an invalid response",
            OAuthError::InsecureEndpoint => "the identity provider endpoint must use https",
            OAuthError::IssuerMismatch => "the identity provider reported a different issuer",
            OAuthError::NoAccessToken => "the identity provider returned no access token",
        }
    }
}

impl std::fmt::Display for OAuthError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.text())
    }
}

impl std::error::Error for OAuthError {}

impl From<OAuthError> for ApiError {
    fn from(e: OAuthError) -> Self {
        let status = if e == OAuthError::InvalidIssuer { StatusCode::BAD_REQUEST } else { StatusCode::BAD_GATEWAY };
        ApiError::new(status, e.text())
    }
}

impl From<OAuthError> for FlowError {
    fn from(e: OAuthError) -> Self {
        FlowError(e.text())
    }
}

/// The OAuth redirect URI for a listener: `http://127.0.0.1:<port>/callback`
/// when it listens on exactly `127.0.0.1`, else `None` (sign-in unavailable).
pub fn redirect_uri_for(addr: SocketAddr) -> Option<String> {
    (addr.ip() == std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST))
        .then(|| format!("http://127.0.0.1:{}/callback", addr.port()))
}

/// `https`, or `http` to a loopback host.
pub(crate) fn is_secure_endpoint(url: &url::Url) -> bool {
    match url.scheme() {
        "https" => true,
        "http" => match url.host() {
            Some(url::Host::Domain(d)) => d.eq_ignore_ascii_case("localhost"),
            Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
            Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
            None => false,
        },
        _ => false,
    }
}

// Crate-private helpers, exposed only for the integration tests.
#[doc(hidden)]
pub use pkce::challenge_for as __test_challenge_for;
#[doc(hidden)]
pub use token::{
    HTTP_TIMEOUT as __TEST_HTTP_TIMEOUT, MAX_BODY as __TEST_MAX_BODY, authorize_url as __test_authorize_url,
    exchange_code as __test_exchange_code, http_client as __test_http_client,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_debug_redacts_every_value() {
        let t = Tokens {
            access_token: "fake-access-not-real-9".into(),
            refresh_token: Some("fake-refresh-not-real-9".into()),
            id_token: Some("fake-id-not-real-9".into()),
            expires_in: Some(4242),
            token_type: Some("FakeType9".into()),
        };
        let s = format!("{t:?} {t:#?}");
        for v in ["fake-access-not-real-9", "fake-refresh-not-real-9", "fake-id-not-real-9", "4242", "FakeType9"] {
            assert!(!s.contains(v), "{v} in {s}");
        }
    }

    #[test]
    fn redirect_uri_only_for_ipv4_loopback() {
        let r = |a: &str| redirect_uri_for(a.parse().unwrap());
        assert_eq!(r("127.0.0.1:8787").as_deref(), Some("http://127.0.0.1:8787/callback"));
        for a in ["0.0.0.0:8787", "[::1]:8787", "[::]:8787", "127.0.0.2:8787", "192.168.1.5:8787"] {
            assert_eq!(r(a), None, "{a}");
        }
    }

    #[test]
    fn without_authorization_query_clears_only_the_query() {
        let d = Discovery {
            authorization_endpoint: "https://idp.example.com/auth/x?fixed=1&b=2".parse().unwrap(),
            token_endpoint: "https://idp.example.com/token?t=1".parse().unwrap(),
        }
        .without_authorization_query();
        assert_eq!(d.authorization_endpoint.as_str(), "https://idp.example.com/auth/x");
        assert_eq!(d.token_endpoint.as_str(), "https://idp.example.com/token?t=1");
    }

    #[test]
    fn errors_map_to_fixed_statuses() {
        assert_eq!(ApiError::from(OAuthError::InvalidIssuer).status, StatusCode::BAD_REQUEST);
        assert_eq!(ApiError::from(OAuthError::Timeout).status, StatusCode::BAD_GATEWAY);
        assert_eq!(ApiError::from(OAuthError::Timeout).message, OAuthError::Timeout.text());
        assert_eq!(FlowError::from(OAuthError::HttpStatus).0, OAuthError::HttpStatus.text());
    }
}
