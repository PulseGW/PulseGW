//! Admin API for workspaces / tenants.

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use pulsegw_core::{AdminRole, Tenant, TenantAiPolicy, TenantMember, TenantQuota};
use serde::Deserialize;

use crate::audit::with_audit_header;
use crate::principal::AdminPrincipal;
use crate::router::AdminAppState;
use crate::store::{self, with_config_version_header};
use crate::tenancy::request_tenant_filter;

#[derive(Deserialize)]
pub struct TenantQuery {
    pub tenant: Option<String>,
}

pub async fn list_tenants(
    State(state): State<AdminAppState>,
    Extension(principal): Extension<AdminPrincipal>,
) -> Json<Vec<Tenant>> {
    let all = state.app.tenants.load();
    let items = if principal.role == AdminRole::Superadmin {
        (**all).clone()
    } else {
        all.iter()
            .filter(|t| principal.tenants.iter().any(|id| id == &t.id))
            .cloned()
            .collect()
    };
    Json(items)
}

pub async fn get_tenant(
    State(state): State<AdminAppState>,
    Extension(principal): Extension<AdminPrincipal>,
    Path(id): Path<String>,
) -> Result<Json<Tenant>, Response> {
    let all = state.app.tenants.load();
    let Some(tenant) = all.iter().find(|t| t.id == id).cloned() else {
        return Err((
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error":"tenant not found"})),
        )
            .into_response());
    };
    if principal.role != AdminRole::Superadmin
        && !principal.tenants.iter().any(|t| t == &id)
    {
        return Err(crate::tenancy::forbid_tenant());
    }
    Ok(Json(tenant))
}

#[derive(Clone, Deserialize)]
pub struct UpsertTenantBody {
    pub id: String,
    #[serde(default)]
    pub display_name: String,
    #[serde(default)]
    pub labels: std::collections::HashMap<String, String>,
    #[serde(default)]
    pub members: Vec<TenantMember>,
    #[serde(default)]
    pub quotas: Option<TenantQuota>,
    #[serde(default)]
    pub ai_policy: Option<TenantAiPolicy>,
}

pub async fn upsert_tenant(
    State(state): State<AdminAppState>,
    Extension(principal): Extension<AdminPrincipal>,
    headers: HeaderMap,
    Json(body): Json<UpsertTenantBody>,
) -> Response {
    if principal.role != AdminRole::Superadmin {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({
                "error": "forbidden",
                "required_role": "superadmin",
            })),
        )
            .into_response();
    }
    if let Err(resp) = store::check_if_match(&headers, &state.store) {
        return resp;
    }
    let id = body.id.trim().to_owned();
    if id.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error":"id is required"})),
        )
            .into_response();
    }

    let _guard = state.app.write_lock.lock().await;
    let mut authored = state
        .store
        .get(state.store.current_version())
        .map(|v| v.payload)
        .unwrap_or_else(|| state.app.current_gateway_config());

    let existing = authored.tenants.iter().find(|t| t.id == id);
    let existing_quotas = existing.map(|t| t.quotas.clone()).unwrap_or_default();
    let existing_ai = existing.map(|t| t.ai_policy.clone()).unwrap_or_default();
    let tenant = Tenant {
        id: id.clone(),
        display_name: if body.display_name.trim().is_empty() {
            id.clone()
        } else {
            body.display_name
        },
        labels: body.labels,
        members: body.members,
        quotas: body.quotas.unwrap_or(existing_quotas),
        ai_policy: body.ai_policy.unwrap_or(existing_ai),
    };

    if let Some(pos) = authored.tenants.iter().position(|t| t.id == id) {
        authored.tenants[pos] = tenant.clone();
    } else {
        authored.tenants.push(tenant.clone());
    }

    match crate::config_api::apply_gateway_config(
        &state,
        &authored,
        &principal,
        "tenant.upsert",
        Some(&format!("upsert tenant {id}")),
    ) {
        Ok((version, audit_id)) => {
            let mut resp = (StatusCode::OK, Json(tenant)).into_response();
            resp = with_audit_header(resp, &audit_id);
            with_config_version_header(resp, version)
        }
        Err(resp) => resp,
    }
}

pub async fn delete_tenant(
    State(state): State<AdminAppState>,
    Extension(principal): Extension<AdminPrincipal>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    if principal.role != AdminRole::Superadmin {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({
                "error": "forbidden",
                "required_role": "superadmin",
            })),
        )
            .into_response();
    }
    if let Err(resp) = store::check_if_match(&headers, &state.store) {
        return resp;
    }

    let _guard = state.app.write_lock.lock().await;
    let mut authored = state
        .store
        .get(state.store.current_version())
        .map(|v| v.payload)
        .unwrap_or_else(|| state.app.current_gateway_config());

    if authored.routes.iter().any(|r| r.tenant.as_deref() == Some(id.as_str()))
        || authored
            .upstreams
            .iter()
            .any(|u| u.tenant.as_deref() == Some(id.as_str()))
        || authored
            .consumers
            .iter()
            .any(|c| c.tenant.as_deref() == Some(id.as_str()))
    {
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "error": "tenant still referenced by routes, upstreams, or consumers"
            })),
        )
            .into_response();
    }

    let before = authored.tenants.len();
    authored.tenants.retain(|t| t.id != id);
    if authored.tenants.len() == before {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error":"tenant not found"})),
        )
            .into_response();
    }

    match crate::config_api::apply_gateway_config(
        &state,
        &authored,
        &principal,
        "tenant.delete",
        Some(&format!("delete tenant {id}")),
    ) {
        Ok((version, audit_id)) => {
            let resp = with_audit_header(StatusCode::NO_CONTENT.into_response(), &audit_id);
            with_config_version_header(resp, version)
        }
        Err(resp) => resp,
    }
}

#[derive(Deserialize)]
pub struct MembersBody {
    pub members: Vec<TenantMember>,
}

pub async fn put_tenant_members(
    State(state): State<AdminAppState>,
    Extension(principal): Extension<AdminPrincipal>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<MembersBody>,
) -> Response {
    if principal.role != AdminRole::Superadmin {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({
                "error": "forbidden",
                "required_role": "superadmin",
            })),
        )
            .into_response();
    }
    if let Err(resp) = store::check_if_match(&headers, &state.store) {
        return resp;
    }

    let _guard = state.app.write_lock.lock().await;
    let mut authored = state
        .store
        .get(state.store.current_version())
        .map(|v| v.payload)
        .unwrap_or_else(|| state.app.current_gateway_config());

    let Some(tenant) = authored.tenants.iter_mut().find(|t| t.id == id) else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error":"tenant not found"})),
        )
            .into_response();
    };
    tenant.members = body.members;
    let out = tenant.clone();

    match crate::config_api::apply_gateway_config(
        &state,
        &authored,
        &principal,
        "tenant.members.put",
        Some(&format!("update members for {id}")),
    ) {
        Ok((version, audit_id)) => {
            let mut resp = (StatusCode::OK, Json(out)).into_response();
            resp = with_audit_header(resp, &audit_id);
            with_config_version_header(resp, version)
        }
        Err(resp) => resp,
    }
}

pub async fn get_tenant_ai_policy(
    State(state): State<AdminAppState>,
    Extension(principal): Extension<AdminPrincipal>,
    Path(id): Path<String>,
) -> Result<Json<TenantAiPolicy>, Response> {
    let all = state.app.tenants.load();
    let Some(tenant) = all.iter().find(|t| t.id == id) else {
        return Err((
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error":"tenant not found"})),
        )
            .into_response());
    };
    if principal.role != AdminRole::Superadmin
        && !principal.tenants.iter().any(|t| t == &id)
    {
        return Err(crate::tenancy::forbid_tenant());
    }
    Ok(Json(tenant.ai_policy.clone()))
}

pub async fn put_tenant_ai_policy(
    State(state): State<AdminAppState>,
    Extension(principal): Extension<AdminPrincipal>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(policy): Json<TenantAiPolicy>,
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
    if principal.role != AdminRole::Superadmin
        && !principal.tenants.iter().any(|t| t == &id)
    {
        return crate::tenancy::forbid_tenant();
    }
    if let Err(resp) = store::check_if_match(&headers, &state.store) {
        return resp;
    }

    let _guard = state.app.write_lock.lock().await;
    let mut authored = state
        .store
        .get(state.store.current_version())
        .map(|v| v.payload)
        .unwrap_or_else(|| state.app.current_gateway_config());

    let Some(tenant) = authored.tenants.iter_mut().find(|t| t.id == id) else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error":"tenant not found"})),
        )
            .into_response();
    };
    tenant.ai_policy = policy.clone();

    match crate::config_api::apply_gateway_config(
        &state,
        &authored,
        &principal,
        "tenant.ai_policy.put",
        Some(&format!("update ai-policy for {id}")),
    ) {
        Ok((version, audit_id)) => {
            let mut resp = (StatusCode::OK, Json(policy)).into_response();
            resp = with_audit_header(resp, &audit_id);
            with_config_version_header(resp, version)
        }
        Err(resp) => resp,
    }
}

pub async fn get_tenant_quotas(
    State(state): State<AdminAppState>,
    Extension(principal): Extension<AdminPrincipal>,
    Path(id): Path<String>,
) -> Result<Json<TenantQuota>, Response> {
    let all = state.app.tenants.load();
    let Some(tenant) = all.iter().find(|t| t.id == id) else {
        return Err((
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error":"tenant not found"})),
        )
            .into_response());
    };
    if principal.role != AdminRole::Superadmin
        && !principal.tenants.iter().any(|t| t == &id)
    {
        return Err(crate::tenancy::forbid_tenant());
    }
    Ok(Json(tenant.quotas.clone()))
}

pub async fn put_tenant_quotas(
    State(state): State<AdminAppState>,
    Extension(principal): Extension<AdminPrincipal>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(quotas): Json<TenantQuota>,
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
    if principal.role != AdminRole::Superadmin
        && !principal.tenants.iter().any(|t| t == &id)
    {
        return crate::tenancy::forbid_tenant();
    }
    if let Err(resp) = store::check_if_match(&headers, &state.store) {
        return resp;
    }

    let _guard = state.app.write_lock.lock().await;
    let mut authored = state
        .store
        .get(state.store.current_version())
        .map(|v| v.payload)
        .unwrap_or_else(|| state.app.current_gateway_config());

    let Some(tenant) = authored.tenants.iter_mut().find(|t| t.id == id) else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error":"tenant not found"})),
        )
            .into_response();
    };
    tenant.quotas = quotas.clone();
    let out = quotas;

    match crate::config_api::apply_gateway_config(
        &state,
        &authored,
        &principal,
        "tenant.quotas.put",
        Some(&format!("update quotas for {id}")),
    ) {
        Ok((version, audit_id)) => {
            let mut resp = (StatusCode::OK, Json(out)).into_response();
            resp = with_audit_header(resp, &audit_id);
            with_config_version_header(resp, version)
        }
        Err(resp) => resp,
    }
}

/// Shared helper for list handlers.
pub fn active_tenant_filter(
    headers: &HeaderMap,
    query: &TenantQuery,
) -> Option<String> {
    request_tenant_filter(headers, query.tenant.as_deref())
}