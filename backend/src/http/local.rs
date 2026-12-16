//! Endpoints for data from this machine: Docker containers and the local
//! gateway's logs.

use axum::{
    Json, Router,
    extract::{Query, State},
    http::StatusCode,
    routing::get,
};
use std::path::Path;

use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    error::{ApiError, ApiResult},
    local::{docker::Container, host_dirs::Listing},
    state::AppState,
    validate,
};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/local/containers", get(containers))
        .route("/api/local/gateway-log", get(gateway_log))
        .route("/api/local/mount-roots", get(mount_roots))
        .route("/api/local/dirs", get(dirs))
}

async fn containers(State(s): State<AppState>) -> ApiResult<Json<Vec<Container>>> {
    let docker =
        s.docker.as_ref().ok_or_else(|| ApiError::new(StatusCode::SERVICE_UNAVAILABLE, "docker CLI not available"))?;
    docker.containers().await.map(Json).map_err(|e| ApiError::new(StatusCode::BAD_GATEWAY, e))
}

#[derive(Deserialize)]
struct LogQuery {
    n: Option<String>,
}

async fn gateway_log(State(s): State<AppState>, Query(q): Query<LogQuery>) -> Json<Value> {
    let n = validate::clamp(q.n.as_deref(), 300, 1, 5000) as usize;
    let lines = s.gateway_logs.tail(n).await;
    Json(json!({ "dir": s.gateway_logs.describe(), "lines": lines }))
}

async fn mount_roots(State(s): State<AppState>) -> Json<Value> {
    Json(json!({ "roots": s.host_dirs.roots() }))
}

#[derive(Deserialize)]
struct DirsQuery {
    path: Option<String>,
}

async fn dirs(State(s): State<AppState>, Query(q): Query<DirsQuery>) -> ApiResult<Json<Listing>> {
    let path = q.path.ok_or_else(|| ApiError::bad_request("path is required"))?;
    // Directory reads block, so keep them off the async workers, and run only
    // a few at once. The permit moves into the blocking task, so it is held
    // until the read ends even if the request is dropped.
    let host_dirs = s.host_dirs.clone();
    let permit = host_dirs.listing_permit().await;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        host_dirs.list(Path::new(&path))
    })
    .await
    .map_err(|e| ApiError::internal(e.to_string()))?
    .map(Json)
}
