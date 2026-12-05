# Quotas & consumer keys

Enterprise E6: soft limits per tenant (or consumer/route) plus hashed API key lifecycle.

## Tenant quotas

Set via Admin or YAML:

```yaml
tenants:
  - id: payments
    quotas:
      qps: 1000
      concurrent: 200
      monthly_requests: 50000000
      ai_tokens_per_day: 10000000
```

| Method | Path | Role |
|--------|------|------|
| GET | `/admin/tenants/{id}/quotas` | viewer (membership) |
| PUT | `/admin/tenants/{id}/quotas` | admin |

Attach the **`quota`** plugin on routes that should enforce these limits (`key_by: tenant` by default). Optional config overrides (`qps`, `concurrent`, …) take precedence over the tenant record.

Exceeded quotas return **429** with:

- `Retry-After`
- `X-RateLimit-Limit` / `X-RateLimit-Remaining` / `X-RateLimit-Reset`

Metric: `pulsegw_quota_exceeded_total{tenant,dimension}`.

## Consumer API keys

Legacy `consumer.api_key` still works (plaintext in config). Prefer hashed keys:

| Method | Path | Notes |
|--------|------|--------|
| POST | `/admin/consumers/{username}/keys` | **201** `{ key_id, api_key, created_at, prefix }` — plaintext once |
| POST | `/admin/consumers/{username}/keys/{key_id}/revoke` | Sets `revoked_at` |
| POST | `/admin/consumers/{username}/keys/{key_id}/rotate` | Revoke + issue new key |

Stored shape:

```yaml
consumers:
  - username: bob
    keys:
      - id: key_…
        key_hash: "<sha256 hex>"
        prefix: "pgw_a1b2"
        created_at: "2026-03-01T12:00:00.000Z"
        revoked_at: null
```

`key-auth` accepts either the legacy plaintext `api_key` or any active hashed key.
