use serde::{Deserialize, Serialize};

use crate::consumer::Consumer;
use crate::route::Route;
use crate::tenant::Tenant;
use crate::upstream::Upstream;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GatewayConfig {
    #[serde(default = "default_listeners")]
    pub listeners: Vec<ListenerConfig>,
    #[serde(default)]
    pub admin: AdminConfig,
    #[serde(default)]
    pub tenants: Vec<Tenant>,
    #[serde(default)]
    pub routes: Vec<Route>,
    #[serde(default)]
    pub upstreams: Vec<Upstream>,
    #[serde(default)]
    pub consumers: Vec<Consumer>,
}

fn default_listeners() -> Vec<ListenerConfig> {
    vec![ListenerConfig {
        address: "0.0.0.0:8080".into(),
        tls: None,
        protocol: ListenerProtocol::Http,
        upstream_id: None,
    }]
}

/// Data-plane listener mode.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ListenerProtocol {
    /// HTTP/1.1 + HTTP/2 reverse proxy (default).
    #[default]
    Http,
    /// Raw TCP byte tunnel to an upstream (L4).
    Tcp,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ListenerConfig {
    pub address: String,
    /// Optional TLS termination for this listener (PEM cert + key paths).
    /// Only applied for [`ListenerProtocol::Http`].
    #[serde(default)]
    pub tls: Option<TlsConfig>,
    /// `http` (default) or `tcp` stream proxy.
    #[serde(default)]
    pub protocol: ListenerProtocol,
    /// Required when `protocol: tcp` — upstream id to tunnel into.
    #[serde(default)]
    pub upstream_id: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct TlsConfig {
    pub cert_file: String,
    pub key_file: String,
    /// Optional client CA PEM. When set, listeners require client certificates (mTLS).
    #[serde(default)]
    pub client_ca_file: Option<String>,
}

/// Optional OIDC resource-server settings for Admin API bearer JWTs.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct AdminOidcConfig {
    /// `https://idp/.well-known/openid-configuration`
    pub discovery_url: String,
    /// OIDC client id (also used by Admin UI SPA login).
    pub client_id: String,
    /// Expected `iss` (defaults to discovery `issuer` when omitted).
    #[serde(default)]
    pub issuer: Option<String>,
    /// Expected `aud` on access/id tokens.
    #[serde(default)]
    pub audience: Option<String>,
    /// Scopes requested by Admin UI (default `openid profile`).
    #[serde(default = "default_admin_oidc_scopes")]
    pub scopes: String,
}

fn default_admin_oidc_scopes() -> String {
    "openid profile".into()
}

/// Admin API authorization role (enterprise RBAC).
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum AdminRole {
    Viewer,
    Operator,
    Admin,
    Superadmin,
}

impl AdminRole {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Viewer => "viewer",
            Self::Operator => "operator",
            Self::Admin => "admin",
            Self::Superadmin => "superadmin",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "viewer" => Some(Self::Viewer),
            "operator" => Some(Self::Operator),
            "admin" => Some(Self::Admin),
            "superadmin" | "super_admin" => Some(Self::Superadmin),
            _ => None,
        }
    }

    pub fn allows(self, required: Self) -> bool {
        self >= required
    }
}

impl std::fmt::Display for AdminRole {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Map IdP group / role claim values onto [`AdminRole`].
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct AdminRbacConfig {
    /// JWT claim holding group or role names (default `groups`).
    #[serde(default = "default_rbac_claim")]
    pub claim: String,
    /// Claim value → role. Highest matching role wins.
    #[serde(default)]
    pub map: std::collections::BTreeMap<String, AdminRole>,
    /// Used when no mapped claim value matches.
    #[serde(default = "default_rbac_role")]
    pub default_role: AdminRole,
}

fn default_rbac_claim() -> String {
    "groups".into()
}

fn default_rbac_role() -> AdminRole {
    AdminRole::Viewer
}

impl Default for AdminRbacConfig {
    fn default() -> Self {
        Self {
            claim: default_rbac_claim(),
            map: std::collections::BTreeMap::new(),
            default_role: default_rbac_role(),
        }
    }
}

impl AdminRbacConfig {
    /// Resolve role from claim values. Empty input → `default_role`.
    pub fn resolve(&self, claim_values: &[String]) -> AdminRole {
        let mut best: Option<AdminRole> = None;
        for value in claim_values {
            if let Some(role) = self.map.get(value) {
                best = Some(best.map_or(*role, |b| b.max(*role)));
            }
        }
        best.unwrap_or(self.default_role)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct AdminConfig {
    #[serde(default = "default_admin_address")]
    pub address: String,
    #[serde(default = "default_admin_token")]
    pub token: String,
    /// When set, Admin API also accepts Bearer JWTs validated via OIDC JWKS.
    #[serde(default)]
    pub oidc: Option<AdminOidcConfig>,
    /// When set, OIDC principals are role-mapped. Absent → authenticated callers
    /// keep full access (backward compatible). Static admin token is always `superadmin`.
    #[serde(default)]
    pub rbac: Option<AdminRbacConfig>,
    /// GitOps / change-request gates for production mutations.
    #[serde(default)]
    pub gitops: Option<AdminGitopsConfig>,
    /// Control-plane HA / leader election.
    #[serde(default)]
    pub ha: Option<AdminHaConfig>,
    /// SAML 2.0 SSO for the Admin console / API session tokens.
    #[serde(default)]
    pub saml: Option<AdminSamlConfig>,
    /// SCIM 2.0 provisioning endpoint (users/groups → RBAC enrichment).
    #[serde(default)]
    pub scim: Option<AdminScimConfig>,
    /// Optional commercial license file gate.
    #[serde(default)]
    pub license: Option<AdminLicenseConfig>,
    /// Durable config-version backend (file / postgres). Default: memory-only.
    #[serde(default)]
    pub persist: Option<AdminPersistConfig>,
    /// Allowed Admin UI / browser origins for CORS (exact Origin values).
    /// Empty → local Admin UI defaults only (`http://127.0.0.1:8081`, `http://localhost:8081`).
    /// Never mirrors arbitrary request Origins.
    #[serde(default)]
    pub cors_origins: Vec<String>,
}

impl Default for AdminConfig {
    fn default() -> Self {
        Self {
            address: default_admin_address(),
            token: default_admin_token(),
            oidc: None,
            rbac: None,
            gitops: None,
            ha: None,
            saml: None,
            scim: None,
            license: None,
            persist: None,
            cors_origins: Vec::new(),
        }
    }
}

/// Durable storage for versioned Admin config snapshots (and optional SCIM).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct AdminPersistConfig {
    /// `memory` (default) | `file` | `postgres`
    #[serde(default = "default_persist_backend")]
    pub backend: String,
    /// JSON history file for `file` backend (also used as local cache).
    #[serde(default)]
    pub path: Option<String>,
    /// Postgres URL, e.g. `postgres://user:pass@host/db` (`sslmode` supported by driver).
    #[serde(default)]
    pub postgres_url: Option<String>,
}

fn default_persist_backend() -> String {
    "memory".into()
}

/// SAML 2.0 service-provider settings for Admin SSO.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct AdminSamlConfig {
    /// SP entity ID (often the ACS URL or a URN).
    pub entity_id: String,
    /// Assertion Consumer Service URL (absolute).
    pub acs_url: String,
    /// IdP SSO HTTP-Redirect URL.
    pub idp_sso_url: String,
    /// Optional IdP X.509 cert PEM (signature verification when `require_signature`).
    #[serde(default)]
    pub idp_certificate_pem: Option<String>,
    /// When true (default), ACS rejects unsigned assertions.
    #[serde(default = "default_true")]
    pub require_signature: bool,
    /// Attribute name for groups (default `groups`).
    #[serde(default = "default_saml_groups_attr")]
    pub groups_attribute: String,
    /// When true, ACS also accepts JSON test assertions (lab only).
    #[serde(default)]
    pub allow_test_assertion: bool,
    /// Session JWT TTL seconds (default 8h).
    #[serde(default = "default_saml_session_ttl")]
    pub session_ttl_secs: u64,
    /// Absolute `RelayState` / Admin UI origins allowed for post-ACS redirect
    /// (e.g. `http://127.0.0.1:8081`). Empty = absolute redirects disabled.
    #[serde(default)]
    pub allowed_relay_origins: Vec<String>,
}

fn default_saml_groups_attr() -> String {
    "groups".into()
}
fn default_saml_session_ttl() -> u64 {
    28_800
}

/// SCIM 2.0 bearer-token protected directory sync.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct AdminScimConfig {
    /// Bearer token for `/scim/v2/*` (distinct from admin.token).
    pub token: String,
    /// Base path (default `/scim/v2`).
    #[serde(default = "default_scim_base")]
    pub base_path: String,
    /// Optional JSON file to persist Users/Groups across restarts.
    #[serde(default)]
    pub persist_path: Option<String>,
}

fn default_scim_base() -> String {
    "/scim/v2".into()
}

/// License file enforcement for air-gapped / commercial builds.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct AdminLicenseConfig {
    /// Path to license JSON (`subject`, `expires_at`, `features`, `signature` optional).
    pub path: String,
    /// When true, refuse to start Admin if license missing/expired.
    #[serde(default)]
    pub enforce: bool,
}

/// Change-request / webhook controls for the Admin control plane.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct AdminGitopsConfig {
    /// When true, direct Admin CRUD returns **423** (except `superadmin` break-glass).
    /// Mutations must go through `/admin/changes` approve → apply.
    #[serde(default)]
    pub require_approval: bool,
    /// Shared secret for `POST /admin/gitops/webhook` (Git push / PR merge).
    #[serde(default)]
    pub webhook_token: Option<String>,
    /// When true, webhook creates an approved change and applies immediately.
    #[serde(default)]
    pub auto_apply_webhook: bool,
}

/// File-lease leader election for multi-replica control planes.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct AdminHaConfig {
    #[serde(default)]
    pub enabled: bool,
    /// Shared filesystem path for the lease JSON file.
    #[serde(default = "default_lease_path")]
    pub lease_path: String,
    #[serde(default = "default_lease_ttl")]
    pub lease_ttl_secs: u64,
    #[serde(default = "default_lease_renew")]
    pub renew_secs: u64,
    /// Stable instance id (default: random UUID at boot).
    #[serde(default)]
    pub instance_id: Option<String>,
    /// URL peers should forward writes to when this instance holds the lease.
    #[serde(default)]
    pub advertise_url: Option<String>,
    /// HMAC key for lease integrity. Defaults to `admin.token` when unset.
    #[serde(default)]
    pub lease_hmac_secret: Option<String>,
    /// Allowed leader `advertise_url` values for write-forwarding (SSRF guard).
    /// When empty, followers refuse to forward.
    #[serde(default)]
    pub allowed_advertise_urls: Vec<String>,
}

impl Default for AdminHaConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            lease_path: default_lease_path(),
            lease_ttl_secs: default_lease_ttl(),
            renew_secs: default_lease_renew(),
            instance_id: None,
            advertise_url: None,
            lease_hmac_secret: None,
            allowed_advertise_urls: Vec::new(),
        }
    }
}

fn default_lease_path() -> String {
    "/tmp/pulsegw-cp.lease".into()
}
fn default_lease_ttl() -> u64 {
    10
}
fn default_lease_renew() -> u64 {
    3
}

fn default_admin_address() -> String {
    "127.0.0.1:9180".into()
}

fn default_admin_token() -> String {
    String::new()
}

/// Well-known insecure tokens that must never be accepted at runtime.
pub fn is_insecure_admin_token(token: &str) -> bool {
    matches!(
        token.trim(),
        "pulsegw-dev-token" | "changeme" | "change-me" | "secret" | "admin" | "password"
    )
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TimeoutConfig {
    /// Connect timeout in milliseconds.
    #[serde(default = "default_connect_ms")]
    pub connect_ms: u64,
    /// Full request/response timeout in milliseconds.
    #[serde(default = "default_request_ms")]
    pub request_ms: u64,
}

impl Default for TimeoutConfig {
    fn default() -> Self {
        Self {
            connect_ms: default_connect_ms(),
            request_ms: default_request_ms(),
        }
    }
}

fn default_connect_ms() -> u64 {
    5_000
}

fn default_request_ms() -> u64 {
    30_000
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PluginConfig {
    pub name: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub config: serde_json::Value,
}

fn default_true() -> bool {
    true
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HealthCheckConfig {
    /// Probe path (e.g. `/health`).
    #[serde(default = "default_hc_path")]
    pub path: String,
    /// Interval between active probes in milliseconds.
    #[serde(default = "default_hc_interval_ms")]
    pub interval_ms: u64,
    /// Passive consecutive failures before marking unhealthy.
    #[serde(default = "default_hc_unhealthy")]
    pub unhealthy_threshold: u32,
    /// Passive consecutive successes before marking healthy.
    #[serde(default = "default_hc_healthy")]
    pub healthy_threshold: u32,
    /// Expected HTTP status for active check.
    #[serde(default = "default_hc_status")]
    pub expected_status: u16,
}

impl Default for HealthCheckConfig {
    fn default() -> Self {
        Self {
            path: default_hc_path(),
            interval_ms: default_hc_interval_ms(),
            unhealthy_threshold: default_hc_unhealthy(),
            healthy_threshold: default_hc_healthy(),
            expected_status: default_hc_status(),
        }
    }
}

fn default_hc_path() -> String {
    "/health".into()
}

fn default_hc_interval_ms() -> u64 {
    5_000
}

fn default_hc_unhealthy() -> u32 {
    3
}

fn default_hc_healthy() -> u32 {
    2
}

fn default_hc_status() -> u16 {
    200
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CircuitBreakerConfig {
    /// Failures before opening the circuit.
    #[serde(default = "default_cb_failure")]
    pub failure_threshold: u32,
    /// Successes in half-open before closing.
    #[serde(default = "default_cb_success")]
    pub success_threshold: u32,
    /// Open state duration in milliseconds.
    #[serde(default = "default_cb_open_ms")]
    pub open_ms: u64,
}

impl Default for CircuitBreakerConfig {
    fn default() -> Self {
        Self {
            failure_threshold: default_cb_failure(),
            success_threshold: default_cb_success(),
            open_ms: default_cb_open_ms(),
        }
    }
}

fn default_cb_failure() -> u32 {
    5
}

fn default_cb_success() -> u32 {
    2
}

fn default_cb_open_ms() -> u64 {
    10_000
}
