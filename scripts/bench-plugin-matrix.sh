#!/usr/bin/env bash
# Measure plugin overhead vs plugin-free baseline.
# Requires: release pulsegw + pulsegw-echo, oha. See docs/PERFORMANCE.md.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

export PULSEGW_ADMIN_TOKEN="${PULSEGW_ADMIN_TOKEN:-pulsegw-bench-local-token}"
OHA_Z="${OHA_Z:-15s}"
OHA_C="${OHA_C:-50}"
ECHO_LISTEN="${ECHO_LISTEN:-127.0.0.1:9000}"
GATEWAY_LISTEN="${GATEWAY_LISTEN:-127.0.0.1:8080}"
ADMIN_LISTEN="${ADMIN_LISTEN:-127.0.0.1:9180}"
OUT_DIR="${OUT_DIR:-/tmp/pulsegw-plugin-matrix}"
# Quiet logs for fair plugin CPU comparison; logging scenario overrides to info.
export RUST_LOG="${RUST_LOG:-error}"
JWT_SECRET='pulsegw-bench-jwt-hs256-secret-32chars!!'
API_KEY='pulsegw-bench-api-key-local-only'

mkdir -p "$OUT_DIR"
cargo build --release -p pulsegw -p pulsegw-echo

write_cfg() {
  local name="$1" plugins_yaml="$2"
  cat >"$OUT_DIR/$name.yaml" <<YAML
listeners:
  - address: "0.0.0.0:8080"
    protocol: http
admin:
  address: "${ADMIN_LISTEN}"
  token: "env:PULSEGW_ADMIN_TOKEN"
upstreams:
  - id: echo
    scheme: http
    lb: round_robin
    nodes:
      - host: 127.0.0.1
        port: 9000
        weight: 1
routes:
  - id: echo-route
    uri: /echo/*
    methods: [GET, POST, PUT, DELETE]
    upstream_id: echo
    priority: 10
    timeout:
      connect_ms: 3000
      request_ms: 15000
    plugins:
${plugins_yaml}
YAML
}

write_cfg baseline '      []'
write_cfg logging '      - name: logging
        enabled: true
        config: {}'
write_cfg cors '      - name: cors
        enabled: true
        config:
          allow_origins: "*"'
write_cfg rate_limit_high '      - name: rate-limit
        enabled: true
        config:
          requests_per_second: 1000000
          burst: 1000000'
write_cfg api_key "      - name: api-key-auth
        enabled: true
        config:
          header: X-API-Key
          keys:
            - \"${API_KEY}\""
write_cfg jwt_hs256 "      - name: jwt-auth
        enabled: true
        config:
          algorithm: HS256
          secret: \"${JWT_SECRET}\"
          audience: \"pulsegw\""

gen_jwt() {
  python3 - <<'PY'
import base64, hashlib, hmac, json, time
def b64url(data: bytes) -> str:
    return base64.urlsafe_b64encode(data).rstrip(b"=").decode()
secret = b"pulsegw-bench-jwt-hs256-secret-32chars!!"
header = b64url(json.dumps({"alg":"HS256","typ":"JWT"}, separators=(",", ":")).encode())
now = int(time.time())
payload = b64url(json.dumps(
    {"sub":"bench","aud":"pulsegw","iat":now,"exp":now + 86400},
    separators=(",", ":"),
).encode())
sig = b64url(hmac.new(secret, f"{header}.{payload}".encode(), hashlib.sha256).digest())
print(f"{header}.{payload}.{sig}")
PY
}

JWT_TOKEN="$(gen_jwt)"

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

start_echo() {
  kill_port 9000
  ./target/release/pulsegw-echo --listen "$ECHO_LISTEN" >"$OUT_DIR/echo.log" 2>&1 &
  echo $! >"$OUT_DIR/echo.pid"
  for _ in $(seq 1 40); do
    curl -fsS "http://${ECHO_LISTEN}/health" >/dev/null 2>&1 && return 0
    sleep 0.1
  done
  echo "echo failed to start" >&2
  exit 1
}

start_gateway() {
  local cfg="$1"
  local log_level="${2:-$RUST_LOG}"
  kill_port 8080
  kill_port 9180
  : >"$OUT_DIR/gateway.log"
  RUST_LOG="$log_level" ./target/release/pulsegw \
    --config "$cfg" \
    --config-watch-secs 0 \
    >"$OUT_DIR/gateway.log" 2>&1 &
  echo $! >"$OUT_DIR/gateway.pid"
  for _ in $(seq 1 60); do
    if curl -fsS -H "Authorization: Bearer ${PULSEGW_ADMIN_TOKEN}" \
      "http://${ADMIN_LISTEN}/admin/health" >/dev/null 2>&1; then
      return 0
    fi
    sleep 0.2
  done
  echo "gateway failed to start (cfg=$cfg)" >&2
  tail -50 "$OUT_DIR/gateway.log" >&2 || true
  exit 1
}

stop_gateway() {
  if [[ -f "$OUT_DIR/gateway.pid" ]]; then
    kill "$(cat "$OUT_DIR/gateway.pid")" 2>/dev/null || true
    rm -f "$OUT_DIR/gateway.pid"
  fi
  kill_port 8080
  kill_port 9180
}

run_one() {
  local name="$1"
  local log_level="$2"
  shift 2
  local cfg="$OUT_DIR/$name.yaml"
  local out="$OUT_DIR/$name.oha.txt"
  start_gateway "$cfg" "$log_level"
  # Discard first pass (JIT / page cache); measure second.
  oha -z 5s -c "$OHA_C" --no-tui "$@" "http://${GATEWAY_LISTEN}/echo/hello" >/dev/null
  sleep 1
  oha -z "$OHA_Z" -c "$OHA_C" --latency-correction --no-tui "$@" \
    "http://${GATEWAY_LISTEN}/echo/hello" | tee "$out"
  stop_gateway
  sleep 1
}

summarize() {
  local name="$1" file="$2"
  local rps p50 p99 status
  rps="$(grep -E 'Requests/sec:' "$file" | awk '{print $2}')"
  p50="$(grep -E '50\.00% in' "$file" | head -1 | awk '{print $3,$4}')"
  p99="$(grep -E '99\.00% in' "$file" | head -1 | awk '{print $3,$4}')"
  status="$(grep -A20 'Status code distribution:' "$file" | grep -E '^\s+\[' | tr '\n' ' ' | sed 's/  */ /g')"
  printf '%-16s  RPS=%-12s  p50=%-12s  p99=%-12s  %s\n' "$name" "$rps" "$p50" "$p99" "$status"
}

cleanup() {
  stop_gateway
  if [[ -f "$OUT_DIR/echo.pid" ]]; then
    kill "$(cat "$OUT_DIR/echo.pid")" 2>/dev/null || true
    rm -f "$OUT_DIR/echo.pid"
  fi
  kill_port 9000
}
trap cleanup EXIT

echo "commit: $(git rev-parse --short HEAD 2>/dev/null || echo unknown)"
echo "machine: $(uname -srm) | $(sysctl -n machdep.cpu.brand_string 2>/dev/null || true)"
echo "oha: $(oha --version 2>/dev/null | head -1)"
echo "params: oha -z $OHA_Z -c $OHA_C --latency-correction"
echo

start_echo

# Quiet log level for CPU comparison; logging scenario uses info to show I/O cost.
cp "$OUT_DIR/baseline.yaml" "$OUT_DIR/baseline_end.yaml"
run_one baseline error
run_one cors error
run_one rate_limit_high error
run_one api_key error -H "X-API-Key: ${API_KEY}"
run_one jwt_hs256 error -H "Authorization: Bearer ${JWT_TOKEN}"
run_one logging info
# Control: baseline again (order/thermal check)
run_one baseline_end error

echo
echo "=== Plugin cost matrix ==="
summarize baseline "$OUT_DIR/baseline.oha.txt"
summarize cors "$OUT_DIR/cors.oha.txt"
summarize rate_limit_high "$OUT_DIR/rate_limit_high.oha.txt"
summarize api_key "$OUT_DIR/api_key.oha.txt"
summarize jwt_hs256 "$OUT_DIR/jwt_hs256.oha.txt"
summarize logging "$OUT_DIR/logging.oha.txt"
summarize baseline_end "$OUT_DIR/baseline_end.oha.txt"
echo
echo "Raw oha logs: $OUT_DIR/*.oha.txt"
