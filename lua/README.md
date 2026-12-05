# Lua plugins

Place `.lua` scripts here (or set `PULSEGW_LUA_DIR`). See docs: Lua plugins.

Example (`allow_key.lua`):

```lua
local key = pulsegw.get_header("x-api-key")
if key ~= "demo" then
  return pulsegw.reject(401, '{"error":"unauthorized"}')
end
```
