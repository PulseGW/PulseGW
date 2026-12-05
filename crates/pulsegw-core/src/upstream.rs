use serde::{Deserialize, Serialize};

use crate::config::{CircuitBreakerConfig, HealthCheckConfig};

pub type UpstreamId = String;

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Scheme {
    #[default]
    Http,
    Https,
}

impl Scheme {
    pub fn as_str(self) -> &'static str {
        match self {
            Scheme::Http => "http",
            Scheme::Https => "https",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum LbAlgorithm {
    #[default]
    RoundRobin,
    WeightedRoundRobin,
    LeastConn,
    ConsistentHash,
    StickyCookie,
}

/// Optional LB hints derived from the request / plugins.
#[derive(Clone, Debug, Default)]
pub struct PeerPickHint {
    /// Hash key for consistent_hash (header / cookie / ip).
    pub hash_key: Option<String>,
    /// Sticky peer index from cookie.
    pub sticky_index: Option<usize>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct UpstreamNode {
    pub host: String,
    pub port: u16,
    #[serde(default = "default_weight")]
    pub weight: u32,
}

fn default_weight() -> u32 {
    1
}

impl UpstreamNode {
    pub fn authority(&self) -> String {
        format!("{}:{}", self.host, self.port)
    }

    pub fn address(&self) -> String {
        format!("{}:{}", self.host, self.port)
    }
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DiscoveryType {
    #[default]
    Dns,
    Consul,
}

/// Optional dynamic peer discovery (DNS A/AAAA or Consul). Static `nodes` remain valid as seed.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct DiscoveryConfig {
    #[serde(rename = "type", default)]
    pub kind: DiscoveryType,
    /// DNS hostname, or Consul service name.
    pub name: String,
    /// Port for DNS peers, or fallback when Consul entry has no ServicePort.
    pub port: u16,
    /// How often to re-resolve (milliseconds). Default 5000.
    #[serde(default = "default_discovery_refresh")]
    pub refresh_ms: u64,
    /// Consul HTTP API base (e.g. `http://127.0.0.1:8500`). Required for `type: consul`.
    #[serde(default)]
    pub consul_url: Option<String>,
    /// Optional Consul datacenter query param.
    #[serde(default)]
    pub consul_datacenter: Option<String>,
    /// Optional Consul service tag filter.
    #[serde(default)]
    pub consul_tag: Option<String>,
    /// Optional Consul ACL token (`X-Consul-Token`).
    #[serde(default)]
    pub consul_token: Option<String>,
}

fn default_discovery_refresh() -> u64 {
    5_000
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Upstream {
    pub id: UpstreamId,
    /// Static seed peers. May be empty when `discovery` is set.
    #[serde(default)]
    pub nodes: Vec<UpstreamNode>,
    #[serde(default)]
    pub scheme: Scheme,
    #[serde(default)]
    pub lb: LbAlgorithm,
    #[serde(default)]
    pub health_check: Option<HealthCheckConfig>,
    #[serde(default)]
    pub circuit_breaker: Option<CircuitBreakerConfig>,
    /// Header/cookie name used by consistent_hash / sticky_cookie.
    #[serde(default)]
    pub hash_on: Option<String>,
    /// Sticky cookie name (defaults to `pulsegw_sticky`).
    #[serde(default)]
    pub sticky_cookie: Option<String>,
    /// Optional client certificate PEM for upstream mTLS.
    #[serde(default)]
    pub client_cert_file: Option<String>,
    /// Optional client private key PEM for upstream mTLS.
    #[serde(default)]
    pub client_key_file: Option<String>,
    /// Optional DNS (or future Consul) discovery replacing/extending static nodes.
    #[serde(default)]
    pub discovery: Option<DiscoveryConfig>,
    /// Owning workspace (`None` / omitted = global).
    #[serde(default)]
    pub tenant: Option<String>,
}
