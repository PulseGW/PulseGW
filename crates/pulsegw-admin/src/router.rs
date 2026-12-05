use std::net::SocketAddr;
use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::{header, HeaderMap, Method};
use axum::middleware;
use axum::routing::get;
use axum::{Extension, Json, Router};
use metrics_exporter_prometheus::PrometheusHandle;
use pulsegw_core::{AppState, Consumer, Route, Upstream};
use tower_http::cors::{AllowOrigin, Any, CorsLayer};
use tower_http::trace::TraceLayer;
use tracing::info;

use crate::audit::{self, AuditLog};
use crate::auth::{auth_methods, me, require_bearer};
use crate::config_api::{
    export_config, get_config_status, get_config_version, import_config, list_config_versions,
    rollback_config,
};
use crate::handlers::{
    delete_consumer, delete_route, delete_upstream, get_route, get_upstream, health,
    list_consumers, list_listeners, list_plugins, list_routes, list_upstream_peers, list_upstreams,
    register_wasm_stub, reload_config, upsert_consumer, upsert_route, upsert_upstream,
};
use crate::principal::AdminPrincipal;
use crate::store::VersionedConfigStore;
use crate::surface::AdminSurface;

#[derive(Clone)]
pub struct AdminApp {
    pub state: AppState,
    pub metrics: Option<Arc<PrometheusHandle>>,
    pub audit: Arc<AuditLog>,
    pub store: Arc<VersionedConfigStore>,
}

impl AdminApp {
    pub fn new(state: AppState, metrics: Option<Arc<PrometheusHandle>>) -> Self {
        let store = Arc::new(VersionedConfigStore::default());
        let boot = state.current_gateway_config();
        store.seed(&boot, "bootstrap", Some("process start"));
        Self {
            state,
            metrics,
            audit: Arc::new(AuditLog::default()),
            store,
        }
    }
}

/// Axum state shared by Admin routes (app + audit + versioned config).
#[derive(Clone)]
pub struct AdminAppState {
    pub app: AppState,
    pub audit: Arc<AuditLog>,
    pub store: Arc<VersionedConfigStore>,
}

impl From<&AdminApp> for AdminAppState {
    fn from(app: &AdminApp) -> Self {
        Self {
            app: app.state.clone(),
            audit: app.audit.clone(),
            store: app.store.clone(),
        }
    }
}

pub fn build_router(app: AdminApp) -> Router {
    build_router_with_surface(app, AdminSurface::Full)
}

pub fn build_router_with_surface(app: AdminApp, surface: AdminSurface) -> Router {
    let metrics_handle = app.metrics.clone();
    let state = AdminAppState::from(&app);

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
        .route("/admin/me", get(me))
        .route("/admin/audit", get(audit::list_audit))
        .route("/admin/config", get(get_config_status))
        .route("/admin/config/export", get(export_config))
        .route("/admin/config/versions", get(list_config_versions))
        .route("/admin/config/versions/{version}", get(get_config_version))
        .route("/admin/metrics", metrics_route)
        .route("/admin/plugins", get(list_plugins))
        .route("/admin/listeners", get(list_listeners));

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
            .route("/admin/config/import", axum::routing::post(import_config))
            .route(
                "/admin/config/versions/{version}/rollback",
                axum::routing::post(rollback_config),
            )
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
        router = router
            .route("/admin/routes", get(list_routes))
            .route("/admin/routes/{id}", get(get_route))
            .route("/admin/upstreams", get(list_upstreams))
            .route("/admin/upstreams/{id}", get(get_upstream))
            .route("/admin/upstreams/{id}/peers", get(list_upstream_peers))
            .route("/admin/consumers", get(list_consumers));
    }

    router
        .layer(Extension(surface))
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
                .allow_headers([
                    header::AUTHORIZATION,
                    header::CONTENT_TYPE,
                    header::IF_MATCH,
                ])
                .allow_credentials(false)
                .expose_headers(Any),
        )
        .with_state(state)
}

async fn upsert_route_path(
    State(state): State<AdminAppState>,
    Extension(principal): Extension<AdminPrincipal>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(mut route): Json<Route>,
) -> axum::response::Response {
    route.id = id;
    upsert_route(State(state), Extension(principal), headers, Json(route)).await
}

async fn upsert_upstream_path(
    State(state): State<AdminAppState>,
    Extension(principal): Extension<AdminPrincipal>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(mut upstream): Json<Upstream>,
) -> axum::response::Response {
    upstream.id = id;
    upsert_upstream(State(state), Extension(principal), headers, Json(upstream)).await
}

async fn upsert_consumer_path(
    State(state): State<AdminAppState>,
    Extension(principal): Extension<AdminPrincipal>,
    headers: HeaderMap,
    Path(username): Path<String>,
    Json(mut consumer): Json<Consumer>,
) -> axum::response::Response {
    consumer.username = username;
    upsert_consumer(State(state), Extension(principal), headers, Json(consumer)).await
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
