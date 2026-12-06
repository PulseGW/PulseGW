# Observability

## Prometheus

`GET /admin/metrics` — **authenticated** (Bearer admin token or OIDC JWT).

Useful series:

| Metric | Meaning |
|--------|---------|
| `pulsegw_requests_total` | Requests |
| `pulsegw_upstream_errors_total` | Upstream failures |
| `pulsegw_upstream_latency_*` | Upstream latency |
| `pulsegw_circuit_open_total` | Circuit opens |
| `pulsegw_ai_prompt_tokens_total{model,source}` | AI prompt tokens |
| `pulsegw_ai_completion_tokens_total` | AI completion tokens |
| `pulsegw_ai_cache_total{result}` | Prompt cache hit/miss |

Scrape from the Admin port (or a metrics-only sidecar role). Pass `Authorization: Bearer …` in the scrape config.

## Health

`GET /admin/health` — unauthenticated JSON `{ "status":"ok", "routes":N, "upstreams":N, "consumers":N, "persist_to_disk":bool, "writable":bool, "surface":"full"|"observability" }` for probes and Admin UI banners.

Live peers: `GET /admin/upstreams/{id}/peers` (auth).

## OpenTelemetry

Set `OTEL_EXPORTER_OTLP_ENDPOINT` (e.g. `http://otel-collector:4317`) to export traces. Request handling is instrumented as `pulsegw.request`.

## Logging

`RUST_LOG` (default `info`). Structured via `tracing`. Plugin access logs from `logging` plugin (`sample_rate` 0.0–1.0 to cut hot-path I/O).

## Upstream connection pool

Outbound Hyper client (env, process start):

| Env | Default | Meaning |
|-----|---------|---------|
| `PULSEGW_POOL_MAX_IDLE_PER_HOST` | `64` | Idle keep-alive conns retained per upstream host |
| `PULSEGW_POOL_IDLE_TIMEOUT_SECS` | `90` | Idle pooled connection lifetime |

Raise idle pool on dedicated load hosts with many concurrent upstreams; laptop benches usually keep defaults.
