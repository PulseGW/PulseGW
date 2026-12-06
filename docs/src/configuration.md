# Configuration reference

Gateway config is YAML (or JSON). Load with `--config path`. Canonical example: [`configs/gateway.example.yaml`](https://github.com/keremzytn/PulseGW/blob/main/configs/gateway.example.yaml). Compose default: PulseGW-Docker `conf/gateway.yaml`.

Top-level:

```yaml
listeners: []
admin: {}
consumers: []
upstreams: []
routes: []
```

## `listeners`

| Field | Type | Notes |
|-------|------|--------|
| `address` | string | Bind, e.g. `0.0.0.0:8080` |
| `protocol` | `http` \| `tcp` | Default `http` |
| `upstream_id` | string? | Required for `tcp` L4 tunnel |
| `tls` | object? | Only for `http` |

### `tls`

| Field | Notes |
|-------|--------|
| `cert_file` / `key_file` | Server PEM paths |
| `client_ca_file` | Optional; when set, require client certs (mTLS) |

Listener bind and `admin.address` are fixed at process start. Changing them on disk → reload **409** (restart).

## `admin`

| Field | Default | Notes |
|-------|---------|--------|
| `address` | `127.0.0.1:9180` | Use `0.0.0.0:9180` in containers |
| `token` | _(required)_ | Static Bearer (= `superadmin`); no insecure default — use a unique secret or `env:PULSEGW_ADMIN_TOKEN` |
| `oidc` | omit | Optional IdP for Admin API / UI |
| `rbac` | omit | Optional OIDC group→role map; see [RBAC](./rbac.md) |

### `admin.oidc`

| Field | Notes |
|-------|--------|
| `discovery_url` | `…/.well-known/openid-configuration` |
| `client_id` | Public client for Admin UI SPA |
| `issuer` | Optional; defaults from discovery |
| `audience` | Optional expected `aud` |
| `scopes` | Default `openid profile` |

### `admin.rbac`

| Field | Notes |
|-------|--------|
| `claim` | JWT claim for groups/roles (default `groups`) |
| `map` | Claim value → `viewer` \| `operator` \| `admin` \| `superadmin` |
| `default_role` | When no map entry matches (default `viewer`) |

See [Authentication](./authentication.md) and [RBAC & audit](./rbac.md).

## `consumers`

Used by `key-auth` / `acl`:

```yaml
consumers:
  - username: alice
    api_key: "alice-key"
    labels:
      team: demo
```

## `upstreams`

| Field | Notes |
|-------|--------|
| `id` | Referenced by routes |
| `nodes` | Static peers; may be `[]` if `discovery` set |
| `scheme` | `http` \| `https` |
| `lb` | `round_robin`, `weighted_round_robin`, `least_conn`, `consistent_hash`, `sticky_cookie` |
| `hash_on` / `sticky_cookie` | For consistent hash / sticky |
| `health_check` | Active probes |
| `circuit_breaker` | Failure / open window |
| `client_cert_file` / `client_key_file` | Upstream mTLS |
| `discovery` | DNS or Consul — [Service discovery](./discovery.md) |

### `nodes[]`

`host`, `port`, `weight` (default `1`).

### `health_check`

| Field | Typical |
|-------|---------|
| `path` | `/health` |
| `interval_ms` | `5000` |
| `unhealthy_threshold` / `healthy_threshold` | `3` / `2` |
| `expected_status` | `200` |

### `circuit_breaker`

`failure_threshold`, `success_threshold`, `open_ms`.

## `routes`

| Field | Notes |
|-------|--------|
| `id` | Unique |
| `uri` | Path pattern (`/api/*` → matchit wildcard) |
| `methods` | e.g. `[GET, POST]`; mismatch → **405** |
| `hosts` | `[]` = any host; else hostname match (port stripped, case-insensitive) |
| `upstream_id` | Must exist |
| `priority` | Higher wins among same path |
| `timeout` | `connect_ms`, `request_ms` |
| `plugins` | Ordered chain |

### `plugins[]`

```yaml
- name: rate-limit
  enabled: true          # default true
  config: { ... }        # plugin-specific JSON object
```

Unknown `name` fails chain build. See [Plugins](./plugins.md).

## CLI

```text
pulsegw --config FILE [--role all|data|control] [--config-watch-secs N]
```

| Flag | Notes |
|------|--------|
| `--role all` | Proxy + full Admin (default) |
| `--role data` | Proxy + observability Admin + config watch |
| `--role control` | Full Admin, persist forced, no proxy |
| `--config-watch-secs` | Default `2`; `0` disables mtime poll |
