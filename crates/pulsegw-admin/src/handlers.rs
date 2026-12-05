use std::sync::atomic::Ordering;

use axum::extract::{Extension, Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use pulsegw_config::load_from_file;
use pulsegw_core::{
    AppState, Consumer, GatewayConfig, ListenerConfig, Route, RoutingTable, Upstream,
};
use serde::Serialize;
use tracing::info;

use crate::audit::{self, with_audit_header};
use crate::config_api::install_authored_config;
use crate::principal::AdminPrincipal;
use crate::router::AdminAppState;
use crate::store::{self, with_config_version_header};
use crate::surface::AdminSurface;
use crate::tenancy::{ensure_write_resource, filter_by_tenant_read};
use crate::tenants_api::{active_tenant_filter, TenantQuery};
use pulsegw_config::{redact_consumer, redact_route};

#[derive(Serialize)]
pub struct HealthResponse {
    pub status: &'static str,
    pub routes: usize,
    pub upstreams: usize,
    pub consumers: usize,
    /// Admin mutations write YAML when true (`PULSEGW_PERSIST_CONFIG` / control role).
    pub persist_to_disk: bool,
    /// False on `--role data` observability surface (read-only Admin).
    pub writable: bool,
    /// `full` or `observability`.
    pub surface: &'static str,
    /// Current versioned config revision (E3).
    pub config_version: u64,
}

pub async fn health(
    State(state): State<AdminAppState>,
    Extension(surface): Extension<AdminSurface>,
) -> Json<HealthResponse> {
    let table = state.app.load_table();
    Json(HealthResponse {
        status: "ok",
        routes: table.routes.len(),
        upstreams: table.upstreams.len(),
        consumers: pulsegw_core::consumers_unique(&state.app.consumers.load()).len(),
        persist_to_disk: state.app.persist_to_disk,
        writable: surface == AdminSurface::Full,
        surface: match surface {
            AdminSurface::Full => "full",
            AdminSurface::Observability => "observability",
        },
        config_version: state.store.current_version(),
    })
}

fn mutation_response(
    state: &AdminAppState,
    principal: &AdminPrincipal,
    authored: &GatewayConfig,
    action: &str,
    resource_type: &str,
    resource_id: &str,
    comment: &str,
    response: Response,
) -> Response {
    let version = state
        .store
        .commit(authored, &principal.subject, Some(comment));
    let event = audit::record_mutation(
        principal,
        &state.audit,
        action,
        resource_type,
        resource_id,
        "ok",
    );
    let response = with_audit_header(response, &event.id);
    with_config_version_header(response, version)
}

#[derive(Serialize)]
pub struct ListenerView {
    pub address: String,
    pub protocol: String,
    pub tls: bool,
    pub mtls: bool,
    pub upstream_id: Option<String>,
}

impl From<&ListenerConfig> for ListenerView {
    fn from(l: &ListenerConfig) -> Self {
        let tls = l.tls.is_some();
        let mtls = l
            .tls
            .as_ref()
            .and_then(|t| t.client_ca_file.as_ref())
            .is_some();
        Self {
            address: l.address.clone(),
            protocol: match l.protocol {
                pulsegw_core::ListenerProtocol::Http => "http".into(),
                pulsegw_core::ListenerProtocol::Tcp => "tcp".into(),
            },
            tls,
            mtls,
            upstream_id: l.upstream_id.clone(),
        }
    }
}

pub async fn list_listeners(State(state): State<AdminAppState>) -> Json<Vec<ListenerView>> {
    let listeners = state.app.listeners.load();
    Json(listeners.iter().map(ListenerView::from).collect())
}

pub async fn list_plugins() -> Json<serde_json::Value> {
    let plugins = pulsegw_plugins::builtin_plugin_catalog();
    Json(serde_json::json!({ "plugins": plugins }))
}

pub async fn list_routes(
    State(state): State<AdminAppState>,
    Extension(principal): Extension<AdminPrincipal>,
    headers: HeaderMap,
    Query(query): Query<TenantQuery>,
) -> Json<Vec<Route>> {
    let filter = active_tenant_filter(&headers, &query);
    let table = state.app.load_table();
    let routes: Vec<Route> = table
        .route_order
        .iter()
        .filter_map(|id| table.routes.get(id).map(|r| (**r).clone()))
        .collect();
    let routes = filter_by_tenant_read(&principal, filter.as_deref(), routes, |r| {
        r.tenant.as_deref()
    });
    Json(routes.into_iter().map(|r| redact_route(&r)).collect())
}

pub async fn get_route(
    State(state): State<AdminAppState>,
    Extension(principal): Extension<AdminPrincipal>,
    Path(id): Path<String>,
) -> Result<Json<Route>, Response> {
    let table = state.app.load_table();
    let Some(route) = table.routes.get(&id).map(|r| (**r).clone()) else {
        return Err((
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error":"route not found"})),
        )
            .into_response());
    };
    if !principal.can_read_tenant(route.tenant.as_deref()) {
        return Err(crate::tenancy::forbid_tenant());
    }
    Ok(Json(redact_route(&route)))
}

pub async fn upsert_route(
    State(state): State<AdminAppState>,
    Extension(principal): Extension<AdminPrincipal>,
    headers: HeaderMap,
    Json(route): Json<Route>,
) -> Response {
    if let Err(resp) = store::check_if_match(&headers, &state.store) {
        return resp;
    }
    if let Err(resp) = ensure_write_resource(&principal, route.tenant.as_deref()) {
        return resp;
    }
    let _guard = state.app.write_lock.lock().await;
    let table = state.app.load_table();
    let (mut routes, upstreams) = table.to_config_routes_upstreams();
    drop(table);

    if let Some(pos) = routes.iter().position(|r| r.id == route.id) {
        routes[pos] = route.clone();
    } else {
        routes.push(route.clone());
    }

    let authored = match rebuild_and_store(&state, routes, upstreams) {
        Ok(cfg) => cfg,
        Err(err) => return err.into_response(),
    };
    let route_id = route.id.clone();
    info!(route_id = %route_id, "route upserted");
    mutation_response(
        &state,
        &principal,
        &authored,
        "route.upsert",
        "route",
        &route_id,
        &format!("upsert route {route_id}"),
        (StatusCode::OK, Json(redact_route(&route))).into_response(),
    )
}

pub async fn delete_route(
    State(state): State<AdminAppState>,
    Extension(principal): Extension<AdminPrincipal>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    if let Err(resp) = store::check_if_match(&headers, &state.store) {
        return resp;
    }
    let _guard = state.app.write_lock.lock().await;
    let table = state.app.load_table();
    let (mut routes, upstreams) = table.to_config_routes_upstreams();
    drop(table);

    let Some(existing) = routes.iter().find(|r| r.id == id) else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error":"route not found"})),
        )
            .into_response();
    };
    if let Err(resp) = ensure_write_resource(&principal, existing.tenant.as_deref()) {
        return resp;
    }
    routes.retain(|r| r.id != id);

    let authored = match rebuild_and_store(&state, routes, upstreams) {
        Ok(cfg) => cfg,
        Err(err) => return err.into_response(),
    };
    info!(route_id = %id, "route deleted");
    mutation_response(
        &state,
        &principal,
        &authored,
        "route.delete",
        "route",
        &id,
        &format!("delete route {id}"),
        StatusCode::NO_CONTENT.into_response(),
    )
}

pub async fn list_upstreams(
    State(state): State<AdminAppState>,
    Extension(principal): Extension<AdminPrincipal>,
    headers: HeaderMap,
    Query(query): Query<TenantQuery>,
) -> Json<Vec<Upstream>> {
    let filter = active_tenant_filter(&headers, &query);
    let table = state.app.load_table();
    let (_, upstreams) = table.to_config_routes_upstreams();
    Json(filter_by_tenant_read(
        &principal,
        filter.as_deref(),
        upstreams,
        |u| u.tenant.as_deref(),
    ))
}

#[derive(Serialize)]
pub struct PeerStatus {
    pub host: String,
    pub port: u16,
    pub weight: u32,
    pub index: usize,
    pub healthy: bool,
    pub circuit: &'static str,
    pub consecutive_failures: u32,
    pub active_conns: usize,
}

#[derive(Serialize)]
pub struct UpstreamPeersResponse {
    pub upstream_id: String,
    pub peers: Vec<PeerStatus>,
}

pub async fn list_upstream_peers(
    State(state): State<AdminAppState>,
    Path(id): Path<String>,
) -> Result<Json<UpstreamPeersResponse>, (StatusCode, Json<serde_json::Value>)> {
    let table = state.app.load_table();
    let Some(up) = table.upstreams.get(&id) else {
        return Err((
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error":"upstream not found"})),
        ));
    };
    let peers = up
        .peers
        .iter()
        .map(|p| PeerStatus {
            host: p.node.host.clone(),
            port: p.node.port,
            weight: p.node.weight,
            index: p.index,
            healthy: p.is_healthy(),
            circuit: p.circuit_state().as_str(),
            consecutive_failures: p.consecutive_failures.load(Ordering::Relaxed),
            active_conns: p.active(),
        })
        .collect();
    Ok(Json(UpstreamPeersResponse {
        upstream_id: id,
        peers,
    }))
}

#[derive(Serialize)]
pub struct ReloadResponse {
    pub status: &'static str,
    pub routes: usize,
    pub upstreams: usize,
    pub consumers: usize,
}

/// Reload gateway config from the on-disk YAML path (GitOps / external sync).
pub async fn reload_config(
    State(state): State<AdminAppState>,
    Extension(principal): Extension<AdminPrincipal>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = store::check_if_match(&headers, &state.store) {
        return resp;
    }
    let _guard = state.app.write_lock.lock().await;
    match reload_from_disk(&state.app) {
        Ok(body) => {
            let authored = state.app.current_gateway_config();
            if let Err(err) = install_authored_config(&state, &authored) {
                return err.into_response();
            }
            mutation_response(
                &state,
                &principal,
                &authored,
                "config.reload",
                "config",
                "disk",
                "reload from disk",
                (StatusCode::OK, Json(body)).into_response(),
            )
        }
        Err(err) => err.into_response(),
    }
}

pub fn reload_from_disk(
    state: &AppState,
) -> Result<ReloadResponse, (StatusCode, Json<serde_json::Value>)> {
    let Some(path) = state.config_path.as_ref() else {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "error": "no config_path configured; start pulsegw with --config"
            })),
        ));
    };
    let cfg = load_from_file(path).map_err(|e| {
        (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": format!("load failed: {e}")})),
        )
    })?;

    let current_listeners = state.listeners.load();
    if cfg.listeners.as_slice() != current_listeners.as_slice() {
        return Err((
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "error": "listeners changed on disk; process restart required (listener hot-reload is not supported)"
            })),
        ));
    }
    let current_admin = state.admin_config.load();
    if cfg.admin.address != current_admin.address {
        return Err((
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "error": "admin.address changed on disk; process restart required"
            })),
        ));
    }

    let previous = state.load_table();
    let new_table = RoutingTable::build_preserving(&cfg, Some(previous.as_ref())).map_err(|e| {
        (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": e.to_string()})),
        )
    })?;
    drop(previous);
    let routes = cfg.routes.len();
    let upstreams = cfg.upstreams.len();
    let consumers = cfg.consumers.len();
    // Token may rotate without rebind; listeners/admin.address require process restart.
    state.admin_config.store(std::sync::Arc::new(cfg.admin));
    state.store_consumers(cfg.consumers);
    state.store_tenants(cfg.tenants);
    state.store_table(new_table);
    info!(path = %path.display(), routes, upstreams, consumers, "config reloaded from disk");
    Ok(ReloadResponse {
        status: "ok",
        routes,
        upstreams,
        consumers,
    })
}

pub async fn get_upstream(
    State(state): State<AdminAppState>,
    Extension(principal): Extension<AdminPrincipal>,
    Path(id): Path<String>,
) -> Result<Json<Upstream>, Response> {
    let table = state.app.load_table();
    let (_, upstreams) = table.to_config_routes_upstreams();
    let Some(upstream) = upstreams.into_iter().find(|u| u.id == id) else {
        return Err((
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error":"upstream not found"})),
        )
            .into_response());
    };
    if !principal.can_read_tenant(upstream.tenant.as_deref()) {
        return Err(crate::tenancy::forbid_tenant());
    }
    Ok(Json(upstream))
}

pub async fn upsert_upstream(
    State(state): State<AdminAppState>,
    Extension(principal): Extension<AdminPrincipal>,
    headers: HeaderMap,
    Json(upstream): Json<Upstream>,
) -> Response {
    if let Err(resp) = store::check_if_match(&headers, &state.store) {
        return resp;
    }
    if let Err(resp) = ensure_write_resource(&principal, upstream.tenant.as_deref()) {
        return resp;
    }
    let _guard = state.app.write_lock.lock().await;
    let table = state.app.load_table();
    let (routes, mut upstreams) = table.to_config_routes_upstreams();
    drop(table);

    if let Some(pos) = upstreams.iter().position(|u| u.id == upstream.id) {
        upstreams[pos] = upstream.clone();
    } else {
        upstreams.push(upstream.clone());
    }

    let authored = match rebuild_and_store(&state, routes, upstreams) {
        Ok(cfg) => cfg,
        Err(err) => return err.into_response(),
    };
    let upstream_id = upstream.id.clone();
    info!(upstream_id = %upstream_id, "upstream upserted");
    mutation_response(
        &state,
        &principal,
        &authored,
        "upstream.upsert",
        "upstream",
        &upstream_id,
        &format!("upsert upstream {upstream_id}"),
        (StatusCode::OK, Json(upstream)).into_response(),
    )
}

pub async fn delete_upstream(
    State(state): State<AdminAppState>,
    Extension(principal): Extension<AdminPrincipal>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    if let Err(resp) = store::check_if_match(&headers, &state.store) {
        return resp;
    }
    let _guard = state.app.write_lock.lock().await;
    let table = state.app.load_table();
    let (routes, mut upstreams) = table.to_config_routes_upstreams();
    drop(table);

    let Some(existing) = upstreams.iter().find(|u| u.id == id) else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error":"upstream not found"})),
        )
            .into_response();
    };
    if let Err(resp) = ensure_write_resource(&principal, existing.tenant.as_deref()) {
        return resp;
    }

    if routes.iter().any(|r| r.upstream_id == id) {
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({"error":"upstream still referenced by routes"})),
        )
            .into_response();
    }

    upstreams.retain(|u| u.id != id);

    let authored = match rebuild_and_store(&state, routes, upstreams) {
        Ok(cfg) => cfg,
        Err(err) => return err.into_response(),
    };
    info!(upstream_id = %id, "upstream deleted");
    mutation_response(
        &state,
        &principal,
        &authored,
        "upstream.delete",
        "upstream",
        &id,
        &format!("delete upstream {id}"),
        StatusCode::NO_CONTENT.into_response(),
    )
}

pub async fn list_consumers(
    State(state): State<AdminAppState>,
    Extension(principal): Extension<AdminPrincipal>,
    headers: HeaderMap,
    Query(query): Query<TenantQuery>,
) -> Json<Vec<Consumer>> {
    let filter = active_tenant_filter(&headers, &query);
    let consumers = state
        .store
        .get(state.store.current_version())
        .map(|v| v.payload.consumers)
        .unwrap_or_else(|| pulsegw_core::consumers_unique(&state.app.consumers.load()));
    let mut consumers = filter_by_tenant_read(&principal, filter.as_deref(), consumers, |c| {
        c.tenant.as_deref()
    });
    consumers.sort_by(|a, b| a.username.cmp(&b.username));
    Json(consumers.into_iter().map(|c| redact_consumer(&c)).collect())
}

pub async fn upsert_consumer(
    State(state): State<AdminAppState>,
    Extension(principal): Extension<AdminPrincipal>,
    headers: HeaderMap,
    Json(mut consumer): Json<Consumer>,
) -> Response {
    if consumer.username.trim().is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error":"username is required"})),
        )
            .into_response();
    }
    if let Err(resp) = store::check_if_match(&headers, &state.store) {
        return resp;
    }
    if let Err(resp) = ensure_write_resource(&principal, consumer.tenant.as_deref()) {
        return resp;
    }
    let _guard = state.app.write_lock.lock().await;
    let mut consumers = state
        .store
        .get(state.store.current_version())
        .map(|v| v.payload.consumers)
        .unwrap_or_else(|| pulsegw_core::consumers_unique(&state.app.consumers.load()));
    if let Some(existing) = consumers
        .iter()
        .find(|c| c.username == consumer.username)
        .cloned()
    {
        // Preserve hashed keys; ignore redacted legacy api_key from UI.
        if consumer.api_key.trim().is_empty() || consumer.api_key == "***" {
            consumer.api_key = existing.api_key;
        }
        if consumer.keys.is_empty() {
            consumer.keys = existing.keys;
        }
    }
    if let Some(pos) = consumers
        .iter()
        .position(|c| c.username == consumer.username)
    {
        consumers[pos] = consumer.clone();
    } else {
        consumers.push(consumer.clone());
    }
    let authored = match persist_full(&state, None, None, Some(consumers)) {
        Ok(cfg) => cfg,
        Err(err) => return err.into_response(),
    };
    let username = consumer.username.clone();
    info!(username = %username, "consumer upserted");
    mutation_response(
        &state,
        &principal,
        &authored,
        "consumer.upsert",
        "consumer",
        &username,
        &format!("upsert consumer {username}"),
        (StatusCode::OK, Json(redact_consumer(&consumer))).into_response(),
    )
}

pub async fn delete_consumer(
    State(state): State<AdminAppState>,
    Extension(principal): Extension<AdminPrincipal>,
    headers: HeaderMap,
    Path(username): Path<String>,
) -> Response {
    if let Err(resp) = store::check_if_match(&headers, &state.store) {
        return resp;
    }
    let _guard = state.app.write_lock.lock().await;
    let mut consumers = state
        .store
        .get(state.store.current_version())
        .map(|v| v.payload.consumers)
        .unwrap_or_else(|| pulsegw_core::consumers_unique(&state.app.consumers.load()));
    let Some(existing) = consumers.iter().find(|c| c.username == username) else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error":"consumer not found"})),
        )
            .into_response();
    };
    if let Err(resp) = ensure_write_resource(&principal, existing.tenant.as_deref()) {
        return resp;
    }
    consumers.retain(|c| c.username != username);
    let authored = match persist_full(&state, None, None, Some(consumers)) {
        Ok(cfg) => cfg,
        Err(err) => return err.into_response(),
    };
    info!(username = %username, "consumer deleted");
    mutation_response(
        &state,
        &principal,
        &authored,
        "consumer.delete",
        "consumer",
        &username,
        &format!("delete consumer {username}"),
        StatusCode::NO_CONTENT.into_response(),
    )
}

/// Validate a WASM module path against the allowlist and report loadability.
pub async fn register_wasm_stub(
    State(state): State<AdminAppState>,
    Extension(principal): Extension<AdminPrincipal>,
    Json(body): Json<serde_json::Value>,
) -> Response {
    let path = body
        .get("module_path")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    if path.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error":"module_path is required"})),
        )
            .into_response();
    }
    match pulsegw_plugins::resolve_module_path(path) {
        Ok(resolved) => {
            let resolved_str = resolved.display().to_string();
            let event = audit::record_mutation(
                &principal,
                &state.audit,
                "plugin.wasm.validate",
                "wasm",
                &resolved_str,
                "ok",
            );
            with_audit_header(
                (
                    StatusCode::OK,
                    Json(serde_json::json!({
                        "status": "ok",
                        "module_path": resolved,
                        "hint": "attach via route plugin {\"name\":\"wasm\",\"config\":{\"module_path\":\"...\"}}"
                    })),
                )
                    .into_response(),
                &event.id,
            )
        }
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": e.to_string()})),
        )
            .into_response(),
    }
}

fn rebuild_and_store(
    state: &AdminAppState,
    routes: Vec<Route>,
    upstreams: Vec<Upstream>,
) -> Result<GatewayConfig, (StatusCode, Json<serde_json::Value>)> {
    persist_full(state, Some(routes), Some(upstreams), None)
}

fn persist_full(
    state: &AdminAppState,
    routes: Option<Vec<Route>>,
    upstreams: Option<Vec<Upstream>>,
    consumers: Option<Vec<Consumer>>,
) -> Result<GatewayConfig, (StatusCode, Json<serde_json::Value>)> {
    // Prefer authored snapshot (keeps secret refs) when available.
    let baseline = state
        .store
        .get(state.store.current_version())
        .map(|v| v.payload)
        .unwrap_or_else(|| state.app.current_gateway_config());

    let routes = routes.unwrap_or(baseline.routes);
    let upstreams = upstreams.unwrap_or(baseline.upstreams);
    let consumers = consumers.unwrap_or(baseline.consumers);

    let authored = GatewayConfig {
        listeners: baseline.listeners,
        admin: baseline.admin,
        tenants: baseline.tenants,
        routes,
        upstreams,
        consumers,
    };

    install_authored_config(state, &authored)?;
    Ok(authored)
}
