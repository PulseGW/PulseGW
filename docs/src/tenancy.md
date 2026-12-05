# Multi-tenancy (workspaces)

Enterprise E5: Admin resources can belong to a **tenant**. Operators only mutate workspaces they belong to; `superadmin` / static token is unrestricted.

## Config

```yaml
tenants:
  - id: payments
    display_name: Payments
    members:
      - subject: alice@corp
        role: operator

routes:
  - id: checkout
    tenant: payments
    uri: /checkout/*
    upstream_id: checkout-svc
```

`tenant` is optional on `routes`, `upstreams`, and `consumers`. Omitted = **global** (only `superadmin` may write).

## Admin API

| Method | Path | Role | Notes |
|--------|------|------|--------|
| GET | `/admin/tenants` | viewer | Membership-filtered |
| POST/PUT/DELETE | `/admin/tenants…` | superadmin | Workspace CRUD |
| PUT | `/admin/tenants/{id}/members` | superadmin | Replace members |
| GET/PUT | `/admin/tenants/{id}/quotas` | viewer / admin | Soft limits — see [Quotas](./quotas.md) |
| GET | `/admin/routes?tenant=payments` | viewer | Also `X-PulseGW-Tenant` |

`/admin/me` includes `tenants: […]` for UI switchers.

## Rules

- List/get: non-members cannot see another tenant’s resources; global resources remain readable.
- Write: non-`superadmin` must set `tenant` to a workspace they belong to.
- Delete tenant: **409** if any route/upstream/consumer still references it.

See [RBAC](./rbac.md) and [ENTERPRISE_BACKLOG.md](../../ENTERPRISE_BACKLOG.md).
