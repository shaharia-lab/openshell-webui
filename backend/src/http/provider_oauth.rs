//! `POST /api/gw/{gw}/providers/{name}/oauth-authorize`: starts a provider's
//! browser authorization; see `crate::provider_oauth`.

use axum::{
    Json, Router,
    body::Bytes,
    extract::{Path, Query, State},
    routing::post,
};
use serde::Deserialize;

use crate::{
    error::{ApiError, ApiResult},
    provider_oauth::{self, AuthorizeInput, StartedAuthorization},
    sensitive::INVALID_BODY,
    state::AppState,
    workspace::Workspace,
};

pub fn routes() -> Router<AppState> {
    Router::new().route("/api/gw/{gw}/providers/{name}/oauth-authorize", post(authorize))
}

#[derive(Deserialize)]
struct WorkspaceQuery {
    workspace: Option<String>,
}

async fn authorize(
    State(s): State<AppState>,
    Path((gw, name)): Path<(String, String)>,
    Query(q): Query<WorkspaceQuery>,
    body: Bytes,
) -> ApiResult<Json<StartedAuthorization>> {
    // Like the call endpoint: any content type, and a fixed parse error.
    let input: AuthorizeInput = serde_json::from_slice(&body).map_err(|_| ApiError::bad_request(INVALID_BODY))?;
    let ws = Workspace::parse(q.workspace.as_deref())?;
    provider_oauth::start(&s, &gw, ws, &name, input).await.map(Json)
}
