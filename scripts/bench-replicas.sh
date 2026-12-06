#!/usr/bin/env bash
# Two PulseGW replicas behind pulsegw-echo lb (horizontal scale smoke).
# See docs/PERFORMANCE.md.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

export PULSEGW_ADMIN_TOKEN="${PULSEGW_ADMIN_TOKEN:-pulsegw-bench-local-token}"
export RUST_LOG="${RUST_LOG:-error}"

OHA_C="${OHA_C:-50}"
OHA_Z="${OHA_Z:-15s}"
WARM_Z="${WARM_Z:-5s}"
OUT_DIR="${OUT_DIR:-/tmp/pulsegw-bench-replicas}"

mkdir -p "$OUT_DIR"
cargo build --release -p pulsegw -p pulsegw-echo

kill_port() {
  local port="$1"
  if command -v lsof >/dev/null 2>&1; then
    local pids
    pids="$(lsof -tiTCP:"$port" -sTCP:LISTEN 2>/dev/null || true)"
    if [[ -n "$pids" ]]; then
      # shellcheck disable=SC2086
      kill $pids 2>/dev/null || true
      sleep 0.2
    fi
  fi
}

cleanup() {
  for f in echo.pid gw1.pid gw2.pid lb.pid; do
    if [[ -f "$OUT_DIR/$f" ]]; then
      kill "$(cat "$OUT_DIR/$f")" 2>/dev/null || true
      rm -f "$OUT_DIR/$f"
    fi
  done
  for p in 9000 8080 8081 8082 9181 9182; do kill_port "$p"; done
}
trap cleanup EXIT

echo "commit: $(git rev-parse --short HEAD 2>/dev/null || echo unknown)"
echo "machine: $(uname -srm) | $(sysctl -n machdep.cpu.brand_string 2>/dev/null || true)"
echo "params: oha -z $OHA_Z -c $OHA_C"
echo

for p in 9000 8080 8081 8082 9181 9182; do kill_port "$p"; done

./target/release/pulsegw-echo --listen 127.0.0.1:9000 >"$OUT_DIR/echo.log" 2>&1 &
echo $! >"$OUT_DIR/echo.pid"
for _ in $(seq 1 40); do
  curl -fsS http://127.0.0.1:9000/health >/dev/null 2>&1 && break
  sleep 0.1
done

./target/release/pulsegw --config configs/gateway.bench.r1.yaml --config-watch-secs 0 \
  >"$OUT_DIR/gw1.log" 2>&1 &
echo $! >"$OUT_DIR/gw1.pid"
./target/release/pulsegw --config configs/gateway.bench.r2.yaml --config-watch-secs 0 \
  >"$OUT_DIR/gw2.log" 2>&1 &
echo $! >"$OUT_DIR/gw2.pid"

for port in 9181 9182; do
  for _ in $(seq 1 60); do
    if curl -fsS -H "Authorization: Bearer ${PULSEGW_ADMIN_TOKEN}" \
      "http://127.0.0.1:${port}/admin/health" >/dev/null 2>&1; then
      break
    fi
    sleep 0.2
  done
done

./target/release/pulsegw-echo lb \
  --listen 127.0.0.1:8080 \
  --backends 127.0.0.1:8081,127.0.0.1:8082 \
  >"$OUT_DIR/lb.log" 2>&1 &
echo $! >"$OUT_DIR/lb.pid"
sleep 0.3
curl -fsS http://127.0.0.1:8080/echo/hello | grep -q 'path=/echo/hello'

run_one() {
  local name="$1" url="$2"
  oha -z "$WARM_Z" -c "$OHA_C" --no-tui "$url" >/dev/null
  oha -z "$OHA_Z" -c "$OHA_C" --latency-correction --no-tui "$url" | tee "$OUT_DIR/${name}.oha.txt"
}

echo "=== single replica r1 ==="
run_one r1 http://127.0.0.1:8081/echo/hello
echo "=== single replica r2 ==="
run_one r2 http://127.0.0.1:8082/echo/hello
echo "=== LB → r1+r2 ==="
run_one lb http://127.0.0.1:8080/echo/hello

summarize() {
  local name="$1" file="$2"
  local rps p50 p99
  rps="$(grep -E 'Requests/sec:' "$file" | awk '{print $2}')"
  p50="$(grep -E '50\.00% in' "$file" | head -1 | awk '{print $3,$4}')"
  p99="$(grep -E '99\.00% in' "$file" | head -1 | awk '{print $3,$4}')"
  local status
  status="$(grep -A10 'Status code distribution:' "$file" | grep -E '^\s+\[' | tr '\n' ' ' | sed 's/  */ /g')"
  printf '%-6s  RPS=%-12s  p50=%-12s  p99=%-12s  %s\n' "$name" "$rps" "$p50" "$p99" "$status"
}

echo
echo "=== Replica summary ==="
summarize r1 "$OUT_DIR/r1.oha.txt"
summarize r2 "$OUT_DIR/r2.oha.txt"
summarize lb "$OUT_DIR/lb.oha.txt"
echo
echo "Expect: LB RPS ≈ max(r1,r2) on one laptop (shared CPU/upstream), not 2×; both replicas must stay 200."
echo "raw: $OUT_DIR/"
