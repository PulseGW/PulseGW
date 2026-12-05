# Architecture

```text
Client → Listener (HTTP/TLS) → Route match (matchit)
      → Plugin chain (request)
      → LB + health/circuit
      → Upstream forward (stream / upgrade)
      → Plugin chain (response)
```

Hot-reload uses `arc-swap`: Admin writes rebuild a `RoutingTable` and swap atomically; in-flight requests keep the previous snapshot.

Control plane (Admin API) and data plane share one process; Admin mutations can persist YAML to disk.
