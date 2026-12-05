# Operations

## GitOps-first config

Default: Admin CRUD updates **memory only**. Durable source of truth is the YAML file (ConfigMap / mounted file).

| Mechanism | Behavior |
|-----------|----------|
| `POST /admin/config/reload` | Re-read file; swap routing table |
| `--config-watch-secs N` | Poll mtime (default `2`; `0` off) |
| `PULSEGW_PERSIST_CONFIG=1` | Opt-in: Admin writes YAML back to disk |

`--role control` forces persist for the control-plane process.

## Reload contracts

| Change | Hot-reload | Action |
|--------|------------|--------|
| Routes / upstreams / consumers / plugins | Yes | reload or Admin CRUD |
| Listener bind / TLS files path | **409** | Restart process |
| `admin.address` | **409** | Restart |
| `admin.token` / `admin.oidc` | Via reload of admin metadata where supported; prefer restart for oidc JWKS cache clarity |

## Health & metrics

- Liveness: `GET /admin/health` (no auth)
- Metrics: `GET /admin/metrics` (**Bearer required**)
- Peer detail: `GET /admin/upstreams/{id}/peers`

## Multi-replica

1. Shared Redis: `PULSEGW_REDIS_URL` so `rate-limit` is consistent.
2. Do not rely on per-pod Admin memory edits — push config via GitOps + reload on each pod (or shared volume + watch).
3. Ingress controller: enable leader election so only one writer updates Admin.

## Logging

`RUST_LOG=info` default. Useful filters:

```bash
RUST_LOG=pulsegw=debug,pulsegw_proxy=debug,pulsegw_plugins=info
```

## Backups

Treat the gateway YAML (and Helm values) as the backup. With persist off, Admin-only edits are ephemeral.

## Upgrades

1. Ship new image / chart version.
2. Run `cargo test` / CI green.
3. `helm upgrade` or Compose recreate.
4. Smoke: health + a known route.
5. Retag GHCR on release (`v*`).
