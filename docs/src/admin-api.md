# Admin API

Base URL example: `http://127.0.0.1:9180`.

## Authentication

Bearer token = YAML `admin.token` or `PULSEGW_ADMIN_TOKEN`, **or** (when configured) a JWT validated via `admin.oidc`. See [Authentication](./authentication.md).

| Path | Auth |
|------|------|
| `GET /admin/health` | None |
| `GET /admin/auth/methods` | None |
| All other `/admin/*` | Bearer + RBAC |

`--role data` exposes a reduced surface (health, metrics, read-only lists). `--role control` / `all` expose full CRUD. Role matrix: [RBAC & audit](./rbac.md).

## Endpoints

| Method | Path | Description |
|--------|------|-------------|
| GET | `/admin/health` | Liveness + counts + `persist_to_disk` / `writable` / `surface` |
| GET | `/admin/auth/methods` | `{ "token": true, "oidc": {…}\|null, "rbac": bool }` |
| GET | `/admin/me` | Caller `{ subject, role, auth, tenants }` |
| GET | `/admin/audit` | Recent Admin mutation events |
| GET | `/admin/config` | Current config version status |
| GET | `/admin/config/versions` | Version list (newest first) |
| GET | `/admin/config/versions/{v}` | Snapshot meta + payload |
| GET | `/admin/config/export` | Live config (`?format=json\|yaml`) |
| GET | `/admin/config/backup` | Full version history backup |
| POST | `/admin/config/import` | Replace live config from body |
| POST | `/admin/config/restore` | Restore from backup (admin) |
| POST | `/admin/config/versions/{v}/rollback` | Restore snapshot (new version) |
| GET | `/admin/ha` | CP leader election status |
| GET/POST | `/admin/changes` | List / create change requests |
| GET | `/admin/changes/{id}` | Change detail |
| POST | `/admin/changes/{id}/approve` | Approve (admin) |
| POST | `/admin/changes/{id}/reject` | Reject (admin) |
| POST | `/admin/changes/{id}/apply` | Apply approved snapshot (admin) |
| POST | `/admin/gitops/webhook` | CI webhook import (`X-PulseGW-Gitops-Token`) |
| GET | `/admin/secrets` | Secret binding metadata (no values) |
| POST | `/admin/secrets/bindings` | Upsert binding |
| DELETE | `/admin/secrets/{name}` | Delete binding |
| POST | `/admin/secrets/{name}/rotate` | Re-resolve + version bump |
| GET | `/admin/metrics` | Prometheus text |
| GET | `/admin/plugins` | Built-in plugin schemas for Admin UI forms |
| GET | `/admin/listeners` | Read-only listener binds (TLS / protocol) |
| GET/POST | `/admin/routes` | List / upsert |
| GET/PUT/DELETE | `/admin/routes/{id}` | CRUD |
| GET/POST | `/admin/upstreams` | List / upsert |
| GET/PUT/DELETE | `/admin/upstreams/{id}` | CRUD |
| GET | `/admin/upstreams/{id}/peers` | Live peer health / circuit / conns |
| POST | `/admin/config/reload` | Reload YAML from disk |
| GET/POST | `/admin/tenants` | List / upsert workspaces |
| GET/PUT/DELETE | `/admin/tenants/{id}` | Tenant CRUD |
| GET/PUT | `/admin/tenants/{id}/quotas` | Soft quotas (PUT = admin) |
| GET/PUT | `/admin/tenants/{id}/ai-policy` | AI model/budget policy (PUT = admin) |
| GET | `/admin/usage/ai` | AI usage rollups + cache hit ratio |
| GET | `/admin/usage/ai/export` | Same (`?format=csv`) |
| GET/POST | `/admin/consumers` | List / upsert |
| PUT/DELETE | `/admin/consumers/{username}` | Upsert / delete |
| POST | `/admin/consumers/{username}/keys` | Generate hashed API key (plaintext once) |
| POST | `/admin/consumers/{username}/keys/{key_id}/revoke` | Revoke key |
| POST | `/admin/consumers/{username}/keys/{key_id}/rotate` | Revoke + issue new |
| POST | `/admin/plugins/wasm` | Validate WASM module path |

Mutations set `X-PulseGW-Audit-Id` and `X-PulseGW-Config-Version`. Optional request header `If-Match: <version>` → **409** `stale_version` on mismatch. Forbidden → **403** + `X-PulseGW-Required-Role`. Details: [config store](./config-store.md), [RBAC](./rbac.md).

## Bodies

Upsert bodies match config shapes ([Configuration](./configuration.md)): `Route`, `Upstream` (including `discovery`), `Consumer`.

CORS: mirrors request origin; methods GET/POST/PUT/DELETE/OPTIONS; header `Authorization`.

## Reload semantics

- Success: new `RoutingTable` swapped via `arc-swap`
- **409:** listener / admin bind change requires restart
- Persist: off unless `PULSEGW_PERSIST_CONFIG=1` (or `--role control`)

File watch: `--config-watch-secs` (default `2`).
