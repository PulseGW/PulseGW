# Architecture

```text
Client → Listener
         ├─ protocol: http (+ optional TLS, ALPN h2/http1.1)
         │     → Route match (matchit path → host → method / priority)
         │     → Plugin chain (cached by config fingerprint)
         │     → LB + health/circuit
         │     → Upstream forward (stream / gRPC / WS upgrade)
         │     → Plugin chain (response)
         └─ protocol: tcp → L4 byte tunnel to upstream_id
```

Hot-reload uses `arc-swap`: Admin writes rebuild a `RoutingTable` and swap atomically; in-flight requests keep the previous snapshot.

**Routing:** path patterns may be shared by multiple routes. Candidates are filtered by `hosts` (empty = any) then HTTP method; higher `priority` wins. Method miss returns **405**; no host/path match returns **404**.

Plugin chains are fingerprint-cached (`chain_for`) so stateful plugins like rate-limit keep process-local state. Set `PULSEGW_REDIS_URL` (or plugin `redis_url`) for distributed rate-limit across replicas.

TLS listeners may set `client_ca_file` to require client certs (mTLS). Upstreams may set `client_cert_file` / `client_key_file` to present a client certificate to backends.

## Control plane vs GitOps

- **Default (GitOps-first):** Admin CRUD updates the in-memory table only. Disk YAML is the source of truth via `POST /admin/config/reload` or `--config-watch-secs`. Set `PULSEGW_PERSIST_CONFIG=1` to opt into Admin write-back to the config file.
- **Listeners / `admin.address`:** bound at process start. Changing them on disk returns **409 Conflict** on reload — restart the process.
- **Process roles** (`--role`):
  - `all` (default): proxy + full Admin API in one process
  - `data`: proxy + observability Admin (`/admin/health`, `/admin/metrics`, read-only lists) + config watch
  - `control`: full Admin API with disk persist forced; no proxy (pair with `data` via shared config volume)
- Override bind with `PULSEGW_ADMIN_ADDRESS` (useful for sidecar: data `:9180`, control `:9181`).

## Upstream discovery

Static `nodes` and/or DNS / Consul `discovery`. Peers refresh in the background; health/circuit state is preserved for stable `host:port`. Details and YAML: [Service discovery](./discovery.md).

## Auth / OIDC

- Data plane: `jwt-auth` (API), `oidc-auth` (browser)
- Admin: static token and optional `admin.oidc`

Full reference: [Authentication](./authentication.md).
