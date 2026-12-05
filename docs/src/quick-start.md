# Quick start

```bash
cargo build --release
cargo run -- --config configs/gateway.example.yaml
```

- **Proxy:** `0.0.0.0:8080`
- **Admin:** `127.0.0.1:9180` (Bearer `pulsegw-dev-token`)

```bash
# mock upstream on :9000, then:
curl http://127.0.0.1:8080/echo/hello
curl -H "Authorization: Bearer pulsegw-dev-token" http://127.0.0.1:9180/admin/health
```

Override the admin token with `PULSEGW_ADMIN_TOKEN`.
