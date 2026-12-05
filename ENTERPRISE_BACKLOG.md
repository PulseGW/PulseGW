# PulseGW — Enterprise Backlog

Kurumsal (large-enterprise) adoption için epic / issue kırılımı, Admin API şeması ve kabul kriterleri.

**Hedef konumlandırma:** yüksek performanslı Rust API gateway + **AI traffic control plane** (policy, audit, tenant isolation, FinOps).

**İlkeler**
- Data plane hot path’e lock / remote I/O ekleme; control plane karmaşıklığı CP’de kalsın.
- GitOps-first kalır: DB/source of truth + versioned config; YAML export/import zorunlu.
- Breaking Admin API değişiklikleri `/admin/v2` altında; mevcut CRUD deprecate edilir, silinmez.
- Her P0 epic’in Admin UI + Helm + docs karşılığı vardır.

Mevcut durum özeti: OIDC/JWT, rate-limit, mTLS dosya path’leri, split CP/DP, Helm/Ingress, AI proxy var. **RBAC, audit, merkezi config store, multi-tenant, secrets manager, WAF, chargeback yok.**

---

## Yol haritası (özet)

| Çeyrek | Epic’ler | Çıktı |
|--------|----------|--------|
| **Q1** | E1 RBAC · E2 Audit · E3 Config Store · E4 Secrets | Security review geçebilir POC |
| **Q2** | E5 Tenancy · E6 Quotas · E7 GitOps approval | Platform ekibi self-service |
| **Q3** | E8 WAF/validation · E9 AI FinOps · E10 HA CP | AI gateway farklılaşması |
| **Q4+** | E11 SAML/SCIM · E12 Compliance pack · E13 Air-gap/LTS | Satış / RFP checklist |

---

## Roller (ortak model)

Tüm Admin endpoint’leri bu rollere bağlanır. Statik `admin.token` = `superadmin` (break-glass).

| Role | Yetki |
|------|--------|
| `viewer` | GET list/get/health/metrics/peers/audit (read) |
| `operator` | viewer + route/upstream/consumer CRUD kendi tenant’ında |
| `admin` | operator + plugin register, reload, quota, secrets bind |
| `superadmin` | admin + tenant CRUD, RBAC mapping, global policy |

OIDC claim mapping (YAML / DB):

```yaml
admin:
  oidc: { ... }
  rbac:
    claim: "groups"          # veya "roles"
    map:
      pulsegw-viewers: viewer
      pulsegw-operators: operator
      pulsegw-admins: admin
      pulsegw-superadmins: superadmin
    default_role: viewer     # bilinen group yoksa
```

---

## Epic E1 — Admin RBAC

**Neden:** Auth olan herkes bugün god-mode; enterprise blocker #1.

### Issues

| ID | Issue | Repo |
|----|-------|------|
| E1.1 | `AdminPrincipal { subject, role, tenant_ids }` middleware; JWT groups → role | PulseGW |
| E1.2 | Endpoint × role matrisi; 403 + `X-PulseGW-Required-Role` | PulseGW |
| E1.3 | `GET /admin/me` — subject, role, tenants | PulseGW |
| E1.4 | Admin UI: role’e göre menü / action gizle | PulseGW-Admin |
| E1.5 | Docs: RBAC matrix + IdP group örnekleri | PulseGW |
| E1.6 | Test: viewer POST → 403; operator CRUD → 200; cross-tenant → 403 | PulseGW |

### Admin API

```http
GET /admin/me
Authorization: Bearer <oidc|token>

200 {
  "subject": "alice@corp",
  "role": "operator",
  "tenants": ["payments", "ai-platform"],
  "auth": "oidc" | "token"
}
```

### Kabul

- Role olmayan / yetersiz role → **403** (401 değil).
- Break-glass token `superadmin`; audit’te `auth=token` işaretlenir.
- Data-plane surface (`--role data`) değişmez; yalnızca control surface RBAC uygular.

---

## Epic E2 — Audit Log

**Neden:** SOC2 / ISO 27001 / PCI’da “who changed what” zorunlu.

### Issues

| ID | Issue | Repo |
|----|-------|------|
| E2.1 | `AuditEvent` modeli + append-only writer (stdout JSON + optional Postgres/file) | PulseGW |
| E2.2 | Her Admin mutation’da event (before/after hash veya diff) | PulseGW |
| E2.3 | `GET /admin/audit` filtre: since, actor, action, resource, tenant | PulseGW |
| E2.4 | Admin UI Audit sayfası | PulseGW-Admin |
| E2.5 | Retention config (`audit.retention_days`) + export endpoint | PulseGW |
| E2.6 | SIEM: OTLP log attribute veya webhook sink | PulseGW |

### Admin API

```http
GET /admin/audit?since=2026-01-01T00:00:00Z&actor=alice@corp&action=route.upsert&limit=100

200 {
  "items": [
    {
      "id": "01J...",
      "ts": "2026-03-01T12:00:00Z",
      "actor": "alice@corp",
      "auth": "oidc",
      "role": "operator",
      "tenant": "payments",
      "action": "route.upsert",
      "resource_type": "route",
      "resource_id": "checkout",
      "result": "ok",
      "config_version": 42,
      "diff": { "priority": { "from": 0, "to": 10 } },
      "request_id": "…"
    }
  ],
  "next_cursor": null
}
```

Mutasyon response header: `X-PulseGW-Audit-Id`.

### Kabul

- Başarısız mutasyonlar da `result=denied|error` ile loglanır.
- Audit okuma en az `viewer`; silme yok (append-only).
- Config version her event’te varsa E3 ile birleşir.

---

## Epic E3 — Distributed Config Store

**Neden:** Multi-replica + concurrent Admin yazma + rollback.

### Issues

| ID | Issue | Repo |
|----|-------|------|
| E3.1 | `ConfigBackend` trait: `File` (mevcut) \| `Postgres` \| `Etcd` | PulseGW |
| E3.2 | Versioned snapshot: `version`, `hash`, `created_by`, `created_at`, `comment` | PulseGW |
| E3.3 | Optimistic concurrency: `If-Match: <version>` → 409 stale | PulseGW |
| E3.4 | `GET/POST /admin/config/versions`, rollback | PulseGW |
| E3.5 | Data plane watch: version poll / NOTIFY / etcd watch → arc-swap | PulseGW |
| E3.6 | YAML import/export (GitOps bridge) | PulseGW |
| E3.7 | Helm: Postgres/etcd values + migration Job | PulseGW-Helm |
| E3.8 | Control HA: tek writer veya leader lease | PulseGW |

### Admin API

```http
GET  /admin/config
GET  /admin/config/versions?limit=20
GET  /admin/config/versions/{version}
POST /admin/config/versions/{version}/rollback
POST /admin/config/import          # body: full GatewayConfig YAML/JSON
GET  /admin/config/export

# Mevcut CRUD’lar version üretir:
PUT /admin/routes/{id}
If-Match: 41
→ 200 + header X-PulseGW-Config-Version: 42
→ 409 { "error": "stale_version", "current": 42 }
```

### Veri modeli

```text
config_versions (
  version BIGSERIAL PRIMARY KEY,
  hash TEXT NOT NULL,
  payload JSONB NOT NULL,      -- full gateway snapshot
  actor TEXT,
  comment TEXT,
  created_at TIMESTAMPTZ
)
```

### Kabul

- N data replica aynı version’ı görür (eventual &lt; 2s varsayılan).
- Rollback önceki RoutingTable’ı atomik swap eder; audit event yazar.
- `PULSEGW_PERSIST_CONFIG` File backend’de kalır; DB backend’de no-op.

---

## Epic E4 — Secrets Manager

**Neden:** Token / API key / TLS key YAML’da kalmamalı.

### Issues

| ID | Issue | Repo |
|----|-------|------|
| E4.1 | Secret ref syntax: `secret://vault/path#key` \| `k8s://ns/name#key` \| `env:NAME` | PulseGW |
| E4.2 | Resolvers: Vault KV, K8s Secret, AWS SM, env | PulseGW |
| E4.3 | Admin: secret **değer** dönmez; sadece bind / rotate trigger | PulseGW |
| E4.4 | Rotate hook: version bump → DP re-resolve | PulseGW |
| E4.5 | Docs + cookbook: Vault Agent / External Secrets | PulseGW |

### Admin API

```http
GET  /admin/secrets                 # metadata only
POST /admin/secrets/bindings
{
  "name": "openai-key",
  "ref": "secret://vault/ai/openai#api_key",
  "tenant": "ai-platform"
}

POST /admin/secrets/{name}/rotate   # re-resolve + config bump
```

Config kullanımı:

```yaml
plugins:
  - name: key-auth
    config:
      # eski: keys: ["sk-..."]
      keys_from: "secret://vault/consumers/demo#api_key"
```

### Kabul

- `GET /admin/*` response’larında secret value redacted (`***`).
- Resolve failure → route unhealthy / 503 + audit `secret.resolve_failed`.

---

## Epic E5 — Multi-tenancy / Workspaces

**Neden:** Takımlara güvenli self-service vermek.

### Issues

| ID | Issue | Repo |
|----|-------|------|
| E5.1 | `Tenant { id, display_name, labels }` + membership | PulseGW |
| E5.2 | Resource ownership: route/upstream/consumer `tenant` alanı | PulseGW |
| E5.3 | List/get filtre + cross-tenant 403 | PulseGW |
| E5.4 | Optional host/path isolation policy (tenant prefix) | PulseGW |
| E5.5 | Admin UI tenant switcher | PulseGW-Admin |
| E5.6 | Ingress: annotation `pulsegw.io/tenant` | PulseGW-Ingress |

### Admin API

```http
GET/POST   /admin/tenants
GET/PUT/DELETE /admin/tenants/{id}
GET/PUT    /admin/tenants/{id}/members   # subject → role within tenant

# Scoped lists
GET /admin/routes?tenant=payments
```

```yaml
routes:
  - id: checkout
    tenant: payments
    uri: /checkout/*
    upstream_id: checkout-svc
```

### Kabul

- `operator` yalnız üye olduğu tenant’ta yazar.
- `superadmin` global görür; tenant filter opsiyonel.
- Tenant silme: boş değilse **409** (veya cascade flag).

---

## Epic E6 — Quotas & Consumer Lifecycle

**Neden:** Org/team/app bazlı limit + self-service key.

### Issues

| ID | Issue | Repo |
|----|-------|------|
| E6.1 | Quota model: QPS, concurrent, monthly requests, AI tokens | PulseGW |
| E6.2 | Plugin `quota` + Redis counters (tenant/consumer/route) | PulseGW |
| E6.3 | Consumer API key generate / revoke / rotate | PulseGW |
| E6.4 | Admin UI quotas + key management | PulseGW-Admin |
| E6.5 | 429 response standard: `Retry-After`, `X-RateLimit-*` | PulseGW |

### Admin API

```http
GET/PUT /admin/tenants/{id}/quotas
{
  "qps": 1000,
  "concurrent": 200,
  "monthly_requests": 50_000_000,
  "ai_tokens_per_day": 10_000_000
}

POST /admin/consumers/{username}/keys
→ 201 { "key_id": "key_…", "api_key": "pgw_…", "created_at": "…" }  # key yalnız bir kez

POST /admin/consumers/{username}/keys/{key_id}/revoke
```

### Kabul

- Quota aşımı 429; metrics: `pulsegw_quota_exceeded_total{tenant,dimension}`.
- Key plaintext yalnız create response’ta; sonrasında hash saklanır.

---

## Epic E7 — GitOps Approval / Policy-as-Code

**Neden:** Prod değişikliği PR + onay ister.

### Issues

| ID | Issue | Repo |
|----|-------|------|
| E7.1 | Change request: draft → review → apply | PulseGW |
| E7.2 | Webhook: Git push / PR merge → import | PulseGW |
| E7.3 | OPA/Cedar opsiyonel policy gate (deny plugin combo vb.) | PulseGW |
| E7.4 | UI: diff viewer + approve | PulseGW-Admin |

### Admin API

```http
POST /admin/changes
{ "comment": "add canary", "patch": { ... } }   # or full snapshot
→ 201 { "id": "chg_…", "status": "pending", "base_version": 42 }

POST /admin/changes/{id}/approve
POST /admin/changes/{id}/apply     # requires approved; produces config version 43
POST /admin/changes/{id}/reject
GET  /admin/changes?status=pending
```

### Kabul

- `admin.gitops.require_approval: true` iken direkt CRUD **423** veya auto-draft.
- Apply audit + config version üretir.

---

## Epic E8 — WAF / Request Validation

**Neden:** Gateway katmanında minimum güvenlik kontrolü.

### Issues

| ID | Issue | Repo |
|----|-------|------|
| E8.1 | Plugin `request-validation`: method, headers, query, JSON Schema body | PulseGW |
| E8.2 | Plugin `waf-basic`: size limits, path traversal, common SQLi/XSS signatures | PulseGW |
| E8.3 | Opsiyonel Coraza/OWASP CRS adapter (feature-flag) | PulseGW |
| E8.4 | Metrics + audit sample on block | PulseGW |

### Config örneği

```yaml
plugins:
  - name: request-validation
    config:
      max_body_bytes: 1048576
      content_types: ["application/json"]
      json_schema:
        type: object
        required: ["model"]
```

### Kabul

- Block → 400/403; `pulsegw_waf_blocked_total`.
- False-positive escape: route `waf_mode: detect|block`.

---

## Epic E9 — AI FinOps & Governance

**Neden:** PulseGW farklılaşması; mevcut `ai-proxy` üzerine.

### Issues

| ID | Issue | Repo |
|----|-------|------|
| E9.1 | Model/provider policy per tenant (allow/deny + default) | PulseGW |
| E9.2 | Budget caps ($ veya token) + alert webhook | PulseGW |
| E9.3 | Usage export: CSV / Prometheus remote / sink HTTP | PulseGW |
| E9.4 | PII/prompt redaction plugin (pattern + optional external) | PulseGW |
| E9.5 | Response/semantic cache metrics & hit ratio UI | PulseGW-Admin |
| E9.6 | Guardrails plugin stub (toxicity/jailbreak hook) | PulseGW |

### Admin API

```http
GET/PUT /admin/tenants/{id}/ai-policy
{
  "allow_models": ["gpt-4o-mini", "claude-sonnet"],
  "deny_providers": ["*"],
  "daily_token_budget": 5_000_000,
  "daily_cost_budget_usd": 200,
  "redact_patterns": ["email", "iban"]
}

GET /admin/usage/ai?tenant=ai-platform&from=...&to=...
→ { "items": [ { "model", "tokens_in", "tokens_out", "cost_usd", "consumer" } ] }

GET /admin/usage/ai/export?format=csv&...
```

### Kabul

- Budget aşımı 429 + audit `ai.budget_exceeded`.
- Export en az daily rollup; raw request body saklanmaz (privacy default).

---

## Epic E10 — HA Control Plane Hardening

### Issues

| ID | Issue | Repo |
|----|-------|------|
| E10.1 | CP leader election (lease) — tek mutasyon leader | PulseGW |
| E10.2 | Read-replica CP: GET her yerde, yazma leader’a forward | PulseGW |
| E10.3 | Rolling upgrade runbook + Helm PDB/HPA gözden geçirme | PulseGW-Helm |
| E10.4 | Chaos test: kill leader → failover &lt; 10s | PulseGW |
| E10.5 | Backup/restore config_versions | PulseGW |

---

## Epic E11–E13 — Sales / Compliance (Q4+)

| Epic | Kapsam |
|------|--------|
| **E11** SAML + SCIM | Admin SSO SAML 2.0; SCIM user/group sync → RBAC |
| **E12** Compliance pack | SBOM CI, CVE SLA, SOC2 kontrol map’i, signed releases |
| **E13** Air-gap / LTS | Offline install bundle, license file, N-1 LTS branch |

---

## Admin API yüzey haritası (hedef)

```text
/admin/health                         # public
/admin/auth/methods                   # public
/admin/me                             # E1
/admin/metrics

/admin/routes|upstreams|consumers     # + tenant scope (E5), If-Match (E3)
/admin/plugins|listeners|plugins/wasm

/admin/tenants                        # E5
/admin/tenants/{id}/quotas            # E6
/admin/tenants/{id}/ai-policy         # E9
/admin/tenants/{id}/members           # E5

/admin/config|/versions|/import|/export|/rollback   # E3
/admin/changes|/approve|/apply                      # E7
/admin/audit                                        # E2
/admin/secrets|/bindings|/rotate                    # E4
/admin/usage/ai|/export                             # E9
```

CORS / auth mevcut kurallar; RBAC E1 middleware tüm korumalı path’lerde.

---

## Crate / repo etkileri

| Bileşen | Değişiklik |
|---------|------------|
| `pulsegw-core` | `TenantId`, `ConfigVersion`, resource ownership |
| `pulsegw-admin` | RBAC middleware, audit, yeni router’lar |
| `pulsegw-config` | secret refs, tenant field, backend loaders |
| `pulsegw-plugins` | quota, validation, waf, ai-policy, redaction |
| `pulsegw-metrics` | quota / waf / ai budget serileri |
| yeni `pulsegw-store` (opsiyonel) | Postgres/etcd ConfigBackend |
| PulseGW-Admin | me/RBAC UI, audit, tenants, quotas, AI usage |
| PulseGW-Helm | store, audit sink, split CP leader |
| PulseGW-Ingress | tenant annotation |

---

## Issue şablonu (GitHub)

```markdown
### Epic
E?

### Problem
…

### Proposal
…

### API / config touchpoints
…

### Acceptance
- [ ] …
- [ ] Admin UI (if user-facing)
- [ ] Docs + cookbook
- [ ] Tests (unit + integration)

### Non-goals
…
```

---

## İlk sprint önerisi (2 hafta)

1. **E1.1–E1.3** — `AdminPrincipal` + `/admin/me` + 403 matrix (routes/upstreams write).
2. **E2.1–E2.3** — stdout JSON audit + `GET /admin/audit` (in-memory/ring buffer OK).
3. Admin UI: `/me` ile read-only ban + basit Audit listesi.
4. Docs: RBAC matrix sayfası.

**Durum (2026-12-06):**
- **E1–E10:** RBAC, audit, config store, secrets, tenancy, quotas, GitOps, WAF, AI FinOps, HA CP — tamam.
- **E11:** SAML ACS + session JWT, SCIM Users/Groups (in-memory) — tamam.
- **E12:** SBOM workflow + compliance docs — tamam.
- **E13:** License gate + air-gap/LTS docs — tamam.
- **Follow-ups done:** file/Postgres config persist, SAML XML-DSig (RSA-SHA256), SCIM JSON persist, cosign release-sign workflow.
- **Sonraki (opsiyonel):** etcd backend, exclusive-C14N hardening, SCIM→Postgres, image cosign in container publish.

---

## Bilinçli non-goals (şimdilik)

- Tam Kong feature parity (OPA marketplace, GraphQL gateway, vb.)
- Multi-cluster federation (sonra)
- Billing chargeback UI’da muhasebe entegrasyonu (export yeterli)
- Data plane içinde policy decision remote call (latency riski; cache’li local policy)
