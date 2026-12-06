# PulseGW Benchmark Strategy

## Tools

- [`oha`](https://github.com/hatoo/oha) — preferred HTTP load generator
- [`wrk`](https://github.com/wg/wrk) — alternative
- [`pulsegw-echo`](../bins/pulsegw-echo) — in-repo keep-alive HTTP/1.1 echo upstream (`make bench-echo`)

## Fair throughput (recommended)

Use the **plugin-free** bench config and a **keep-alive** echo. Example config rate-limits and logging distort RPS (many `429`s or extra I/O). Do **not** use Python `BaseHTTPRequestHandler` for capacity runs — it speaks HTTP/1.0 without reuse and causes port exhaustion / gateway `502`s under load.

### Recipe

Three terminals (or background processes):

```bash
# 1) Keep-alive echo on :9000
make bench-echo
# equivalent: cargo build --release -p pulsegw-echo && ./target/release/pulsegw-echo

# 2) Gateway (plugins: [], config watch off)
make bench-gateway
# equivalent:
# cargo build --release -p pulsegw
# ./target/release/pulsegw --config configs/gateway.bench.yaml --config-watch-secs 0

# 3) Warm-up + measure (prefer c=50 on a single laptop)
oha -z 5s  -c 50 http://127.0.0.1:8080/echo/hello
oha -z 30s -c 50 --latency-correction http://127.0.0.1:8080/echo/hello

# Overhead baseline (direct upstream)
oha -z 10s -c 50 --latency-correction http://127.0.0.1:9000/echo/hello
```

**Must use:** `configs/gateway.bench.yaml` (empty `plugins`, no rate-limit).  
**Laptop concurrency:** `c=50–100`. Higher `c` on one macOS machine often hits ephemeral-port / buffer limits (`os error 49` / `55`) and is not a product capacity claim.

### Result template (paste into PR / release notes)

```text
PulseGW bench
  commit:     <git rev-parse --short HEAD>
  machine:    <OS / CPU / cores>
  oha:        <oha --version>
  config:     configs/gateway.bench.yaml
  upstream:   pulsegw-echo keep-alive @ 127.0.0.1:9000
  command:    oha -z 30s -c 50 --latency-correction http://127.0.0.1:8080/echo/hello

  gateway:    RPS=…  p50=…  p99=…  status={200: …, other: …}
  direct:     RPS=…  p50=…  p99=…  (same oha flags against :9000)
  notes:      (os errors? 429/502? discard run if os 49/55)
```

Report RPS, p50/p99, **status code distribution**, and OS errors. `Success rate: 100%` in oha only means the client got HTTP responses — check for `429` / `502`.

Plugin cost matrix (one plugin at a time):

```bash
make bench-plugins
# or: bash scripts/bench-plugin-matrix.sh
```

Performance backlog, baseline, and filled plugin matrix: [`PERFORMANCE.md`](./PERFORMANCE.md).

## Baseline scenario (example config)

`configs/gateway.example.yaml` enables rate-limit on `/echo/*` — fine for behavior checks, **not** for max RPS.

```bash
oha -z 5s -c 50 http://127.0.0.1:8080/echo/
oha -z 30s -c 200 --latency-correction http://127.0.0.1:8080/echo/
wrk -t4 -c200 -d30s --latency http://127.0.0.1:8080/echo/
```

On one laptop, `c=200` may hit ephemeral-port / buffer limits (`os error 49` / `55`) and produce `502`s — treat as harness noise unless reproduced on a dedicated load host.

## Horizontal replicas

```bash
make bench-replicas
# 2× gateway (:8081/:8082) + pulsegw-echo lb on :8080
```

Configs: `configs/gateway.bench.r1.yaml`, `configs/gateway.bench.r2.yaml`. On one laptop, LB RPS will not be ~2× a single replica (shared CPU/upstream); use separate hosts for additive capacity claims.

## PulseGW vs Apache APISIX (local)

```bash
make bench-vs-apisix
# or: bash scripts/bench-vs-apisix.sh
```

Requires Docker. Starts host `pulsegw-echo` + host PulseGW (`:8080`) + APISIX standalone YAML in Docker (`:9080` → `host.docker.internal:9000`). Same `oha -z 15s -c 50` against direct / PulseGW / APISIX. Artifacts: `/tmp/pulsegw-vs-apisix/`.

**Caveat:** APISIX pays Docker Desktop + `host.docker.internal` hop; PulseGW is a host release binary. Useful for local smoke, not a published claim.

Fairer (both gateways in Docker, same network + nginx echo; needs `pulsegw:dev`):

```bash
make bench-vs-apisix-docker
# artifacts: /tmp/pulsegw-vs-apisix-docker/
```

## TLS / HTTP/2

```bash
make bench-tls
# generates certs/bench/*.pem, oha --insecure https://127.0.0.1:8443/echo/hello
# then oha --insecure --http2 (same URL)
```

Config: [`configs/gateway.bench.tls.yaml`](../configs/gateway.bench.tls.yaml). Cleartext upstream remains HTTP/1.1; the proxy downgrades client HTTP/2 when forwarding to `scheme: http`.

## Sustained soak + metrics

```bash
# Recommended capacity evidence (10–15 minutes):
make bench-soak                 # SOAK_Z=10m, c=50, samples every 15s

# Short smoke:
SOAK_Z=90s make bench-soak
```

While `oha` runs, the script scrapes authenticated `GET /admin/metrics` and samples gateway RSS / FD counts. Artifacts land in `/tmp/pulsegw-bench-soak/` (`oha.txt`, `samples.tsv`, `metrics_*.txt`).

**Pass hints:** oha status ≈ all `200`; `upstream_errors` / `circuit_open` flat; RSS and FD not climbing unboundedly.

## Hot-reload chaos

While `oha` is running, repeatedly upsert a route via Admin API:

```bash
TOKEN=${PULSEGW_ADMIN_TOKEN:?set PULSEGW_ADMIN_TOKEN}
while true; do
  curl -s -X POST http://127.0.0.1:9180/admin/routes \
    -H "Authorization: Bearer $TOKEN" \
    -H "Content-Type: application/json" \
    -d '{"id":"echo-route","uri":"/echo/*","methods":["GET","POST"],"upstream_id":"echo","plugins":[],"priority":10}'
  sleep 0.2
done
```

**Success criteria:** zero connection resets attributable to reload; p99 overhead vs direct upstream < ~1–2 ms on localhost (warm).

## CI

GitHub Actions (`.github/workflows/ci.yml`):

1. `cargo test --workspace`
2. Release build of `pulsegw` + `pulsegw-echo` + short `oha` smoke (`Success rate: 100%`)

CI smoke is **not** a capacity claim.
