//! Admin API for secret bindings (metadata only — values never returned).

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use pulsegw_config::SecretBinding;
use serde::Deserialize;

use crate::audit::{self, with_audit_header};
use crate::config_api::apply_gateway_config;
use crate::principal::AdminPrincipal;
use crate::router::AdminAppState;
use crate::store::{self, with_config_version_header};

pub async fn list_secrets(State(state): State<AdminAppState>) -> Json<serde_json::Value> {
    let items: Vec<_> = state
        .secrets
        .list()
        .iter()
        .map(|b| state.secrets.view_binding(b))
        .collect();
    Json(serde_json::json!({ "items": items }))
}

#[derive(Deserialize)]
pub struct UpsertBindingBody {
    pub name: String,
    pub r#ref: String,
    #[serde(default)]
    pub tenant: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
}

pub async fn upsert_secret_binding(
    State(state): State<AdminAppState>,
    Extension(principal): Extension<AdminPrincipal>,
    headers: HeaderMap,
    Json(body): Json<UpsertBindingBody>,
) -> Response {
    if let Err(resp) = store::check_if_match(&headers, &state.store) {
        return resp;
    }
    let binding = SecretBinding {
        name: body.name.trim().to_owned(),
        r#ref: body.r#ref.trim().to_owned(),
        tenant: body.tenant,
        description: body.description,
    };
    if let Err(e) = state.secrets.upsert(binding.clone()) {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": e.to_string()})),
        )
            .into_response();
    }
    let event = audit::record_mutation(
        &principal,
        &state.audit,
        "secret.binding.upsert",
        "secret",
        &binding.name,
        "ok",
    );
    let view = state.secrets.view_binding(&binding);
    with_audit_header((StatusCode::OK, Json(view)).into_response(), &event.id)
}

pub async fn delete_secret_binding(
    State(state): State<AdminAppState>,
    Extension(principal): Extension<AdminPrincipal>,
    Path(name): Path<String>,
) -> Response {
    if !state.secrets.remove(&name) {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error":"binding not found"})),
        )
            .into_response();
    }
    let event = audit::record_mutation(
        &principal,
        &state.audit,
        "secret.binding.delete",
        "secret",
        &name,
        "ok",
    );
    with_audit_header(StatusCode::NO_CONTENT.into_response(), &event.id)
}

/// Re-resolve secrets into the live routing table and bump config version.
pub async fn rotate_secret(
    State(state): State<AdminAppState>,
    Extension(principal): Extension<AdminPrincipal>,
    headers: HeaderMap,
    Path(name): Path<String>,
) -> Response {
    if let Err(resp) = store::check_if_match(&headers, &state.store) {
        return resp;
    }
    let Some(binding) = state.secrets.get(&name) else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error":"binding not found"})),
        )
            .into_response();
    };
    let view = state.secrets.view_binding(&binding);
    if !view.resolved {
        let _ = audit::record_mutation(
            &principal,
            &state.audit,
            "secret.rotate",
            "secret",
            &name,
            "error",
        );
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "error": "secret resolve failed",
                "detail": view.last_error,
            })),
        )
            .into_response();
    }

    // Prefer authored snapshot from the version store; fall back to live table.
    let authored = state
        .store
        .get(state.store.current_version())
        .map(|v| v.payload)
        .unwrap_or_else(|| state.app.current_gateway_config());

    let _guard = state.app.write_lock.lock().await;
    match apply_gateway_config(
        &state,
        &authored,
        &principal,
        "secret.rotate",
        Some(&format!("rotate secret {name}")),
    ) {
        Ok((version, audit_id)) => {
            let mut resp = (
                StatusCode::OK,
                Json(serde_json::json!({
                    "status": "ok",
                    "name": name,
                    "version": version,
                })),
            )
                .into_response();
            resp = with_audit_header(resp, &audit_id);
            with_config_version_header(resp, version)
        }
        Err(resp) => resp,
    }
}
