use std::collections::HashSet;
use std::net::IpAddr;
use std::sync::Arc;

use async_trait::async_trait;
use http::{Request, StatusCode};
use serde::Deserialize;

use crate::context::ProxyContext;
use crate::error::{PluginError, PluginResult};
use crate::trait_plugin::{BoxBody, Plugin, PluginAction, PluginFactory};

use super::json_response;

#[derive(Clone, Debug, Deserialize, Default)]
struct IpRestrictionConfig {
    #[serde(default)]
    whitelist: Vec<String>,
    #[serde(default)]
    blacklist: Vec<String>,
    /// When true, fall back to the *rightmost* `X-Forwarded-For` hop if the
    /// TCP peer IP is unavailable. Default false — client-controlled XFF is
    /// not trusted.
    #[serde(default)]
    trust_xff: bool,
}

pub struct IpRestrictionPlugin {
    whitelist: HashSet<IpAddr>,
    blacklist: HashSet<IpAddr>,
    trust_xff: bool,
}

fn parse_ips(list: &[String], plugin: &str) -> PluginResult<HashSet<IpAddr>> {
    let mut out = HashSet::new();
    for item in list {
        let ip: IpAddr = item.parse().map_err(|e| {
            PluginError::Config(plugin.into(), format!("invalid IP `{item}`: {e}"))
        })?;
        out.insert(ip);
    }
    Ok(out)
}

fn client_ip(ctx: &ProxyContext, req: &Request<BoxBody>, trust_xff: bool) -> Option<IpAddr> {
    if let Some(ip) = ctx.get_ext("client_ip") {
        return ip.parse().ok();
    }
    if !trust_xff {
        return None;
    }
    // Rightmost hop is the one added by the nearest proxy when headers are
    // appended left-to-right by successive proxies.
    req.headers()
        .get("x-forwarded-for")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.split(',').map(str::trim).filter(|p| !p.is_empty()).next_back())
        .and_then(|s| s.parse().ok())
}

#[async_trait]
impl Plugin for IpRestrictionPlugin {
    fn name(&self) -> &str {
        "ip-restriction"
    }

    async fn on_request(
        &self,
        ctx: &mut ProxyContext,
        req: &mut Request<BoxBody>,
    ) -> PluginResult<PluginAction> {
        let Some(ip) = client_ip(ctx, req, self.trust_xff) else {
            return Ok(PluginAction::ShortCircuit(json_response(
                StatusCode::FORBIDDEN,
                r#"{"error":"client ip unavailable"}"#,
            )));
        };

        if !self.blacklist.is_empty() && self.blacklist.contains(&ip) {
            return Ok(PluginAction::ShortCircuit(json_response(
                StatusCode::FORBIDDEN,
                r#"{"error":"ip blacklisted"}"#,
            )));
        }
        if !self.whitelist.is_empty() && !self.whitelist.contains(&ip) {
            return Ok(PluginAction::ShortCircuit(json_response(
                StatusCode::FORBIDDEN,
                r#"{"error":"ip not whitelisted"}"#,
            )));
        }
        Ok(PluginAction::Continue)
    }
}

pub struct IpRestrictionFactory;

impl PluginFactory for IpRestrictionFactory {
    fn name(&self) -> &'static str {
        "ip-restriction"
    }

    fn create(&self, config: &serde_json::Value) -> PluginResult<Arc<dyn Plugin>> {
        let cfg: IpRestrictionConfig = if config.is_null() {
            IpRestrictionConfig::default()
        } else {
            serde_json::from_value(config.clone()).map_err(|e| {
                PluginError::Config("ip-restriction".into(), e.to_string())
            })?
        };
        if cfg.whitelist.is_empty() && cfg.blacklist.is_empty() {
            return Err(PluginError::Config(
                "ip-restriction".into(),
                "whitelist or blacklist must be set".into(),
            ));
        }
        Ok(Arc::new(IpRestrictionPlugin {
            whitelist: parse_ips(&cfg.whitelist, "ip-restriction")?,
            blacklist: parse_ips(&cfg.blacklist, "ip-restriction")?,
            trust_xff: cfg.trust_xff,
        }))
    }
}
