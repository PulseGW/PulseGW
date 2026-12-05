# Admin API

Base URL example: `http://127.0.0.1:9180`.

## Authentication

Bearer token = YAML `admin.token` or `PULSEGW_ADMIN_TOKEN`, **or** (when configured) a JWT validated via `admin.oidc`. See [Authentication](./authentication.md).

| Path | Auth |
|------|------|
| `GET /admin/health` | None |
| `GET /admin/auth/methods` | None |
| All other `/admin/*` | Bearer |

`--role data` exposes a reduced surface (health, metrics, read-only lists). `--role control` / `all` expose full CRUD.

## Endpoints

| Method | Path | Description |
|--------|------|-------------|
| GET | `/admin/health` | Liveness + counts + `persist_to_disk` / `writable` / `surface` |
| GET | `/admin/auth/methods` | `{ "token": true, "oidc": {…}\|null }` |
| GET | `/admin/metrics` | Prometheus text |
| GET | `/admin/plugins` | Built-in plugin schemas for Admin UI forms |
| GET | `/admin/listeners` | Read-only listener binds (TLS / protocol) |
| GET/POST | `/admin/routes` | List / upsert |
| GET/PUT/DELETE | `/admin/routes/{id}` | CRUD |
| GET/POST | `/admin/upstreams` | List / upsert |
| GET/PUT/DELETE | `/admin/upstreams/{id}` | CRUD |
| GET | `/admin/upstreams/{id}/peers` | Live peer health / circuit / conns |
| POST | `/admin/config/reload` | Reload YAML from disk |
| GET/POST | `/admin/consumers` | List / upsert |
| PUT/DELETE | `/admin/consumers/{username}` | Upsert / delete |
| POST | `/admin/plugins/wasm` | Validate WASM module path |

## Bodies

Upsert bodies match config shapes ([Configuration](./configuration.md)): `Route`, `Upstream` (including `discovery`), `Consumer`.

CORS: mirrors request origin; methods GET/POST/PUT/DELETE/OPTIONS; header `Authorization`.

## Reload semantics

- Success: new `RoutingTable` swapped via `arc-swap`
- **409:** listener / admin bind change requires restart
- Persist: off unless `PULSEGW_PERSIST_CONFIG=1` (or `--role control`)

File watch: `--config-watch-secs` (default `2`).
