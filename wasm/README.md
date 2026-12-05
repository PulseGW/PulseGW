# WASM plugins

PulseGW loads `.wasm` / `.wat` modules from this allowlisted directory (`PULSEGW_WASM_DIR`, default `./wasm`).

## Guest ABI

Export:

- `memory`
- `on_request() -> i32` — `0` continue, non-zero short-circuit

Optional imports (`pulsegw`):

| Function | Purpose |
|----------|---------|
| `get_path(ptr, max)` | write request path |
| `get_method(ptr, max)` | write HTTP method |
| `get_header(name_ptr, name_len, out_ptr, out_max)` | read request header |
| `set_request_header(name_ptr, name_len, val_ptr, val_len)` | mutate request |
| `reject(status)` | short-circuit with HTTP status |

## Example route config

```yaml
plugins:
  - name: wasm
    enabled: true
    config:
      module_path: "deny.wat"   # relative to wasm/
      timeout_ms: 50
      memory_limit_bytes: 1048576
```

See `deny.wat` for a reject-all fixture.
