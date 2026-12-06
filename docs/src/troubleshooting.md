# Troubleshooting

## `curl: (52) Empty reply from server` on the proxy

**Symptom:** `GET /admin/health` works; `GET http://127.0.0.1:8080/...` closes with empty reply.

**Cause (fixed on main):** With `PULSEGW_REDIS_URL` set, `rate-limit` used to `block_on` Redis connect inside Tokio during plugin create → worker panic.

**Check:**

```bash
docker compose -f docker-compose.local.yml logs pulsegw --tail 50
# look for: Cannot start a runtime from within a runtime
```

**Fix:** Upgrade to a build that lazily connects Redis (post rate-limit fix), or temporarily unset `PULSEGW_REDIS_URL` / disable the `rate-limit` plugin.

## Smoke: health OK, `/get` fails

1. Confirm httpbin is up: `docker compose -f docker-compose.local.yml ps`
2. Confirm route `/get` → upstream `httpbin` in `conf/gateway.yaml`
3. Check peer health:  
   `curl -H "Authorization: Bearer …" http://127.0.0.1:9180/admin/upstreams/httpbin/peers`
4. Watch logs for `health check error` / `NoHealthyPeers`

## HTTPS **502** `upstream connect error` with HTTP/2 clients

If logs show `UserUnsupportedVersion` / “Connection is HTTP/1, but request requires HTTP/2”, the client negotiated HTTP/2 to PulseGW while the upstream is cleartext HTTP/1.1. Current builds force HTTP/1.1 on `scheme: http` upstreams (except gRPC h2c). Upgrade, or speak HTTP/1.1 to the gateway.

## Proxy **502** vs **503**

| Status | Meaning | Client hint |
|--------|---------|-------------|
| **502** | Upstream misconfig / connect/transport failure (`upstream connect error`, `upstream missing`, empty peers) | Fix upstream; not a capacity signal |
| **503** + `Retry-After` | Temporary: no healthy peers, all circuits open, or local overload (`os error 49/55`) | Back off using `Retry-After` |
| **504** | Upstream request timeout | Raise route `timeout` or fix slow backend |

Body JSON `{"error":"…"}` names the reason (`no healthy upstream peers`, `all upstream circuits open`, `upstream overloaded`, …).

## Admin **401**

- Wrong token (YAML vs `PULSEGW_ADMIN_TOKEN`)
- Using OIDC access token without `admin.oidc` configured
- Calling `/admin/metrics` without Bearer (health is public; metrics is not)

## Admin **409** on reload

Listener or `admin.address` changed on disk. Restart the process/pod; hot-reload cannot rebind sockets.

## Route **404** / **405**

- **404:** path or `hosts` mismatch
- **405:** path/host matched but method not allowed

## OIDC Admin login button missing

UI loads `GET {adminBaseUrl}/admin/auth/methods`. If `oidc` is `null`, only token login shows. Check Admin API URL on the login form and YAML `admin.oidc`.

## OIDC SPA callback errors

- Redirect URI must be exactly `{Admin UI origin}/login`
- Clear `sessionStorage` key `pulsegw.admin.oidc.pkce` and retry
- IdP must allow public client + PKCE

## Consul discovery empty

- `consul_url` required
- Service must be `passing`
- Non-empty `Service.Address`
- ACL token if required

## WASM / Lua plugin failures

See [WASM](./wasm.md) and [Lua](./lua.md). Validate module path with `POST /admin/plugins/wasm`.

## Getting more signal

```bash
RUST_LOG=pulsegw=debug,pulsegw_proxy=debug,pulsegw_plugins=debug
```
