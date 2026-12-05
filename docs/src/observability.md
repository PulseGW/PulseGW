# Observability

## Prometheus

`GET /admin/metrics` (authenticated).

Useful series:

- `pulsegw_requests_total`, `pulsegw_upstream_errors_total`, `pulsegw_circuit_open_total`
- AI: `pulsegw_ai_prompt_tokens_total{model,source}`, `pulsegw_ai_completion_tokens_total`, `pulsegw_ai_cache_total`

## OpenTelemetry

Set `OTEL_EXPORTER_OTLP_ENDPOINT` (e.g. `http://otel-collector:4317`) to export traces. Request handling is instrumented as `pulsegw.request`.
