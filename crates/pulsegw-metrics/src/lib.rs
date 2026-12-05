//! Tracing bootstrap (optional OTLP) and Prometheus metrics helpers for PulseGW.

use metrics::{counter, histogram};
use metrics_exporter_prometheus::{PrometheusBuilder, PrometheusHandle};
use opentelemetry::trace::TracerProvider as _;
use opentelemetry_otlp::WithExportConfig;
use opentelemetry_sdk::propagation::TraceContextPropagator;
use opentelemetry_sdk::trace::{Tracer, TracerProvider};
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::{fmt, EnvFilter};

/// Initialize tracing. If `OTEL_EXPORTER_OTLP_ENDPOINT` is set, also export spans via OTLP/gRPC.
pub fn init_tracing(default_level: &str) {
    let filter =
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(default_level));

    let fmt_layer = fmt::layer()
        .with_target(true)
        .with_level(true)
        .compact();

    if let Ok(endpoint) = std::env::var("OTEL_EXPORTER_OTLP_ENDPOINT") {
        if !endpoint.trim().is_empty() {
            match build_otel_tracer(&endpoint) {
                Ok(tracer) => {
                    let otel_layer = tracing_opentelemetry::layer().with_tracer(tracer);
                    tracing_subscriber::registry()
                        .with(filter)
                        .with(fmt_layer)
                        .with(otel_layer)
                        .init();
                    tracing::info!(%endpoint, "OpenTelemetry OTLP exporter enabled");
                    return;
                }
                Err(e) => {
                    eprintln!("otel init failed, falling back to fmt only: {e:#}");
                }
            }
        }
    }

    tracing_subscriber::registry()
        .with(filter)
        .with(fmt_layer)
        .init();
}

fn build_otel_tracer(endpoint: &str) -> anyhow::Result<Tracer> {
    opentelemetry::global::set_text_map_propagator(TraceContextPropagator::new());

    let exporter = opentelemetry_otlp::SpanExporter::builder()
        .with_tonic()
        .with_endpoint(endpoint)
        .build()?;

    let provider = TracerProvider::builder()
        .with_batch_exporter(exporter, opentelemetry_sdk::runtime::Tokio)
        .build();

    let tracer = provider.tracer("pulsegw");
    // Keep provider alive for process lifetime.
    std::mem::forget(provider);
    Ok(tracer)
}

/// Default latency buckets (seconds) for gateway / upstream histograms.
const LATENCY_BUCKETS_SECS: &[f64] = &[
    0.0005, 0.001, 0.0025, 0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0,
];

/// Install Prometheus recorder; scrape via `handle.render()`.
pub fn install_prometheus_recorder() -> anyhow::Result<PrometheusHandle> {
    PrometheusBuilder::new()
        .set_buckets(LATENCY_BUCKETS_SECS)
        .map_err(|e| anyhow::anyhow!("prometheus buckets: {e}"))?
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
