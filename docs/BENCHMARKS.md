# PulseGW Benchmark Strategy

## Tools

- [`oha`](https://github.com/hatoo/oha) — preferred HTTP load generator
- [`wrk`](https://github.com/wg/wrk) — alternative

## Baseline scenario

1. Start a fast echo upstream on `127.0.0.1:9000`.
2. Start PulseGW with `configs/gateway.example.yaml`.
3. Warm up: `oha -z 5s -c 50 http://127.0.0.1:8080/echo/`
4. Measure:

```bash
oha -z 30s -c 200 --latency-correction http://127.0.0.1:8080/echo/
wrk -t4 -c200 -d30s --latency http://127.0.0.1:8080/echo/
```

## Hot-reload chaos

While `oha` is running, repeatedly upsert a route via Admin API:

```bash
TOKEN=pulsegw-dev-token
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
2. Release build + 5s `oha` smoke (`Success rate: 100%`)

```bash
cargo test --workspace
cargo build --release -p pulsegw
```
