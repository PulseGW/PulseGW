//! GitOps change requests: draft → approve → apply.

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use pulsegw_config::validate;
use pulsegw_core::{AdminRole, GatewayConfig};
use serde::Deserialize;

use crate::audit::with_audit_header;
use crate::change_store::{ChangeRequest, ChangeStatus, ChangeSummary};
use crate::config_api::apply_gateway_config;
use crate::principal::AdminPrincipal;
use crate::router::AdminAppState;
use crate::store::{self, with_config_version_header};

fn now_rfc3339() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let dur = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let secs = dur.as_secs();
    let millis = dur.subsec_millis();
    let days = secs / 86_400;
    let tod = secs % 86_400;
    let (y, m, d) = civil_from_days(days as i32);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{millis:03}Z",
        tod / 3600,
        (tod % 3600) / 60,
        tod % 60
    )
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

/// Block direct CRUD when `admin.gitops.require_approval` is set.
/// `superadmin` is break-glass. Actions that already go through change apply are exempt.
pub fn ensure_direct_mutation_allowed(
    state: &AdminAppState,
    principal: &AdminPrincipal,
    action: &str,
) -> Result<(), Response> {
    if action.starts_with("change.") || action == "config.rollback" {
        return Ok(());
    }
    let require = state
        .app
        .admin_config
        .load()
        .gitops
        .as_ref()
        .map(|g| g.require_approval)
        .unwrap_or(false);
    if !require {
        return Ok(());
    }
    if principal.role == AdminRole::Superadmin {
        return Ok(());
    }
    Err((
        StatusCode::LOCKED,
        Json(serde_json::json!({
            "error": "gitops_require_approval",
            "message": "direct mutations are locked; create a change request via POST /admin/changes"
        })),
    )
        .into_response())
}

/// Lightweight built-in policy gate (E7.3 lite).
pub fn policy_check(cfg: &GatewayConfig) -> Result<(), String> {
    for route in &cfg.routes {
        let names: Vec<&str> = route
            .plugins
            .iter()
            .filter(|p| p.enabled)
            .map(|p| p.name.as_str())
            .collect();
        if names.contains(&"jwt-auth") && names.contains(&"oidc-auth") {
            return Err(format!(
                "policy deny: route '{}' enables both jwt-auth and oidc-auth",
                route.id
            ));
        }
        if names.contains(&"api-key-auth") && names.contains(&"key-auth") {
            return Err(format!(
                "policy deny: route '{}' enables both api-key-auth and key-auth",
                route.id
            ));
        }
    }
    Ok(())
}

#[derive(Deserialize)]
pub struct CreateChangeBody {
    #[serde(default)]
    pub comment: String,
    /// Full gateway snapshot to apply. Defaults to current authored config.
    pub snapshot: Option<GatewayConfig>,
}

#[derive(Deserialize)]
pub struct ListChangesQuery {
    pub status: Option<String>,
    pub limit: Option<usize>,
}

#[derive(Deserialize)]
pub struct RejectBody {
    #[serde(default)]
    pub reason: String,
}

fn parse_status(raw: &str) -> Option<ChangeStatus> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "pending" => Some(ChangeStatus::Pending),
        "approved" => Some(ChangeStatus::Approved),
        "rejected" => Some(ChangeStatus::Rejected),
        "applied" => Some(ChangeStatus::Applied),
        _ => None,
    }
}

fn redact_change(mut c: ChangeRequest) -> ChangeRequest {
    c.snapshot = pulsegw_config::redact_gateway_config(&c.snapshot);
    c
}

pub async fn list_changes(
    State(state): State<AdminAppState>,
    Query(q): Query<ListChangesQuery>,
) -> Result<Json<serde_json::Value>, Response> {
    let status = match q.status.as_deref() {
        Some(s) => Some(parse_status(s).ok_or_else(|| {
            (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({"error":"invalid status filter"})),
            )
                .into_response()
        })?),
        None => None,
    };
    let items: Vec<_> = state
        .changes
        .list(status.as_ref(), q.limit.unwrap_or(50))
        .into_iter()
        .map(redact_change)
        .collect();
    Ok(Json(serde_json::json!({ "items": items })))
}

pub async fn get_change(
    State(state): State<AdminAppState>,
    Path(id): Path<String>,
) -> Result<Json<ChangeRequest>, Response> {
    let Some(c) = state.changes.get(&id) else {
        return Err((
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error":"change not found"})),
        )
            .into_response());
    };
    Ok(Json(redact_change(c)))
}

pub async fn create_change(
    State(state): State<AdminAppState>,
    Extension(principal): Extension<AdminPrincipal>,
    Json(body): Json<CreateChangeBody>,
) -> Response {
    let snapshot = body.snapshot.unwrap_or_else(|| {
        state
            .store
            .get(state.store.current_version())
            .map(|v| v.payload)
            .unwrap_or_else(|| state.app.current_gateway_config())
    });
    if let Err(e) = validate(&snapshot) {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": e.to_string()})),
        )
            .into_response();
    }
    if let Err(e) = policy_check(&snapshot) {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": e, "code": "policy_denied"})),
        )
            .into_response();
    }

    let id = format!("chg_{}", uuid::Uuid::new_v4().as_simple());
    let req = ChangeRequest {
        id: id.clone(),
        status: ChangeStatus::Pending,
        comment: body.comment,
        base_version: state.store.current_version(),
        author: principal.subject.clone(),
        created_at: now_rfc3339(),
        reviewed_by: None,
        reviewed_at: None,
        applied_version: None,
        reject_reason: None,
        summary: ChangeSummary::from_config(&snapshot),
        snapshot,
    };
    let created = state.changes.create(req);
    let event = crate::audit::record_mutation(
        &principal,
        &state.audit,
        "change.create",
        "change",
        &id,
        "ok",
    );
    with_audit_header(
        (StatusCode::CREATED, Json(redact_change(created))).into_response(),
        &event.id,
    )
}

pub async fn approve_change(
    State(state): State<AdminAppState>,
    Extension(principal): Extension<AdminPrincipal>,
    Path(id): Path<String>,
) -> Response {
    if principal.role < AdminRole::Admin {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({
                "error": "forbidden",
                "required_role": "admin",
            })),
        )
            .into_response();
    }
    let Some(before) = state.changes.get(&id) else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error":"change not found"})),
        )
            .into_response();
    };
    if before.status != ChangeStatus::Pending {
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "error": "change not pending",
                "status": before.status,
            })),
        )
            .into_response();
    }
    let updated = state
        .changes
        .update(&id, |c| {
            c.status = ChangeStatus::Approved;
            c.reviewed_by = Some(principal.subject.clone());
            c.reviewed_at = Some(now_rfc3339());
        })
        .expect("change exists");
    let event = crate::audit::record_mutation(
        &principal,
        &state.audit,
        "change.approve",
        "change",
        &id,
        "ok",
    );
    with_audit_header(
        (StatusCode::OK, Json(redact_change(updated))).into_response(),
        &event.id,
    )
}

pub async fn reject_change(
    State(state): State<AdminAppState>,
    Extension(principal): Extension<AdminPrincipal>,
    Path(id): Path<String>,
    Json(body): Json<RejectBody>,
) -> Response {
    if principal.role < AdminRole::Admin {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({
                "error": "forbidden",
                "required_role": "admin",
            })),
        )
            .into_response();
    }
    let Some(before) = state.changes.get(&id) else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error":"change not found"})),
        )
            .into_response();
    };
    if before.status != ChangeStatus::Pending && before.status != ChangeStatus::Approved {
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "error": "change cannot be rejected",
                "status": before.status,
            })),
        )
            .into_response();
    }
    let updated = state
        .changes
        .update(&id, |c| {
            c.status = ChangeStatus::Rejected;
            c.reviewed_by = Some(principal.subject.clone());
            c.reviewed_at = Some(now_rfc3339());
            c.reject_reason = Some(body.reason.clone());
        })
        .expect("change exists");
    let event = crate::audit::record_mutation(
        &principal,
        &state.audit,
        "change.reject",
        "change",
        &id,
        "ok",
    );
    with_audit_header(
        (StatusCode::OK, Json(redact_change(updated))).into_response(),
        &event.id,
    )
}

pub async fn apply_change(
    State(state): State<AdminAppState>,
    Extension(principal): Extension<AdminPrincipal>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    if principal.role < AdminRole::Admin {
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

    let Some(change) = state.changes.get(&id) else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error":"change not found"})),
        )
            .into_response();
    };
    if change.status != ChangeStatus::Approved {
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "error": "change must be approved before apply",
                "status": change.status,
            })),
        )
            .into_response();
    }
    if let Err(e) = policy_check(&change.snapshot) {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": e, "code": "policy_denied"})),
        )
            .into_response();
    }

    let _guard = state.app.write_lock.lock().await;
    let comment = if change.comment.is_empty() {
        format!("apply change {id}")
    } else {
        change.comment.clone()
    };
    match apply_gateway_config(
        &state,
        &change.snapshot,
        &principal,
        "change.apply",
        Some(&comment),
    ) {
        Ok((version, audit_id)) => {
            let updated = state.changes.update(&id, |c| {
                c.status = ChangeStatus::Applied;
                c.applied_version = Some(version);
            });
            let body = updated.unwrap_or(change);
            let mut resp = (StatusCode::OK, Json(redact_change(body))).into_response();
            resp = with_audit_header(resp, &audit_id);
            with_config_version_header(resp, version)
        }
        Err(resp) => resp,
    }
}

/// Git push / PR merge webhook: create change; optionally auto-approve+apply.
pub async fn gitops_webhook(
    State(state): State<AdminAppState>,
    Extension(principal): Extension<AdminPrincipal>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let gitops = state.app.admin_config.load().gitops.clone();
    let Some(gitops) = gitops else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error":"gitops not configured"})),
        )
            .into_response();
    };
    let expected = gitops.webhook_token.as_deref().unwrap_or("").trim();
    if expected.is_empty() {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error":"gitops webhook_token not set"})),
        )
            .into_response();
    }
    let provided = headers
        .get("X-PulseGW-Gitops-Token")
        .and_then(|v| v.to_str().ok())
        .or_else(|| {
            headers
                .get(axum::http::header::AUTHORIZATION)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.strip_prefix("Bearer "))
        })
        .unwrap_or("");
    if provided != expected {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({"error":"invalid gitops token"})),
        )
            .into_response();
    }

    let raw = String::from_utf8_lossy(&body);
    let snapshot = if raw.trim_start().starts_with('{') {
        match pulsegw_config::load_from_json(&raw) {
            Ok(c) => c,
            Err(e) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({"error": format!("json: {e}")})),
                )
                    .into_response();
            }
        }
    } else {
        match pulsegw_config::load_from_yaml(&raw) {
            Ok(c) => c,
            Err(e) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({"error": format!("yaml: {e}")})),
                )
                    .into_response();
            }
        }
    };

    if let Err(e) = validate(&snapshot) {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": e.to_string()})),
        )
            .into_response();
    }
    if let Err(e) = policy_check(&snapshot) {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": e, "code": "policy_denied"})),
        )
            .into_response();
    }

    let id = format!("chg_{}", uuid::Uuid::new_v4().as_simple());
    let mut req = ChangeRequest {
        id: id.clone(),
        status: ChangeStatus::Pending,
        comment: "gitops webhook".into(),
        base_version: state.store.current_version(),
        author: principal.subject.clone(),
        created_at: now_rfc3339(),
        reviewed_by: None,
        reviewed_at: None,
        applied_version: None,
        reject_reason: None,
        summary: ChangeSummary::from_config(&snapshot),
        snapshot: snapshot.clone(),
    };

    if gitops.auto_apply_webhook {
        req.status = ChangeStatus::Approved;
        req.reviewed_by = Some("gitops-webhook".into());
        req.reviewed_at = Some(now_rfc3339());
        let created = state.changes.create(req);
        let _guard = state.app.write_lock.lock().await;
        match apply_gateway_config(
            &state,
            &snapshot,
            &principal,
            "change.apply",
            Some("gitops webhook auto-apply"),
        ) {
            Ok((version, audit_id)) => {
                let updated = state.changes.update(&id, |c| {
                    c.status = ChangeStatus::Applied;
                    c.applied_version = Some(version);
                });
                let body = updated.unwrap_or(created);
                let mut resp = (StatusCode::OK, Json(redact_change(body))).into_response();
                resp = with_audit_header(resp, &audit_id);
                return with_config_version_header(resp, version);
            }
            Err(resp) => return resp,
        }
    }

    let created = state.changes.create(req);
    let event = crate::audit::record_mutation(
        &principal,
        &state.audit,
        "change.webhook",
        "change",
        &id,
        "ok",
    );
    with_audit_header(
        (StatusCode::CREATED, Json(redact_change(created))).into_response(),
        &event.id,
    )
}
