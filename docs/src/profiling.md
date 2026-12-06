# Profiling

Local CPU profiles for the data-plane hot path.

## macOS / Linux with `samply`

```bash
cargo install samply
cargo build --release -p pulsegw -p pulsegw-echo

# Terminal A
./target/release/pulsegw-echo --listen 127.0.0.1:9000
PULSEGW_ADMIN_TOKEN=pulsegw-bench-local-token RUST_LOG=error \
  ./target/release/pulsegw --config configs/gateway.bench.yaml --config-watch-secs 0

# Terminal B — record while load runs
samply record -o /tmp/pulsegw.samply \
  ./target/release/pulsegw --config configs/gateway.bench.yaml --config-watch-secs 0
# (or attach) while:
oha -z 20s -c 50 http://127.0.0.1:8080/echo/hello
```

Open the `samply` UI locally and look for `forward_request`, plugin chains, and alloc-heavy frames under `logging` / JSON.

## Notes

- Profile **release** builds (`lto = true`); debug profiles lie.
- Prefer `RUST_LOG=error` so logging I/O does not dominate the flame.
- CI does not run flamegraphs; this is a local capacity/debug tool.
