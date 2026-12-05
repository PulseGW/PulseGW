# SAML SSO & SCIM

Enterprise E11: Admin SAML 2.0 login and SCIM 2.0 user/group provisioning.

## SAML

```yaml
admin:
  token: "…"
  rbac:
    claim: groups
    map:
      pulsegw-admins: admin
      pulsegw-viewers: viewer
    default_role: viewer
  saml:
    entity_id: "https://pulsegw.example/sp"
    acs_url: "https://pulsegw.example/admin/auth/saml/acs"
    idp_sso_url: "https://idp.example/app/sso"
    groups_attribute: groups
    allow_test_assertion: false
    session_ttl_secs: 28800
```

| Path | Auth | Notes |
|------|------|--------|
| `GET /admin/auth/saml/login` | public | Redirect to IdP with AuthnRequest |
| `POST /admin/auth/saml/acs` | public | Form `SAMLResponse` → session JWT |
| `POST /admin/auth/saml/acs/test` | public | Lab JSON assertion when `allow_test_assertion` |

Successful ACS returns `{ access_token, me, expires_in }`. Use the token as `Authorization: Bearer …` on Admin APIs (`auth: saml`).

Groups from the assertion (and SCIM membership) are mapped through `admin.rbac`.

## SCIM 2.0

```yaml
admin:
  scim:
    token: "scim-provisioning-secret"
    base_path: /scim/v2
```

| Path | Bearer |
|------|--------|
| `GET/POST /scim/v2/Users` | `admin.scim.token` |
| `GET/DELETE /scim/v2/Users/{id}` | same |
| `GET/POST /scim/v2/Groups` | same |
| `GET /scim/v2/Groups/{id}` | same |
| `GET /scim/v2/ServiceProviderConfig` | same |
| `GET /admin/scim/directory` | Admin RBAC (viewer+) |

In-memory directory; group `displayName` values participate in RBAC map lookups during SAML login.
