//! The authorization URL and the code exchange.

use std::time::Duration;

use super::{Discovery, OAuthError, Tokens, discovery::map_send};
use crate::error::ApiError;

/// Timeout of every request to the identity provider.
pub const HTTP_TIMEOUT: Duration = Duration::from_secs(10);
/// Upper bound on a response body from the identity provider.
pub const MAX_BODY: usize = 64 * 1024;

/// Parameters the flow sets itself; a feature's extras may not use them.
const RESERVED: [&str; 7] =
    ["response_type", "client_id", "redirect_uri", "scope", "state", "code_challenge", "code_challenge_method"];

/// An HTTP client for the identity provider: no redirects, `timeout` per
/// request, verified TLS.
pub fn http_client(timeout: Duration) -> reqwest::Client {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(timeout)
        .user_agent("openshell-webui")
        .build()
        .expect("HTTP client")
}

/// Reads a body of at most `MAX_BODY` bytes; a larger one is invalid.
pub(crate) async fn read_bounded(mut res: reqwest::Response) -> Result<Vec<u8>, OAuthError> {
    let mut body = Vec::new();
    while let Some(chunk) = res.chunk().await.map_err(map_send)? {
        if body.len() + chunk.len() > MAX_BODY {
            return Err(OAuthError::InvalidResponse);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

/// The authorization URL: the endpoint (its query kept), then
/// `response_type`, `client_id`, `redirect_uri`, `scope`, `state`,
/// `code_challenge`, `code_challenge_method`, then the extras in order.
pub fn authorize_url(
    discovery: &Discovery,
    client_id: &str,
    redirect_uri: &str,
    scopes: &[String],
    state: &str,
    challenge: &str,
    extras: &[(String, String)],
) -> Result<String, ApiError> {
    if extras.iter().any(|(k, _)| RESERVED.contains(&k.as_str())) {
        return Err(ApiError::bad_request("an extra authorization parameter uses a reserved name"));
    }
    let mut url = discovery.authorization_endpoint.clone();
    {
        let mut q = url.query_pairs_mut();
        q.append_pair("response_type", "code")
            .append_pair("client_id", client_id)
            .append_pair("redirect_uri", redirect_uri)
            .append_pair("scope", &scopes.join(" "))
            .append_pair("state", state)
            .append_pair("code_challenge", challenge)
            .append_pair("code_challenge_method", "S256");
        for (k, v) in extras {
            q.append_pair(k, v);
        }
    }
    Ok(url.into())
}

/// Exchanges an authorization code at the token endpoint (form POST, no
/// client secret). Every failure is a fixed error; the response body is
/// never logged or returned.
pub async fn exchange_code(
    http: &reqwest::Client,
    discovery: &Discovery,
    client_id: &str,
    redirect_uri: &str,
    code: &str,
    verifier: &str,
) -> Result<Tokens, OAuthError> {
    let form = [
        ("grant_type", "authorization_code"),
        ("code", code),
        ("redirect_uri", redirect_uri),
        ("client_id", client_id),
        ("code_verifier", verifier),
    ];
    let res = http
        .post(discovery.token_endpoint.clone())
        .header(reqwest::header::ACCEPT, "application/json")
        .form(&form)
        .send()
        .await
        .map_err(map_send)?;
    if !res.status().is_success() {
        return Err(OAuthError::HttpStatus);
    }
    let body = read_bounded(res).await?;
    let value: serde_json::Value = serde_json::from_slice(&body).map_err(|_| OAuthError::InvalidResponse)?;
    match value.get("access_token") {
        Some(serde_json::Value::String(s)) if !s.is_empty() => {}
        None | Some(serde_json::Value::Null) | Some(serde_json::Value::String(_)) if value.is_object() => {
            return Err(OAuthError::NoAccessToken);
        }
        _ => return Err(OAuthError::InvalidResponse),
    }
    serde_json::from_value(value).map_err(|_| OAuthError::InvalidResponse)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn disco(auth: &str) -> Discovery {
        Discovery {
            authorization_endpoint: auth.parse().unwrap(),
            token_endpoint: "https://idp.example.com/token".parse().unwrap(),
        }
    }

    fn scopes() -> Vec<String> {
        vec!["openid".into(), "offline_access".into()]
    }

    #[test]
    fn authorize_url_has_the_spec_params_in_order_and_appends_extras() {
        let url = authorize_url(
            &disco("https://idp.example.com/authorize"),
            "webui client",
            "http://127.0.0.1:8787/callback",
            &scopes(),
            "fake-state-1",
            "fake-challenge-1",
            &[("prompt".into(), "login".into()), ("audience".into(), "api://x".into())],
        )
        .unwrap();
        assert_eq!(
            url,
            "https://idp.example.com/authorize?response_type=code&client_id=webui+client\
             &redirect_uri=http%3A%2F%2F127.0.0.1%3A8787%2Fcallback&scope=openid+offline_access\
             &state=fake-state-1&code_challenge=fake-challenge-1&code_challenge_method=S256\
             &prompt=login&audience=api%3A%2F%2Fx"
        );
    }

    #[test]
    fn authorize_url_keeps_an_existing_endpoint_query() {
        let url =
            authorize_url(&disco("https://idp.example.com/authorize?fixed=1"), "c", "r", &scopes(), "s", "ch", &[])
                .unwrap();
        assert!(url.starts_with("https://idp.example.com/authorize?fixed=1&response_type=code&client_id=c&"), "{url}");
    }

    #[test]
    fn reserved_extra_params_are_refused() {
        for k in RESERVED {
            let e = authorize_url(
                &disco("https://idp.example.com/authorize"),
                "c",
                "r",
                &scopes(),
                "s",
                "ch",
                &[(k.to_owned(), "x".into())],
            )
            .unwrap_err();
            assert_eq!(e.status, axum::http::StatusCode::BAD_REQUEST, "{k}");
        }
    }
}
