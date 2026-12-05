use std::sync::atomic::Ordering;

use axum::extract::{Extension, Path, State};
use axum::http::StatusCode;
use axum::Json;
use pulsegw_config::{load_from_file, save_to_file};
use pulsegw_core::{
    AppState, Consumer, GatewayConfig, ListenerConfig, Route, RoutingTable, Upstream,
};
use serde::Serialize;
use tracing::{info, warn};

use crate::surface::AdminSurface;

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
}

pub async fn health(
    State(state): State<AppState>,
    Extension(surface): Extension<AdminSurface>,
) -> Json<HealthResponse> {
    let table = state.load_table();
    Json(HealthResponse {
        status: "ok",
        routes: table.routes.len(),
        upstreams: table.upstreams.len(),
        consumers: state.consumers.load().len(),
        persist_to_disk: state.persist_to_disk,
        writable: surface == AdminSurface::Full,
        surface: match surface {
            AdminSurface::Full => "full",
            AdminSurface::Observability => "observability",
        },
    })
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

pub async fn list_listeners(State(state): State<AppState>) -> Json<Vec<ListenerView>> {
    let listeners = state.listeners.load();
    Json(listeners.iter().map(ListenerView::from).collect())
}

pub async fn list_plugins() -> Json<serde_json::Value> {
    let plugins = pulsegw_plugins::builtin_plugin_catalog();
    Json(serde_json::json!({ "plugins": plugins }))
}

pub async fn list_routes(State(state): State<AppState>) -> Json<Vec<Route>> {
    let table = state.load_table();
    let routes: Vec<Route> = table
        .route_order
        .iter()
        .filter_map(|id| table.routes.get(id).map(|r| (**r).clone()))
        .collect();
    Json(routes)
}

pub async fn get_route(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Route>, (StatusCode, Json<serde_json::Value>)> {
    let table = state.load_table();
    table
        .routes
        .get(&id)
        .map(|r| Json((**r).clone()))
        .ok_or_else(|| {
            (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({"error":"route not found"})),
            )
        })
}

pub async fn upsert_route(
    State(state): State<AppState>,
    Json(route): Json<Route>,
) -> Result<(StatusCode, Json<Route>), (StatusCode, Json<serde_json::Value>)> {
    let _guard = state.write_lock.lock().await;
    let table = state.load_table();
    let (mut routes, upstreams) = table.to_config_routes_upstreams();
    drop(table);

    if let Some(pos) = routes.iter().position(|r| r.id == route.id) {
        routes[pos] = route.clone();
    } else {
        routes.push(route.clone());
    }

    rebuild_and_store(&state, routes, upstreams)?;
    info!(route_id = %route.id, "route upserted");
    Ok((StatusCode::OK, Json(route)))
}

pub async fn delete_route(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<StatusCode, (StatusCode, Json<serde_json::Value>)> {
    let _guard = state.write_lock.lock().await;
    let table = state.load_table();
    let (mut routes, upstreams) = table.to_config_routes_upstreams();
    drop(table);

    let before = routes.len();
    routes.retain(|r| r.id != id);
    if routes.len() == before {
        return Err((
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error":"route not found"})),
        ));
    }

    rebuild_and_store(&state, routes, upstreams)?;
    info!(route_id = %id, "route deleted");
    Ok(StatusCode::NO_CONTENT)
}

pub async fn list_upstreams(State(state): State<AppState>) -> Json<Vec<Upstream>> {
    let table = state.load_table();
    let (_, upstreams) = table.to_config_routes_upstreams();
    Json(upstreams)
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
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<UpstreamPeersResponse>, (StatusCode, Json<serde_json::Value>)> {
    let table = state.load_table();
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
    State(state): State<AppState>,
) -> Result<Json<ReloadResponse>, (StatusCode, Json<serde_json::Value>)> {
    let _guard = state.write_lock.lock().await;
    reload_from_disk(&state).map(Json)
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
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Upstream>, (StatusCode, Json<serde_json::Value>)> {
    let table = state.load_table();
    let (_, upstreams) = table.to_config_routes_upstreams();
    upstreams
        .into_iter()
        .find(|u| u.id == id)
        .map(Json)
        .ok_or_else(|| {
            (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({"error":"upstream not found"})),
            )
        })
}

pub async fn upsert_upstream(
    State(state): State<AppState>,
    Json(upstream): Json<Upstream>,
) -> Result<(StatusCode, Json<Upstream>), (StatusCode, Json<serde_json::Value>)> {
    let _guard = state.write_lock.lock().await;
    let table = state.load_table();
    let (routes, mut upstreams) = table.to_config_routes_upstreams();
    drop(table);

    if let Some(pos) = upstreams.iter().position(|u| u.id == upstream.id) {
        // Preserve peer health by rebuilding; new PeerState starts healthy.
        upstreams[pos] = upstream.clone();
    } else {
        upstreams.push(upstream.clone());
    }

    rebuild_and_store(&state, routes, upstreams)?;
    info!(upstream_id = %upstream.id, "upstream upserted");
    Ok((StatusCode::OK, Json(upstream)))
}

pub async fn delete_upstream(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<StatusCode, (StatusCode, Json<serde_json::Value>)> {
    let _guard = state.write_lock.lock().await;
    let table = state.load_table();
    let (routes, mut upstreams) = table.to_config_routes_upstreams();
    drop(table);

    if routes.iter().any(|r| r.upstream_id == id) {
        return Err((
            StatusCode::CONFLICT,
            Json(serde_json::json!({"error":"upstream still referenced by routes"})),
        ));
    }

    let before = upstreams.len();
    upstreams.retain(|u| u.id != id);
    if upstreams.len() == before {
        return Err((
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error":"upstream not found"})),
        ));
    }

    rebuild_and_store(&state, routes, upstreams)?;
    info!(upstream_id = %id, "upstream deleted");
    Ok(StatusCode::NO_CONTENT)
}

pub async fn list_consumers(State(state): State<AppState>) -> Json<Vec<Consumer>> {
    let mut consumers: Vec<Consumer> = state.consumers.load().values().cloned().collect();
    consumers.sort_by(|a, b| a.username.cmp(&b.username));
    Json(consumers)
}

pub async fn upsert_consumer(
    State(state): State<AppState>,
    Json(consumer): Json<Consumer>,
) -> Result<(StatusCode, Json<Consumer>), (StatusCode, Json<serde_json::Value>)> {
    if consumer.username.trim().is_empty() || consumer.api_key.trim().is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error":"username and api_key are required"})),
        ));
    }
    let _guard = state.write_lock.lock().await;
    let mut consumers: Vec<Consumer> = state.consumers.load().values().cloned().collect();
    if let Some(pos) = consumers
        .iter()
        .position(|c| c.username == consumer.username)
    {
        consumers[pos] = consumer.clone();
    } else {
        consumers.push(consumer.clone());
    }
    persist_full(&state, None, None, Some(consumers))?;
    info!(username = %consumer.username, "consumer upserted");
    Ok((StatusCode::OK, Json(consumer)))
}

pub async fn delete_consumer(
    State(state): State<AppState>,
    Path(username): Path<String>,
) -> Result<StatusCode, (StatusCode, Json<serde_json::Value>)> {
    let _guard = state.write_lock.lock().await;
    let mut consumers: Vec<Consumer> = state.consumers.load().values().cloned().collect();
    let before = consumers.len();
    consumers.retain(|c| c.username != username);
    if consumers.len() == before {
        return Err((
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error":"consumer not found"})),
        ));
    }
    persist_full(&state, None, None, Some(consumers))?;
    info!(username = %username, "consumer deleted");
    Ok(StatusCode::NO_CONTENT)
}

/// Validate a WASM module path against the allowlist and report loadability.
pub async fn register_wasm_stub(
    Json(body): Json<serde_json::Value>,
) -> (StatusCode, Json<serde_json::Value>) {
    let path = body
        .get("module_path")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    if path.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error":"module_path is required"})),
        );
    }
    match pulsegw_plugins::resolve_module_path(path) {
        Ok(resolved) => (
            StatusCode::OK,
            Json(serde_json::json!({
                "status": "ok",
                "module_path": resolved,
                "hint": "attach via route plugin {\"name\":\"wasm\",\"config\":{\"module_path\":\"...\"}}"
            })),
        ),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": e.to_string()})),
        ),
    }
}

fn rebuild_and_store(
    state: &AppState,
    routes: Vec<Route>,
    upstreams: Vec<Upstream>,
) -> Result<(), (StatusCode, Json<serde_json::Value>)> {
    persist_full(state, Some(routes), Some(upstreams), None)
}

fn persist_full(
    state: &AppState,
    routes: Option<Vec<Route>>,
    upstreams: Option<Vec<Upstream>>,
    consumers: Option<Vec<Consumer>>,
) -> Result<(), (StatusCode, Json<serde_json::Value>)> {
    let table = state.load_table();
    let (cur_routes, cur_upstreams) = table.to_config_routes_upstreams();
    drop(table);

    let routes = routes.unwrap_or(cur_routes);
    let upstreams = upstreams.unwrap_or(cur_upstreams);
    let consumers = consumers.unwrap_or_else(|| {
        state.consumers.load().values().cloned().collect()
    });

    let cfg = GatewayConfig {
        listeners: (**state.listeners.load()).clone(),
        admin: (**state.admin_config.load()).clone(),
        routes,
        upstreams,
        consumers: consumers.clone(),
    };

    let previous = state.load_table();
    let new_table = RoutingTable::build_preserving(&cfg, Some(previous.as_ref())).map_err(|e| {
        (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": e.to_string()})),
        )
    })?;
    drop(previous);

    if state.persist_to_disk {
        if let Some(path) = state.config_path.as_ref() {
            if let Err(e) = save_to_file(path, &cfg) {
                warn!(error = %e, path = %path.display(), "config persistence failed");
                return Err((
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({
                        "error": format!("failed to persist config: {e}")
                    })),
                ));
            }
        }
    }

    state.store_table(new_table);
    state.store_consumers(consumers);
    Ok(())
}
