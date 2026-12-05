# Air-gap / LTS

Enterprise E13: offline install, license file, long-term support posture.

## Offline bundle (suggested layout)

```text
pulsegw-airgap-0.1.0/
  bin/pulsegw
  configs/gateway.example.yaml
  license.example.json
  sbom/pulsegw.cdx.json
  images/pulsegw-0.1.0.tar          # docker load
  images/pulsegw-admin-0.1.0.tar
  charts/pulsegw-*.tgz
  SHA256SUMS
  README-OFFLINE.md
```

Load images on the air-gapped host, install Helm charts from the chart tarball, mount `license.json` read-only.

## License file

```yaml
admin:
  license:
    path: /etc/pulsegw/license.json
    enforce: true
```

```json
{
  "subject": "acme-corp",
  "expires_at": "2027-12-31",
  "features": ["ha", "saml", "scim"],
  "signature": null
}
```

With `enforce: true`, PulseGW refuses to start when the file is missing or expired. Signature verification is reserved for commercial builds (HMAC/ed25519) — open-source builds treat `signature` as informational.

Env override: `PULSEGW_LICENSE_FILE=/path/to/license.json` (optional helper for ops).

## LTS policy

| Stream | Window | Notes |
|--------|--------|--------|
| Current minor (`0.x`) | Active | Features + security |
| N-1 minor | 6 months | Security + critical fixes only |
| Older | Best effort | Upgrade path docs only |

Tag LTS branches as `lts/0.1` after a minor is superseded. Backports require cherry-pick + SBOM refresh.
