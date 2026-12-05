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

Recommended release flow:

1. `cargo publish` / container build from tagged commit.
2. Generate SBOM + attach to GitHub Release.
3. Sign container image with [cosign](https://docs.sigstore.dev/cosign/overview/) keyless or key-based.
4. Publish checksums (`sha256sum`) for air-gap tarballs.

Verify example:

```bash
cosign verify ghcr.io/keremzytn/pulsegw:0.1.0
sha256sum -c pulsegw-0.1.0.sha256
```
