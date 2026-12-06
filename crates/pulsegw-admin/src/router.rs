use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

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
use crate::change_store::ChangeStore;
use crate::changes_api::{
    approve_change, apply_change, create_change, get_change, gitops_webhook, list_changes,
    reject_change,
};
use crate::config_api::{
    backup_config, export_config, get_config_status, get_config_version, import_config,
    list_config_versions, restore_config, rollback_config,
};
use crate::ha::{ha_status, require_leader_or_forward, LeaderElector};
use crate::saml::{saml_acs, saml_acs_test, saml_exchange, saml_login, SamlCodeStore};
use crate::scim::{
    admin_scim_directory, create_scim_group, create_scim_user, delete_scim_user, get_scim_group,
    get_scim_user, list_scim_groups, list_scim_users, scim_service_provider_config, ScimDirectory,
};
use crate::handlers::{
    delete_consumer, delete_route, delete_upstream, get_route, get_upstream, health,
    list_consumers, list_listeners, list_plugins, list_routes, list_upstream_peers, list_upstreams,
    register_wasm_stub, reload_config, upsert_consumer, upsert_route, upsert_upstream,
};
use crate::principal::AdminPrincipal;
use crate::secrets_api::{
    delete_secret_binding, list_secrets, rotate_secret, upsert_secret_binding,
};
use crate::store::VersionedConfigStore;
use crate::surface::AdminSurface;
use crate::consumers_api::{create_consumer_key, revoke_consumer_key, rotate_consumer_key};
use crate::tenants_api::{
    delete_tenant, get_tenant, get_tenant_ai_policy, get_tenant_quotas, list_tenants,
    put_tenant_ai_policy, put_tenant_members, put_tenant_quotas, upsert_tenant,
};
use crate::usage_api::list_ai_usage;
use pulsegw_config::SecretRegistry;

#[derive(Clone)]
pub struct AdminApp {
    pub state: AppState,
    pub metrics: Option<Arc<PrometheusHandle>>,
    pub audit: Arc<AuditLog>,
    pub store: Arc<VersionedConfigStore>,
    pub secrets: Arc<SecretRegistry>,
    pub changes: Arc<ChangeStore>,
    pub ha: Arc<LeaderElector>,
    pub scim: Arc<Mutex<ScimDirectory>>,
    pub saml_codes: SamlCodeStore,
}

impl AdminApp {
    pub fn new(state: AppState, metrics: Option<Arc<PrometheusHandle>>) -> Self {
        let secrets = Arc::new(SecretRegistry::default());
        let boot = state.current_gateway_config();
        // Resolve boot secrets into runtime when possible (env/file refs in YAML).
        if let Ok(resolved) = secrets.resolve_config(&boot) {
            let _ = state.store_consumers(resolved.consumers.clone());
            if let Ok(table) = pulsegw_core::RoutingTable::build_preserving(
                &resolved,
                Some(state.load_table().as_ref()),
            ) {
                state.store_table(table);
            }
            state
                .admin_config
                .store(std::sync::Arc::new(resolved.admin));
        }
        let admin_cfg = state.admin_config.load();
        let store = Arc::new(VersionedConfigStore::with_persist(
            256,
            admin_cfg.persist.as_ref(),
        ));
        // Prefer last durable snapshot payload when history was restored.
        if let Some(entry) = store.get(store.current_version()) {
            let cfg = &entry.payload;
            let _ = state.store_consumers(cfg.consumers.clone());
            if let Ok(table) = pulsegw_core::RoutingTable::build_preserving(
                cfg,
                Some(state.load_table().as_ref()),
            ) {
                state.store_table(table);
            }
            state
                .admin_config
                .store(std::sync::Arc::new(cfg.admin.clone()));
        } else {
            store.seed(&boot, "bootstrap", Some("process start"));
        }
        let admin_cfg = state.admin_config.load();
        if let Some(lic) = admin_cfg.license.as_ref() {
            if let Err(e) = crate::license::check_license(&lic.path, lic.enforce) {
                tracing::error!(error = %e, "license enforcement failed");
                // Soft-fail at AdminApp construction; binary main can exit hard.
            }
        }
        let scim_path = admin_cfg
            .scim
            .as_ref()
            .and_then(|s| s.persist_path.clone());
        let advertise = format!("http://{}", admin_cfg.address);
        let ha = match admin_cfg.ha.as_ref() {
            Some(cfg) => LeaderElector::spawn(cfg, advertise, &admin_cfg.token),
            None => LeaderElector::disabled(),
        };
        Self {
            state,
            metrics,
            audit: Arc::new(AuditLog::default()),
            store,
            secrets,
            changes: Arc::new(ChangeStore::default()),
            ha,
            scim: Arc::new(Mutex::new(ScimDirectory::with_persist_path(scim_path))),
            saml_codes: SamlCodeStore::default(),
        }
    }
}

/// Axum state shared by Admin routes (app + audit + versioned config).
#[derive(Clone)]
pub struct AdminAppState {
    pub app: AppState,
    pub audit: Arc<AuditLog>,
    pub store: Arc<VersionedConfigStore>,
    pub secrets: Arc<SecretRegistry>,
    pub changes: Arc<ChangeStore>,
    pub ha: Arc<LeaderElector>,
    pub scim: Arc<Mutex<ScimDirectory>>,
    pub saml_codes: SamlCodeStore,
}

impl From<&AdminApp> for AdminAppState {
    fn from(app: &AdminApp) -> Self {
        Self {
            app: app.state.clone(),
            audit: app.audit.clone(),
            store: app.store.clone(),
            secrets: app.secrets.clone(),
            changes: app.changes.clone(),
            ha: app.ha.clone(),
            scim: app.scim.clone(),
            saml_codes: app.saml_codes.clone(),
        }
    }
}

pub fn build_router(app: AdminApp) -> Router {
    build_router_with_surface(app, AdminSurface::Full)
}

fn admin_cors_layer(cors_origins: &[String]) -> CorsLayer {
    let defaults = [
        "http://127.0.0.1:8081",
        "http://localhost:8081",
    ];
    let list: Vec<header::HeaderValue> = if cors_origins.is_empty() {
        defaults
            .iter()
            .filter_map(|o| o.parse().ok())
            .collect()
    } else {
        cors_origins
            .iter()
            .filter_map(|o| o.trim().parse().ok())
            .collect()
    };
    CorsLayer::new()
        .allow_origin(AllowOrigin::list(list))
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
        .expose_headers(Any)
}

pub fn build_router_with_surface(app: AdminApp, surface: AdminSurface) -> Router {
    let metrics_handle = app.metrics.clone();
    let cors = admin_cors_layer(&app.state.admin_config.load().cors_origins);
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
        .route("/admin/auth/saml/login", get(saml_login))
        .route("/admin/auth/saml/acs", axum::routing::post(saml_acs))
        .route(
            "/admin/auth/saml/acs/test",
            axum::routing::post(saml_acs_test),
        )
        .route(
            "/admin/auth/saml/exchange",
            axum::routing::post(saml_exchange),
        )
        .route("/admin/me", get(me))
        .route(
            "/scim/v2/ServiceProviderConfig",
            get(scim_service_provider_config),
        )
        .route("/scim/v2/Users", get(list_scim_users).post(create_scim_user))
        .route(
            "/scim/v2/Users/{id}",
            get(get_scim_user).delete(delete_scim_user),
        )
        .route(
            "/scim/v2/Groups",
            get(list_scim_groups).post(create_scim_group),
        )
        .route("/scim/v2/Groups/{id}", get(get_scim_group))
        .route("/admin/audit", get(audit::list_audit))
        .route("/admin/config", get(get_config_status))
        .route("/admin/config/export", get(export_config))
        .route("/admin/config/backup", get(backup_config))
        .route("/admin/config/versions", get(list_config_versions))
        .route("/admin/config/versions/{version}", get(get_config_version))
        .route("/admin/ha", get(ha_status))
        .route("/admin/secrets", get(list_secrets))
        .route("/admin/metrics", metrics_route)
        .route("/admin/plugins", get(list_plugins))
        .route("/admin/listeners", get(list_listeners));

    if surface == AdminSurface::Full {
        router = router
            .route("/admin/tenants", get(list_tenants).post(upsert_tenant))
            .route(
                "/admin/tenants/{id}",
                get(get_tenant)
                    .put(upsert_tenant_path)
                    .delete(delete_tenant),
            )
            .route(
                "/admin/tenants/{id}/members",
                axum::routing::put(put_tenant_members),
            )
            .route(
                "/admin/tenants/{id}/quotas",
                get(get_tenant_quotas).put(put_tenant_quotas),
            )
            .route(
                "/admin/tenants/{id}/ai-policy",
                get(get_tenant_ai_policy).put(put_tenant_ai_policy),
            )
            .route("/admin/usage/ai", get(list_ai_usage))
            .route("/admin/usage/ai/export", get(list_ai_usage))
            .route("/admin/scim/directory", get(admin_scim_directory))
            .route("/admin/changes", get(list_changes).post(create_change))
            .route("/admin/changes/{id}", get(get_change))
            .route(
                "/admin/changes/{id}/approve",
                axum::routing::post(approve_change),
            )
            .route(
                "/admin/changes/{id}/reject",
                axum::routing::post(reject_change),
            )
            .route(
                "/admin/changes/{id}/apply",
                axum::routing::post(apply_change),
            )
            .route(
                "/admin/gitops/webhook",
                axum::routing::post(gitops_webhook),
            )
            .route(
                "/admin/secrets/bindings",
                axum::routing::post(upsert_secret_binding),
            )
            .route(
                "/admin/secrets/{name}",
                axum::routing::delete(delete_secret_binding),
            )
            .route(
                "/admin/secrets/{name}/rotate",
                axum::routing::post(rotate_secret),
            )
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
            .route("/admin/config/restore", axum::routing::post(restore_config))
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
                "/admin/consumers/{username}/keys",
                axum::routing::post(create_consumer_key),
            )
            .route(
                "/admin/consumers/{username}/keys/{key_id}/revoke",
                axum::routing::post(revoke_consumer_key),
            )
            .route(
                "/admin/consumers/{username}/keys/{key_id}/rotate",
                axum::routing::post(rotate_consumer_key),
            )
            .route(
                "/admin/plugins/wasm",
                axum::routing::post(register_wasm_stub),
            );
    } else {
        router = router
            .route("/admin/tenants", get(list_tenants))
            .route("/admin/tenants/{id}", get(get_tenant))
            .route(
                "/admin/tenants/{id}/quotas",
                get(get_tenant_quotas),
            )
            .route(
                "/admin/tenants/{id}/ai-policy",
                get(get_tenant_ai_policy),
            )
            .route("/admin/usage/ai", get(list_ai_usage))
            .route("/admin/usage/ai/export", get(list_ai_usage))
            .route("/admin/changes", get(list_changes))
            .route("/admin/changes/{id}", get(get_change))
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
            require_leader_or_forward,
        ))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            require_bearer,
        ))
        .layer(TraceLayer::new_for_http())
        .layer(cors)
        .with_state(state)
}

async fn upsert_tenant_path(
    State(state): State<AdminAppState>,
    Extension(principal): Extension<AdminPrincipal>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(mut body): Json<crate::tenants_api::UpsertTenantBody>,
) -> axum::response::Response {
    body.id = id;
    upsert_tenant(State(state), Extension(principal), headers, Json(body)).await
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
