# Plugins

Built-ins (attach on routes):

| Name | Role |
|------|------|
| `logging` | Access log |
| `cors` | CORS |
| `rate-limit` | RPS / burst (`key_by: global\|consumer`); optional Redis via `redis_url` or `PULSEGW_REDIS_URL` |
| `api-key-auth` | Static API keys |
| `key-auth` | Consumer directory keys |
| `acl` | Consumer allow/deny |
| `jwt-auth` | JWT (`HS256` / `RS256` / `ES256` / `auto`); `jwks_url` or `oidc_discovery_url`, optional `issuer` / `audience` |
| `oidc-auth` | Browser OIDC login (auth code + PKCE); session cookie; callback path |
| `proxy-rewrite` | Path/host/header rewrite |
| `request-id` | Request id propagation |
| `ip-restriction` | IP allow/deny |
| `retry` | Upstream retries |
| `ai-proxy` | LLM allowlist, prompt cache (`cache_ttl_seconds`), token estimate + usage metrics |
| `ext-plugin` | Sidecar RPC over `http_url` or `unix_socket` (JSON continue/reject) |
| `canary` | Weighted traffic split to another upstream (`weight` %, optional `hash_header`) |
| `fault-injection` | Artificial delay / abort for chaos testing |
| `response-cache` | In-memory GET/HEAD response cache (`X-Cache: HIT\|MISS`) |
| `wasm` | wasmtime guest module |
| `lua` | mlua sandboxed script (`script` / `script_path`) |
