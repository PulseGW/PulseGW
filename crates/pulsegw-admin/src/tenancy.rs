//! Tenant scoping helpers for Admin mutations and lists.

use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use pulsegw_core::{AdminRole, Tenant};

use crate::principal::AdminPrincipal;

/// Active tenant filter from `?tenant=` or `X-PulseGW-Tenant`.
pub fn request_tenant_filter(headers: &HeaderMap, query_tenant: Option<&str>) -> Option<String> {
    query_tenant
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            headers
                .get("x-pulsegw-tenant")
                .and_then(|v| v.to_str().ok())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        })
}

impl AdminPrincipal {
    /// `None` = unrestricted (superadmin / break-glass).
    pub fn tenant_scope(&self) -> Option<&[String]> {
        if self.role == AdminRole::Superadmin {
            None
        } else {
            Some(self.tenants.as_slice())
        }
    }

    pub fn can_access_tenant(&self, tenant: Option<&str>) -> bool {
        match self.tenant_scope() {
            None => true,
            Some(_) if tenant.is_none() => {
                // Global (untagged) resources: only superadmin, or viewers listing all their tenants
                // Operators cannot mutate global resources unless unrestricted.
                false
            }
            Some(ids) => tenant.map(|t| ids.iter().any(|id| id == t)).unwrap_or(false),
        }
    }

    pub fn can_read_tenant(&self, tenant: Option<&str>) -> bool {
        match self.tenant_scope() {
            None => true,
            Some(ids) => match tenant {
                None => true, // global resources visible to all authenticated readers
                Some(t) => ids.iter().any(|id| id == t),
            },
        }
    }
}

pub fn populate_principal_tenants(principal: &mut AdminPrincipal, tenants: &[Tenant]) {
    if principal.role == AdminRole::Superadmin {
        principal.tenants = tenants.iter().map(|t| t.id.clone()).collect();
        return;
    }
    principal.tenants = tenants
        .iter()
        .filter(|t| t.is_member(&principal.subject))
        .map(|t| t.id.clone())
        .collect();
}

pub fn forbid_tenant() -> Response {
    (
        StatusCode::FORBIDDEN,
        Json(serde_json::json!({
            "error": "forbidden",
            "reason": "tenant_access_denied",
        })),
    )
        .into_response()
}

/// Superadmin can write global; others need membership on the resource tenant.
pub fn ensure_write_resource(
    principal: &AdminPrincipal,
    tenant: Option<&str>,
) -> Result<(), Response> {
    if principal.role == AdminRole::Superadmin {
        return Ok(());
    }
    match tenant {
        Some(t) if principal.tenants.iter().any(|id| id == t) => Ok(()),
        Some(_) => Err(forbid_tenant()),
        None => Err((
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({
                "error": "forbidden",
                "reason": "tenant_required",
                "hint": "set resource.tenant to a workspace you belong to",
            })),
        )
            .into_response()),
    }
}

pub fn filter_by_tenant_read<T>(
    principal: &AdminPrincipal,
    filter: Option<&str>,
    items: impl IntoIterator<Item = T>,
    tenant_of: impl Fn(&T) -> Option<&str>,
) -> Vec<T> {
    items
        .into_iter()
        .filter(|item| {
            let t = tenant_of(item);
            if let Some(want) = filter {
                return t == Some(want) && principal.can_read_tenant(t);
            }
            principal.can_read_tenant(t)
        })
        .collect()
}
