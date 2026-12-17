//! OIDC discovery: `{issuer}/.well-known/openid-configuration`.

use serde::Deserialize;

use super::{Discovery, OAuthError, is_secure_endpoint, token::read_bounded};

#[derive(Deserialize)]
struct Document {
    issuer: String,
    authorization_endpoint: String,
    token_endpoint: String,
}

/// Fetches the issuer's discovery document with `http` (which follows no
/// redirects and carries the timeout). The issuer must be `https` (or `http`
/// to loopback); so must both endpoints. The published issuer must equal the
/// requested one, trailing slashes trimmed on both sides. The authorization
/// endpoint's query is kept.
pub async fn discover(http: &reqwest::Client, issuer: &str) -> Result<Discovery, OAuthError> {
    let trimmed = issuer.trim().trim_end_matches('/');
    let parsed = url::Url::parse(trimmed).map_err(|_| OAuthError::InvalidIssuer)?;
    if !is_secure_endpoint(&parsed) || parsed.cannot_be_a_base() {
        return Err(OAuthError::InvalidIssuer);
    }
    let url = url::Url::parse(&format!("{trimmed}/.well-known/openid-configuration"))
        .map_err(|_| OAuthError::InvalidIssuer)?;
    let res = http.get(url).header(reqwest::header::ACCEPT, "application/json").send().await.map_err(map_send)?;
    if !res.status().is_success() {
        return Err(OAuthError::HttpStatus);
    }
    let body = read_bounded(res).await?;
    let doc: Document = serde_json::from_slice(&body).map_err(|_| OAuthError::InvalidResponse)?;
    if doc.issuer.trim_end_matches('/') != trimmed {
        return Err(OAuthError::IssuerMismatch);
    }
    let endpoint = |raw: &str| -> Result<url::Url, OAuthError> {
        let u = url::Url::parse(raw).map_err(|_| OAuthError::InvalidResponse)?;
        if is_secure_endpoint(&u) { Ok(u) } else { Err(OAuthError::InsecureEndpoint) }
    };
    Ok(Discovery {
        authorization_endpoint: endpoint(&doc.authorization_endpoint)?,
        token_endpoint: endpoint(&doc.token_endpoint)?,
    })
}

/// Maps a request failure to a fixed error. Never formats the error itself
/// (it can carry the URL).
pub(crate) fn map_send(e: reqwest::Error) -> OAuthError {
    if e.is_timeout() { OAuthError::Timeout } else { OAuthError::Unreachable }
}
