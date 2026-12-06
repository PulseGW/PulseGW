# Admin RBAC & audit

Enterprise control-plane access control for the Admin API and UI.

## Roles

| Role | Capabilities |
|------|----------------|
| `viewer` | Read routes/upstreams/consumers/listeners/metrics/audit/`/admin/me` |
| `operator` | viewer + route/upstream/consumer CRUD |
| `admin` | operator + `POST /admin/config/reload`, `POST /admin/plugins/wasm` |
| `superadmin` | admin + future tenant/RBAC management |

Static `admin.token` is always **`superadmin`** (break-glass / automation).

## Configuration

When `admin.rbac` is **omitted**, authenticated OIDC users keep full access (backward compatible).

When set, OIDC JWT claim values are mapped to roles (highest match wins):

```yaml
admin:
  token: "env:PULSEGW_ADMIN_TOKEN"
  oidc:
    discovery_url: "https://idp.example/.well-known/openid-configuration"
    client_id: "pulsegw-admin"
    audience: "pulsegw-admin"
  rbac:
    claim: groups          # or roles
    default_role: viewer
    map:
      pulsegw-viewers: viewer
      pulsegw-operators: operator
      pulsegw-admins: admin
      pulsegw-superadmins: superadmin
```

## Endpoints

| Method | Path | Min role | Notes |
|--------|------|----------|--------|
| GET | `/admin/me` | viewer | `{ subject, role, auth, tenants }` |
| GET | `/admin/audit` | viewer | Filter: `since`, `actor`, `action`, `limit` |
| GET | `/admin/*` lists | viewer | |
| POST/PUT/DELETE | routes/upstreams/consumers | operator | Sets `X-PulseGW-Audit-Id` |
| POST | `/admin/config/reload` | admin | |
| POST | `/admin/plugins/wasm` | admin | |

Insufficient role → **403** `{ "error":"forbidden","required_role":"…" }` and header `X-PulseGW-Required-Role`. Denied attempts are audited as `result=denied`.

## Audit log

Successful mutations append an in-memory ring buffer event (also emitted on the `pulsegw_audit` tracing target as JSON-friendly fields).

```bash
curl -H "Authorization: Bearer $TOKEN" \
  'http://127.0.0.1:9180/admin/audit?limit=20'
```

Persistence / SIEM sinks are tracked in [ENTERPRISE_BACKLOG.md](../../ENTERPRISE_BACKLOG.md) (E2).
