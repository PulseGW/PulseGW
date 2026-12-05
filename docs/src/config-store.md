# Versioned config store

Enterprise E3: every successful Admin mutation (and import/reload/rollback) appends an immutable snapshot. The first backend is **in-memory** (per control-plane process); Postgres/etcd adapters are planned next.

## Concepts

| Term | Meaning |
|------|---------|
| `version` | Monotonic `u64` starting at `1` on process boot |
| `hash` | Fingerprint of the full `GatewayConfig` JSON |
| `If-Match` | Optional optimistic lock; mismatch → **409** `stale_version` |
| Header `X-PulseGW-Config-Version` | New version after a mutating call |

Boot seeds **v1** from the loaded YAML (`actor=bootstrap`).

## API

| Method | Path | Min role | Notes |
|--------|------|----------|--------|
| GET | `/admin/config` | viewer | `{ version, hash, routes, upstreams, consumers, backend }` |
| GET | `/admin/config/versions?limit=20` | viewer | Newest first |
| GET | `/admin/config/versions/{v}` | viewer | Meta + full `payload` |
| GET | `/admin/config/export?format=json\|yaml` | viewer | Live config |
| POST | `/admin/config/import` | admin | Body: JSON or YAML gateway config |
| POST | `/admin/config/versions/{v}/rollback` | admin | Applies snapshot; creates a **new** version |
| POST | `/admin/config/reload` | admin | Disk YAML → live + new version |

Listener binds and `admin.address` still cannot hot-change (**409**, restart required).

### Optimistic concurrency

```bash
# Read current
curl -sH "Authorization: Bearer $TOKEN" http://127.0.0.1:9180/admin/config
# {"version":2,...}

curl -X POST -H "Authorization: Bearer $TOKEN" -H "If-Match: 2" \
  -H "Content-Type: application/json" \
  -d @route.json \
  http://127.0.0.1:9180/admin/routes
# 200 + X-PulseGW-Config-Version: 3

curl -X POST -H "Authorization: Bearer $TOKEN" -H "If-Match: 2" \
  -H "Content-Type: application/json" \
  -d @route.json \
  http://127.0.0.1:9180/admin/routes
# 409 {"error":"stale_version","current":3,"if_match":2}
```

`If-Match` is optional; omitted → last-write-wins (still versions).

## Limits (current)

- Store is process-local — multi-replica CP does not yet share versions (E3.7/E3.8).
- Capacity defaults to **256** snapshots (ring).
- Prefer GitOps YAML as long-term source of truth; use versions for rollback / audit trail inside the running CP.

See also [Admin RBAC & audit](./rbac.md) and [ENTERPRISE_BACKLOG.md](../../ENTERPRISE_BACKLOG.md).
