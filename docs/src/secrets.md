# Secrets

Enterprise E4: keep credentials out of plain YAML by using **secret refs**. Values are resolved at apply time; Admin GET responses redact concrete secrets (`***`) while leaving refs visible.

## Ref syntax

| Ref | Example | Resolver |
|-----|---------|----------|
| Env | `env:OPENAI_API_KEY` | Process environment |
| File | `file:/run/secrets/openai` | File contents (trim trailing newline) |
| Binding | `secret://binding/openai` | Named Admin binding → another ref |
| Vault KV v2 | `secret://vault/secret/ai#api_key` | `VAULT_ADDR` + `VAULT_TOKEN` |

Any string field in gateway config (plugin config, `consumers[].api_key`, `admin.token`, …) may use a ref.

```yaml
consumers:
  - username: alice
    api_key: "env:ALICE_API_KEY"

routes:
  - id: llm
    uri: /v1/*
    upstream_id: openai
    plugins:
      - name: jwt-auth
        config:
          algorithm: HS256
          secret: "file:/run/secrets/jwt-hs256"
```

## Admin API

| Method | Path | Role | Notes |
|--------|------|------|--------|
| GET | `/admin/secrets` | viewer | Binding metadata + `resolved` flag (no values) |
| POST | `/admin/secrets/bindings` | admin | `{ name, ref, tenant?, description? }` |
| DELETE | `/admin/secrets/{name}` | admin | Drop binding |
| POST | `/admin/secrets/{name}/rotate` | admin | Re-resolve live config + new version |

Rotate re-applies the current authored snapshot through the secret registry (useful after Vault/env rotation).

## Redaction

- `GET /admin/consumers`, routes, config export/version payloads: sensitive keys → `***`
- Secret refs (`env:…`, `file:…`, `secret://…`) are **not** redacted so GitOps stays readable

## Ops notes

- Set `VAULT_ADDR` / `VAULT_TOKEN` only on the control plane that resolves Vault refs.
- Prefer External Secrets / Vault Agent to render `file:` mounts in Kubernetes.
- Multi-replica: bindings are process-local today; persist them in config/DB in a later iteration.

See [ENTERPRISE_BACKLOG.md](../../ENTERPRISE_BACKLOG.md) E4.
