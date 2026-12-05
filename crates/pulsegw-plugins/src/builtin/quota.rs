//! Tenant / consumer / route soft quotas with standard 429 headers.

use std::collections::HashMap;
use std::num::NonZeroU32;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use arc_swap::ArcSwap;
use async_trait::async_trait;
use governor::{
    clock::DefaultClock, state::keyed::DefaultKeyedStateStore, Quota, RateLimiter,
};
use http::{header, HeaderValue, Request, Response, StatusCode};
use metrics::counter;
use pulsegw_core::{Tenant, TenantQuota};
use serde::Deserialize;

use crate::context::ProxyContext;
use crate::error::{PluginError, PluginResult};
use crate::trait_plugin::{BoxBody, Plugin, PluginAction, PluginFactory};

use super::json_response;

#[derive(Clone, Debug, Deserialize)]
struct QuotaConfig {
    /// `tenant` (default), `consumer`, or `route`.
    #[serde(default = "default_key_by")]
    key_by: String,
    /// Optional overrides (otherwise tenant quotas from control plane are used).
    #[serde(default)]
    qps: Option<u32>,
    #[serde(default)]
    concurrent: Option<u32>,
    #[serde(default)]
    monthly_requests: Option<u64>,
    #[serde(default)]
    ai_tokens_per_day: Option<u64>,
}

fn default_key_by() -> String {
    "tenant".into()
}

pub struct QuotaRuntime {
    /// Per-key QPS limiters sized lazily from the effective qps.
    qps_limiters: Mutex<HashMap<u32, Arc<RateLimiter<String, DefaultKeyedStateStore<String>, DefaultClock>>>>,
    concurrent: Mutex<HashMap<String, Arc<AtomicU32>>>,
    monthly: Mutex<HashMap<String, (u32, AtomicU64)>>, // key -> (yyyymm, count)
    daily_tokens: Mutex<HashMap<String, (u32, AtomicU64)>>, // key -> (yyyymmdd, count)
}

impl QuotaRuntime {
    pub fn new() -> Self {
        Self {
            qps_limiters: Mutex::new(HashMap::new()),
            concurrent: Mutex::new(HashMap::new()),
            monthly: Mutex::new(HashMap::new()),
            daily_tokens: Mutex::new(HashMap::new()),
        }
    }

    fn qps_limiter(
        &self,
        qps: u32,
    ) -> Arc<RateLimiter<String, DefaultKeyedStateStore<String>, DefaultClock>> {
        let qps = qps.max(1);
        let mut guard = self.qps_limiters.lock().expect("quota qps lock");
        guard
            .entry(qps)
            .or_insert_with(|| {
                let n = NonZeroU32::new(qps).unwrap();
                Arc::new(RateLimiter::keyed(Quota::per_second(n).allow_burst(n)))
            })
            .clone()
    }

    fn try_qps(&self, key: &str, qps: u32) -> bool {
        self.qps_limiter(qps).check_key(&key.to_string()).is_ok()
    }

    fn try_concurrent(&self, key: &str, limit: u32) -> bool {
        let limit = limit.max(1);
        let counter = {
            let mut guard = self.concurrent.lock().expect("quota concurrent lock");
            guard
                .entry(key.to_string())
                .or_insert_with(|| Arc::new(AtomicU32::new(0)))
                .clone()
        };
        let mut cur = counter.load(Ordering::Relaxed);
        loop {
            if cur >= limit {
                return false;
            }
            match counter.compare_exchange_weak(
                cur,
                cur + 1,
                Ordering::SeqCst,
                Ordering::Relaxed,
            ) {
                Ok(_) => return true,
                Err(v) => cur = v,
            }
        }
    }

    fn release_concurrent(&self, key: &str) {
        if let Some(counter) = self
            .concurrent
            .lock()
            .expect("quota concurrent lock")
            .get(key)
        {
            let mut cur = counter.load(Ordering::Relaxed);
            while cur > 0 {
                match counter.compare_exchange_weak(
                    cur,
                    cur - 1,
                    Ordering::SeqCst,
                    Ordering::Relaxed,
                ) {
                    Ok(_) => break,
                    Err(v) => cur = v,
                }
            }
        }
    }

    fn try_monthly(&self, key: &str, limit: u64) -> bool {
        let ym = utc_yyyymm();
        let mut guard = self.monthly.lock().expect("quota monthly lock");
        let entry = guard.entry(key.to_string()).or_insert_with(|| (ym, AtomicU64::new(0)));
        if entry.0 != ym {
            entry.0 = ym;
            entry.1.store(0, Ordering::Relaxed);
        }
        let next = entry.1.fetch_add(1, Ordering::SeqCst) + 1;
        next <= limit
    }

    fn try_daily_tokens(&self, key: &str, tokens: u64, limit: u64) -> bool {
        if tokens == 0 {
            return true;
        }
        let day = utc_yyyymmdd();
        let mut guard = self.daily_tokens.lock().expect("quota daily lock");
        let entry = guard
            .entry(key.to_string())
            .or_insert_with(|| (day, AtomicU64::new(0)));
        if entry.0 != day {
            entry.0 = day;
            entry.1.store(0, Ordering::Relaxed);
        }
        let next = entry.1.fetch_add(tokens, Ordering::SeqCst) + tokens;
        next <= limit
    }
}

fn utc_yyyymm() -> u32 {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let days = (secs / 86_400) as i32;
    let (y, m, _) = civil_from_days(days);
    (y as u32) * 100 + m
}

fn utc_yyyymmdd() -> u32 {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let days = (secs / 86_400) as i32;
    let (y, m, d) = civil_from_days(days);
    (y as u32) * 10_000 + m * 100 + d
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

pub struct QuotaPlugin {
    key_by: String,
    overrides: TenantQuota,
    tenants: Arc<ArcSwap<Vec<Tenant>>>,
    runtime: Arc<QuotaRuntime>,
}

impl QuotaPlugin {
    fn scope_key(&self, ctx: &ProxyContext) -> String {
        match self.key_by.as_str() {
            "consumer" => ctx
                .get_ext("consumer")
                .unwrap_or("anonymous")
                .to_string(),
            "route" => ctx.route.id.clone(),
            _ => ctx
                .route
                .tenant
                .clone()
                .or_else(|| ctx.get_ext("consumer_tenant").map(str::to_string))
                .unwrap_or_else(|| "_global".into()),
        }
    }

    fn effective_quota(&self, ctx: &ProxyContext) -> TenantQuota {
        let mut q = self.overrides.clone();
        if self.key_by == "tenant" {
            if let Some(tid) = ctx
                .route
                .tenant
                .as_deref()
                .or_else(|| ctx.get_ext("consumer_tenant"))
            {
                if let Some(tenant) = self.tenants.load().iter().find(|t| t.id == tid) {
                    if q.qps.is_none() {
                        q.qps = tenant.quotas.qps;
                    }
                    if q.concurrent.is_none() {
                        q.concurrent = tenant.quotas.concurrent;
                    }
                    if q.monthly_requests.is_none() {
                        q.monthly_requests = tenant.quotas.monthly_requests;
                    }
                    if q.ai_tokens_per_day.is_none() {
                        q.ai_tokens_per_day = tenant.quotas.ai_tokens_per_day;
                    }
                }
            }
        }
        q
    }
}

fn too_many(dimension: &str, tenant: &str, limit: u64) -> PluginAction {
    counter!(
        "pulsegw_quota_exceeded_total",
        "tenant" => tenant.to_string(),
        "dimension" => dimension.to_string()
    )
    .increment(1);

    let mut resp: Response<BoxBody> = json_response(
        StatusCode::TOO_MANY_REQUESTS,
        &format!(r#"{{"error":"quota exceeded","dimension":"{dimension}"}}"#),
    );
    let headers = resp.headers_mut();
    headers.insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
    if let Ok(v) = HeaderValue::from_str(&limit.to_string()) {
        headers.insert("X-RateLimit-Limit", v);
    }
    headers.insert("X-RateLimit-Remaining", HeaderValue::from_static("0"));
    headers.insert("X-RateLimit-Reset", HeaderValue::from_static("1"));
    PluginAction::ShortCircuit(resp)
}

#[async_trait]
impl Plugin for QuotaPlugin {
    fn name(&self) -> &str {
        "quota"
    }

    async fn on_request(
        &self,
        ctx: &mut ProxyContext,
        _req: &mut Request<BoxBody>,
    ) -> PluginResult<PluginAction> {
        let quota = self.effective_quota(ctx);
        if quota.is_empty() {
            return Ok(PluginAction::Continue);
        }

        let scope = self.scope_key(ctx);
        let tenant_label = ctx
            .route
            .tenant
            .clone()
            .unwrap_or_else(|| scope.clone());

        if let Some(qps) = quota.qps {
            if !self.runtime.try_qps(&format!("qps:{scope}"), qps) {
                return Ok(too_many("qps", &tenant_label, u64::from(qps)));
            }
        }

        if let Some(limit) = quota.concurrent {
            let key = format!("conc:{scope}");
            if !self.runtime.try_concurrent(&key, limit) {
                return Ok(too_many("concurrent", &tenant_label, u64::from(limit)));
            }
            ctx.set_ext("quota_concurrent_key", key);
        }

        if let Some(limit) = quota.monthly_requests {
            if !self.runtime.try_monthly(&format!("month:{scope}"), limit) {
                if let Some(k) = ctx.get_ext("quota_concurrent_key").map(str::to_string) {
                    self.runtime.release_concurrent(&k);
                    ctx.extensions.remove("quota_concurrent_key");
                }
                return Ok(too_many("monthly_requests", &tenant_label, limit));
            }
        }

        if let Some(limit) = quota.ai_tokens_per_day {
            let tokens = ctx
                .get_ext("ai_tokens")
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(0);
            if tokens > 0
                && !self
                    .runtime
                    .try_daily_tokens(&format!("tokens:{scope}"), tokens, limit)
            {
                if let Some(k) = ctx.get_ext("quota_concurrent_key").map(str::to_string) {
                    self.runtime.release_concurrent(&k);
                    ctx.extensions.remove("quota_concurrent_key");
                }
                return Ok(too_many("ai_tokens_per_day", &tenant_label, limit));
            }
        }

        Ok(PluginAction::Continue)
    }

    async fn on_response(
        &self,
        ctx: &mut ProxyContext,
        _res: &mut Response<BoxBody>,
    ) -> PluginResult<()> {
        if let Some(key) = ctx.get_ext("quota_concurrent_key").map(str::to_string) {
            self.runtime.release_concurrent(&key);
            ctx.extensions.remove("quota_concurrent_key");
        }
        Ok(())
    }
}

pub struct QuotaFactory {
    pub tenants: Arc<ArcSwap<Vec<Tenant>>>,
    pub runtime: Arc<QuotaRuntime>,
}

impl PluginFactory for QuotaFactory {
    fn name(&self) -> &'static str {
        "quota"
    }

    fn create(&self, config: &serde_json::Value) -> PluginResult<Arc<dyn Plugin>> {
        let cfg: QuotaConfig = if config.is_null() {
            QuotaConfig {
                key_by: default_key_by(),
                qps: None,
                concurrent: None,
                monthly_requests: None,
                ai_tokens_per_day: None,
            }
        } else {
            serde_json::from_value(config.clone())
                .map_err(|e| PluginError::Config("quota".into(), e.to_string()))?
        };

        Ok(Arc::new(QuotaPlugin {
            key_by: cfg.key_by,
            overrides: TenantQuota {
                qps: cfg.qps,
                concurrent: cfg.concurrent,
                monthly_requests: cfg.monthly_requests,
                ai_tokens_per_day: cfg.ai_tokens_per_day,
            },
            tenants: Arc::clone(&self.tenants),
            runtime: Arc::clone(&self.runtime),
        }))
    }
}
