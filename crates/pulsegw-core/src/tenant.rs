//! Multi-tenant workspace model for the Admin control plane.

use serde::{Deserialize, Serialize};

use crate::config::AdminRole;

pub type TenantId = String;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct TenantMember {
    /// IdP subject (`sub`) or stable username.
    pub subject: String,
    /// Role inside this tenant (defaults to operator).
    #[serde(default = "default_member_role")]
    pub role: AdminRole,
}

fn default_member_role() -> AdminRole {
    AdminRole::Operator
}

/// Soft limits enforced by the `quota` plugin (and Admin APIs).
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct TenantQuota {
    /// Requests per second (token bucket).
    #[serde(default)]
    pub qps: Option<u32>,
    /// Max in-flight requests.
    #[serde(default)]
    pub concurrent: Option<u32>,
    /// Soft cap for the UTC calendar month.
    #[serde(default)]
    pub monthly_requests: Option<u64>,
    /// Soft cap for AI tokens per UTC day (when plugin observes token usage).
    #[serde(default)]
    pub ai_tokens_per_day: Option<u64>,
}

impl TenantQuota {
    pub fn is_empty(&self) -> bool {
        self.qps.is_none()
            && self.concurrent.is_none()
            && self.monthly_requests.is_none()
            && self.ai_tokens_per_day.is_none()
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Tenant {
    pub id: TenantId,
    #[serde(default)]
    pub display_name: String,
    #[serde(default)]
    pub labels: std::collections::HashMap<String, String>,
    #[serde(default)]
    pub members: Vec<TenantMember>,
    #[serde(default)]
    pub quotas: TenantQuota,
}

impl Tenant {
    pub fn display(&self) -> &str {
        if self.display_name.trim().is_empty() {
            &self.id
        } else {
            &self.display_name
        }
    }

    pub fn member_subjects(&self) -> impl Iterator<Item = &str> {
        self.members.iter().map(|m| m.subject.as_str())
    }

    pub fn is_member(&self, subject: &str) -> bool {
        self.members.iter().any(|m| m.subject == subject)
    }
}

/// Resolve tenant ids a principal can access.
/// Superadmin / empty membership directory → unrestricted (`None`).
pub fn tenants_for_subject(tenants: &[Tenant], subject: &str, global_role: AdminRole) -> Option<Vec<String>> {
    if global_role == AdminRole::Superadmin {
        return None; // unrestricted
    }
    let ids: Vec<String> = tenants
        .iter()
        .filter(|t| t.is_member(subject))
        .map(|t| t.id.clone())
        .collect();
    Some(ids)
}
