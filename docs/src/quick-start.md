# Quick start

Pick one path: **Compose (recommended)** or **cargo**.

## Docker Compose (local workspace)

With sibling checkouts `PulseGW`, `PulseGW-Admin`, and `PulseGW-Docker`:

```bash
cd PulseGW-Docker
make up-local          # builds from local source
make smoke             # admin health + GET /get via httpbin
```

| Port | Service |
|------|---------|
| `8080` | Proxy |
| `9180` | Admin API |
| `8081` | Admin UI |

```bash
curl -H "Authorization: Bearer pulsegw-dev-token" http://127.0.0.1:9180/admin/health
curl http://127.0.0.1:8080/get
curl -H "X-API-Key: demo-key-1" http://127.0.0.1:8080/headers
```

Admin UI: http://127.0.0.1:8081 — paste token `pulsegw-dev-token`.

Stop: `make down-local`.

Published images (tag releases): `ghcr.io/keremzytn/pulsegw:0.1.0`, `pulsegw-admin:0.1.0`. Prefer `make up-local` when testing `main`.

## Cargo (dev)

```bash
# Terminal A — mock upstream matching gateway.example.yaml
python3 -m http.server 9000

# Terminal B
cargo build --release
cargo run -- --config configs/gateway.example.yaml
```

- **Proxy:** `0.0.0.0:8080`
- **Admin:** `127.0.0.1:9180` (Bearer `pulsegw-dev-token`)

```bash
curl http://127.0.0.1:8080/echo/hello
curl -H "Authorization: Bearer pulsegw-dev-token" http://127.0.0.1:9180/admin/health
```

## Useful env vars

| Variable | Purpose |
|----------|---------|
| `PULSEGW_ADMIN_TOKEN` | Override YAML `admin.token` |
| `PULSEGW_ADMIN_ADDRESS` | Override admin bind (sidecars) |
| `PULSEGW_REDIS_URL` | Shared `rate-limit` (Compose sets `redis://redis:6379`) |
| `PULSEGW_PERSIST_CONFIG=1` | Admin CRUD writes YAML back to disk |
| `RUST_LOG` | e.g. `info`, `pulsegw=debug` |
| `OTEL_EXPORTER_OTLP_ENDPOINT` | OTLP traces |

## Docs locally

```bash
cd docs && mdbook serve
# http://127.0.0.1:3000
```

Next: [Configuration](./configuration.md) · [Deployment](./deployment.md) · [Cookbook](./cookbook.md)
