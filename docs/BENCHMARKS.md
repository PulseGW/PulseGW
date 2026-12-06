# PulseGW Benchmark Strategy

## Tools

- [`oha`](https://github.com/hatoo/oha) — preferred HTTP load generator
- [`wrk`](https://github.com/wg/wrk) — alternative

## Fair throughput (recommended)

Use a **keep-alive** echo upstream and the plugin-free bench config. Example config rate-limits and logging will distort RPS (many `429`s or extra I/O).

1. Start a fast HTTP/1.1 keep-alive echo on `127.0.0.1:9000` (`GET /health` → 200).
2. Start PulseGW:

```bash
cargo build --release -p pulsegw
./target/release/pulsegw \
  --config configs/gateway.bench.yaml \
  --config-watch-secs 0
```

3. Warm up and measure (prefer `c=50` on a single laptop):

```bash
oha -z 5s  -c 50 http://127.0.0.1:8080/echo/hello
oha -z 30s -c 50 --latency-correction http://127.0.0.1:8080/echo/hello
# overhead baseline
oha -z 10s -c 50 --latency-correction http://127.0.0.1:9000/echo/hello
```

Report RPS, p50/p99, **status code distribution**, and OS errors. `Success rate: 100%` in oha only means the client got HTTP responses — check for `429` / `502`.

Performance backlog and recorded baseline: [`PERFORMANCE.md`](./PERFORMANCE.md).

## Baseline scenario (example config)

`configs/gateway.example.yaml` enables rate-limit on `/echo/*` — fine for behavior checks, **not** for max RPS.

```bash
oha -z 5s -c 50 http://127.0.0.1:8080/echo/
oha -z 30s -c 200 --latency-correction http://127.0.0.1:8080/echo/
wrk -t4 -c200 -d30s --latency http://127.0.0.1:8080/echo/
```

On one laptop, `c=200` may hit ephemeral-port / buffer limits (`os error 49` / `55`) and produce `502`s — treat as harness noise unless reproduced on a dedicated load host.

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
2. Release build + short `oha` smoke (`Success rate: 100%`)

```bash
cargo test --workspace
cargo build --release -p pulsegw
```

CI smoke is **not** a capacity claim.
