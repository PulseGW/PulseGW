#!/usr/bin/env bash
# Fairer local throughput: PulseGW + APISIX + nginx echo on one Docker network.
# Requires: docker, oha, local image pulsegw:dev (or PULSEGW_IMAGE).
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

export PULSEGW_ADMIN_TOKEN="${PULSEGW_ADMIN_TOKEN:-pulsegw-bench-local-token}"

OHA_C="${OHA_C:-50}"
OHA_Z="${OHA_Z:-15s}"
WARM_Z="${WARM_Z:-5s}"
OUT_DIR="${OUT_DIR:-/tmp/pulsegw-vs-apisix-docker}"
NET="${NET:-pgw-fair-bench}"
PULSEGW_IMAGE="${PULSEGW_IMAGE:-pulsegw:dev}"
APISIX_IMAGE="${APISIX_IMAGE:-apache/apisix:3.11.0-debian}"

mkdir -p "$OUT_DIR"

cleanup() {
  docker rm -f pgw-echo-fair pgw-gw-fair pgw-apisix-fair >/dev/null 2>&1 || true
  docker network rm "$NET" >/dev/null 2>&1 || true
}
trap cleanup EXIT
cleanup

docker network create "$NET" >/dev/null

cat >"$OUT_DIR/nginx-echo.conf" <<'EOF'
server {
  listen 80;
  location /health { default_type text/plain; return 200 'ok'; }
  location / {
    default_type text/plain;
    return 200 'echo path=$uri';
  }
  access_log off;
}
EOF

cat >"$OUT_DIR/gateway.docker.yaml" <<'EOF'
listeners:
  - address: "0.0.0.0:8080"
    protocol: http

admin:
  address: "0.0.0.0:9180"
  token: "env:PULSEGW_ADMIN_TOKEN"

upstreams:
  - id: echo
    scheme: http
    lb: round_robin
    nodes:
      - host: pgw-echo-fair
        port: 80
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
    plugins: []
EOF

cat >"$OUT_DIR/apisix.yaml" <<'EOF'
routes:
  - id: echo
    uri: /echo/*
    upstream:
      type: roundrobin
      scheme: http
      nodes:
        "pgw-echo-fair:80": 1
#END
EOF

echo "commit: $(git rev-parse --short HEAD 2>/dev/null || echo unknown)"
echo "machine: $(uname -srm)"
echo "pulsegw image: $PULSEGW_IMAGE"
echo "apisix image: $APISIX_IMAGE"
echo "params: oha -z $OHA_Z -c $OHA_C"
echo

if ! docker image inspect "$PULSEGW_IMAGE" >/dev/null 2>&1; then
  echo "missing image $PULSEGW_IMAGE — build with PulseGW-Docker: docker compose -f docker-compose.local.yml build pulsegw" >&2
  exit 1
fi

docker run -d --name pgw-echo-fair --network "$NET" -p 9000:80 \
  -v "$OUT_DIR/nginx-echo.conf:/etc/nginx/conf.d/default.conf:ro" \
  nginx:alpine >/dev/null

docker run -d --name pgw-gw-fair --network "$NET" \
  -p 8080:8080 \
  -e PULSEGW_ADMIN_TOKEN="$PULSEGW_ADMIN_TOKEN" \
  -e RUST_LOG=error \
  -v "$OUT_DIR/gateway.docker.yaml:/etc/pulsegw/gateway.yaml:ro" \
  "$PULSEGW_IMAGE" \
  --config /etc/pulsegw/gateway.yaml --config-watch-secs 0 >/dev/null

docker run -d --name pgw-apisix-fair --network "$NET" \
  -p 9080:9080 \
  -v "$ROOT/configs/apisix-bench/config.yaml:/usr/local/apisix/conf/config.yaml:ro" \
  -v "$OUT_DIR/apisix.yaml:/usr/local/apisix/conf/apisix.yaml:ro" \
  "$APISIX_IMAGE" >/dev/null

for _ in $(seq 1 80); do
  if curl -fsS http://127.0.0.1:9000/echo/hello >/dev/null 2>&1 \
    && curl -fsS http://127.0.0.1:8080/echo/hello >/dev/null 2>&1 \
    && curl -fsS http://127.0.0.1:9080/echo/hello >/dev/null 2>&1; then
    break
  fi
  sleep 0.25
done

echo "smoke echo:    $(curl -fsS http://127.0.0.1:9000/echo/hello)"
echo "smoke pulsegw: $(curl -fsS http://127.0.0.1:8080/echo/hello)"
echo "smoke apisix:  $(curl -fsS http://127.0.0.1:9080/echo/hello)"

run_one() {
  local name="$1" url="$2"
  echo "=== $name ==="
  oha -z "$WARM_Z" -c "$OHA_C" --no-tui "$url" >/dev/null
  oha -z "$OHA_Z" -c "$OHA_C" --latency-correction --no-tui "$url" >"$OUT_DIR/${name}.oha.txt"
}

run_one direct http://127.0.0.1:9000/echo/hello
run_one pulsegw http://127.0.0.1:8080/echo/hello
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
echo "=== PulseGW vs APISIX (both Docker, same network + nginx echo) ==="
summarize direct "$OUT_DIR/direct.oha.txt"
summarize pulsegw "$OUT_DIR/pulsegw.oha.txt"
summarize apisix "$OUT_DIR/apisix.oha.txt"
echo
echo "Caveat: Docker Desktop on macOS still adds port-publish tax; fairer than host-vs-container, still not bare-metal Linux."
echo "raw: $OUT_DIR/"
