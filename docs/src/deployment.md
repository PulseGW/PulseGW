# Deployment

## Local Compose

Repo: [PulseGW-Docker](https://github.com/keremzytn/PulseGW-Docker).

```bash
# From sibling workspace
cd PulseGW-Docker
make up-local && make smoke

# Or published / git-based build
cp .env.example .env
make up
```

Services: `pulsegw`, `admin` (UI), `httpbin`, `redis` (`PULSEGW_REDIS_URL` for shared rate-limit).

Config mount: `conf/gateway.yaml` → `/etc/pulsegw/gateway.yaml`.

## GHCR images

| Image | Example tag |
|-------|-------------|
| `ghcr.io/keremzytn/pulsegw` | `0.1.0` |
| `ghcr.io/keremzytn/pulsegw-admin` | `0.1.0` |
| `ghcr.io/keremzytn/pulsegw-ingress` | `0.1.0` |

Built on `v*` tags. PulseGW-Docker publish checks out private Admin via `GH_PAT`. Prefer local builds when developing on `main`.

## Helm

Repo: [PulseGW-Helm](https://github.com/keremzytn/PulseGW-Helm).

```bash
helm install pulsegw ./charts/pulsegw -f values.yaml
```

Typical values:

- Image repository/tag → GHCR
- ConfigMap-embedded `gateway.yaml` (GitOps source of truth)
- Optional ServiceMonitor, PDB, NetworkPolicy
- `splitProcess`: data + control sidecars (`--role data` / `--role control`, admin ports `9180` / `9181`)

See chart `NOTES.txt` after install for GitOps reload guidance.

## Ingress controller

Repo: [PulseGW-Ingress](https://github.com/keremzytn/PulseGW-Ingress).

Translates Kubernetes Ingress / HTTPRoute into PulseGW Admin routes (hosts, HTTPS scheme, Service DNS nodes). Features: watch, leader election (Lease), IngressClass, status annotations.

```bash
helm install pulsegw-ingress ./charts/pulsegw-ingress
```

Image default: `ghcr.io/keremzytn/pulsegw-ingress:0.1.0`.

## Process roles (CP / DP)

| `--role` | Behavior |
|----------|----------|
| `all` | Proxy + full Admin |
| `data` | Proxy + health/metrics + read-only lists; watches config |
| `control` | Full Admin, persist on; no proxy |

Pair `data` + `control` with a shared config volume and `PULSEGW_ADMIN_ADDRESS` for distinct binds. Helm `splitProcess` automates this.

## Admin UI runtime config

Serve `/config.json` next to the SPA (Compose nginx / Helm ConfigMap):

```json
{ "adminBaseUrl": "http://127.0.0.1:9180" }
```

Empty `adminBaseUrl` keeps the build-time `VITE_ADMIN_BASE_URL` default.
