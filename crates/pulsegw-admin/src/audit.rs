//! In-process append-only audit log (ring buffer) for Admin mutations.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::extract::{Query, State};
use axum::http::HeaderValue;
use axum::response::Response;
use axum::Json;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::principal::AdminPrincipal;
use crate::router::AdminAppState;

const DEFAULT_CAPACITY: usize = 10_000;

#[derive(Clone, Debug, Serialize)]
pub struct AuditEvent {
    pub id: String,
    pub ts: String,
    pub actor: String,
    pub auth: String,
    pub role: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tenant: Option<String>,
    pub action: String,
    pub resource_type: String,
    pub resource_id: String,
    pub result: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub diff: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
}

pub struct AuditLog {
    inner: Mutex<VecDeque<AuditEvent>>,
    capacity: usize,
}

impl Default for AuditLog {
    fn default() -> Self {
        Self::with_capacity(DEFAULT_CAPACITY)
    }
}

impl AuditLog {
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            inner: Mutex::new(VecDeque::with_capacity(capacity.min(1024))),
            capacity: capacity.max(1),
        }
    }

    pub fn record(
        &self,
        principal: &AdminPrincipal,
        action: impl Into<String>,
        resource_type: impl Into<String>,
        resource_id: impl Into<String>,
        result: impl Into<String>,
        diff: Option<serde_json::Value>,
    ) -> AuditEvent {
        let event = AuditEvent {
            id: Uuid::new_v4().to_string(),
            ts: now_rfc3339(),
            actor: principal.subject.clone(),
            auth: principal.auth.as_str().into(),
            role: principal.role.as_str().into(),
            tenant: principal.tenants.first().cloned(),
            action: action.into(),
            resource_type: resource_type.into(),
            resource_id: resource_id.into(),
            result: result.into(),
            diff,
            request_id: None,
        };

        if let Ok(mut guard) = self.inner.lock() {
            if guard.len() >= self.capacity {
                guard.pop_front();
            }
            guard.push_back(event.clone());
        }

        tracing::info!(
            target: "pulsegw_audit",
            audit_id = %event.id,
            actor = %event.actor,
            auth = %event.auth,
            role = %event.role,
            action = %event.action,
            resource_type = %event.resource_type,
            resource_id = %event.resource_id,
            result = %event.result,
            "admin audit"
        );

        event
    }

    pub fn list(&self, filter: &AuditFilter) -> Vec<AuditEvent> {
        let Ok(guard) = self.inner.lock() else {
            return Vec::new();
        };
        let limit = filter.limit.unwrap_or(100).clamp(1, 1000);
        guard
            .iter()
            .rev()
            .filter(|e| filter.matches(e))
            .take(limit)
            .cloned()
            .collect()
    }
}

#[derive(Debug, Default, Deserialize)]
pub struct AuditFilter {
    pub since: Option<String>,
    pub actor: Option<String>,
    pub action: Option<String>,
    pub resource_type: Option<String>,
    pub resource_id: Option<String>,
    pub limit: Option<usize>,
}

impl AuditFilter {
    fn matches(&self, event: &AuditEvent) -> bool {
        if let Some(ref since) = self.since {
            if event.ts.as_str() < since.as_str() {
                return false;
            }
        }
        if let Some(ref actor) = self.actor {
            if event.actor != *actor {
                return false;
            }
        }
        if let Some(ref action) = self.action {
            if event.action != *action {
                return false;
            }
        }
        if let Some(ref rt) = self.resource_type {
            if event.resource_type != *rt {
                return false;
            }
        }
        if let Some(ref rid) = self.resource_id {
            if event.resource_id != *rid {
                return false;
            }
        }
        true
    }
}

#[derive(Serialize)]
pub struct AuditListResponse {
    pub items: Vec<AuditEvent>,
    pub next_cursor: Option<String>,
}

pub async fn list_audit(
    State(state): State<AdminAppState>,
    Query(filter): Query<AuditFilter>,
) -> Json<AuditListResponse> {
    Json(AuditListResponse {
        items: state.audit.list(&filter),
        next_cursor: None,
    })
}

/// Attach `X-PulseGW-Audit-Id` to an existing response.
pub fn with_audit_header(mut response: Response, audit_id: &str) -> Response {
    if let Ok(value) = HeaderValue::from_str(audit_id) {
        response.headers_mut().insert("x-pulsegw-audit-id", value);
    }
    response
}

pub fn audit_denied(
    principal: &AdminPrincipal,
    audit: &AuditLog,
    action: &str,
    resource_type: &str,
    resource_id: &str,
) {
    let _ = audit.record(
        principal,
        action,
        resource_type,
        resource_id,
        "denied",
        None,
    );
}

fn now_rfc3339() -> String {
    let dur = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let secs = dur.as_secs();
    let millis = dur.subsec_millis();
    // UTC approximate formatting without chrono: YYYY-MM-DDTHH:MM:SS.mmmZ
    let days = secs / 86_400;
    let time_of_day = secs % 86_400;
    let hour = time_of_day / 3600;
    let min = (time_of_day % 3600) / 60;
    let sec = time_of_day % 60;
    let (year, month, day) = civil_from_days(days as i32);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{min:02}:{sec:02}.{millis:03}Z")
}

/// Days since Unix epoch → proleptic Gregorian Y-M-D (Howard Hinnant algorithm).
fn civil_from_days(days: i32) -> (i32, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u32;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i32 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    (y, m, d)
}

/// Helper used by handlers that already hold Extension principal.
pub fn record_mutation(
    principal: &AdminPrincipal,
    audit: &AuditLog,
    action: &str,
    resource_type: &str,
    resource_id: &str,
    result: &str,
) -> AuditEvent {
    audit.record(
        principal,
        action,
        resource_type,
        resource_id,
        result,
        None,
    )
}
