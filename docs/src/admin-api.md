# Admin API

Bearer token required (YAML `admin.token` or `PULSEGW_ADMIN_TOKEN`), except `GET /admin/health` (probes).

| Method | Path | Description |
|--------|------|-------------|
| GET | `/admin/health` | Liveness (unauthenticated) |
| GET | `/admin/metrics` | Prometheus (authenticated) |
| GET/POST | `/admin/routes` | List / upsert |
| GET/PUT/DELETE | `/admin/routes/{id}` | CRUD |
| GET/POST | `/admin/upstreams` | List / upsert |
| GET/PUT/DELETE | `/admin/upstreams/{id}` | CRUD |
| GET | `/admin/upstreams/{id}/peers` | Live peer health / circuit |
| POST | `/admin/config/reload` | Reload YAML from disk (GitOps) |
| GET/POST | `/admin/consumers` | Consumers |
| DELETE | `/admin/consumers/{username}` | Delete consumer |
| POST | `/admin/plugins/wasm` | Validate WASM module path |

Config file mtime is also polled (`--config-watch-secs`, default `2`; `0` disables).

Admin mutations update memory only unless `PULSEGW_PERSIST_CONFIG=1`. Listener / `admin.address` changes on disk → reload returns **409** (restart required). Routes may set `hosts: []` (any) or explicit hostnames.
