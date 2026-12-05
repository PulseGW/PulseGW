//! In-process AI usage rollups (privacy: no raw prompts stored).

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Hash, PartialEq, Eq)]
struct UsageKey {
    day: String,
    tenant: String,
    consumer: String,
    model: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AiUsageItem {
    pub day: String,
    pub tenant: String,
    pub consumer: String,
    pub model: String,
    pub tokens_in: u64,
    pub tokens_out: u64,
    pub cost_cents: u64,
    pub requests: u64,
}

#[derive(Default)]
struct Counters {
    tokens_in: u64,
    tokens_out: u64,
    cost_cents: u64,
    requests: u64,
}

/// Process-local daily rollup store for AI FinOps.
#[derive(Default)]
pub struct AiUsageStore {
    rows: Mutex<HashMap<UsageKey, Counters>>,
    pub cache_hits: AtomicU64,
    pub cache_misses: AtomicU64,
}

impl AiUsageStore {
    pub fn record(
        &self,
        tenant: &str,
        consumer: &str,
        model: &str,
        tokens_in: u64,
        tokens_out: u64,
        cost_cents: u64,
    ) {
        let key = UsageKey {
            day: utc_day(),
            tenant: if tenant.is_empty() {
                "_global".into()
            } else {
                tenant.into()
            },
            consumer: if consumer.is_empty() {
                "anonymous".into()
            } else {
                consumer.into()
            },
            model: if model.is_empty() {
                "unknown".into()
            } else {
                model.into()
            },
        };
        let mut guard = self.rows.lock().expect("ai usage lock");
        let row = guard.entry(key).or_default();
        row.tokens_in = row.tokens_in.saturating_add(tokens_in);
        row.tokens_out = row.tokens_out.saturating_add(tokens_out);
        row.cost_cents = row.cost_cents.saturating_add(cost_cents);
        row.requests = row.requests.saturating_add(1);
    }

    pub fn day_totals(&self, tenant: &str, day: &str) -> (u64, u64) {
        let guard = self.rows.lock().expect("ai usage lock");
        let mut tokens = 0u64;
        let mut cost = 0u64;
        for (k, v) in guard.iter() {
            if k.day == day && (tenant.is_empty() || k.tenant == tenant) {
                tokens = tokens.saturating_add(v.tokens_in.saturating_add(v.tokens_out));
                cost = cost.saturating_add(v.cost_cents);
            }
        }
        (tokens, cost)
    }

    pub fn query(
        &self,
        tenant: Option<&str>,
        from_day: Option<&str>,
        to_day: Option<&str>,
    ) -> Vec<AiUsageItem> {
        let guard = self.rows.lock().expect("ai usage lock");
        let mut items: Vec<_> = guard
            .iter()
            .filter(|(k, _)| {
                if let Some(t) = tenant {
                    if k.tenant != t {
                        return false;
                    }
                }
                if let Some(from) = from_day {
                    if k.day.as_str() < from {
                        return false;
                    }
                }
                if let Some(to) = to_day {
                    if k.day.as_str() > to {
                        return false;
                    }
                }
                true
            })
            .map(|(k, v)| AiUsageItem {
                day: k.day.clone(),
                tenant: k.tenant.clone(),
                consumer: k.consumer.clone(),
                model: k.model.clone(),
                tokens_in: v.tokens_in,
                tokens_out: v.tokens_out,
                cost_cents: v.cost_cents,
                requests: v.requests,
            })
            .collect();
        items.sort_by(|a, b| {
            (&a.day, &a.tenant, &a.model, &a.consumer).cmp(&(
                &b.day,
                &b.tenant,
                &b.model,
                &b.consumer,
            ))
        });
        items
    }

    pub fn cache_stats(&self) -> (u64, u64) {
        (
            self.cache_hits.load(Ordering::Relaxed),
            self.cache_misses.load(Ordering::Relaxed),
        )
    }

    pub fn record_cache(&self, hit: bool) {
        if hit {
            self.cache_hits.fetch_add(1, Ordering::Relaxed);
        } else {
            self.cache_misses.fetch_add(1, Ordering::Relaxed);
        }
    }
}

pub fn utc_day() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let days = (secs / 86_400) as i32;
    let (y, m, d) = civil_from_days(days);
    format!("{y:04}-{m:02}-{d:02}")
}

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

/// Estimate cost in USD cents from total tokens and micros-per-1k rate.
pub fn estimate_cost_cents(tokens: u64, micros_per_1k: u64) -> u64 {
    // tokens * micros / 1000 / 10_000 = cents
    tokens.saturating_mul(micros_per_1k) / 1_000 / 10_000
}
