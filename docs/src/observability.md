# Observability

## Prometheus

`GET /admin/metrics` (authenticated).

## OpenTelemetry

Set `OTEL_EXPORTER_OTLP_ENDPOINT` (e.g. `http://otel-collector:4317`) to export traces. Request handling is instrumented as `pulsegw.request`.
