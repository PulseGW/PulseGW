//! Versioned config Admin API: status, export/import, versions, rollback.

use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use pulsegw_config::{load_from_json, load_from_yaml, redact_gateway_config, validate};
use pulsegw_core::{GatewayConfig, RoutingTable};
use serde::Deserialize;
use tracing::info;

use crate::audit::{self, with_audit_header};
use crate::principal::AdminPrincipal;
use crate::router::AdminAppState;
use crate::store::{self, config_hash, with_config_version_header, ConfigVersionMeta};

#[derive(serde::Serialize)]
pub struct ConfigStatus {
    pub version: u64,
    pub hash: String,
    pub routes: usize,
    pub upstreams: usize,
    pub consumers: usize,
    pub backend: &'static str,
}

#[derive(Deserialize)]
pub struct VersionsQuery {
    pub limit: Option<usize>,
}

#[derive(serde::Serialize)]
pub struct VersionsResponse {
    pub current: u64,
    pub items: Vec<ConfigVersionMeta>,
}

#[derive(Deserialize)]
pub struct ExportQuery {
    /// `json` (default) or `yaml`
    pub format: Option<String>,
}

pub async fn get_config_status(State(state): State<AdminAppState>) -> Json<ConfigStatus> {
    let cfg = state.app.current_gateway_config();
    let version = state.store.current_version();
    let hash = state
        .store
        .current_meta()
        .map(|m| m.hash)
        .unwrap_or_else(|| config_hash(&cfg));
    Json(ConfigStatus {
        version,
        hash,
        routes: cfg.routes.len(),
        upstreams: cfg.upstreams.len(),
        consumers: cfg.consumers.len(),
        backend: state.store.backend_name(),
    })
}

pub async fn list_config_versions(
    State(state): State<AdminAppState>,
    Query(q): Query<VersionsQuery>,
) -> Json<VersionsResponse> {
    Json(VersionsResponse {
        current: state.store.current_version(),
        items: state.store.list(q.limit.unwrap_or(20)),
    })
}

pub async fn get_config_version(
    State(state): State<AdminAppState>,
    Path(version): Path<u64>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let Some(entry) = state.store.get(version) else {
        return Err((
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error":"version not found"})),
        ));
    };
    Ok(Json(serde_json::json!({
        "meta": entry.meta,
        "payload": redact_gateway_config(&entry.payload),
    })))
}

pub async fn export_config(
    State(state): State<AdminAppState>,
    Query(q): Query<ExportQuery>,
) -> Response {
    // Prefer authored snapshot (may contain secret refs); redact sensitive literals.
    let cfg = state
        .store
        .get(state.store.current_version())
        .map(|v| v.payload)
        .unwrap_or_else(|| state.app.current_gateway_config());
    let cfg = redact_gateway_config(&cfg);
    let version = state.store.current_version();
    let format = q.format.as_deref().unwrap_or("json").to_ascii_lowercase();
    let mut response = if format == "yaml" || format == "yml" {
        match serde_yaml::to_string(&cfg) {
            Ok(yaml) => (
                StatusCode::OK,
                [(header::CONTENT_TYPE, "application/yaml")],
                yaml,
            )
                .into_response(),
            Err(e) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": e.to_string()})),
            )
                .into_response(),
        }
    } else {
        (StatusCode::OK, Json(cfg)).into_response()
    };
    response = with_config_version_header(response, version);
    response
}

pub async fn import_config(
    State(state): State<AdminAppState>,
    Extension(principal): Extension<AdminPrincipal>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    if let Err(resp) = store::check_if_match(&headers, &state.store) {
        return resp;
    }

    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();

    let raw = String::from_utf8_lossy(&body);
    let cfg = if content_type.contains("yaml") || raw.trim_start().starts_with("listeners:") {
        match load_from_yaml(&raw) {
            Ok(c) => c,
            Err(e) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({"error": format!("yaml: {e}")})),
                )
                    .into_response();
            }
        }
    } else {
        match load_from_json(&raw) {
            Ok(c) => c,
            Err(e) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({"error": format!("json: {e}")})),
                )
                    .into_response();
            }
        }
    };

    let _guard = state.app.write_lock.lock().await;
    match apply_gateway_config(&state, &cfg, &principal, "config.import", Some("import")) {
        Ok((version, audit_id)) => {
            info!(version, "config imported");
            let mut resp = (
                StatusCode::OK,
                Json(serde_json::json!({
                    "status": "ok",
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

#[derive(serde::Serialize, serde::Deserialize)]
pub struct ConfigBackup {
    pub current: u64,
    pub versions: Vec<ConfigBackupEntry>,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct ConfigBackupEntry {
    pub meta: ConfigVersionMeta,
    pub payload: GatewayConfig,
}

pub async fn backup_config(
    State(state): State<AdminAppState>,
    Extension(principal): Extension<AdminPrincipal>,
) -> Result<Json<ConfigBackup>, Response> {
    if principal.role < pulsegw_core::AdminRole::Admin {
        return Err((
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({
                "error": "forbidden",
                "required_role": "admin",
            })),
        )
            .into_response());
    }
    // Admin (and below) get redacted backups. Superadmin break-glass may export
    // authored payloads for disaster recovery (still treat as highly sensitive).
    let redact = principal.role < pulsegw_core::AdminRole::Superadmin;
    let versions = state
        .store
        .export_all()
        .into_iter()
        .map(|v| ConfigBackupEntry {
            meta: v.meta,
            payload: if redact {
                redact_gateway_config(&v.payload)
            } else {
                v.payload
            },
        })
        .collect();
    Ok(Json(ConfigBackup {
        current: state.store.current_version(),
        versions,
    }))
}

pub async fn restore_config(
    State(state): State<AdminAppState>,
    Extension(principal): Extension<AdminPrincipal>,
    headers: HeaderMap,
    Json(body): Json<ConfigBackup>,
) -> Response {
    if principal.role < pulsegw_core::AdminRole::Admin {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({
                "error": "forbidden",
                "required_role": "admin",
            })),
        )
            .into_response();
    }
    if let Err(resp) = store::check_if_match(&headers, &state.store) {
        return resp;
    }
    if body.versions.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error":"backup has no versions"})),
        )
            .into_response();
    }

    let entries: Vec<store::ConfigVersion> = body
        .versions
        .into_iter()
        .map(|v| store::ConfigVersion {
            meta: v.meta,
            payload: v.payload,
        })
        .collect();
    let Some(latest) = entries.last().map(|e| e.payload.clone()) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error":"empty backup"})),
        )
            .into_response();
    };

    let _guard = state.app.write_lock.lock().await;
    if let Err(resp) =
        crate::changes_api::ensure_direct_mutation_allowed(&state, &principal, "config.restore")
    {
        return resp;
    }
    if let Err(e) = state.store.restore_history(entries) {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": e})),
        )
            .into_response();
    }
    if let Err(err) = install_authored_config(&state, &latest) {
        return err.into_response();
    }
    let version = state.store.current_version();
    let event = audit::record_mutation(
        &principal,
        &state.audit,
        "config.restore",
        "config",
        &version.to_string(),
        "ok",
    );
    info!(version, "config backup restored");
    let mut resp = (
        StatusCode::OK,
        Json(serde_json::json!({
            "status": "ok",
            "version": version,
        })),
    )
        .into_response();
    resp = with_audit_header(resp, &event.id);
    with_config_version_header(resp, version)
}

pub async fn rollback_config(
    State(state): State<AdminAppState>,
    Extension(principal): Extension<AdminPrincipal>,
    headers: HeaderMap,
    Path(version): Path<u64>,
) -> Response {
    if let Err(resp) = store::check_if_match(&headers, &state.store) {
        return resp;
    }
    let Some(entry) = state.store.get(version) else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error":"version not found"})),
        )
            .into_response();
    };

    let _guard = state.app.write_lock.lock().await;
    let comment = format!("rollback to {version}");
    match apply_gateway_config(
        &state,
        &entry.payload,
        &principal,
        "config.rollback",
        Some(&comment),
    ) {
        Ok((new_version, audit_id)) => {
            info!(from = version, to = new_version, "config rolled back");
            let mut resp = (
                StatusCode::OK,
                Json(serde_json::json!({
                    "status": "ok",
                    "rolled_back_from": version,
                    "version": new_version,
                })),
            )
                .into_response();
            resp = with_audit_header(resp, &audit_id);
            with_config_version_header(resp, new_version)
        }
        Err(resp) => resp,
    }
}

/// Apply a full gateway snapshot (listeners/admin.address immutable without restart).
/// `cfg` is the authored form (may contain secret refs); runtime installs the resolved copy.
pub fn apply_gateway_config(
    state: &AdminAppState,
    cfg: &GatewayConfig,
    principal: &AdminPrincipal,
    action: &str,
    comment: Option<&str>,
) -> Result<(u64, String), Response> {
    crate::changes_api::ensure_direct_mutation_allowed(state, principal, action)?;
    install_authored_config(state, cfg).map_err(|e| e.into_response())?;

    let version = state
        .store
        .commit(cfg, &principal.subject, comment);
    let event = audit::record_mutation(
        principal,
        &state.audit,
        action,
        "config",
        &version.to_string(),
        "ok",
    );
    Ok((version, event.id))
}

type InstallError = (StatusCode, Json<serde_json::Value>);

/// Validate + resolve secrets + swap runtime tables. Persists **authored** YAML when enabled.
pub fn install_authored_config(
    state: &AdminAppState,
    authored: &GatewayConfig,
) -> Result<(), InstallError> {
    if let Err(e) = validate(authored) {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": e.to_string()})),
        ));
    }

    let current_listeners = state.app.listeners.load();
    if authored.listeners.as_slice() != current_listeners.as_slice() {
        return Err((
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "error": "listeners changed; process restart required (listener hot-reload is not supported)"
            })),
        ));
    }
    let current_admin = state.app.admin_config.load();
    if authored.admin.address != current_admin.address {
        return Err((
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "error": "admin.address changed; process restart required"
            })),
        ));
    }

    let resolved = state.secrets.resolve_config(authored).map_err(|e| {
        (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "error": format!("secret resolve failed: {e}")
            })),
        )
    })?;

    if let Err(e) = validate(&resolved) {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": e.to_string()})),
        ));
    }

    let previous = state.app.load_table();
    let new_table =
        RoutingTable::build_preserving(&resolved, Some(previous.as_ref())).map_err(|e| {
            (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({"error": e.to_string()})),
            )
        })?;
    drop(previous);

    if state.app.persist_to_disk {
        if let Some(path) = state.app.config_path.as_ref() {
            if let Err(e) = pulsegw_config::save_to_file(path, authored) {
                return Err((
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({
                        "error": format!("failed to persist config: {e}")
                    })),
                ));
            }
        }
    }

    state
        .app
        .admin_config
        .store(std::sync::Arc::new(resolved.admin.clone()));
    state.app.store_consumers(resolved.consumers.clone());
    state.app.store_tenants(authored.tenants.clone());
    state.app.store_table(new_table);
    Ok(())
}
