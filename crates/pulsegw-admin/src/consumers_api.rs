//! Consumer API key lifecycle (generate / revoke / rotate).

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use pulsegw_core::{
    api_key_prefix, consumers_unique, generate_api_key_plaintext, hash_api_key, Consumer,
    ConsumerApiKey,
};
use serde::Serialize;

use crate::audit::with_audit_header;
use crate::principal::AdminPrincipal;
use crate::router::AdminAppState;
use crate::store::{self, with_config_version_header};
use crate::tenancy::ensure_write_resource;

#[derive(Serialize)]
pub struct CreateKeyResponse {
    pub key_id: String,
    pub api_key: String,
    pub created_at: String,
    pub prefix: String,
}

fn now_rfc3339() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let dur = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let secs = dur.as_secs();
    let millis = dur.subsec_millis();
    let days = secs / 86_400;
    let time_of_day = secs % 86_400;
    let hour = time_of_day / 3600;
    let min = (time_of_day % 3600) / 60;
    let sec = time_of_day % 60;
    let (year, month, day) = civil_from_days(days as i32);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{min:02}:{sec:02}.{millis:03}Z")
}

fn civil_from_days(days: i32) -> (i32, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u32;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i32 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    (y, m, d)
}

fn load_consumers(state: &AdminAppState) -> Vec<Consumer> {
    state
        .store
        .get(state.store.current_version())
        .map(|v| v.payload.consumers)
        .unwrap_or_else(|| consumers_unique(&state.app.consumers.load()))
}

fn persist_consumers(
    state: &AdminAppState,
    principal: &AdminPrincipal,
    consumers: Vec<Consumer>,
    action: &str,
    resource_id: &str,
    summary: &str,
    body: Response,
) -> Response {
    let mut authored = state
        .store
        .get(state.store.current_version())
        .map(|v| v.payload)
        .unwrap_or_else(|| state.app.current_gateway_config());
    authored.consumers = consumers;
    match crate::config_api::apply_gateway_config(
        state,
        &authored,
        principal,
        action,
        Some(summary),
    ) {
        Ok((version, audit_id)) => {
            let _ = resource_id;
            let resp = with_audit_header(body, &audit_id);
            with_config_version_header(resp, version)
        }
        Err(resp) => resp,
    }
}

fn issue_key(consumer: &mut Consumer) -> CreateKeyResponse {
    let plaintext = generate_api_key_plaintext();
    let created_at = now_rfc3339();
    let prefix = api_key_prefix(&plaintext);
    let key = ConsumerApiKey {
        id: format!("key_{}", uuid::Uuid::new_v4().as_simple()),
        key_hash: hash_api_key(&plaintext),
        prefix: prefix.clone(),
        created_at: created_at.clone(),
        revoked_at: None,
    };
    let key_id = key.id.clone();
    consumer.keys.push(key);
    CreateKeyResponse {
        key_id,
        api_key: plaintext,
        created_at,
        prefix,
    }
}

pub async fn create_consumer_key(
    State(state): State<AdminAppState>,
    Extension(principal): Extension<AdminPrincipal>,
    headers: HeaderMap,
    Path(username): Path<String>,
) -> Response {
    if let Err(resp) = store::check_if_match(&headers, &state.store) {
        return resp;
    }
    let _guard = state.app.write_lock.lock().await;
    let mut consumers = load_consumers(&state);
    let Some(consumer) = consumers.iter_mut().find(|c| c.username == username) else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error":"consumer not found"})),
        )
            .into_response();
    };
    if let Err(resp) = ensure_write_resource(&principal, consumer.tenant.as_deref()) {
        return resp;
    }

    let out = issue_key(consumer);
    let key_id = out.key_id.clone();
    persist_consumers(
        &state,
        &principal,
        consumers,
        "consumer.key.create",
        &key_id,
        &format!("create key {key_id} for consumer {username}"),
        (StatusCode::CREATED, Json(out)).into_response(),
    )
}

pub async fn revoke_consumer_key(
    State(state): State<AdminAppState>,
    Extension(principal): Extension<AdminPrincipal>,
    headers: HeaderMap,
    Path((username, key_id)): Path<(String, String)>,
) -> Response {
    if let Err(resp) = store::check_if_match(&headers, &state.store) {
        return resp;
    }
    let _guard = state.app.write_lock.lock().await;
    let mut consumers = load_consumers(&state);
    let Some(consumer) = consumers.iter_mut().find(|c| c.username == username) else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error":"consumer not found"})),
        )
            .into_response();
    };
    if let Err(resp) = ensure_write_resource(&principal, consumer.tenant.as_deref()) {
        return resp;
    }

    let Some(key) = consumer.keys.iter_mut().find(|k| k.id == key_id) else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error":"key not found"})),
        )
            .into_response();
    };
    if key.revoked_at.is_none() {
        key.revoked_at = Some(now_rfc3339());
    }
    let view = key.clone();

    persist_consumers(
        &state,
        &principal,
        consumers,
        "consumer.key.revoke",
        &key_id,
        &format!("revoke key {key_id} for consumer {username}"),
        (StatusCode::OK, Json(view)).into_response(),
    )
}

pub async fn rotate_consumer_key(
    State(state): State<AdminAppState>,
    Extension(principal): Extension<AdminPrincipal>,
    headers: HeaderMap,
    Path((username, key_id)): Path<(String, String)>,
) -> Response {
    if let Err(resp) = store::check_if_match(&headers, &state.store) {
        return resp;
    }
    let _guard = state.app.write_lock.lock().await;
    let mut consumers = load_consumers(&state);
    let Some(consumer) = consumers.iter_mut().find(|c| c.username == username) else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error":"consumer not found"})),
        )
            .into_response();
    };
    if let Err(resp) = ensure_write_resource(&principal, consumer.tenant.as_deref()) {
        return resp;
    }

    let Some(key) = consumer.keys.iter_mut().find(|k| k.id == key_id) else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error":"key not found"})),
        )
            .into_response();
    };
    if key.revoked_at.is_none() {
        key.revoked_at = Some(now_rfc3339());
    }

    let out = issue_key(consumer);
    let new_id = out.key_id.clone();
    persist_consumers(
        &state,
        &principal,
        consumers,
        "consumer.key.rotate",
        &new_id,
        &format!("rotate key {key_id} → {new_id} for consumer {username}"),
        (StatusCode::CREATED, Json(out)).into_response(),
    )
}
