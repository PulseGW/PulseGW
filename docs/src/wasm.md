# WASM plugins

Modules must live under `PULSEGW_WASM_DIR` (default `./wasm`).

See repository [`wasm/README.md`](../../wasm/README.md) for the host ABI and `deny.wat` fixture.

```yaml
plugins:
  - name: wasm
    enabled: true
    config:
      module_path: "deny.wat"
      timeout_ms: 50
```
