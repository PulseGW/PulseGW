use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use clap::{Parser, ValueEnum};
use pulsegw_admin::{reload_from_disk, serve_admin, AdminApp, AdminSurface};
use pulsegw_config::{build_table, load_from_file, validate_admin_token, SecretRef, SecretRegistry};
use pulsegw_core::AppState;
use pulsegw_metrics::{init_tracing, install_prometheus_recorder};
use pulsegw_proxy::{ensure_crypto_provider, ProxyServer};
use tracing::{info, warn};

/// Process role: combined (default), data-plane only, or control-plane only.
#[derive(Clone, Copy, Debug, Default, ValueEnum)]
enum Role {
    /// Proxy + full Admin API (single process).
    #[default]
    All,
    /// Data plane: proxy + config watch + observability Admin (health/metrics).
    Data,
    /// Control plane: full Admin API with disk persist; no proxy.
    Control,
}

#[derive(Debug, Parser)]
#[command(name = "pulsegw", about = "PulseGW — high-performance API Gateway")]
struct Cli {
    /// Path to gateway YAML/JSON configuration.
    #[arg(short, long, default_value = "configs/gateway.example.yaml")]
    config: PathBuf,
    /// Poll config mtime and hot-reload (GitOps). 0 disables.
    #[arg(long, default_value_t = 2)]
    config_watch_secs: u64,
    /// Process role for control/data plane isolation.
    #[arg(long, value_enum, default_value_t = Role::All)]
    role: Role,
}

fn file_mtime(path: &std::path::Path) -> Option<std::time::SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

fn spawn_config_watcher(state: AppState, path: PathBuf, interval_secs: u64) {
    if interval_secs == 0 {
        return;
    }
    tokio::spawn(async move {
        let mut last = file_mtime(&path);
        let interval = Duration::from_secs(interval_secs.max(1));
        loop {
            tokio::time::sleep(interval).await;
            let now = file_mtime(&path);
            if now.is_some() && now != last {
                let _guard = state.write_lock.lock().await;
                match reload_from_disk(&state) {
                    Ok(resp) => {
                        info!(
                            path = %path.display(),
                            routes = resp.routes,
                            upstreams = resp.upstreams,
                            "config file changed; reloaded"
                        );
                        last = now;
                    }
                    Err((status, body)) => {
                        warn!(
                            path = %path.display(),
                            %status,
                            error = %body.0,
                            "config reload from watcher failed"
                        );
                    }
                }
            }
        }
    });
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    init_tracing("info");
    ensure_crypto_provider();
    let cli = Cli::parse();

    let mut config = load_from_file(&cli.config)
        .with_context(|| format!("loading config from {}", cli.config.display()))?;

    if let Ok(token) = std::env::var("PULSEGW_ADMIN_TOKEN") {
        if !token.trim().is_empty() {
            info!("overriding admin token from PULSEGW_ADMIN_TOKEN");
            config.admin.token = token;
        }
    }
    if let Ok(addr) = std::env::var("PULSEGW_ADMIN_ADDRESS") {
        if !addr.trim().is_empty() {
            info!(%addr, "overriding admin address from PULSEGW_ADMIN_ADDRESS");
            config.admin.address = addr;
        }
    }

    // Resolve admin.token secret refs before serving; fail closed on empty/insecure values.
    if SecretRef::looks_like_ref(&config.admin.token) {
        let secrets = SecretRegistry::default();
        let resolved = secrets
            .resolve_raw(&config.admin.token)
            .map_err(|e| anyhow::anyhow!("admin.token secret resolve failed: {e}"))?
            .ok_or_else(|| anyhow::anyhow!("admin.token secret ref did not resolve"))?;
        config.admin.token = resolved;
    }
    validate_admin_token(&config.admin.token)
        .map_err(|e| anyhow::anyhow!("insecure or missing admin token: {e}"))?;

    let table = build_table(&config)?;
    let mut state = AppState::from_gateway(table, &config, Some(cli.config.clone()));

    // Control plane must write YAML so data-plane watchers / sidecars pick up Admin CRUD.
    if matches!(cli.role, Role::Control) {
        state = state.with_persist_to_disk(true);
        info!("control role: config disk persist enabled");
    }

    if let Some(lic) = config.admin.license.as_ref() {
        pulsegw_admin::check_license(&lic.path, lic.enforce)
            .map_err(|e| anyhow::anyhow!("license: {e}"))?;
    }

    let metrics = install_prometheus_recorder().ok().map(Arc::new);

    let admin_addr: SocketAddr = config
        .admin
        .address
        .parse()
        .with_context(|| format!("invalid admin address {}", config.admin.address))?;

    info!(
        role = ?cli.role,
        admin = %admin_addr,
        listeners = config.listeners.len(),
        routes = config.routes.len(),
        upstreams = config.upstreams.len(),
        config = %cli.config.display(),
        watch_secs = cli.config_watch_secs,
        "starting PulseGW"
    );

    let watch_secs = match cli.role {
        Role::Control => 0, // control owns writes; no need to re-read own file
        Role::Data | Role::All => cli.config_watch_secs,
    };
    spawn_config_watcher(state.clone(), cli.config.clone(), watch_secs);

    let listeners = config.listeners.clone();
    let admin = AdminApp::new(state.clone(), metrics);

    match cli.role {
        Role::All => {
            let proxy = ProxyServer::new(state.clone());
            tokio::select! {
                res = proxy.serve_listeners(listeners) => res?,
                res = serve_admin(admin, admin_addr, AdminSurface::Full) => res?,
            }
        }
        Role::Data => {
            let proxy = ProxyServer::new(state.clone());
            tokio::select! {
                res = proxy.serve_listeners(listeners) => res?,
                res = serve_admin(admin, admin_addr, AdminSurface::Observability) => res?,
            }
        }
        Role::Control => {
            serve_admin(admin, admin_addr, AdminSurface::Full).await?;
        }
    }

    Ok(())
}
