# AI FinOps & governance

Enterprise E9: tenant model policy, budgets, usage export, redaction, guardrails.

## Tenant AI policy

```yaml
tenants:
  - id: ai-platform
    ai_policy:
      allow_models: [gpt-4o-mini, claude-sonnet]
      deny_providers: []
      default_model: gpt-4o-mini
      daily_token_budget: 5000000
      daily_cost_budget_cents: 20000   # $200
      cost_per_1k_tokens_micros: 2000  # $0.002 / 1k
      redact_patterns: [email, iban]
      alert_webhook_url: https://hooks.example/budget
```

| Method | Path | Role |
|--------|------|------|
| GET/PUT | `/admin/tenants/{id}/ai-policy` | viewer / admin |

`ai-proxy` enforces allow/deny + daily budgets → **429** `{ "error":"ai budget exceeded" }`. Optional webhook on exceed.

## Usage

```http
GET /admin/usage/ai?tenant=ai-platform&from=2026-03-01&to=2026-03-31
GET /admin/usage/ai/export?format=csv&tenant=ai-platform
```

Rollups only (`tokens_in/out`, `cost_cents`, `requests`) — **no raw prompts**. Response includes prompt-cache hit ratio.

## Plugins

| Plugin | Role |
|--------|------|
| `ai-proxy` | Model/provider policy + budgets + cache + metering |
| `prompt-redaction` | Strip email/iban/phone/ssn (or literals) from body |
| `guardrails` | Jailbreak / toxicity phrase stub (`mode: block\|detect`) |
