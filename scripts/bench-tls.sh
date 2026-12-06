#!/usr/bin/env bash
# TLS termination (+ optional HTTP/2) bench vs cleartext baseline recipe.
# Requires: openssl, oha, release pulsegw + pulsegw-echo. See docs/PERFORMANCE.md.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

export PULSEGW_ADMIN_TOKEN="${PULSEGW_ADMIN_TOKEN:-pulsegw-bench-local-token}"
export RUST_LOG="${RUST_LOG:-error}"

ECHO_LISTEN="${ECHO_LISTEN:-127.0.0.1:9000}"
ADMIN_LISTEN="${ADMIN_LISTEN:-127.0.0.1:9180}"
TLS_LISTEN="${TLS_LISTEN:-127.0.0.1:8443}"
GATEWAY_CONFIG="${GATEWAY_CONFIG:-configs/gateway.bench.tls.yaml}"
OHA_C="${OHA_C:-50}"
OHA_Z="${OHA_Z:-15s}"
WARM_Z="${WARM_Z:-5s}"
CERT_DIR="${CERT_DIR:-certs/bench}"
OUT_DIR="${OUT_DIR:-/tmp/pulsegw-bench-tls}"

mkdir -p "$OUT_DIR" "$CERT_DIR"
cargo build --release -p pulsegw -p pulsegw-echo

kill_port() {
  local port="$1"
  if command -v lsof >/dev/null 2>&1; then
    local pids
    pids="$(lsof -tiTCP:"$port" -sTCP:LISTEN 2>/dev/null || true)"
    if [[ -n "$pids" ]]; then
      # shellcheck disable=SC2086
      kill $pids 2>/dev/null || true
      sleep 0.3
    fi
  fi
}

ensure_certs() {
  local crt="$CERT_DIR/server.crt" key="$CERT_DIR/server.key"
  if [[ -f "$crt" && -f "$key" ]]; then
    echo "using existing $crt"
    return 0
  fi
  echo "generating self-signed bench cert → $CERT_DIR"
  openssl req -x509 -newkey rsa:2048 -sha256 -days 3650 -nodes \
    -keyout "$key" \
    -out "$crt" \
    -subj "/CN=localhost" \
    -addext "subjectAltName=DNS:localhost,IP:127.0.0.1" \
    >/dev/null 2>&1
}

run_oha() {
  local name="$1"
  shift
  local out="$OUT_DIR/${name}.oha.txt"
  oha -z "$WARM_Z" -c "$OHA_C" --no-tui "$@" >/dev/null
  oha -z "$OHA_Z" -c "$OHA_C" --latency-correction --no-tui "$@" | tee "$out"
}

summarize() {
  local name="$1" file="$2"
  local rps p50 p99 status
  rps="$(grep -E 'Requests/sec:' "$file" | awk '{print $2}')"
  p50="$(grep -E '50\.00% in' "$file" | head -1 | awk '{print $3,$4}')"
  p99="$(grep -E '99\.00% in' "$file" | head -1 | awk '{print $3,$4}')"
  status="$(grep -A20 'Status code distribution:' "$file" | grep -E '^\s+\[' | tr '\n' ' ' | sed 's/  */ /g')"
  printf '%-14s  RPS=%-12s  p50=%-12s  p99=%-12s  %s\n' "$name" "$rps" "$p50" "$p99" "$status"
}

cleanup() {
  if [[ -f "$OUT_DIR/gateway.pid" ]]; then
    kill "$(cat "$OUT_DIR/gateway.pid")" 2>/dev/null || true
    rm -f "$OUT_DIR/gateway.pid"
  fi
  if [[ -f "$OUT_DIR/echo.pid" ]]; then
    kill "$(cat "$OUT_DIR/echo.pid")" 2>/dev/null || true
    rm -f "$OUT_DIR/echo.pid"
  fi
  kill_port 8443
  kill_port 9180
  kill_port 9000
}
trap cleanup EXIT

echo "commit: $(git rev-parse --short HEAD 2>/dev/null || echo unknown)"
echo "machine: $(uname -srm) | $(sysctl -n machdep.cpu.brand_string 2>/dev/null || true)"
echo "oha: $(oha --version 2>/dev/null | head -1)"
echo "params: oha -z $OHA_Z -c $OHA_C config=$GATEWAY_CONFIG"
echo

ensure_certs
kill_port 9000
kill_port 8443
kill_port 9180

./target/release/pulsegw-echo --listen "$ECHO_LISTEN" >"$OUT_DIR/echo.log" 2>&1 &
echo $! >"$OUT_DIR/echo.pid"
for _ in $(seq 1 40); do
  curl -fsS "http://${ECHO_LISTEN}/health" >/dev/null 2>&1 && break
  sleep 0.1
done

./target/release/pulsegw \
  --config "$GATEWAY_CONFIG" \
  --config-watch-secs 0 \
  >"$OUT_DIR/gateway.log" 2>&1 &
echo $! >"$OUT_DIR/gateway.pid"
for _ in $(seq 1 60); do
  if curl -fsS -H "Authorization: Bearer ${PULSEGW_ADMIN_TOKEN}" \
    "http://${ADMIN_LISTEN}/admin/health" >/dev/null 2>&1; then
    break
  fi
  sleep 0.2
done

# Sanity: TLS handshake + path
curl -fsSk "https://${TLS_LISTEN}/echo/hello" | grep -q 'path=/echo/hello'

echo "=== HTTPS/1.1 (TLS terminate) ==="
run_oha https11 --insecure "https://${TLS_LISTEN}/echo/hello"

echo "=== HTTPS/2 (TLS + h2) ==="
run_oha https2 --insecure --http2 "https://${TLS_LISTEN}/echo/hello"

echo
echo "=== TLS bench summary ==="
summarize https11 "$OUT_DIR/https11.oha.txt"
summarize https2 "$OUT_DIR/https2.oha.txt"
echo
echo "Compare to cleartext: make bench-gateway + oha http://127.0.0.1:8080/echo/hello"
echo "raw: $OUT_DIR/"
