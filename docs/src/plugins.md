# Plugins

Attach plugins on routes (`plugins: [{ name, enabled, config }]`). Chains are built once per config fingerprint and reused (important for in-memory rate-limit / cache state).

## Catalog

| Name | Role |
|------|------|
| `logging` | Access log (`sample_rate` 0.0–1.0; default 1.0) |
| `cors` | CORS |
| `rate-limit` | RPS / burst (`key_by: global\|consumer`); Redis via `redis_url` or `PULSEGW_REDIS_URL` (lazy connect); 429 + `X-RateLimit-*` |
| `quota` | Soft QPS / concurrent / monthly / AI-token caps (`key_by: tenant\|consumer\|route`); uses tenant `quotas` when `key_by: tenant` |
| `request-validation` | Methods, required headers, content-types, `max_body_bytes`, lite JSON Schema; `mode: block\|detect` |
| `waf-basic` | URI/header size, path traversal, SQLi/XSS signatures; `mode: block\|detect`; metric `pulsegw_waf_blocked_total` |
| `ai-proxy` | Model allowlist, tenant AI policy/budgets, prompt cache, token metering |
| `prompt-redaction` | Redact email/iban/phone/ssn (or literals) from request bodies |
| `guardrails` | Jailbreak / toxicity phrase stub (`mode: block\|detect`) |
| `api-key-auth` | Static API keys |
| `key-auth` | Consumer directory keys |
| `acl` | Consumer allow/deny |
| `jwt-auth` | JWT HS256 / RS256 / ES256 / auto; JWKS + OIDC discovery; `issuer` / `audience` |
| `oidc-auth` | Browser OIDC (auth code + PKCE); session cookie |
| `proxy-rewrite` | Path/host/header rewrite |
| `request-id` | Request id propagation |
| `ip-restriction` | IP allow/deny |
| `retry` | Upstream retries on selected statuses |
| `ai-proxy` | LLM allowlist, prompt cache, token metrics |
| `ext-plugin` | Sidecar RPC (`http_url` / `unix_socket`) |
| `canary` | Weighted split to another upstream |
| `fault-injection` | Delay / abort |
| `response-cache` | In-memory GET/HEAD cache (`X-Cache`) |
| `wasm` | wasmtime guest |
| `lua` | mlua sandbox (`script` / `script_path`) |

Auth details: [Authentication](./authentication.md). Ext / WASM / Lua: dedicated chapters.

## Common config snippets

### `logging`

```yaml
config:
  log_request: true
  log_response: true
  sample_rate: 0.01   # 1% of requests (pairs request+response); default 1.0
```

High RPS: prefer `sample_rate` (or `RUST_LOG` above `info`) — full access logs dominate CPU/I/O (see [PERFORMANCE.md](../PERFORMANCE.md)).

### `rate-limit`

```yaml
config:
  requests_per_second: 100
  burst: 200
  key_by: global          # or consumer
  redis_url: null         # else PULSEGW_REDIS_URL
  redis_prefix: pulsegw:rl
```

### `jwt-auth`

```yaml
config:
  algorithm: auto
  jwks_url: "https://idp.example/jwks"
  # or oidc_discovery_url: "https://idp.example/.well-known/openid-configuration"
  issuer: "https://idp.example/"
  audience: "pulsegw"
```

### `cors`

```yaml
config:
  allow_origins: "*"
```

### `canary`

```yaml
config:
  upstream_id: canary-upstream
  weight: 10
  hash_header: X-User-Id
```

### `proxy-rewrite`

```yaml
config:
  strip_prefix: /api
  # uri, host, headers.add|set|remove …
```

## Ordering tips

1. `cors` / `request-id` early  
2. Auth (`api-key-auth`, `jwt-auth`, `oidc-auth`) before business plugins  
3. `rate-limit` / `quota` after identity plugins if keyed by consumer  
4. `proxy-rewrite` before upstream-sensitive logic  
5. `logging` anywhere (often first or last)
