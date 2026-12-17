//! Port-forward routes. Thin: read-only check, parse, `Forwards`, audit.

use std::collections::BTreeMap;

use axum::{
    Json, Router,
    body::Bytes,
    extract::{Path, Query, State},
    routing::{delete, get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};

use super::reads::{ScopeQuery, sandbox_name};
use crate::{
    audit::Entry,
    error::{ApiError, ApiResult},
    forward::{ForwardInfo, StartForward, Target, texts},
    sensitive,
    state::AppState,
    workspace::Workspace,
};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/forwards", get(list))
        .route("/api/gw/{gw}/sandboxes/{name}/forwards", post(start))
        .route("/api/forwards/{id}", delete(stop))
}

/// The POST body: the `Target` JSON plus an optional local port. Other
/// fields are ignored and never recorded.
#[derive(Deserialize)]
struct StartBody {
    #[serde(flatten)]
    target: Target,
    local_port: Option<u16>,
}

/// The audit target of a forward: sandbox, target and local port only.
fn audit_target(sandbox: &str, target: &Target, local_port: u16) -> BTreeMap<String, String> {
    BTreeMap::from([
        ("sandbox".to_owned(), sandbox.to_owned()),
        ("target".to_owned(), target.audit_label()),
        ("local_port".to_owned(), local_port.to_string()),
    ])
}

fn port_of(info: &ForwardInfo) -> u16 {
    info.local_addr.rsplit(':').next().and_then(|p| p.parse().ok()).unwrap_or(0)
}

async fn list(State(s): State<AppState>) -> Json<Vec<ForwardInfo>> {
    Json(s.forwards.list())
}

async fn start(
    State(s): State<AppState>,
    Path((gw, name)): Path<(String, String)>,
    Query(q): Query<ScopeQuery>,
    body: Bytes,
) -> ApiResult<Json<ForwardInfo>> {
    if s.read_only {
        return Err(ApiError::read_only());
    }
    let sandbox = sandbox_name(&name)?.to_owned();
    let workspace = q.workspace()?;
    if workspace == Workspace::All {
        return Err(ApiError::bad_request(texts::ONE_WORKSPACE));
    }
    let body: StartBody = serde_json::from_slice(&body).map_err(|_| ApiError::bad_request(sensitive::INVALID_BODY))?;
    body.target.validate()?;
    let requested = body.local_port.unwrap_or(0);
    let req = StartForward {
        gw: gw.clone(),
        workspace: workspace.clone(),
        sandbox: sandbox.clone(),
        target: body.target.clone(),
        local_port: requested,
    };
    let result = s.forwards.start(s.clone(), req).await;
    let port = result.as_ref().map_or(requested, port_of);
    s.audit.record(&Entry::with_target(
        &gw,
        workspace.label(),
        "ForwardStart",
        audit_target(&sandbox, &body.target, port),
        result.as_ref().map(|_| ()),
    ));
    result.map(Json)
}

async fn stop(State(s): State<AppState>, Path(id): Path<String>) -> ApiResult<Json<Value>> {
    if s.read_only {
        return Err(ApiError::read_only());
    }
    let info = s.forwards.get(&id).ok_or_else(|| ApiError::not_found(texts::NO_SUCH_FORWARD))?;
    let result = s.forwards.stop(&id);
    s.audit.record(&Entry::with_target(
        &info.gw,
        &info.workspace,
        "ForwardStop",
        audit_target(&info.sandbox, &info.target, port_of(&info)),
        result.as_ref().map(|_| ()),
    ));
    result.map(|()| Json(json!({})))
}
