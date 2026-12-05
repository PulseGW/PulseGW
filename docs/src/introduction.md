# PulseGW

PulseGW is a high-performance, low-latency **API Gateway & Reverse Proxy** written in Rust.

**Stack:** `tokio` + `hyper` + `tower` · `matchit` · `arc-swap` · `axum` Admin API · plugins · optional OpenTelemetry · wasmtime WASM · mlua

## What you can do

- Path / host / method routing with priority and **405** vs **404**
- Dynamic Admin API + optional Admin UI (token or OIDC)
- Built-in auth, rate-limit (Redis), canary, AI helpers, WASM/Lua
- DNS / Consul upstream discovery
- GitOps-friendly config (persist off by default)
- Split control / data plane (`--role`)
- Kubernetes via Helm + Ingress controller

## Ecosystem

| Repo | Role |
|------|------|
| [PulseGW](https://github.com/keremzytn/PulseGW) | Core gateway |
| [PulseGW-Admin](https://github.com/keremzytn/PulseGW-Admin) | Web console |
| [PulseGW-Docker](https://github.com/keremzytn/PulseGW-Docker) | Images / Compose |
| [PulseGW-Helm](https://github.com/keremzytn/PulseGW-Helm) | Helm charts |
| [PulseGW-Ingress](https://github.com/keremzytn/PulseGW-Ingress) | Ingress / Gateway API controller |

## How to read these docs

| If you are… | Start here |
|-------------|------------|
| Trying it locally | [Quick start](./quick-start.md) |
| Writing YAML | [Configuration](./configuration.md) |
| Shipping to K8s / Compose | [Deployment](./deployment.md) |
| Wiring IdP / keys | [Authentication](./authentication.md) |
| Debugging | [Troubleshooting](./troubleshooting.md) |

Build this book: `cd docs && mdbook serve`.
