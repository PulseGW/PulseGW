use std::net::SocketAddr;
use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::{header, Method, StatusCode};
use axum::middleware;
use axum::routing::get;
use axum::{Json, Router};
use metrics_exporter_prometheus::PrometheusHandle;
use pulsegw_core::{AppState, Consumer, Route, Upstream};
use tower_http::cors::{AllowOrigin, Any, CorsLayer};
use tower_http::trace::TraceLayer;
use tracing::info;

use crate::auth::{auth_methods, require_bearer};
use crate::handlers::{
    delete_consumer, delete_route, delete_upstream, get_route, get_upstream, health,
    list_consumers, list_routes, list_upstream_peers, list_upstreams, register_wasm_stub,
    reload_config, upsert_consumer, upsert_route, upsert_upstream,
};

#[derive(Clone)]
pub struct AdminApp {
    pub state: AppState,
    pub metrics: Option<Arc<PrometheusHandle>>,
}

/// Which Admin HTTP surface to expose.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AdminSurface {
    /// Full control plane (CRUD + reload).
    #[default]
    Full,
    /// Data-plane sidecar: health + metrics (+ optional read-only lists).
    Observability,
}

pub fn build_router(app: AdminApp) -> Router {
    build_router_with_surface(app, AdminSurface::Full)
}

pub fn build_router_with_surface(app: AdminApp, surface: AdminSurface) -> Router {
    let metrics_handle = app.metrics.clone();
    let state = app.state.clone();

    let metrics_route = {
        let metrics_handle = metrics_handle.clone();
        get(move || {
            let metrics_handle = metrics_handle.clone();
            async move {
                match metrics_handle {
                    Some(h) => h.render(),
                    None => "# metrics disabled\n".to_string(),
                }
            }
        })
    };

    let mut router = Router::new()
        .route("/admin/health", get(health))
        .route("/admin/auth/methods", get(auth_methods))
        .route("/admin/metrics", metrics_route);

    if surface == AdminSurface::Full {
        router = router
            .route("/admin/routes", get(list_routes).post(upsert_route))
            .route(
                "/admin/routes/{id}",
                get(get_route).put(upsert_route_path).delete(delete_route),
            )
            .route(
                "/admin/upstreams",
                get(list_upstreams).post(upsert_upstream),
            )
            .route(
                "/admin/upstreams/{id}",
                get(get_upstream)
                    .put(upsert_upstream_path)
                    .delete(delete_upstream),
            )
            .route("/admin/upstreams/{id}/peers", get(list_upstream_peers))
            .route("/admin/config/reload", axum::routing::post(reload_config))
            .route(
                "/admin/consumers",
                get(list_consumers).post(upsert_consumer),
            )
            .route(
                "/admin/consumers/{username}",
                axum::routing::put(upsert_consumer_path).delete(delete_consumer),
            )
            .route(
                "/admin/plugins/wasm",
                axum::routing::post(register_wasm_stub),
            );
    } else {
        // Read-only lists help local debugging on the data-plane container.
        router = router
            .route("/admin/routes", get(list_routes))
            .route("/admin/routes/{id}", get(get_route))
            .route("/admin/upstreams", get(list_upstreams))
            .route("/admin/upstreams/{id}", get(get_upstream))
            .route("/admin/upstreams/{id}/peers", get(list_upstream_peers))
            .route("/admin/consumers", get(list_consumers));
    }

    router
        .layer(middleware::from_fn_with_state(
            state.clone(),
            require_bearer,
        ))
        .layer(TraceLayer::new_for_http())
        .layer(
            CorsLayer::new()
                .allow_origin(AllowOrigin::mirror_request())
                .allow_methods([
                    Method::GET,
                    Method::POST,
                    Method::PUT,
                    Method::DELETE,
                    Method::OPTIONS,
                ])
                .allow_headers([header::AUTHORIZATION, header::CONTENT_TYPE])
                .allow_credentials(false)
                .expose_headers(Any),
        )
        .with_state(state)
}

async fn upsert_route_path(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(mut route): Json<Route>,
) -> Result<(StatusCode, Json<Route>), (StatusCode, Json<serde_json::Value>)> {
    route.id = id;
    upsert_route(State(state), Json(route)).await
}

async fn upsert_upstream_path(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(mut upstream): Json<Upstream>,
) -> Result<(StatusCode, Json<Upstream>), (StatusCode, Json<serde_json::Value>)> {
    upstream.id = id;
    upsert_upstream(State(state), Json(upstream)).await
}

async fn upsert_consumer_path(
    State(state): State<AppState>,
    Path(username): Path<String>,
    Json(mut consumer): Json<Consumer>,
) -> Result<(StatusCode, Json<Consumer>), (StatusCode, Json<serde_json::Value>)> {
    consumer.username = username;
    upsert_consumer(State(state), Json(consumer)).await
}

pub async fn serve_admin(
    app: AdminApp,
    addr: SocketAddr,
    surface: AdminSurface,
) -> anyhow::Result<()> {
    let router = build_router_with_surface(app, surface);
    let listener = tokio::net::TcpListener::bind(addr).await?;
    info!(%addr, ?surface, "admin API listening");
    axum::serve(listener, router).await?;
    Ok(())
}
