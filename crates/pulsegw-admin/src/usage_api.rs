//! AI usage rollups + CSV export (no raw prompts).

use axum::extract::{Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use pulsegw_core::AdminRole;
use serde::Deserialize;

use crate::principal::AdminPrincipal;
use crate::router::AdminAppState;
use crate::tenancy::request_tenant_filter;

#[derive(Deserialize)]
pub struct UsageQuery {
    pub tenant: Option<String>,
    pub from: Option<String>,
    pub to: Option<String>,
    pub format: Option<String>,
}

fn scoped_tenant(
    principal: &AdminPrincipal,
    headers: &HeaderMap,
    query_tenant: Option<&str>,
) -> Result<Option<String>, Response> {
    let filter = request_tenant_filter(headers, query_tenant);
    if principal.role == AdminRole::Superadmin {
        return Ok(filter);
    }
    if let Some(t) = filter {
        if !principal.tenants.iter().any(|x| x == &t) {
            return Err(crate::tenancy::forbid_tenant());
        }
        return Ok(Some(t));
    }
    // Non-superadmin without filter: only their tenants — if exactly one, use it; else require filter.
    if principal.tenants.len() == 1 {
        return Ok(Some(principal.tenants[0].clone()));
    }
    Ok(None)
}

pub async fn list_ai_usage(
    State(state): State<AdminAppState>,
    Extension(principal): Extension<AdminPrincipal>,
    headers: HeaderMap,
    Query(q): Query<UsageQuery>,
) -> Result<Response, Response> {
    let tenant = scoped_tenant(&principal, &headers, q.tenant.as_deref())?;
    let items = state
        .app
        .ai_usage
        .query(tenant.as_deref(), q.from.as_deref(), q.to.as_deref());

    // If operator has multiple tenants and no filter, only include their tenants.
    let items = if principal.role != AdminRole::Superadmin && tenant.is_none() {
        items
            .into_iter()
            .filter(|i| principal.tenants.iter().any(|t| t == &i.tenant))
            .collect()
    } else {
        items
    };

    let (hits, misses) = state.app.ai_usage.cache_stats();
    let hit_ratio = if hits + misses == 0 {
        0.0
    } else {
        hits as f64 / (hits + misses) as f64
    };

    if q.format.as_deref().is_some_and(|f| f.eq_ignore_ascii_case("csv")) {
        let mut csv = String::from(
            "day,tenant,consumer,model,tokens_in,tokens_out,cost_cents,requests\n",
        );
        for i in &items {
            csv.push_str(&format!(
                "{},{},{},{},{},{},{},{}\n",
                i.day,
                i.tenant,
                i.consumer,
                i.model,
                i.tokens_in,
                i.tokens_out,
                i.cost_cents,
                i.requests
            ));
        }
        return Ok((
            StatusCode::OK,
            [(header::CONTENT_TYPE, "text/csv; charset=utf-8")],
            csv,
        )
            .into_response());
    }

    Ok(Json(serde_json::json!({
        "items": items,
        "cache": {
            "hits": hits,
            "misses": misses,
            "hit_ratio": hit_ratio,
        }
    }))
    .into_response())
}
