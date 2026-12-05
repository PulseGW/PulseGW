use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::Json;
use pulsegw_core::{AppState, GatewayConfig, Route, RoutingTable, Upstream};
use serde::Serialize;
use tracing::info;

#[derive(Serialize)]
pub struct HealthResponse {
    pub status: &'static str,
    pub routes: usize,
    pub upstreams: usize,
}

pub async fn health(State(state): State<AppState>) -> Json<HealthResponse> {
    let table = state.load_table();
    Json(HealthResponse {
        status: "ok",
        routes: table.routes.len(),
        upstreams: table.upstreams.len(),
    })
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

/// Phase 5 stub: register external WASM plugin metadata (not executed).
pub async fn register_wasm_stub(
    Json(body): Json<serde_json::Value>,
) -> (StatusCode, Json<serde_json::Value>) {
    (
        StatusCode::NOT_IMPLEMENTED,
        Json(serde_json::json!({
            "error": "wasm plugin loading is a V2 feature",
            "received": body,
            "security": "modules must be loaded from an allowlisted path only"
        })),
    )
}

fn rebuild_and_store(
    state: &AppState,
    routes: Vec<Route>,
    upstreams: Vec<Upstream>,
) -> Result<(), (StatusCode, Json<serde_json::Value>)> {
    let table = state.load_table();
    // Preserve listener/admin from current logical config via token already in state.
    let cfg = GatewayConfig {
        listeners: vec![pulsegw_core::ListenerConfig {
            address: "0.0.0.0:0".into(),
        }],
        admin: pulsegw_core::AdminConfig {
            address: "127.0.0.1:0".into(),
            token: state.admin_token.as_ref().clone(),
        },
        routes,
        upstreams,
    };
    drop(table);

    let new_table = RoutingTable::build(&cfg).map_err(|e| {
        (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": e.to_string()})),
        )
    })?;
    state.store_table(new_table);
    Ok(())
}
