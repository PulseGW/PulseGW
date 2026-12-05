# GitOps change requests

Enterprise E7: draft → approve → apply for production config changes.

## Config

```yaml
admin:
  token: "…"
  gitops:
    require_approval: true          # non-superadmin CRUD → 423 Locked
    webhook_token: "ci-secret"      # POST /admin/gitops/webhook
    auto_apply_webhook: false       # true = approve+apply in one step
```

Static admin token remains **superadmin** break-glass (direct mutations still allowed).

## API

| Method | Path | Role | Notes |
|--------|------|------|--------|
| GET | `/admin/changes?status=pending` | viewer | List |
| GET | `/admin/changes/{id}` | viewer | Detail + redacted snapshot |
| POST | `/admin/changes` | operator | `{ comment, snapshot? }` → pending |
| POST | `/admin/changes/{id}/approve` | admin | pending → approved |
| POST | `/admin/changes/{id}/reject` | admin | `{ reason }` |
| POST | `/admin/changes/{id}/apply` | admin | approved → live config version |
| POST | `/admin/gitops/webhook` | operator + `X-PulseGW-Gitops-Token` | YAML/JSON body |

Apply produces a new config store version and audit `change.apply`.

## Built-in policy gate

Create/apply reject snapshots that enable incompatible plugin pairs on the same route:

- `jwt-auth` + `oidc-auth`
- `api-key-auth` + `key-auth`

Response: **400** `{ "code": "policy_denied", … }`.
