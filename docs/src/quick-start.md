# Quick start

Pick one path: **Compose (recommended)** or **cargo**.

## Docker Compose (local workspace)

With sibling checkouts `PulseGW`, `PulseGW-Admin`, and `PulseGW-Docker`:

```bash
cd PulseGW-Docker
cp .env.example .env
echo "PULSEGW_ADMIN_TOKEN=$(openssl rand -hex 32)" >> .env
echo "REDIS_PASSWORD=$(openssl rand -hex 16)" >> .env
echo "PULSEGW_DEMO_API_KEY=$(openssl rand -hex 16)" >> .env
make up-local          # builds from local source
make smoke             # admin health + GET /get via httpbin
```

| Port | Service |
|------|---------|
| `8080` | Proxy |
| `9180` | Admin API |
| `8081` | Admin UI |

```bash
source .env
curl -H "Authorization: Bearer $PULSEGW_ADMIN_TOKEN" http://127.0.0.1:9180/admin/health
curl http://127.0.0.1:8080/get
curl -H "X-API-Key: $PULSEGW_DEMO_API_KEY" http://127.0.0.1:8080/headers
```

Admin UI: http://127.0.0.1:8081 — paste `$PULSEGW_ADMIN_TOKEN`.

Stop: `make down-local`.

Published images (tag releases): `ghcr.io/keremzytn/pulsegw:0.1.0`, `pulsegw-admin:0.1.0`. Prefer `make up-local` when testing `main`.

## Cargo (dev)

```bash
# Terminal A — mock upstream matching gateway.example.yaml
python3 -m http.server 9000

# Terminal B
export PULSEGW_ADMIN_TOKEN="$(openssl rand -hex 32)"
cargo build --release
cargo run -- --config configs/gateway.example.yaml
```

- **Proxy:** `0.0.0.0:8080`
- **Admin:** `127.0.0.1:9180` (Bearer `$PULSEGW_ADMIN_TOKEN`)

```bash
curl http://127.0.0.1:8080/echo/hello
curl -H "Authorization: Bearer $PULSEGW_ADMIN_TOKEN" http://127.0.0.1:9180/admin/health
```

## Useful env vars

| Variable | Purpose |
|----------|---------|
| `PULSEGW_ADMIN_TOKEN` | **Required** admin Bearer (or set `admin.token` to a unique secret / secret ref) |
| `PULSEGW_ADMIN_ADDRESS` | Override admin bind (sidecars) |
| `PULSEGW_DEMO_API_KEY` | Demo `/headers` (Compose) / `/secure/*` (example) API key |
| `PULSEGW_REDIS_URL` | Shared `rate-limit` (Compose sets `redis://redis:6379`) |
| `PULSEGW_PERSIST_CONFIG=1` | Admin CRUD writes YAML back to disk |
| `RUST_LOG` | e.g. `info`, `pulsegw=debug` |
