# Version matrix

Cross-repo release train for PulseGW. Bump these together for a coordinated release.

| Component | Repo | Artifact | Current |
|-----------|------|----------|---------|
| Gateway | PulseGW | crate / binary `pulsegw` | `0.1.0` (`--role all\|data\|control`) |
| Admin UI | PulseGW-Admin | npm package / SPA | `0.0.0` |
| Images | PulseGW-Docker | `ghcr.io/keremzytn/pulsegw`, `pulsegw-admin` | `0.1.0` |
| Helm gateway | PulseGW-Helm | chart `pulsegw` | `0.1.0` (default GHCR images) |
| Helm admin | PulseGW-Helm | chart `pulsegw-admin` | `ghcr.io/keremzytn/pulsegw-admin:0.1.0` |
| Ingress | PulseGW-Ingress | binary + chart + image | `ghcr.io/keremzytn/pulsegw-ingress:0.1.0` |

## Config schema

Shared fixture: `PulseGW/configs/gateway.example.yaml`. Packaging overlays:

- Docker: `PulseGW-Docker/conf/gateway.yaml`
- Helm: `charts/pulsegw/values.yaml` → `config.gateway`

Admin API JSON fields (`hosts` on routes, etc.) must stay in sync with Ingress `src/admin.rs` DTOs.

## Image pins

Prefer digest-pinned installs:

```bash
helm upgrade --install pulsegw charts/pulsegw \
  --set image.repository=ghcr.io/OWNER/pulsegw \
  --set image.tag=0.1.0@sha256:DIGEST
```
