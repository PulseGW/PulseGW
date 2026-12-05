use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Context;
use clap::Parser;
use pulsegw_admin::{serve_admin, AdminApp};
use pulsegw_config::{build_table, load_from_file};
use pulsegw_core::AppState;
use pulsegw_metrics::{init_tracing, install_prometheus_recorder};
use pulsegw_proxy::{ensure_crypto_provider, ProxyServer};
use tracing::info;

#[derive(Debug, Parser)]
#[command(name = "pulsegw", about = "PulseGW — high-performance API Gateway")]
struct Cli {
    /// Path to gateway YAML/JSON configuration.
    #[arg(short, long, default_value = "configs/gateway.example.yaml")]
    config: PathBuf,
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
        "starting PulseGW"
    );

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
