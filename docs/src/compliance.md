# Compliance pack

Enterprise E12: SBOM, CVE handling, SOC2 control map, signed releases.

## SBOM

CI job `sbom` (`.github/workflows/sbom.yml`) builds a CycloneDX JSON SBOM for the `pulsegw` binary via `cargo cyclonedx` (or falls back to `cargo metadata` inventory).

Artifacts: `pulsegw.cdx.json` uploaded on every `main` push and release tag.

## CVE SLA

| Severity | Triage | Fix / mitigation target |
|----------|--------|-------------------------|
| Critical | 24h | 7 days (or temporary WAF/network control) |
| High | 72h | 30 days |
| Medium | 1 week | Next minor |
| Low | Best effort | LTS window |

Track advisories in GitHub Security / Dependabot. Air-gapped customers receive advisory notes with the offline bundle.

## SOC2 control map (sample)

| Control theme | PulseGW evidence |
|---------------|------------------|
| Access control | Admin RBAC roles, OIDC/SAML, break-glass token audit |
| Change management | Versioned config store, GitOps change approve/apply, audit log |
| Logging / monitoring | `GET /admin/audit`, Prometheus metrics, OTLP hooks |
| Encryption | TLS listeners, mTLS upstream options, secret refs (no plaintext in UI lists) |
| Availability | HA CP lease, PDB, config backup/restore |
| Vendor / supply chain | SBOM artifact, pinned CI toolchain |

## Signed releases

CI workflow `.github/workflows/release-sign.yml` runs on `v*` tags:

1. Builds `pulsegw` release binary.
2. Writes `sha256` checksums.
3. **Cosign keyless** (`sign-blob`) via GitHub OIDC → `.cosign.bundle`.
4. Uploads binary + checksum + bundle to the GitHub Release.

Verify a release blob:

```bash
cosign verify-blob \
  --bundle pulsegw-linux-amd64.cosign.bundle \
  --certificate-identity-regexp 'https://github.com/.*/\.github/workflows/release-sign\.yml@.*' \
  --certificate-oidc-issuer https://token.actions.githubusercontent.com \
  pulsegw-linux-amd64
sha256sum -c pulsegw-linux-amd64.sha256
```

Container images (optional): `cosign sign` / `cosign verify` against `ghcr.io/...` with the same keyless identity.
