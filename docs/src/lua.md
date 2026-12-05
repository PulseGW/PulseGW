# Lua plugins

PulseGW embeds Lua 5.4 via `mlua` (restricted stdlib, memory-limited, wall-clock timeout).

Scripts may be inline (`script`) or loaded from `PULSEGW_LUA_DIR` (default `./lua`) via `script_path`.

## Host API (`pulsegw`)

| Field / fn | Role |
|---|---|
| `path` / `method` | Request path and method |
| `get_header(name)` | Header value or `nil` |
| `set_header(name, value)` | Mutate request header |
| `set_ext(key, value)` | Proxy context extension (e.g. canary hints) |
| `reject(status[, body])` | Short-circuit; return value `"reject"` |

```yaml
plugins:
  - name: lua
    enabled: true
    config:
      timeout_ms: 50
      script: |
        local key = pulsegw.get_header("x-api-key")
        if key ~= "ok" then
          return pulsegw.reject(401, '{"error":"unauthorized"}')
        end
        pulsegw.set_header("X-Lua", "1")
```
