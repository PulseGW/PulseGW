use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Context;
use clap::Parser;
use pulsegw_admin::{serve_admin, AdminApp};
use pulsegw_config::{build_table, load_from_file};
use pulsegw_core::AppState;
use pulsegw_metrics::{init_tracing, install_prometheus_recorder};
use pulsegw_proxy::ProxyServer;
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
    let cli = Cli::parse();

    let config = load_from_file(&cli.config)
        .with_context(|| format!("loading config from {}", cli.config.display()))?;

    let table = build_table(&config)?;
    let state = AppState::new(table, config.admin.token.clone());

    let metrics = install_prometheus_recorder().ok().map(Arc::new);

    let proxy_addr: SocketAddr = config.listeners[0]
        .address
        .parse()
        .with_context(|| format!("invalid listener address {}", config.listeners[0].address))?;

    let admin_addr: SocketAddr = config
        .admin
        .address
        .parse()
        .with_context(|| format!("invalid admin address {}", config.admin.address))?;

    info!(
        proxy = %proxy_addr,
        admin = %admin_addr,
        routes = config.routes.len(),
        upstreams = config.upstreams.len(),
        "starting PulseGW"
    );

    let proxy = ProxyServer::new(state.clone());
    let admin = AdminApp {
        state: state.clone(),
        metrics,
    };

    tokio::select! {
        res = proxy.serve(proxy_addr) => res?,
        res = serve_admin(admin, admin_addr) => res?,
    }

    Ok(())
}
