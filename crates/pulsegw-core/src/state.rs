use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::AtomicUsize;
use std::sync::Arc;

use arc_swap::ArcSwap;
use matchit::Router;

use crate::config::{AdminConfig, HealthCheckConfig, ListenerConfig, TimeoutConfig};
use crate::consumer::Consumer;
use crate::error::{CoreError, CoreResult};
use crate::peer::PeerState;
use crate::route::{normalize_host, Route, RouteId, RouteMatch};
use crate::upstream::{
    DiscoveryConfig, LbAlgorithm, PeerPickHint, Scheme, Upstream, UpstreamId,
};
use crate::GatewayConfig;

/// Runtime view of an upstream with shared peer state and LB counter.
#[derive(Debug)]
pub struct UpstreamRuntime {
    pub id: UpstreamId,
    pub scheme: Scheme,
    pub lb: LbAlgorithm,
    pub peers: Vec<Arc<PeerState>>,
    pub rr_counter: AtomicUsize,
    pub health_check: Option<HealthCheckConfig>,
    pub circuit_breaker: Option<crate::config::CircuitBreakerConfig>,
    pub timeout: TimeoutConfig,
    pub hash_on: Option<String>,
    pub sticky_cookie: Option<String>,
    pub client_cert_file: Option<String>,
    pub client_key_file: Option<String>,
    pub discovery: Option<DiscoveryConfig>,
    pub tenant: Option<String>,
}

impl UpstreamRuntime {
    pub fn from_upstream(upstream: &Upstream) -> CoreResult<Self> {
        Self::from_upstream_preserving(upstream, None)
    }

    /// Rebuild runtime, reusing `PeerState` arcs for matching `host:port` when `previous` is set.
    pub fn from_upstream_preserving(
        upstream: &Upstream,
        previous: Option<&UpstreamRuntime>,
    ) -> CoreResult<Self> {
        if upstream.nodes.is_empty() && upstream.discovery.is_none() {
            return Err(CoreError::EmptyUpstream(upstream.id.clone()));
        }
        let peers = upstream
            .nodes
            .iter()
            .cloned()
            .enumerate()
            .map(|(i, n)| {
                if let Some(prev) = previous {
                    if let Some(existing) = prev
                        .peers
                        .iter()
                        .find(|p| p.node.host == n.host && p.node.port == n.port)
                    {
                        // Keep health/circuit atomics for the same host:port.
                        return Arc::clone(existing);
                    }
                }
                Arc::new(PeerState::new(n, i))
            })
            .collect();
        Ok(Self {
            id: upstream.id.clone(),
            scheme: upstream.scheme,
            lb: upstream.lb,
            peers,
            rr_counter: previous
                .map(|p| AtomicUsize::new(p.rr_counter.load(std::sync::atomic::Ordering::Relaxed)))
                .unwrap_or_else(|| AtomicUsize::new(0)),
            health_check: upstream.health_check.clone(),
            circuit_breaker: upstream.circuit_breaker.clone(),
            timeout: TimeoutConfig::default(),
            hash_on: upstream.hash_on.clone(),
            sticky_cookie: upstream.sticky_cookie.clone(),
            client_cert_file: upstream.client_cert_file.clone(),
            client_key_file: upstream.client_key_file.clone(),
            discovery: upstream.discovery.clone(),
            tenant: upstream.tenant.clone(),
        })
    }

    pub fn mtls_client_identity(&self) -> Option<(&str, &str)> {
        match (
            self.client_cert_file.as_deref(),
            self.client_key_file.as_deref(),
        ) {
            (Some(c), Some(k)) if !c.is_empty() && !k.is_empty() => Some((c, k)),
            _ => None,
        }
    }

    /// Pick next eligible peer using configured LB algorithm.
    pub fn pick_peer(&self) -> CoreResult<Arc<PeerState>> {
        self.pick_peer_with_hint(&PeerPickHint::default())
    }

    /// Why no peer can be selected: health-check vs circuit breaker vs empty.
    /// Useful for distinguishing 502/503 causes under load.
    pub fn unavailability_reason(&self) -> &'static str {
        if self.peers.is_empty() {
            return "no upstream peers configured";
        }
        let any_healthy = self.peers.iter().any(|p| p.is_healthy());
        if !any_healthy {
            return "no healthy upstream peers";
        }
        let any_circuit = self
            .peers
            .iter()
            .any(|p| p.circuit_allows(self.circuit_breaker.as_ref()));
        if !any_circuit {
            return "all upstream circuits open";
        }
        "no eligible upstream peers"
    }

    /// Suggested `Retry-After` seconds when no peer is eligible.
    /// Empty/misconfigured peers return `None` (permanent 502, do not retry-as-capacity).
    pub fn unavailability_retry_after_secs(&self) -> Option<u64> {
        match self.unavailability_reason() {
            "no upstream peers configured" => None,
            "all upstream circuits open" => {
                let ms = self
                    .circuit_breaker
                    .as_ref()
                    .map(|c| c.open_ms)
                    .unwrap_or(10_000);
                Some((ms.div_ceil(1000)).max(1))
            }
            _ => Some(1),
        }
    }

    pub fn pick_peer_with_hint(&self, hint: &PeerPickHint) -> CoreResult<Arc<PeerState>> {
        let eligible: Vec<&Arc<PeerState>> = self
            .peers
            .iter()
            .filter(|p| p.is_healthy() && p.circuit_allows(self.circuit_breaker.as_ref()))
            .collect();

        if eligible.is_empty() {
            return Err(CoreError::NoHealthyPeers(self.id.clone()));
        }

        match self.lb {
            LbAlgorithm::RoundRobin => {
                let idx = self
                    .rr_counter
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                Ok(Arc::clone(eligible[idx % eligible.len()]))
            }
            LbAlgorithm::WeightedRoundRobin => {
                let total_weight: u32 = eligible.iter().map(|p| p.node.weight.max(1)).sum();
                let idx = self
                    .rr_counter
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let mut cursor = (idx as u32) % total_weight;
                for peer in &eligible {
                    let w = peer.node.weight.max(1);
                    if cursor < w {
                        return Ok(Arc::clone(peer));
                    }
                    cursor -= w;
                }
                Ok(Arc::clone(eligible[0]))
            }
            LbAlgorithm::LeastConn => {
                let peer = eligible
                    .iter()
                    .min_by_key(|p| p.active())
                    .copied()
                    .unwrap();
                Ok(Arc::clone(peer))
            }
            LbAlgorithm::ConsistentHash => {
                let key = hint.hash_key.as_deref().unwrap_or("");
                let hash = fnv1a(key);
                Ok(Arc::clone(eligible[hash % eligible.len()]))
            }
            LbAlgorithm::StickyCookie => {
                if let Some(idx) = hint.sticky_index {
                    if let Some(peer) = eligible.iter().find(|p| p.index == idx) {
                        return Ok(Arc::clone(peer));
                    }
                }
                let idx = self
                    .rr_counter
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                Ok(Arc::clone(eligible[idx % eligible.len()]))
            }
        }
    }
}

fn fnv1a(input: &str) -> usize {
    let mut hash: u64 = 0xcbf29ce484222325;
    for b in input.as_bytes() {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash as usize
}

/// Immutable routing snapshot swapped atomically via ArcSwap.
#[derive(Debug)]
pub struct RoutingTable {
    /// Path pattern → candidate route ids (priority desc). Host/method filtered after match.
    pub matcher: Router<Vec<RouteId>>,
    pub routes: HashMap<RouteId, Arc<Route>>,
    pub upstreams: HashMap<UpstreamId, Arc<UpstreamRuntime>>,
    /// Routes sorted by priority descending for rebuild determinism.
    pub route_order: Vec<RouteId>,
}

impl RoutingTable {
    pub fn build(config: &GatewayConfig) -> CoreResult<Self> {
        Self::build_preserving(config, None)
    }

    pub fn build_preserving(
        config: &GatewayConfig,
        previous: Option<&RoutingTable>,
    ) -> CoreResult<Self> {
        let mut upstreams = HashMap::new();
        for up in &config.upstreams {
            if upstreams.contains_key(&up.id) {
                return Err(CoreError::DuplicateUpstream(up.id.clone()));
            }
            let prev_up = previous.and_then(|t| t.upstreams.get(&up.id)).map(|a| a.as_ref());
            upstreams.insert(
                up.id.clone(),
                Arc::new(UpstreamRuntime::from_upstream_preserving(up, prev_up)?),
            );
        }

        let mut routes_sorted = config.routes.clone();
        routes_sorted.sort_by(|a, b| b.priority.cmp(&a.priority).then(a.id.cmp(&b.id)));

        let mut routes = HashMap::new();
        let mut route_order = Vec::new();
        // uri pattern → route ids in priority order
        let mut by_uri: HashMap<String, Vec<RouteId>> = HashMap::new();

        for route in routes_sorted {
            if routes.contains_key(&route.id) {
                return Err(CoreError::DuplicateRoute(route.id.clone()));
            }
            if !upstreams.contains_key(&route.upstream_id) {
                return Err(CoreError::OrphanUpstream {
                    route: route.id.clone(),
                    upstream: route.upstream_id.clone(),
                });
            }

            let uri = normalize_uri(&route.uri);
            by_uri.entry(uri).or_default().push(route.id.clone());
            route_order.push(route.id.clone());
            routes.insert(route.id.clone(), Arc::new(route));
        }

        let mut matcher = Router::new();
        for (uri, ids) in by_uri {
            matcher.insert(uri.clone(), ids).map_err(|source| {
                CoreError::InvalidRouteUri {
                    uri,
                    source,
                }
            })?;
        }

        Ok(Self {
            matcher,
            routes,
            upstreams,
            route_order,
        })
    }

    /// Match by path, optional Host header, and method.
    ///
    /// When several routes share a path pattern, higher `priority` wins among
    /// candidates that accept the host; method filtering yields 405 vs 404.
    pub fn match_route(
        &self,
        path: &str,
        method: &http::Method,
        host: Option<&str>,
    ) -> RouteMatch {
        let Ok(matched) = self.matcher.at(path) else {
            return RouteMatch::NotFound;
        };
        let req_host = normalize_host(host.unwrap_or(""));

        let mut host_hit = false;
        for id in matched.value.iter() {
            let Some(route) = self.routes.get(id) else {
                continue;
            };
            if !route.allows_host(&req_host) {
                continue;
            }
            host_hit = true;
            if route.allows_method(method) {
                return RouteMatch::Found(Arc::clone(route));
            }
        }

        if host_hit {
            RouteMatch::MethodNotAllowed
        } else {
            RouteMatch::NotFound
        }
    }

    pub fn to_config_routes_upstreams(&self) -> (Vec<Route>, Vec<Upstream>) {
        let routes: Vec<Route> = self
            .route_order
            .iter()
            .filter_map(|id| self.routes.get(id).map(|r| (**r).clone()))
            .collect();

        let upstreams: Vec<Upstream> = self
            .upstreams
            .values()
            .map(|rt| Upstream {
                id: rt.id.clone(),
                nodes: rt.peers.iter().map(|p| p.node.clone()).collect(),
                scheme: rt.scheme,
                lb: rt.lb,
                health_check: rt.health_check.clone(),
                circuit_breaker: rt.circuit_breaker.clone(),
                hash_on: rt.hash_on.clone(),
                sticky_cookie: rt.sticky_cookie.clone(),
                client_cert_file: rt.client_cert_file.clone(),
                client_key_file: rt.client_key_file.clone(),
                discovery: rt.discovery.clone(),
                tenant: rt.tenant.clone(),
            })
            .collect();

        (routes, upstreams)
    }
}

/// Build plaintext / hashed-key → Consumer index for `key-auth`.
pub fn consumer_key_index(consumers: &[Consumer]) -> HashMap<String, Consumer> {
    let mut map = HashMap::new();
    for c in consumers {
        if !c.api_key.is_empty() && c.api_key != "***" {
            map.insert(c.api_key.clone(), c.clone());
        }
        for key in &c.keys {
            if key.is_active() && !key.key_hash.is_empty() {
                map.insert(format!("sha256:{}", key.key_hash), c.clone());
            }
        }
    }
    map
}

/// Deduplicate the key index back to one consumer per username.
pub fn consumers_unique(map: &HashMap<String, Consumer>) -> Vec<Consumer> {
    let mut by_user: HashMap<String, Consumer> = HashMap::new();
    for c in map.values() {
        by_user
            .entry(c.username.clone())
            .or_insert_with(|| c.clone());
    }
    let mut out: Vec<_> = by_user.into_values().collect();
    out.sort_by(|a, b| a.username.cmp(&b.username));
    out
}

fn normalize_uri(uri: &str) -> String {
    if uri.is_empty() {
        return "/".into();
    }
    // Convert APISIX-style `/api/*` into matchit `{*rest}` when needed.
    if let Some(stripped) = uri.strip_suffix("/*") {
        return format!("{}/{{*rest}}", stripped.trim_end_matches('/'));
    }
    if uri.ends_with('*') && !uri.contains('{') {
        let base = uri.trim_end_matches('*');
        return format!("{base}{{*rest}}");
    }
    uri.to_string()
}

fn env_persist_config() -> bool {
    match std::env::var("PULSEGW_PERSIST_CONFIG") {
        Ok(v) => matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        ),
        Err(_) => false,
    }
}

/// Shared application state. Read path is lock-free via ArcSwap.
#[derive(Clone)]
pub struct AppState {
    pub table: Arc<ArcSwap<RoutingTable>>,
    pub admin_token: Arc<String>,
    /// Serializes admin mutations only; never held on the data-plane read path.
    pub write_lock: Arc<tokio::sync::Mutex<()>>,
    /// Optional path for Admin CRUD YAML write-back.
    pub config_path: Arc<Option<PathBuf>>,
    /// When true, Admin mutations write YAML back to `config_path` (opt-in via `PULSEGW_PERSIST_CONFIG=1`).
    pub persist_to_disk: bool,
    /// Listeners preserved across hot-reload (not part of RoutingTable).
    pub listeners: Arc<ArcSwap<Vec<ListenerConfig>>>,
    /// Admin bind/token metadata preserved for config persistence.
    pub admin_config: Arc<ArcSwap<AdminConfig>>,
    /// api_key → consumer directory for `key-auth`.
    pub consumers: Arc<ArcSwap<HashMap<String, Consumer>>>,
    /// Control-plane workspaces (Admin multi-tenancy).
    pub tenants: Arc<ArcSwap<Vec<crate::tenant::Tenant>>>,
    /// AI FinOps daily usage rollups (shared with `ai-proxy`).
    pub ai_usage: Arc<crate::ai_usage::AiUsageStore>,
}

impl AppState {
    pub fn new(table: RoutingTable, admin_token: impl Into<String>) -> Self {
        let token = admin_token.into();
        Self {
            table: Arc::new(ArcSwap::from_pointee(table)),
            admin_token: Arc::new(token.clone()),
            write_lock: Arc::new(tokio::sync::Mutex::new(())),
            config_path: Arc::new(None),
            persist_to_disk: env_persist_config(),
            listeners: Arc::new(ArcSwap::from_pointee(vec![ListenerConfig {
                address: "0.0.0.0:0".into(),
                tls: None,
                protocol: crate::config::ListenerProtocol::Http,
                upstream_id: None,
            }])),
            admin_config: Arc::new(ArcSwap::from_pointee(AdminConfig {
                address: "127.0.0.1:0".into(),
                token,
                oidc: None,
                rbac: None,
                gitops: None,
            ha: None,
            saml: None,
            scim: None,
            license: None,
            persist: None,
            cors_origins: vec![],
            })),
            consumers: Arc::new(ArcSwap::from_pointee(HashMap::new())),
            tenants: Arc::new(ArcSwap::from_pointee(Vec::new())),
            ai_usage: Arc::new(crate::ai_usage::AiUsageStore::default()),
        }
    }

    pub fn from_gateway(
        table: RoutingTable,
        config: &GatewayConfig,
        config_path: Option<PathBuf>,
    ) -> Self {
        Self {
            table: Arc::new(ArcSwap::from_pointee(table)),
            admin_token: Arc::new(config.admin.token.clone()),
            write_lock: Arc::new(tokio::sync::Mutex::new(())),
            config_path: Arc::new(config_path),
            persist_to_disk: env_persist_config(),
            listeners: Arc::new(ArcSwap::from_pointee(config.listeners.clone())),
            admin_config: Arc::new(ArcSwap::from_pointee(config.admin.clone())),
            consumers: Arc::new(ArcSwap::from_pointee(consumer_key_index(&config.consumers))),
            tenants: Arc::new(ArcSwap::from_pointee(config.tenants.clone())),
            ai_usage: Arc::new(crate::ai_usage::AiUsageStore::default()),
        }
    }

    /// Enable/disable YAML write-back (tests).
    pub fn with_persist_to_disk(mut self, enabled: bool) -> Self {
        self.persist_to_disk = enabled;
        self
    }

    pub fn load_table(&self) -> arc_swap::Guard<Arc<RoutingTable>> {
        self.table.load()
    }

    pub fn store_table(&self, table: RoutingTable) {
        self.table.store(Arc::new(table));
    }

    pub fn store_consumers(&self, consumers: Vec<Consumer>) {
        self.consumers
            .store(Arc::new(consumer_key_index(&consumers)));
    }

    pub fn store_tenants(&self, tenants: Vec<crate::tenant::Tenant>) {
        self.tenants.store(Arc::new(tenants));
    }

    pub fn current_gateway_config(&self) -> GatewayConfig {
        let table = self.load_table();
        let (routes, upstreams) = table.to_config_routes_upstreams();
        let consumers = consumers_unique(&self.consumers.load());
        GatewayConfig {
            listeners: (**self.listeners.load()).clone(),
            admin: (**self.admin_config.load()).clone(),
            tenants: (**self.tenants.load()).clone(),
            routes,
            upstreams,
            consumers,
        }
    }
}

// Re-export tokio Mutex dependency note: AppState needs tokio.
// We add tokio to pulsegw-core for the write lock only.

#[cfg(test)]
mod tests {
    use super::*;
    use crate::upstream::UpstreamNode;

    fn sample_config() -> GatewayConfig {
        GatewayConfig {
            listeners: vec![ListenerConfig {
                address: "0.0.0.0:8080".into(),
                tls: None,
                protocol: crate::config::ListenerProtocol::Http,
                upstream_id: None,
            }],
            admin: Default::default(),
            tenants: vec![],
            routes: vec![Route {
                id: "r1".into(),
                uri: "/api/*".into(),
                methods: vec!["GET".into()],
                hosts: vec![],
                upstream_id: "u1".into(),
                plugins: vec![],
                priority: 0,
timeout: None,
            tenant: None,
            }],
            upstreams: vec![Upstream {
                id: "u1".into(),
                nodes: vec![UpstreamNode {
                    host: "127.0.0.1".into(),
                    port: 9000,
                    weight: 1,
                }],
                scheme: Scheme::Http,
                lb: LbAlgorithm::RoundRobin,
                health_check: None,
                circuit_breaker: None,
                hash_on: None,
                sticky_cookie: None,
                client_cert_file: None,
                client_key_file: None,
discovery: None,
            tenant: None,
            }],
            consumers: vec![],
        }
    }

    #[test]
    fn builds_and_matches_wildcard() {
        let table = RoutingTable::build(&sample_config()).unwrap();
        match table.match_route("/api/v1/hello", &http::Method::GET, None) {
            RouteMatch::Found(route) => assert_eq!(route.id, "r1"),
            other => panic!("expected Found, got {other:?}"),
        }
        assert!(matches!(
            table.match_route("/api/v1/hello", &http::Method::POST, None),
            RouteMatch::MethodNotAllowed
        ));
    }

    #[test]
    fn host_and_priority_arbitration() {
        let mut cfg = sample_config();
        cfg.routes = vec![
            Route {
                id: "low".into(),
                uri: "/api/*".into(),
                methods: vec!["GET".into()],
                hosts: vec!["api.example.com".into()],
                upstream_id: "u1".into(),
                plugins: vec![],
                priority: 10,
timeout: None,
            tenant: None,
            },
            Route {
                id: "high".into(),
                uri: "/api/*".into(),
                methods: vec!["GET".into()],
                hosts: vec!["api.example.com".into()],
                upstream_id: "u1".into(),
                plugins: vec![],
                priority: 100,
timeout: None,
            tenant: None,
            },
            Route {
                id: "other".into(),
                uri: "/api/*".into(),
                methods: vec!["GET".into()],
                hosts: vec!["other.example.com".into()],
                upstream_id: "u1".into(),
                plugins: vec![],
                priority: 50,
timeout: None,
            tenant: None,
            },
        ];
        let table = RoutingTable::build(&cfg).unwrap();
        match table.match_route("/api/v1", &http::Method::GET, Some("api.example.com:443")) {
            RouteMatch::Found(r) => assert_eq!(r.id, "high"),
            other => panic!("expected high, got {other:?}"),
        }
        match table.match_route("/api/v1", &http::Method::GET, Some("Other.Example.Com")) {
            RouteMatch::Found(r) => assert_eq!(r.id, "other"),
            other => panic!("expected other, got {other:?}"),
        }
        assert!(matches!(
            table.match_route("/api/v1", &http::Method::GET, Some("unknown.example.com")),
            RouteMatch::NotFound
        ));
    }

    #[test]
    fn rejects_orphan_upstream() {
        let mut cfg = sample_config();
        cfg.routes[0].upstream_id = "missing".into();
        assert!(matches!(
            RoutingTable::build(&cfg),
            Err(CoreError::OrphanUpstream { .. })
        ));
    }

    #[test]
    fn weighted_rr_prefers_heavier_peer() {
        let up = Upstream {
            id: "u".into(),
            nodes: vec![
                UpstreamNode {
                    host: "a".into(),
                    port: 1,
                    weight: 3,
                },
                UpstreamNode {
                    host: "b".into(),
                    port: 2,
                    weight: 1,
                },
            ],
            scheme: Scheme::Http,
            lb: LbAlgorithm::WeightedRoundRobin,
            health_check: None,
            circuit_breaker: None,
            hash_on: None,
            sticky_cookie: None,
            client_cert_file: None,
            client_key_file: None,
discovery: None,
        tenant: None,
        };
        let rt = UpstreamRuntime::from_upstream(&up).unwrap();
        let mut counts = [0u32; 2];
        for _ in 0..400 {
            let peer = rt.pick_peer().unwrap();
            counts[peer.index] += 1;
        }
        // weight 3:1 → roughly 300:100
        assert!(counts[0] > counts[1] * 2);
    }

    #[test]
    fn least_conn_prefers_idle_peer() {
        let up = Upstream {
            id: "u".into(),
            nodes: vec![
                UpstreamNode {
                    host: "a".into(),
                    port: 1,
                    weight: 1,
                },
                UpstreamNode {
                    host: "b".into(),
                    port: 2,
                    weight: 1,
                },
            ],
            scheme: Scheme::Http,
            lb: LbAlgorithm::LeastConn,
            health_check: None,
            circuit_breaker: None,
            hash_on: None,
            sticky_cookie: None,
            client_cert_file: None,
            client_key_file: None,
discovery: None,
        tenant: None,
        };
        let rt = UpstreamRuntime::from_upstream(&up).unwrap();
        rt.peers[0].acquire();
        rt.peers[0].acquire();
        let peer = rt.pick_peer().unwrap();
        assert_eq!(peer.index, 1);
    }

    #[test]
    fn unavailability_retry_after_for_capacity() {
        let up = Upstream {
            id: "u".into(),
            nodes: vec![UpstreamNode {
                host: "a".into(),
                port: 1,
                weight: 1,
            }],
            scheme: Scheme::Http,
            lb: LbAlgorithm::RoundRobin,
            health_check: None,
            circuit_breaker: Some(crate::config::CircuitBreakerConfig {
                failure_threshold: 1,
                success_threshold: 1,
                open_ms: 5_000,
            }),
            hash_on: None,
            sticky_cookie: None,
            client_cert_file: None,
            client_key_file: None,
            discovery: None,
            tenant: None,
        };
        let rt = UpstreamRuntime::from_upstream(&up).unwrap();
        rt.peers[0].set_healthy(false);
        assert_eq!(rt.unavailability_reason(), "no healthy upstream peers");
        assert_eq!(rt.unavailability_retry_after_secs(), Some(1));

        rt.peers[0].set_healthy(true);
        assert!(rt.peers[0].circuit_on_failure(rt.circuit_breaker.as_ref()));
        assert_eq!(rt.unavailability_reason(), "all upstream circuits open");
        assert_eq!(rt.unavailability_retry_after_secs(), Some(5));
    }
}
