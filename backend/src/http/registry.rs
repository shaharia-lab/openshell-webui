//! Registry writes: add, remove and set as the CLI default. Each handler
//! refuses in `--read-only`, calls `gateway::registry_ops`, and audits the
//! validated name only (never the request body).

use std::collections::BTreeMap;

use axum::{
    Json, Router,
    body::Bytes,
    extract::{Path, State, rejection::PathRejection},
    http::StatusCode,
    routing::{delete, post},
};
use serde_json::{Value, json};

use crate::{
    audit::Entry,
    error::{ApiError, ApiResult},
    gateway::{
        endpoint::check_name,
        registry_ops::{self, Added},
    },
    state::AppState,
};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/gateways", post(add))
        .route("/api/gateways/{name}", delete(remove))
        .route("/api/gateways/{name}/default", post(set_default))
}

/// The gateway name from the path, checked before any I/O. A malformed path
/// gets the same fixed text (the rejection could quote it).
fn name_of(path: Result<Path<String>, PathRejection>) -> ApiResult<String> {
    let Path(name) = path.map_err(|_| check_name("").unwrap_err())?;
    check_name(&name)?;
    Ok(name)
}

fn audit<T>(s: &AppState, name: &str, method: &str, target: BTreeMap<String, String>, r: &ApiResult<T>) {
    s.audit.record(&Entry::with_target(name, "", method, target, r.as_ref().map(|_| ())));
}

async fn add(State(s): State<AppState>, body: Bytes) -> ApiResult<(StatusCode, Json<Added>)> {
    if s.read_only {
        return Err(ApiError::read_only());
    }
    let req = registry_ops::parse_add_request(&body)?;
    let set_default = req.set_default;
    let v = registry_ops::validate(req)?;
    let (name, target) = (v.name.clone(), registry_ops::audit_target(&v));
    let result = registry_ops::add(&s.gateways, &s.registry_writer, &s.local_tls_dirs, v, set_default).await;
    audit(&s, &name, "GatewayAdd", target, &result);
    Ok((StatusCode::CREATED, Json(result?)))
}

async fn remove(State(s): State<AppState>, path: Result<Path<String>, PathRejection>) -> ApiResult<StatusCode> {
    if s.read_only {
        return Err(ApiError::read_only());
    }
    let name = name_of(path)?;
    let result = registry_ops::remove(&s.gateways, &s.registry_writer, &s.oauth, &name).await;
    audit(&s, &name, "GatewayRemove", BTreeMap::new(), &result);
    result.map(|()| StatusCode::NO_CONTENT)
}

async fn set_default(State(s): State<AppState>, path: Result<Path<String>, PathRejection>) -> ApiResult<Json<Value>> {
    if s.read_only {
        return Err(ApiError::read_only());
    }
    let name = name_of(path)?;
    let result = registry_ops::set_default(&s.gateways, &s.registry_writer, &name).await;
    audit(&s, &name, "GatewaySelect", BTreeMap::new(), &result);
    let mut body = json!({ "active": name });
    if let Some(o) = result? {
        body["env_override"] = o.into();
    }
    Ok(Json(body))
}
