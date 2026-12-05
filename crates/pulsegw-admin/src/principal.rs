//! Authenticated Admin API caller identity.

use pulsegw_core::AdminRole;
use serde::Serialize;

/// How the principal authenticated.
#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AdminAuthKind {
    Token,
    Oidc,
    Saml,
}

impl AdminAuthKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Token => "token",
            Self::Oidc => "oidc",
            Self::Saml => "saml",
        }
    }
}

/// Inserted by the auth middleware for every authenticated Admin request.
#[derive(Clone, Debug, Serialize)]
pub struct AdminPrincipal {
    pub subject: String,
    pub role: AdminRole,
    pub auth: AdminAuthKind,
    /// Reserved for multi-tenancy (E5); empty in the RBAC sprint.
    #[serde(default)]
    pub tenants: Vec<String>,
}

impl AdminPrincipal {
    pub fn break_glass_token() -> Self {
        Self {
            subject: "admin-token".into(),
            role: AdminRole::Superadmin,
            auth: AdminAuthKind::Token,
            tenants: Vec::new(),
        }
    }

    pub fn allows(&self, required: AdminRole) -> bool {
        self.role.allows(required)
    }
}
