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

Control plane (Admin API) and data plane share one process.

- **Default (GitOps-first):** Admin CRUD updates the in-memory table only. Disk YAML is the source of truth via `POST /admin/config/reload` or `--config-watch-secs`. Set `PULSEGW_PERSIST_CONFIG=1` to opt into Admin write-back to the config file.
- **Listeners / `admin.address`:** bound at process start. Changing them on disk returns **409 Conflict** on reload — restart the process.
