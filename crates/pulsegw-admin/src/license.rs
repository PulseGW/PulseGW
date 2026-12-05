//! Optional commercial / air-gap license file gate.

use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Deserialize;
use tracing::{info, warn};

#[derive(Clone, Debug, Deserialize)]
pub struct LicenseFile {
    pub subject: String,
    /// RFC3339 or `YYYY-MM-DD` expiry (UTC day).
    pub expires_at: String,
    #[serde(default)]
    pub features: Vec<String>,
    /// Reserved for future signed license verification.
    #[serde(default)]
    #[allow(dead_code)]
    pub signature: Option<String>,
}

#[derive(Clone, Debug)]
pub struct LicenseStatus {
    pub valid: bool,
    pub subject: Option<String>,
    pub expires_at: Option<String>,
    pub features: Vec<String>,
    pub message: String,
}

impl LicenseStatus {
    pub fn missing(msg: impl Into<String>) -> Self {
        Self {
            valid: false,
            subject: None,
            expires_at: None,
            features: vec![],
            message: msg.into(),
        }
    }
}

fn parse_expiry_day(raw: &str) -> Option<String> {
    let s = raw.trim();
    if s.len() >= 10 && s.as_bytes()[4] == b'-' {
        return Some(s[..10].to_string());
    }
    None
}

fn utc_day() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let days = (secs / 86_400) as i32;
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
    format!("{y:04}-{m:02}-{d:02}")
}

pub fn load_license(path: &Path) -> LicenseStatus {
    let raw = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) => return LicenseStatus::missing(format!("license read failed: {e}")),
    };
    let file: LicenseFile = match serde_json::from_str(&raw) {
        Ok(f) => f,
        Err(e) => return LicenseStatus::missing(format!("license parse failed: {e}")),
    };
    let Some(exp) = parse_expiry_day(&file.expires_at) else {
        return LicenseStatus::missing("expires_at must be YYYY-MM-DD or RFC3339");
    };
    let today = utc_day();
    if exp < today {
        return LicenseStatus {
            valid: false,
            subject: Some(file.subject),
            expires_at: Some(exp),
            features: file.features,
            message: "license expired".into(),
        };
    }
    LicenseStatus {
        valid: true,
        subject: Some(file.subject),
        expires_at: Some(exp),
        features: file.features,
        message: "ok".into(),
    }
}

/// Returns error message when enforce=true and license invalid.
pub fn check_license(path: &str, enforce: bool) -> Result<LicenseStatus, String> {
    let status = load_license(Path::new(path));
    if status.valid {
        info!(
            subject = status.subject.as_deref().unwrap_or("-"),
            expires = status.expires_at.as_deref().unwrap_or("-"),
            "license ok"
        );
        return Ok(status);
    }
    if enforce {
        return Err(status.message.clone());
    }
    warn!(error = %status.message, "license invalid (not enforced)");
    Ok(status)
}
