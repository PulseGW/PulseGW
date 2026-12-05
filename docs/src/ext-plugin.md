# Ext-plugin (sidecar)

External process over HTTP or Unix socket. PulseGW POSTs JSON:

```json
{ "method": "GET", "path": "/v1/x", "headers": { "authorization": "..." } }
```

Sidecar responds:

```json
{
  "action": "continue",
  "set_headers": { "X-Ext": "1" },
  "remove_headers": [],
  "set_ext": { "consumer": "alice" }
}
```

Or reject:

```json
{ "action": "reject", "status": 403, "body": "{\"error\":\"denied\"}" }
```

```yaml
plugins:
  - name: ext-plugin
    enabled: true
    config:
      http_url: "http://127.0.0.1:9099/ext"
      # unix_socket: "/tmp/pulsegw-ext.sock"
      timeout_ms: 50
```
