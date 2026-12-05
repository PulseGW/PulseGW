//! In-memory change request store for GitOps approval flows.

use std::sync::Mutex;

use pulsegw_core::GatewayConfig;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ChangeStatus {
    Pending,
    Approved,
    Rejected,
    Applied,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ChangeRequest {
    pub id: String,
    pub status: ChangeStatus,
    pub comment: String,
    pub base_version: u64,
    pub author: String,
    pub created_at: String,
    #[serde(default)]
    pub reviewed_by: Option<String>,
    #[serde(default)]
    pub reviewed_at: Option<String>,
    #[serde(default)]
    pub applied_version: Option<u64>,
    #[serde(default)]
    pub reject_reason: Option<String>,
    pub summary: ChangeSummary,
    /// Authored gateway snapshot to apply.
    pub snapshot: GatewayConfig,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChangeSummary {
    pub routes: usize,
    pub upstreams: usize,
    pub consumers: usize,
    pub tenants: usize,
}

impl ChangeSummary {
    pub fn from_config(cfg: &GatewayConfig) -> Self {
        Self {
            routes: cfg.routes.len(),
            upstreams: cfg.upstreams.len(),
            consumers: cfg.consumers.len(),
            tenants: cfg.tenants.len(),
        }
    }
}

#[derive(Default)]
pub struct ChangeStore {
    inner: Mutex<Vec<ChangeRequest>>,
}

impl ChangeStore {
    pub fn create(&self, req: ChangeRequest) -> ChangeRequest {
        let mut guard = self.inner.lock().expect("change store");
        guard.insert(0, req.clone());
        // Cap history.
        if guard.len() > 500 {
            guard.truncate(500);
        }
        req
    }

    pub fn get(&self, id: &str) -> Option<ChangeRequest> {
        self.inner
            .lock()
            .expect("change store")
            .iter()
            .find(|c| c.id == id)
            .cloned()
    }

    pub fn update<F>(&self, id: &str, f: F) -> Option<ChangeRequest>
    where
        F: FnOnce(&mut ChangeRequest),
    {
        let mut guard = self.inner.lock().expect("change store");
        let item = guard.iter_mut().find(|c| c.id == id)?;
        f(item);
        Some(item.clone())
    }

    pub fn list(&self, status: Option<&ChangeStatus>, limit: usize) -> Vec<ChangeRequest> {
        let guard = self.inner.lock().expect("change store");
        guard
            .iter()
            .filter(|c| status.map(|s| &c.status == s).unwrap_or(true))
            .take(limit.max(1))
            .cloned()
            .collect()
    }
}
