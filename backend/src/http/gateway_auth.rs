//! `POST /api/gateways/{name}/login` and `/logout`: OIDC sign-in to a
//! gateway, as `openshell gateway login|logout <name>`. The logic lives in
//! `crate::gateway::login`.

use std::collections::BTreeMap;

use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    routing::post,
};
use serde_json::{Value, json};

use crate::{
    audit::Entry,
    error::ApiError,
    gateway::{
        login,
        registry_write::{GatewayFile, RegistryWriteError},
    },
    oauth::{self, StartedFlow},
    state::AppState,
};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/gateways/{name}/login", post(start_login))
        .route("/api/gateways/{name}/logout", post(logout))
}

/// Starts the browser sign-in. Nothing is audited here; the flow writes one
/// `GatewayLogin` entry when it ends.
async fn start_login(State(s): State<AppState>, Path(name): Path<String>) -> Result<Json<StartedFlow>, ApiError> {
    if s.read_only {
        return Err(ApiError::read_only());
    }
    let (ticket, settings) = login::ticket(&s, &name).await?;
    if !s.registry_writer.is_writable() {
        return Err(RegistryWriteError::NotWritable.into());
    }
    if s.oauth.redirect_uri().is_none() {
        return Err(ApiError::new(StatusCode::SERVICE_UNAVAILABLE, oauth::NO_REDIRECT_TEXT));
    }
    let discovery = oauth::discover(s.oauth.http(), &settings.issuer).await?;
    let prompt = s.registry_writer.exists(&name, GatewayFile::LoginPromptMarker);
    let spec = login::flow_spec(s.clone(), ticket, &settings, discovery, prompt);
    Ok(Json(s.oauth.start(spec)?))
}

async fn logout(State(s): State<AppState>, Path(name): Path<String>) -> Result<Json<Value>, ApiError> {
    if s.read_only {
        return Err(ApiError::read_only());
    }
    let gw = s.gateways.registry().get(&name)?;
    let result = login::logout(&s, &gw).await;
    s.audit.record(&Entry::with_target(&name, "", "GatewayLogout", BTreeMap::new(), result.as_ref().map(|_| ())));
    result.map(|()| Json(json!({})))
}
