#!/usr/bin/env bash
# Sustained soak + /admin/metrics scrape + RSS/FD sampling.
# See docs/PERFORMANCE.md / docs/BENCHMARKS.md.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

export PULSEGW_ADMIN_TOKEN="${PULSEGW_ADMIN_TOKEN:-pulsegw-bench-local-token}"
export RUST_LOG="${RUST_LOG:-error}"

ECHO_LISTEN="${ECHO_LISTEN:-127.0.0.1:9000}"
GATEWAY_LISTEN="${GATEWAY_LISTEN:-127.0.0.1:8080}"
ADMIN_LISTEN="${ADMIN_LISTEN:-127.0.0.1:9180}"
GATEWAY_CONFIG="${GATEWAY_CONFIG:-configs/gateway.bench.yaml}"
OHA_C="${OHA_C:-50}"
SOAK_Z="${SOAK_Z:-10m}"          # recommended 10–15m; override for smoke (e.g. 90s)
SAMPLE_SECS="${SAMPLE_SECS:-15}" # RSS/FD/metrics sample interval
OUT_DIR="${OUT_DIR:-/tmp/pulsegw-bench-soak}"
WARM_Z="${WARM_Z:-5s}"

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
      sleep 0.3
    fi
  fi
}

scrape_metrics() {
  curl -fsS -H "Authorization: Bearer ${PULSEGW_ADMIN_TOKEN}" \
    "http://${ADMIN_LISTEN}/admin/metrics" 2>/dev/null || true
}

metric_sum() {
  # Sum prometheus counter/gauge lines matching prefix (ignore # HELP/TYPE).
  local prefix="$1" file="$2"
  awk -v p="$prefix" '
    $0 ~ /^#/ { next }
    index($1, p) == 1 {
      v = $NF
      if (v ~ /^[0-9.eE+-]+$/) s += v
    }
    END { printf "%.0f", s+0 }
  ' "$file"
}

sample_proc() {
  local pid="$1" label="$2"
  local rss_kb fd_n
  rss_kb="$(ps -o rss= -p "$pid" 2>/dev/null | tr -d ' ' || echo 0)"
  if command -v lsof >/dev/null 2>&1; then
    fd_n="$(lsof -nP -p "$pid" 2>/dev/null | wc -l | tr -d ' ')"
  else
    fd_n="?"
  fi
  scrape_metrics >"$OUT_DIR/metrics_${label}.txt"
  local reqs errs circuits
  reqs="$(metric_sum pulsegw_requests_total "$OUT_DIR/metrics_${label}.txt")"
  errs="$(metric_sum pulsegw_upstream_errors_total "$OUT_DIR/metrics_${label}.txt")"
  circuits="$(metric_sum pulsegw_circuit_open_total "$OUT_DIR/metrics_${label}.txt")"
  printf '%s\trss_kb=%s\tfd≈%s\trequests_total=%s\tupstream_errors=%s\tcircuit_open=%s\n' \
    "$label" "$rss_kb" "$fd_n" "$reqs" "$errs" "$circuits" | tee -a "$OUT_DIR/samples.tsv"
}

cleanup() {
  if [[ -f "$OUT_DIR/sampler.pid" ]]; then
    kill "$(cat "$OUT_DIR/sampler.pid")" 2>/dev/null || true
    rm -f "$OUT_DIR/sampler.pid"
  fi
  if [[ -f "$OUT_DIR/gateway.pid" ]]; then
    kill "$(cat "$OUT_DIR/gateway.pid")" 2>/dev/null || true
    rm -f "$OUT_DIR/gateway.pid"
  fi
  if [[ -f "$OUT_DIR/echo.pid" ]]; then
    kill "$(cat "$OUT_DIR/echo.pid")" 2>/dev/null || true
    rm -f "$OUT_DIR/echo.pid"
  fi
  kill_port 8080
  kill_port 9180
  kill_port 9000
}
trap cleanup EXIT

echo "commit: $(git rev-parse --short HEAD 2>/dev/null || echo unknown)"
echo "machine: $(uname -srm) | $(sysctl -n machdep.cpu.brand_string 2>/dev/null || true)"
echo "oha: $(oha --version 2>/dev/null | head -1)"
echo "params: soak=$SOAK_Z c=$OHA_C sample=${SAMPLE_SECS}s config=$GATEWAY_CONFIG"
echo

: >"$OUT_DIR/samples.tsv"
kill_port 9000
kill_port 8080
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
GW_PID="$(cat "$OUT_DIR/gateway.pid")"
for _ in $(seq 1 60); do
  if curl -fsS -H "Authorization: Bearer ${PULSEGW_ADMIN_TOKEN}" \
    "http://${ADMIN_LISTEN}/admin/health" >/dev/null 2>&1; then
    break
  fi
  sleep 0.2
done

oha -z "$WARM_Z" -c "$OHA_C" --no-tui "http://${GATEWAY_LISTEN}/echo/hello" >/dev/null
sample_proc "$GW_PID" t0

# Background sampler while oha runs.
(
  n=1
  while true; do
    sleep "$SAMPLE_SECS"
    sample_proc "$GW_PID" "t${n}" || true
    n=$((n + 1))
  done
) >"$OUT_DIR/sampler.log" 2>&1 &
echo $! >"$OUT_DIR/sampler.pid"

oha -z "$SOAK_Z" -c "$OHA_C" --latency-correction --no-tui \
  "http://${GATEWAY_LISTEN}/echo/hello" | tee "$OUT_DIR/oha.txt"

if [[ -f "$OUT_DIR/sampler.pid" ]]; then
  kill "$(cat "$OUT_DIR/sampler.pid")" 2>/dev/null || true
  rm -f "$OUT_DIR/sampler.pid"
fi
sample_proc "$GW_PID" tend

echo
echo "=== Soak summary ==="
grep -E 'Requests/sec:|50\.00%|99\.00%|Status code' -A20 "$OUT_DIR/oha.txt" | head -40
echo
echo "=== RSS / FD / metrics samples ==="
column -t -s $'\t' "$OUT_DIR/samples.tsv" 2>/dev/null || cat "$OUT_DIR/samples.tsv"

rss0="$(awk -F'\t' '/^t0\t/{for(i=1;i<=NF;i++) if($i ~ /^rss_kb=/){sub(/^rss_kb=/,"",$i); print $i}}' "$OUT_DIR/samples.tsv")"
rss1="$(awk -F'\t' '/^tend\t/{for(i=1;i<=NF;i++) if($i ~ /^rss_kb=/){sub(/^rss_kb=/,"",$i); print $i}}' "$OUT_DIR/samples.tsv")"
fd0="$(awk -F'\t' '/^t0\t/{for(i=1;i<=NF;i++) if($i ~ /^fd/){sub(/^fd≈/,"",$i); print $i}}' "$OUT_DIR/samples.tsv")"
fd1="$(awk -F'\t' '/^tend\t/{for(i=1;i<=NF;i++) if($i ~ /^fd/){sub(/^fd≈/,"",$i); print $i}}' "$OUT_DIR/samples.tsv")"
err0="$(awk -F'\t' '/^t0\t/{for(i=1;i<=NF;i++) if($i ~ /^upstream_errors=/){sub(/^upstream_errors=/,"",$i); print $i}}' "$OUT_DIR/samples.tsv")"
err1="$(awk -F'\t' '/^tend\t/{for(i=1;i<=NF;i++) if($i ~ /^upstream_errors=/){sub(/^upstream_errors=/,"",$i); print $i}}' "$OUT_DIR/samples.tsv")"
cir0="$(awk -F'\t' '/^t0\t/{for(i=1;i<=NF;i++) if($i ~ /^circuit_open=/){sub(/^circuit_open=/,"",$i); print $i}}' "$OUT_DIR/samples.tsv")"
cir1="$(awk -F'\t' '/^tend\t/{for(i=1;i<=NF;i++) if($i ~ /^circuit_open=/){sub(/^circuit_open=/,"",$i); print $i}}' "$OUT_DIR/samples.tsv")"

echo
echo "delta: rss_kb ${rss0:-?} → ${rss1:-?} | fd ${fd0:-?} → ${fd1:-?} | upstream_errors ${err0:-?} → ${err1:-?} | circuit_open ${cir0:-?} → ${cir1:-?}"
echo "raw: $OUT_DIR/"

# Soft pass/fail hints (not hard CI gates — soak is capacity evidence).
if grep -qE '\[502\]|\[503\]|\[504\]' "$OUT_DIR/oha.txt"; then
  echo "WARN: non-200 status codes present in oha output" >&2
fi
if [[ -n "${rss0:-}" && -n "${rss1:-}" && "$rss0" =~ ^[0-9]+$ && "$rss1" =~ ^[0-9]+$ ]]; then
  # Fail soft if RSS grew > 3x and more than +200MB (KB).
  growth=$((rss1 - rss0))
  if (( rss1 > rss0 * 3 && growth > 200000 )); then
    echo "WARN: RSS grew sharply (${rss0}KB → ${rss1}KB)" >&2
  fi
fi
