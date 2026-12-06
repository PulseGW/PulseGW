# Cookbook

Short recipes. Full field lists: [Configuration](./configuration.md), [Plugins](./plugins.md).

## Protect a path with an API key

```yaml
routes:
  - id: secure
    uri: /headers
    methods: [GET]
    upstream_id: httpbin
    plugins:
      - name: api-key-auth
        config:
          header: X-API-Key
          keys: ["env:PULSEGW_DEMO_API_KEY"]
```

```bash
curl -H "X-API-Key: $PULSEGW_DEMO_API_KEY" http://127.0.0.1:8080/headers
```

## Host-based routing

```yaml
routes:
  - id: api-v1
    uri: /v1/*
    hosts: ["api.example.com"]
    methods: [GET]
    upstream_id: api
    priority: 100
```

Wrong host → **404**. Wrong method → **405**.

## JWT (OIDC resource server)

```yaml
plugins:
  - name: jwt-auth
    config:
      algorithm: auto
      oidc_discovery_url: "https://idp.example/.well-known/openid-configuration"
      issuer: "https://idp.example/"
      audience: "my-api"
```

## Redis-backed rate limit

Compose already sets `PULSEGW_REDIS_URL=redis://redis:6379`.

```yaml
plugins:
  - name: rate-limit
    config:
      requests_per_second: 50
      burst: 100
      key_by: global
```

Redis connects lazily on the first request (safe inside Tokio).

## DNS discovery upstream

```yaml
upstreams:
  - id: svc
    discovery:
      type: dns
      name: my-svc.default.svc.cluster.local
      port: 8080
      refresh_ms: 5000
    nodes: []
```

## Hot-add a route via Admin

```bash
TOKEN=${PULSEGW_ADMIN_TOKEN:?set PULSEGW_ADMIN_TOKEN}
curl -X POST http://127.0.0.1:9180/admin/routes \
  -H "Authorization: Bearer $TOKEN" \
  -H "Content-Type: application/json" \
  -d '{
    "id": "tmp",
    "uri": "/anything/ping",
    "methods": ["GET"],
    "hosts": [],
    "upstream_id": "httpbin",
    "priority": 1,
    "plugins": [{"name":"logging","enabled":true,"config":{}}]
  }'
```

Without `PULSEGW_PERSIST_CONFIG=1` this is memory-only until YAML is updated and reloaded.

## Split control / data plane

```bash
# Shared config file / volume
pulsegw --config /etc/pulsegw/gateway.yaml --role data \
  --config-watch-secs 2
PULSEGW_ADMIN_ADDRESS=0.0.0.0:9181 \
  pulsegw --config /etc/pulsegw/gateway.yaml --role control
```

Or enable Helm `splitProcess`.

## Browser OIDC in front of an app

1. Register redirect `https://gw.example/_pulsegw/oidc/callback`.
2. Attach `oidc-auth` on the app route and ensure callback path is matched.
3. Use `jwt-auth` for API clients instead.
