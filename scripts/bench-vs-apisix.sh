#!/usr/bin/env bash
# Side-by-side local throughput: PulseGW vs Apache APISIX → same keep-alive echo.
# Requires: docker, oha, release pulsegw + pulsegw-echo.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

export PULSEGW_ADMIN_TOKEN="${PULSEGW_ADMIN_TOKEN:-pulsegw-bench-local-token}"
export RUST_LOG="${RUST_LOG:-error}"

OHA_C="${OHA_C:-50}"
OHA_Z="${OHA_Z:-15s}"
WARM_Z="${WARM_Z:-5s}"
OUT_DIR="${OUT_DIR:-/tmp/pulsegw-vs-apisix}"
APISIX_IMAGE="${APISIX_IMAGE:-apache/apisix:3.11.0-debian}"
APISIX_NAME="${APISIX_NAME:-pulsegw-apisix-bench}"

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
  if [[ -f "$OUT_DIR/echo.pid" ]]; then
    kill "$(cat "$OUT_DIR/echo.pid")" 2>/dev/null || true
    rm -f "$OUT_DIR/echo.pid"
  fi
  if [[ -f "$OUT_DIR/gw.pid" ]]; then
    kill "$(cat "$OUT_DIR/gw.pid")" 2>/dev/null || true
    rm -f "$OUT_DIR/gw.pid"
  fi
  docker rm -f "$APISIX_NAME" >/dev/null 2>&1 || true
  kill_port 9000
  kill_port 8080
  kill_port 9180
  kill_port 9080
}
trap cleanup EXIT

echo "commit: $(git rev-parse --short HEAD 2>/dev/null || echo unknown)"
echo "machine: $(uname -srm) | $(sysctl -n machdep.cpu.brand_string 2>/dev/null || true)"
echo "oha: $(oha --version 2>/dev/null | head -1)"
echo "apisix image: $APISIX_IMAGE"
echo "params: oha -z $OHA_Z -c $OHA_C"
echo

cleanup

./target/release/pulsegw-echo --listen 127.0.0.1:9000 >"$OUT_DIR/echo.log" 2>&1 &
echo $! >"$OUT_DIR/echo.pid"
for _ in $(seq 1 40); do
  curl -fsS http://127.0.0.1:9000/health >/dev/null 2>&1 && break
  sleep 0.1
done

./target/release/pulsegw \
  --config configs/gateway.bench.yaml \
  --config-watch-secs 0 \
  >"$OUT_DIR/pulsegw.log" 2>&1 &
echo $! >"$OUT_DIR/gw.pid"
for _ in $(seq 1 60); do
  if curl -fsS -H "Authorization: Bearer ${PULSEGW_ADMIN_TOKEN}" \
    http://127.0.0.1:9180/admin/health >/dev/null 2>&1; then
    break
  fi
  sleep 0.2
done

docker run -d --name "$APISIX_NAME" \
  --add-host=host.docker.internal:host-gateway \
  -p 9080:9080 \
  -v "$ROOT/configs/apisix-bench/config.yaml:/usr/local/apisix/conf/config.yaml:ro" \
  -v "$ROOT/configs/apisix-bench/apisix.yaml:/usr/local/apisix/conf/apisix.yaml:ro" \
  "$APISIX_IMAGE" >/dev/null

for _ in $(seq 1 60); do
  if curl -fsS http://127.0.0.1:9080/echo/hello >/dev/null 2>&1; then
    break
  fi
  sleep 0.3
done

echo "smoke pulsegw: $(curl -fsS http://127.0.0.1:8080/echo/hello)"
echo "smoke apisix:  $(curl -fsS http://127.0.0.1:9080/echo/hello || true)"
if ! curl -fsS http://127.0.0.1:9080/echo/hello | grep -q 'path=/echo/hello'; then
  echo "APISIX smoke failed; container logs:" >&2
  docker logs "$APISIX_NAME" 2>&1 | tail -80 >&2
  exit 1
fi

run_one() {
  local name="$1" url="$2"
  oha -z "$WARM_Z" -c "$OHA_C" --no-tui "$url" >/dev/null
  oha -z "$OHA_Z" -c "$OHA_C" --latency-correction --no-tui "$url" >"$OUT_DIR/${name}.oha.txt"
}

echo "=== direct echo ==="
run_one direct http://127.0.0.1:9000/echo/hello
echo "=== PulseGW :8080 ==="
run_one pulsegw http://127.0.0.1:8080/echo/hello
echo "=== APISIX  :9080 ==="
run_one apisix http://127.0.0.1:9080/echo/hello

summarize() {
  local name="$1" file="$2"
  local rps p50 p99 status
  rps="$(grep -E 'Requests/sec:' "$file" | awk '{print $2}')"
  p50="$(grep -E '50\.00% in' "$file" | head -1 | awk '{print $3,$4}')"
  p99="$(grep -E '99\.00% in' "$file" | head -1 | awk '{print $3,$4}')"
  status="$(grep -A12 'Status code distribution:' "$file" | grep -E '^\s+\[' | tr '\n' ' ' | sed 's/  */ /g')"
  printf '%-10s  RPS=%-12s  p50=%-12s  p99=%-12s  %s\n' "$name" "$rps" "$p50" "$p99" "$status"
}

echo
echo "=== PulseGW vs APISIX (same echo, localhost) ==="
summarize direct "$OUT_DIR/direct.oha.txt"
summarize pulsegw "$OUT_DIR/pulsegw.oha.txt"
summarize apisix "$OUT_DIR/apisix.oha.txt"
echo
echo "Caveat: APISIX runs in Docker; PulseGW is a host release binary — still useful locally, not a published claim."
echo "raw: $OUT_DIR/"
