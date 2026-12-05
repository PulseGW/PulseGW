//! Tracing bootstrap and Prometheus metrics helpers for PulseGW.

use metrics::{counter, histogram};
use metrics_exporter_prometheus::{PrometheusBuilder, PrometheusHandle};
use tracing_subscriber::{fmt, EnvFilter};

/// Initialize `tracing-subscriber` with an env filter (default `info`).
pub fn init_tracing(default_level: &str) {
    let filter =
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(default_level));

    fmt()
        .with_env_filter(filter)
        .with_target(true)
        .with_level(true)
        .compact()
        .init();
}

/// Install Prometheus recorder; scrape via `handle.render()`.
pub fn install_prometheus_recorder() -> anyhow::Result<PrometheusHandle> {
    PrometheusBuilder::new()
        .install_recorder()
        .map_err(|e| anyhow::anyhow!("prometheus recorder: {e}"))
}

pub fn record_request(route_id: &str, status: u16, latency_secs: f64) {
    counter!(
        "pulsegw_requests_total",
        "route" => route_id.to_string(),
        "status" => status.to_string()
    )
    .increment(1);
    histogram!(
        "pulsegw_request_duration_seconds",
        "route" => route_id.to_string()
    )
    .record(latency_secs);
}

pub fn record_upstream_error(upstream_id: &str) {
    counter!(
        "pulsegw_upstream_errors_total",
        "upstream" => upstream_id.to_string()
    )
    .increment(1);
}

pub fn record_upstream_latency(upstream_id: &str, latency_secs: f64) {
    histogram!(
        "pulsegw_upstream_duration_seconds",
        "upstream" => upstream_id.to_string()
    )
    .record(latency_secs);
}

pub fn record_circuit_open(upstream_id: &str) {
    counter!(
        "pulsegw_circuit_open_total",
        "upstream" => upstream_id.to_string()
    )
    .increment(1);
}
