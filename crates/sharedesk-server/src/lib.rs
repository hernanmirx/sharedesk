pub mod db;
pub mod state;
pub mod ws;

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use serde_json::{json, Value};
use tower_http::cors::CorsLayer;
use tower_http::trace::TraceLayer;

use sharedesk_proto::{
    AuthTokenResponse, BindDeviceRequest, DeviceId, DeviceLookupResponse, DeviceRecord,
    DirectoryEntry, LoginRequest, RegisterAccountRequest,
};

use crate::db::DbError;
use crate::state::AppState;

pub fn build_router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/api/v1/auth/register", post(register_account))
        .route("/api/v1/auth/login", post(login))
        .route("/api/v1/devices", get(list_devices))
        .route("/api/v1/devices/bind", post(bind_device))
        .route("/api/v1/devices/:device_id", delete(unbind_device))
        .route("/api/v1/devices/:device_id/status", get(device_status))
        .route("/api/v1/directory", get(directory))
        .route("/ws", get(ws::ws_handler))
        .layer(CorsLayer::permissive())
        .layer(TraceLayer::new_for_http())
        .with_state(state)
}

async fn health() -> Json<Value> {
    Json(json!({ "status": "ok", "service": "sharedesk-server" }))
}

fn extract_bearer(headers: &HeaderMap) -> Option<String> {
    let auth = headers.get("authorization")?.to_str().ok()?;
    let token = auth.strip_prefix("Bearer ").or_else(|| auth.strip_prefix("bearer "))?;
    Some(token.trim().to_string())
}

fn map_db_error(err: DbError) -> (StatusCode, Json<Value>) {
    let status = match err {
        DbError::EmailExists | DbError::DeviceKeyMismatch => StatusCode::CONFLICT,
        DbError::InvalidCredentials | DbError::Unauthorized => StatusCode::UNAUTHORIZED,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    };
    (status, Json(json!({ "error": err.to_string() })))
}

async fn register_account(
    State(state): State<Arc<AppState>>,
    Json(req): Json<RegisterAccountRequest>,
) -> Result<(StatusCode, Json<AuthTokenResponse>), (StatusCode, Json<Value>)> {
    if !req.email.contains('@') || req.password.len() < 6 {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "valid email and password (>= 6 chars) required" })),
        ));
    }
    let (token, profile) = state
        .db
        .register_account(&req.email, &req.display_name, &req.password)
        .map_err(map_db_error)?;
    Ok((StatusCode::CREATED, Json(AuthTokenResponse { token, profile })))
}

async fn login(
    State(state): State<Arc<AppState>>,
    Json(req): Json<LoginRequest>,
) -> Result<Json<AuthTokenResponse>, (StatusCode, Json<Value>)> {
    let (token, profile) = state
        .db
        .login(&req.email, &req.password)
        .map_err(map_db_error)?;
    Ok(Json(AuthTokenResponse { token, profile }))
}

async fn list_devices(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<Vec<DeviceRecord>>, (StatusCode, Json<Value>)> {
    let token = extract_bearer(&headers).ok_or_else(|| map_db_error(DbError::Unauthorized))?;
    let profile = state.db.authenticate_token(&token).map_err(map_db_error)?;
    let mut devices = state
        .db
        .list_user_devices(profile.user_id)
        .map_err(map_db_error)?;
    for d in &mut devices {
        d.online = state.peers.contains_key(&d.device_id);
    }
    Ok(Json(devices))
}

async fn bind_device(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<BindDeviceRequest>,
) -> Result<StatusCode, (StatusCode, Json<Value>)> {
    let token = extract_bearer(&headers).ok_or_else(|| map_db_error(DbError::Unauthorized))?;
    let profile = state.db.authenticate_token(&token).map_err(map_db_error)?;
    state
        .db
        .bind_device(
            profile.user_id,
            req.device_id,
            &req.public_key_b64,
            &req.alias,
            req.os,
        )
        .map_err(map_db_error)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn unbind_device(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(raw_id): Path<String>,
) -> Result<StatusCode, (StatusCode, Json<Value>)> {
    let token = extract_bearer(&headers).ok_or_else(|| map_db_error(DbError::Unauthorized))?;
    let profile = state.db.authenticate_token(&token).map_err(map_db_error)?;
    let device_id: DeviceId = raw_id.parse().map_err(|_| {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "invalid device id" })),
        )
    })?;
    state
        .db
        .unbind_device(profile.user_id, device_id)
        .map_err(map_db_error)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn device_status(
    State(state): State<Arc<AppState>>,
    Path(raw_id): Path<String>,
) -> Result<Json<DeviceLookupResponse>, (StatusCode, Json<Value>)> {
    let device_id: DeviceId = raw_id.parse().map_err(|_| {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "invalid device id" })),
        )
    })?;
    if let Some(peer) = state.peers.get(&device_id) {
        Ok(Json(DeviceLookupResponse {
            device_id,
            online: true,
            hostname: Some(peer.hostname.clone()),
            os: Some(peer.os),
        }))
    } else {
        Ok(Json(DeviceLookupResponse {
            device_id,
            online: false,
            hostname: None,
            os: None,
        }))
    }
}


async fn directory(
    State(state): State<Arc<AppState>>,
) -> Json<Vec<DirectoryEntry>> {
    let mut hosts: Vec<DirectoryEntry> = state
        .peers
        .iter()
        .map(|peer| DirectoryEntry {
            device_id: peer.device_id,
            hostname: peer.hostname.clone(),
            os: peer.os,
        })
        .collect();
    hosts.sort_by(|a, b| {
        a.hostname
            .to_lowercase()
            .cmp(&b.hostname.to_lowercase())
            .then_with(|| a.device_id.cmp(&b.device_id))
    });
    Json(hosts)
}
