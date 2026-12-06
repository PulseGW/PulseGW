# Local throughput helpers. See docs/BENCHMARKS.md and docs/PERFORMANCE.md.

ECHO_LISTEN ?= 127.0.0.1:9000
GATEWAY_CONFIG ?= configs/gateway.bench.yaml
OHA_CONCURRENCY ?= 50
OHA_DURATION ?= 30s
# Local-only; override with a real secret if the admin API is exposed.
export PULSEGW_ADMIN_TOKEN ?= pulsegw-bench-local-token

.PHONY: bench-echo bench-gateway bench-direct bench-plugins help

help:
	@echo "Targets:"
	@echo "  make bench-echo      Build+run keep-alive echo on $(ECHO_LISTEN)"
	@echo "  make bench-gateway   Release build of pulsegw with bench config"
	@echo "  make bench-direct    oha against echo upstream (overhead baseline)"
	@echo "  make bench-plugins   Plugin cost matrix (oha -z 15s -c 50)"

bench-echo:
	cargo build --release -p pulsegw-echo
	./target/release/pulsegw-echo --listen $(ECHO_LISTEN)

bench-gateway:
	cargo build --release -p pulsegw
	PULSEGW_ADMIN_TOKEN="$(PULSEGW_ADMIN_TOKEN)" ./target/release/pulsegw \
		--config $(GATEWAY_CONFIG) \
		--config-watch-secs 0

bench-direct:
	oha -z $(OHA_DURATION) -c $(OHA_CONCURRENCY) --latency-correction \
		http://$(ECHO_LISTEN)/echo/hello

bench-plugins:
	bash scripts/bench-plugin-matrix.sh
