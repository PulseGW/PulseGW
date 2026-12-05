# Architecture

```text
Client → Listener
         ├─ protocol: http (+ optional TLS, ALPN h2/http1.1)
         │     → Route match (matchit)
         │     → Plugin chain (cached by config fingerprint)
         │     → LB + health/circuit
         │     → Upstream forward (stream / gRPC / WS upgrade)
         │     → Plugin chain (response)
         └─ protocol: tcp → L4 byte tunnel to upstream_id
```

Hot-reload uses `arc-swap`: Admin writes rebuild a `RoutingTable` and swap atomically; in-flight requests keep the previous snapshot.

Plugin chains are fingerprint-cached (`chain_for`) so stateful plugins like rate-limit keep process-local state.

Control plane (Admin API) and data plane share one process; Admin mutations can persist YAML to disk.
