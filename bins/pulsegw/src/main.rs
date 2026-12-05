use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use clap::Parser;
use pulsegw_admin::{reload_from_disk, serve_admin, AdminApp};
use pulsegw_config::{build_table, load_from_file};
use pulsegw_core::AppState;
use pulsegw_metrics::{init_tracing, install_prometheus_recorder};
use pulsegw_proxy::{ensure_crypto_provider, ProxyServer};
use tracing::{info, warn};

#[derive(Debug, Parser)]
#[command(name = "pulsegw", about = "PulseGW — high-performance API Gateway")]
struct Cli {
    /// Path to gateway YAML/JSON configuration.
    #[arg(short, long, default_value = "configs/gateway.example.yaml")]
    config: PathBuf,
    /// Poll config mtime and hot-reload (GitOps). 0 disables.
    #[arg(long, default_value_t = 2)]
    config_watch_secs: u64,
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

    let table = build_table(&config)?;
    let state = AppState::from_gateway(table, &config, Some(cli.config.clone()));

    let metrics = install_prometheus_recorder().ok().map(Arc::new);

    let admin_addr: SocketAddr = config
        .admin
        .address
        .parse()
        .with_context(|| format!("invalid admin address {}", config.admin.address))?;

    info!(
        admin = %admin_addr,
        listeners = config.listeners.len(),
        routes = config.routes.len(),
        upstreams = config.upstreams.len(),
        config = %cli.config.display(),
        watch_secs = cli.config_watch_secs,
        "starting PulseGW"
    );

    spawn_config_watcher(state.clone(), cli.config.clone(), cli.config_watch_secs);

    let listeners = config.listeners.clone();
    let proxy = ProxyServer::new(state.clone());
    let admin = AdminApp {
        state: state.clone(),
        metrics,
    };

    tokio::select! {
        res = proxy.serve_listeners(listeners) => res?,
        res = serve_admin(admin, admin_addr) => res?,
    }

    Ok(())
}
