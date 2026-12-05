# Kubernetes

Deploy with the sibling charts:

- [PulseGW-Helm](https://github.com/keremzytn/PulseGW-Helm) — gateway + Admin UI
- [PulseGW-Ingress](https://github.com/keremzytn/PulseGW-Ingress) — Ingress / HTTPRoute → Admin API sync

## GitOps model

The Helm ConfigMap (`gateway.yaml`) is the durable source of truth. Admin API CRUD updates memory only unless `PULSEGW_PERSIST_CONFIG=1`. After `helm upgrade` (or a mounted file change), call `POST /admin/config/reload` or rely on `--config-watch-secs`.

Listener and `admin.address` changes require a pod restart (reload returns 409).

## Probes

`GET /admin/health` is unauthenticated for kubelet probes. `GET /admin/metrics` requires the admin bearer token.

## Scaling

For `replicaCount > 1`, set `PULSEGW_REDIS_URL` so `rate-limit` is shared. Live Admin edits are per-pod until config is reloaded from the shared GitOps artifact.
