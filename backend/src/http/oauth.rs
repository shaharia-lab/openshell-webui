//! The OAuth redirect target and the flow status route. Features start
//! flows from their own routes; see `crate::oauth`.

use axum::{
    Json, Router,
    extract::{Path, RawQuery, State},
    http::StatusCode,
    response::{Html, IntoResponse, Response},
    routing::get,
};

use crate::{
    error::ApiError,
    oauth::{CallbackOutcome, FlowStatus},
    state::AppState,
};

pub fn routes() -> Router<AppState> {
    Router::new()
        // Explicit HEAD: a link preview must not consume the sign-in.
        .route("/callback", get(callback).head(|| async { Html(NEUTRAL_PAGE) }))
        .route("/api/oauth/flows/{id}", get(flow_status))
}

macro_rules! page {
    ($text:literal) => {
        concat!(
            "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">",
            "<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">",
            "<title>OpenShell WebUI sign-in</title></head>",
            "<body style=\"font-family: system-ui, sans-serif; margin: 3rem auto; max-width: 36rem\"><p>",
            $text,
            "</p></body></html>"
        )
    };
}

/// Static pages without script; the router adds CSP, `no-referrer` and `no-store`.
const NEUTRAL_PAGE: &str = page!("OpenShell WebUI sign-in.");
const OK_PAGE: &str = page!("Authorization complete. You can close this tab.");
const UNKNOWN_PAGE: &str =
    page!("This sign-in is unknown, already used, cancelled or expired. Start again from the OpenShell WebUI.");
const FAILED_PAGE: &str = page!("Authorization failed. Return to the OpenShell WebUI for details.");
const CANCELLED_PAGE: &str = page!("This sign-in was cancelled in the OpenShell WebUI.");

async fn callback(State(s): State<AppState>, RawQuery(query): RawQuery) -> Response {
    let params: Vec<(String, String)> =
        url::form_urlencoded::parse(query.unwrap_or_default().as_bytes()).into_owned().collect();
    let (status, page) = match s.oauth.callback(&params).await {
        CallbackOutcome::Succeeded => (StatusCode::OK, OK_PAGE),
        CallbackOutcome::Unknown => (StatusCode::FORBIDDEN, UNKNOWN_PAGE),
        CallbackOutcome::Failed => (StatusCode::BAD_REQUEST, FAILED_PAGE),
        CallbackOutcome::Cancelled => (StatusCode::CONFLICT, CANCELLED_PAGE),
    };
    (status, Html(page)).into_response()
}

fn unknown() -> ApiError {
    ApiError::not_found("unknown sign-in")
}

async fn flow_status(State(s): State<AppState>, Path(id): Path<String>) -> Result<Json<FlowStatus>, ApiError> {
    let well_formed = id.len() == 64 && id.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    if !well_formed {
        return Err(unknown());
    }
    s.oauth.status(&id).map(Json).ok_or_else(unknown)
}
