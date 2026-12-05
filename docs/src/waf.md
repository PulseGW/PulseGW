# WAF & request validation

Enterprise E8: gateway-edge request guards.

## `request-validation`

```yaml
plugins:
  - name: request-validation
    config:
      allowed_methods: [POST]
      content_types: [application/json]
      max_body_bytes: 1048576
      required_headers: [X-Request-Id]
      json_schema:
        type: object
        required: [model]
        properties:
          model: { type: string }
      mode: block   # or detect
```

Lite schema supports `type`, `required`, and nested `properties` only.

## `waf-basic`

```yaml
plugins:
  - name: waf-basic
    config:
      max_uri_bytes: 2048
      max_header_bytes: 8192
      block_path_traversal: true
      block_sqli: true
      block_xss: true
      mode: block
```

Blocks return **403** (WAF) or **400/413/415** (validation). Metric:

`pulsegw_waf_blocked_total{plugin,reason}`

Use `mode: detect` to count without short-circuiting (false-positive escape).
