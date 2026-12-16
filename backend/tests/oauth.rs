//! OAuth tests against the shared fake issuer: discovery, the code exchange,
//! the flow lifecycle and the HTTP routes.

mod common;

use std::time::Duration;

use common::fake_issuer::{FAKE_ACCESS, FAKE_ID, FAKE_REFRESH, FakeIssuer, TokenMode};
use openshell_webui::oauth::{self, Discovery, OAuthError};
use serde_json::json;

fn http() -> reqwest::Client {
    oauth::__test_http_client(oauth::__TEST_HTTP_TIMEOUT)
}

async fn discovered(fake: &FakeIssuer) -> Discovery {
    oauth::discover(&http(), &fake.issuer).await.unwrap()
}

// --- discovery -------------------------------------------------------------

#[tokio::test]
async fn discovery_reads_endpoints_as_published() {
    let fake = FakeIssuer::start().await;
    let d = discovered(&fake).await;
    assert_eq!(d.authorization_endpoint.as_str(), format!("{}/authorize?fixed=1", fake.issuer));
    assert_eq!(d.token_endpoint.as_str(), format!("{}/token", fake.issuer));
    let stripped = d.without_authorization_query();
    assert_eq!(stripped.authorization_endpoint.as_str(), format!("{}/authorize", fake.issuer));
    assert_eq!(stripped.token_endpoint.as_str(), format!("{}/token", fake.issuer));
}

#[tokio::test]
async fn discovery_compares_issuers_after_trimming_slashes() {
    let fake = FakeIssuer::start().await;
    // The requested issuer has a trailing slash.
    oauth::discover(&http(), &format!("{}/", fake.issuer)).await.unwrap();
    oauth::discover(&http(), &format!("{}//", fake.issuer)).await.unwrap();
    // The published issuer has one.
    let mut doc = fake.default_discovery();
    doc["issuer"] = json!(format!("{}/", fake.issuer));
    fake.set_discovery(doc);
    oauth::discover(&http(), &fake.issuer).await.unwrap();
}

#[tokio::test]
async fn discovery_refuses_bad_issuers_and_documents() {
    let fake = FakeIssuer::start().await;
    let err = |issuer: String| async move { oauth::discover(&http(), &issuer).await.unwrap_err() };
    for bad in ["ftp://idp.example.com", "not a url", "http://idp.example.com", ""] {
        assert_eq!(err(bad.to_owned()).await, OAuthError::InvalidIssuer, "{bad:?}");
    }
    assert_eq!(err(format!("{}/notjson", fake.issuer)).await, OAuthError::InvalidResponse);
    assert_eq!(err(format!("{}/missing", fake.issuer)).await, OAuthError::HttpStatus);
    assert_eq!(err(format!("{}/redirect", fake.issuer)).await, OAuthError::HttpStatus, "a 302 is not followed");

    let mut doc = fake.default_discovery();
    doc["issuer"] = json!("https://other.example.com");
    fake.set_discovery(doc);
    assert_eq!(err(fake.issuer.clone()).await, OAuthError::IssuerMismatch);

    let mut doc = fake.default_discovery();
    doc["token_endpoint"] = json!("http://idp.example.com/token");
    fake.set_discovery(doc);
    assert_eq!(err(fake.issuer.clone()).await, OAuthError::InsecureEndpoint);

    let mut doc = fake.default_discovery();
    doc["authorization_endpoint"] = json!("http://idp.example.com/authorize");
    fake.set_discovery(doc);
    assert_eq!(err(fake.issuer.clone()).await, OAuthError::InsecureEndpoint);

    let mut doc = fake.default_discovery();
    doc.as_object_mut().unwrap().remove("token_endpoint");
    fake.set_discovery(doc);
    assert_eq!(err(fake.issuer.clone()).await, OAuthError::InvalidResponse);

    // An unreachable issuer (nothing listens on port 9 of loopback).
    assert_eq!(err("http://127.0.0.1:9".to_owned()).await, OAuthError::Unreachable);
}

// --- token exchange --------------------------------------------------------

const CODE: &str = "fake-code-not-real-1";
const VERIFIER: &str = "fake-verifier-not-real-1";
const REDIRECT: &str = "http://127.0.0.1:8787/callback";

async fn exchange(fake: &FakeIssuer, client: &reqwest::Client) -> Result<oauth::Tokens, OAuthError> {
    let d = discovered(fake).await;
    oauth::__test_exchange_code(client, &d, "webui-client", REDIRECT, CODE, VERIFIER).await
}

#[tokio::test]
async fn token_exchange_posts_the_pkce_form() {
    let fake = FakeIssuer::start().await;
    let t = exchange(&fake, &http()).await.unwrap();
    assert_eq!(t.access_token, FAKE_ACCESS);
    assert_eq!(t.refresh_token.as_deref(), Some(FAKE_REFRESH));
    assert_eq!(t.id_token.as_deref(), Some(FAKE_ID));
    assert_eq!(t.expires_in, Some(300));
    assert_eq!(t.token_type.as_deref(), Some("Bearer"));
    let reqs = fake.token_requests();
    assert_eq!(reqs.len(), 1);
    let mut keys: Vec<_> = reqs[0].keys().cloned().collect();
    keys.sort();
    assert_eq!(keys, ["client_id", "code", "code_verifier", "grant_type", "redirect_uri"]);
    assert_eq!(reqs[0]["grant_type"], "authorization_code");
    assert_eq!(reqs[0]["code"], CODE);
    assert_eq!(reqs[0]["code_verifier"], VERIFIER);
    assert_eq!(reqs[0]["redirect_uri"], REDIRECT);
    assert_eq!(reqs[0]["client_id"], "webui-client");
}

#[tokio::test]
async fn token_exchange_failures_map_to_fixed_texts() {
    let fake = FakeIssuer::start().await;
    for (mode, want) in [
        (TokenMode::Status500, OAuthError::HttpStatus),
        (TokenMode::EchoCodeError, OAuthError::HttpStatus),
        (TokenMode::NotJson, OAuthError::InvalidResponse),
        (TokenMode::Huge, OAuthError::InvalidResponse),
        (TokenMode::NoAccessToken, OAuthError::NoAccessToken),
    ] {
        fake.set_mode(mode);
        let e = exchange(&fake, &http()).await.unwrap_err();
        assert_eq!(e, want, "{mode:?}");
        assert!(!e.text().contains(CODE) && !e.to_string().contains(CODE));
    }
    fake.set_mode(TokenMode::Slow(Duration::from_secs(2)));
    let short = oauth::__test_http_client(Duration::from_millis(200));
    assert_eq!(exchange(&fake, &short).await.unwrap_err(), OAuthError::Timeout);

    fake.set_mode(TokenMode::Minimal);
    let t = exchange(&fake, &http()).await.unwrap();
    assert_eq!((t.access_token.as_str(), t.refresh_token, t.expires_in), (FAKE_ACCESS, None, None));
    fake.set_mode(TokenMode::MissingRefresh);
    assert_eq!(exchange(&fake, &http()).await.unwrap().refresh_token, None);
    fake.set_mode(TokenMode::BlankRefresh);
    assert_eq!(exchange(&fake, &http()).await.unwrap().refresh_token.as_deref(), Some(""));
}
