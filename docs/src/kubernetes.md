# Kubernetes

Deploy with sibling charts:

- [PulseGW-Helm](https://github.com/keremzytn/PulseGW-Helm) — gateway + Admin UI
- [PulseGW-Ingress](https://github.com/keremzytn/PulseGW-Ingress) — Ingress / HTTPRoute → Admin API sync

Also see [Deployment](./deployment.md) and [Operations](./operations.md).

## GitOps model

The Helm ConfigMap (`gateway.yaml`) is the durable source of truth. Admin API CRUD updates memory only unless `PULSEGW_PERSIST_CONFIG=1`. After `helm upgrade` (or a mounted file change), call `POST /admin/config/reload` or rely on `--config-watch-secs`.

Listener and `admin.address` changes require a pod restart (reload returns **409**).

## Probes

`GET /admin/health` is unauthenticated for kubelet probes. `GET /admin/metrics` requires the admin bearer token (configure ServiceMonitor / scrape headers accordingly).

## Scaling

For `replicaCount > 1`:

1. Set `PULSEGW_REDIS_URL` so `rate-limit` is shared.
2. Treat Admin memory edits as non-durable; reload from the ConfigMap on each pod.
3. Run PulseGW-Ingress with leader election so a single controller writes routes.

## Split process

Helm `splitProcess` runs `--role data` and `--role control` as sidecars (admin `9180` / `9181`). Useful to isolate CRUD from the data path while sharing config.

## Ingress translation

Controller maps:

- Host rules → route `hosts`
- Paths → `uri` patterns
- Backends → upstream nodes as `svc.namespace.svc.cluster.local`
- TLS / HTTPS hints → upstream `scheme` where applicable

Optional DNS `discovery` on upstreams can still be used for headless or multi-IP services.

## Images

Defaults point at `ghcr.io/keremzytn/pulsegw` and `pulsegw-ingress` version tags. Pin digests in production.
