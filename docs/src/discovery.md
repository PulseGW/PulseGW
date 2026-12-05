# Service discovery

Upstreams can use static `nodes` and/or a `discovery` block. When discovery is set, `nodes` may be empty; the data plane refreshes peers in the background and merges them into the routing table (health / circuit state kept for the same `host:port`).

## DNS (`type: dns`)

Resolves A/AAAA for `name` and attaches `port` to each address.

```yaml
upstreams:
  - id: api
    scheme: http
    lb: round_robin
    discovery:
      type: dns
      name: api.default.svc.cluster.local
      port: 80
      refresh_ms: 5000
    nodes: []
```

| Field | Notes |
|-------|--------|
| `name` | Hostname |
| `port` | Applied to every resolved IP |
| `refresh_ms` | Default `5000` (min sleep ~1s across watchers) |

In Kubernetes, Ingress already emits static Service DNS names; discovery is useful for headless services or multi-IP names that change without a ConfigMap bump.

## Consul (`type: consul`)

Calls `GET {consul_url}/v1/health/service/{name}?passing=true`.

```yaml
upstreams:
  - id: payments
    scheme: http
    lb: round_robin
    discovery:
      type: consul
      name: payments
      port: 8080                 # fallback if Service.Port is 0
      consul_url: http://consul:8500
      consul_datacenter: dc1    # optional
      consul_tag: prod          # optional
      consul_token: "…"         # optional X-Consul-Token
      refresh_ms: 5000
    nodes: []
```

| Field | Notes |
|-------|--------|
| `consul_url` | **Required** for Consul |
| `name` | Consul service name |
| `port` | Used when catalog port is `0` |
| `consul_tag` / `consul_datacenter` / `consul_token` | Optional filters / ACL |

Only healthy (`passing`) instances are used. Empty address entries are skipped.

## Admin UI

Upstreams page → enable **Service discovery** → type `dns` or `consul`. Empty node list is allowed when discovery is on.

## Interaction with health checks

Discovery updates the peer list; `health_check` still probes those peers. Prefer discovery for membership and health_check for readiness beyond Consul’s `passing` filter.

## Logging

Failed resolves log at `WARN` (`discovery resolve failed`). Peer set changes log at `DEBUG` (`discovery peers updated`).
