# Enterprise demo walkthrough (~10 min)

Verified against **v0.1.0** (Compose local + kind/Helm smoke).

## 0. Start

```bash
cd PulseGW-Docker
make up-local
# Admin API :9180 · Proxy :8080 · UI :8081
export TOKEN="${PULSEGW_ADMIN_TOKEN:?set PULSEGW_ADMIN_TOKEN}"
export ADMIN=http://127.0.0.1:9180
```

UI: http://127.0.0.1:8081 — bearer `$PULSEGW_ADMIN_TOKEN`.

## 1. Login / identity

```bash
curl -sH "Authorization: Bearer $TOKEN" $ADMIN/admin/me
curl -s $ADMIN/admin/auth/methods
```

Expect `role=superadmin`, `auth=token`. (OIDC/SAML appear when configured in gateway YAML.)

## 2. Tenant + quota

```bash
curl -sH "Authorization: Bearer $TOKEN" -H 'Content-Type: application/json' \
  -d '{"id":"acme","display_name":"Acme"}' $ADMIN/admin/tenants

curl -sH "Authorization: Bearer $TOKEN" -H 'Content-Type: application/json' \
  -d '{"requests_per_minute":120}' $ADMIN/admin/tenants/acme/quotas
```

In the UI: **Tenants** → create / set quota; filter workspace.

## 3. GitOps change (optional gate)

With `admin.gitops.require_approval: true`, direct CRUD returns **423**. Demo flow:

1. `POST /admin/changes` with a route patch  
2. Approve → apply  
3. Confirm `X-PulseGW-Config-Version` bumps and **Changes** page shows history  

Without the gate, create a route in **Routes** and note the config version on **Overview**.

## 4. AI usage / FinOps

```bash
curl -sH "Authorization: Bearer $TOKEN" $ADMIN/admin/usage/ai
# UI: AI usage page — budgets / export when tenant AI policy is set
```

## 5. Config backup

```bash
curl -sH "Authorization: Bearer $TOKEN" $ADMIN/admin/config
curl -sH "Authorization: Bearer $TOKEN" -o backup.json $ADMIN/admin/config/backup
```

Show `backend` (`memory` / `file` / `postgres`) and version ring.

## Talking points

| Theme | Evidence |
|-------|----------|
| Access control | RBAC roles, OIDC/SAML, break-glass token |
| Change mgmt | Versioned config, GitOps approve/apply, audit |
| Multi-tenant | Tenants, quotas, scoped lists |
| AI gateway | Usage export, budgets, redaction plugins |
| Supply chain | GitHub Release + cosign bundle + SBOM artifact |
| Deploy | Helm charts + `ghcr.io/keremzytn/pulsegw:0.1.0` |

## Cleanup

```bash
make down-local
# if kind smoke cluster exists:
# kind delete cluster --name pulsegw-smoke
```
