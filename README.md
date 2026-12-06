# PulseGW

High-performance, low-latency, dynamically configurable **API Gateway & Reverse Proxy** written in Rust.

**Stack:** `tokio` + `hyper 1.x` + `tower` · `matchit` · `arc-swap` · `axum` Admin API · `governor` · `tracing` / Prometheus

## Quick start

```bash
# Build
cargo build --release

# Required admin token (no insecure default)
export PULSEGW_ADMIN_TOKEN="$(openssl rand -hex 32)"

# Run with example config (expects an upstream on 127.0.0.1:9000)
cargo run -- --config configs/gateway.example.yaml
```

- **Data plane (proxy):** `0.0.0.0:8080`
- **Control plane (admin):** `127.0.0.1:9180` (Bearer `$PULSEGW_ADMIN_TOKEN`)

```bash
curl -H "Authorization: Bearer $PULSEGW_ADMIN_TOKEN" http://127.0.0.1:9180/admin/health
curl http://127.0.0.1:8080/echo/hello
```

## Workspace layout

| Crate | Role |
|-------|------|
| `pulsegw-core` | Domain types, `RoutingTable`, lock-free `AppState` |
| `pulsegw-config` | YAML/JSON load + validate |
| `pulsegw-proxy` | Hyper reverse proxy, LB, health, circuit breaker |
| `pulsegw-admin` | Axum Admin API |
| `pulsegw-plugins` | Plugin trait + auth, traffic, AI (`ai-proxy`), CORS, logging |
| `pulsegw-metrics` | Tracing (+ optional OTLP) + Prometheus |
| `pulsegw` (bin) | Process entrypoint |

Set `OTEL_EXPORTER_OTLP_ENDPOINT` (e.g. `http://localhost:4317`) to export spans via OpenTelemetry.

See [IMPLEMENTATION_PLAN.md](IMPLEMENTATION_PLAN.md) for architecture and phases.

**Docs (mdBook):** `cd docs && mdbook serve` — source in [`docs/src`](docs/src) (configuration, auth, discovery, deployment, cookbook, troubleshooting).  
**WASM plugins:** [`wasm/`](wasm/).  
**Local stack:** sibling [PulseGW-Docker](https://github.com/keremzytn/PulseGW-Docker) → `make up-local && make smoke`.

## Admin API

| Method | Path | Description |
|--------|------|-------------|
| GET | `/admin/health` | Liveness + route/upstream counts |
| GET | `/admin/metrics` | Prometheus scrape |
| GET/POST | `/admin/routes` | List / upsert route |
| GET/PUT/DELETE | `/admin/routes/{id}` | Get / upsert / delete |
| GET/POST | `/admin/upstreams` | List / upsert upstream |
| GET/PUT/DELETE | `/admin/upstreams/{id}` | Get / upsert / delete |

Hot-reload uses `arc-swap`: admin writes rebuild a new `RoutingTable` and atomically swap; in-flight requests keep the previous snapshot.

Routes support optional `hosts` (empty = any). Method mismatch returns **405**. Admin disk write-back is off by default (`PULSEGW_PERSIST_CONFIG=1` to enable); prefer GitOps reload. Listener changes require process restart.

Process roles: `--role all` (default), `--role data` (proxy + observability), `--role control` (Admin CRUD + persist). Override admin bind with `PULSEGW_ADMIN_ADDRESS`.

## Benchmarks

See [docs/BENCHMARKS.md](docs/BENCHMARKS.md) and the performance backlog in [docs/PERFORMANCE.md](docs/PERFORMANCE.md).

```bash
oha -z 30s -c 200 http://127.0.0.1:8080/echo/
wrk -t4 -c200 -d30s http://127.0.0.1:8080/echo/
```

## License

Apache-2.0
