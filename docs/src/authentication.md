# Authentication

PulseGW has three auth layers: **Admin API**, **route plugins** (API / browser), and optional **Admin UI OIDC**.

## Admin API token

**Required.** Set YAML `admin.token` to a unique secret (or `env:PULSEGW_ADMIN_TOKEN` / other secret ref) or export `PULSEGW_ADMIN_TOKEN`. There is no insecure default; well-known values such as `pulsegw-dev-token` are rejected at startup.

```bash
export PULSEGW_ADMIN_TOKEN="$(openssl rand -hex 32)"
curl -H "Authorization: Bearer $PULSEGW_ADMIN_TOKEN" \
  http://127.0.0.1:9180/admin/routes
```

| Path | Auth |
|------|------|
| `GET /admin/health` | Public (probes) |
| `GET /admin/auth/methods` | Public (UI discovery) |
| Everything else | Bearer required |

## Admin OIDC (console + API)

When `admin.oidc` is set, the Admin API accepts **either** the static token **or** a Bearer JWT validated against the IdP JWKS (RS256 / ES256).

```yaml
admin:
  address: "0.0.0.0:9180"
  token: "env:PULSEGW_ADMIN_TOKEN"   # break-glass / automation
  oidc:
    discovery_url: "https://idp.example/.well-known/openid-configuration"
    client_id: "pulsegw-admin"
    audience: "pulsegw-admin"
    scopes: "openid profile"
```

Admin UI calls `GET /admin/auth/methods`. If `oidc` is present, **Sign in with OIDC** runs SPA authorization-code + PKCE; redirect URI is `{origin}/login`. Register that URI on the IdP.

```json
{
  "token": true,
  "oidc": {
    "discovery_url": "https://idp.example/.well-known/openid-configuration",
    "client_id": "pulsegw-admin",
    "scopes": "openid profile",
    "audience": "pulsegw-admin"
  },
  "rbac": false
}
```

Optional `admin.rbac` maps IdP groups to Admin roles (`viewer` → `superadmin`). Details: [RBAC & audit](./rbac.md). Call `GET /admin/me` after login to see the resolved role.

SAML 2.0 SSO and SCIM provisioning: [SAML & SCIM](./saml-scim.md).

## Route plugin: `jwt-auth` (API resource server)

Validates inbound Bearer JWTs on the data plane.

| Config | Notes |
|--------|--------|
| `algorithm` | `HS256` (default), `RS256`, `ES256`, or `auto` (JWKS) |
| `secret` | HS256 |
| `public_key_pem` | RSA or EC PEM |
| `jwks_url` | JWKS; keys by `kid`; RSA + EC P-256 |
| `oidc_discovery_url` | Resolves `jwks_uri` |
| `issuer` / `audience` | Optional claim checks |
| `jwks_refresh_secs` | Default `300` |
| `header` / `prefix` | Default `Authorization` / `Bearer ` |

On success sets extension `jwt.sub`.

```yaml
plugins:
  - name: jwt-auth
    config:
      algorithm: auto
      oidc_discovery_url: "https://idp.example/.well-known/openid-configuration"
      issuer: "https://idp.example/"
      audience: "pulsegw"
```

## Route plugin: `oidc-auth` (browser SSO)

Interactive login for browser clients (not Admin UI).

| Config | Notes |
|--------|--------|
| `discovery_url` | Required |
| `client_id` | Required |
| `client_secret` | Optional (confidential) |
| `redirect_uri` | Absolute callback registered at IdP |
| `session_secret` | ≥16 chars; HS256 session cookie |
| `callback_path` | Default `/_pulsegw/oidc/callback` |
| `scopes` / `cookie_name` / `session_ttl_secs` | Defaults apply |

Flow: unauthenticated HTML → 302 IdP → callback exchanges code (PKCE) → session cookie → `oidc.sub`. JSON `Accept` without session → **401** (use `jwt-auth` for APIs).

Put a route that matches `callback_path` (or `/*`) with this plugin enabled.

## API keys

| Plugin | Behavior |
|--------|----------|
| `api-key-auth` | Static `keys` list on the route |
| `key-auth` | Lookup `consumers[].api_key` |
| `acl` | Allow/deny by consumer username |

```yaml
plugins:
  - name: api-key-auth
    config:
      header: X-API-Key
      keys: ["env:PULSEGW_DEMO_API_KEY"]
```

## Choosing a model

| Use case | Mechanism |
|----------|-----------|
| Operators / CI calling Admin | Static `admin.token` |
| Humans in Admin UI via IdP | `admin.oidc` + SPA PKCE |
| Machine clients → proxied API | `jwt-auth` |
| Browser users → proxied app | `oidc-auth` |
| Simple shared secret | `api-key-auth` / `key-auth` |
