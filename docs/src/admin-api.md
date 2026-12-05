# Admin API

Bearer token required (YAML `admin.token` or `PULSEGW_ADMIN_TOKEN`).

| Method | Path | Description |
|--------|------|-------------|
| GET | `/admin/health` | Liveness |
| GET | `/admin/metrics` | Prometheus |
| GET/POST | `/admin/routes` | List / upsert |
| GET/PUT/DELETE | `/admin/routes/{id}` | CRUD |
| GET/POST | `/admin/upstreams` | List / upsert |
| GET/PUT/DELETE | `/admin/upstreams/{id}` | CRUD |
| GET/POST | `/admin/consumers` | Consumers |
| DELETE | `/admin/consumers/{username}` | Delete consumer |
| POST | `/admin/plugins/wasm` | Validate WASM module path |
