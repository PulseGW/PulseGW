use std::collections::HashMap;
use std::sync::atomic::AtomicUsize;
use std::sync::Arc;

use arc_swap::ArcSwap;
use matchit::Router;

use crate::config::{HealthCheckConfig, TimeoutConfig};
use crate::error::{CoreError, CoreResult};
use crate::peer::PeerState;
use crate::route::{Route, RouteId};
use crate::upstream::{LbAlgorithm, Scheme, Upstream, UpstreamId};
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
}

impl UpstreamRuntime {
    pub fn from_upstream(upstream: &Upstream) -> CoreResult<Self> {
        if upstream.nodes.is_empty() {
            return Err(CoreError::EmptyUpstream(upstream.id.clone()));
        }
        let peers = upstream
            .nodes
            .iter()
            .cloned()
            .enumerate()
            .map(|(i, n)| Arc::new(PeerState::new(n, i)))
            .collect();
        Ok(Self {
            id: upstream.id.clone(),
            scheme: upstream.scheme,
            lb: upstream.lb,
            peers,
            rr_counter: AtomicUsize::new(0),
            health_check: upstream.health_check.clone(),
            circuit_breaker: upstream.circuit_breaker.clone(),
            timeout: TimeoutConfig::default(),
        })
    }

    /// Pick next eligible peer using configured LB algorithm.
    pub fn pick_peer(&self) -> CoreResult<Arc<PeerState>> {
        let eligible: Vec<&Arc<PeerState>> = self
            .peers
            .iter()
            .filter(|p| {
                p.is_healthy() && p.circuit_allows(self.circuit_breaker.as_ref())
            })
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
        }
    }
}

/// Immutable routing snapshot swapped atomically via ArcSwap.
#[derive(Debug)]
pub struct RoutingTable {
    /// Path → RouteId (method filtering happens after match).
    pub matcher: Router<RouteId>,
    pub routes: HashMap<RouteId, Arc<Route>>,
    pub upstreams: HashMap<UpstreamId, Arc<UpstreamRuntime>>,
    /// Routes sorted by priority descending for rebuild determinism.
    pub route_order: Vec<RouteId>,
}

impl RoutingTable {
    pub fn build(config: &GatewayConfig) -> CoreResult<Self> {
        let mut upstreams = HashMap::new();
        for up in &config.upstreams {
            if upstreams.contains_key(&up.id) {
                return Err(CoreError::DuplicateUpstream(up.id.clone()));
            }
            upstreams.insert(up.id.clone(), Arc::new(UpstreamRuntime::from_upstream(up)?));
        }

        let mut routes_sorted = config.routes.clone();
        routes_sorted.sort_by(|a, b| b.priority.cmp(&a.priority).then(a.id.cmp(&b.id)));

        let mut matcher = Router::new();
        let mut routes = HashMap::new();
        let mut route_order = Vec::new();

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
            matcher.insert(uri.clone(), route.id.clone()).map_err(|source| {
                CoreError::InvalidRouteUri {
                    uri: route.uri.clone(),
                    source,
                }
            })?;

            route_order.push(route.id.clone());
            routes.insert(route.id.clone(), Arc::new(route));
        }

        Ok(Self {
            matcher,
            routes,
            upstreams,
            route_order,
        })
    }

    pub fn match_route(
        &self,
        path: &str,
        method: &http::Method,
    ) -> Option<Arc<Route>> {
        let matched = self.matcher.at(path).ok()?;
        let route = self.routes.get(matched.value)?;
        if route.allows_method(method) {
            Some(Arc::clone(route))
        } else {
            None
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
            })
            .collect();

        (routes, upstreams)
    }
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

/// Shared application state. Read path is lock-free via ArcSwap.
#[derive(Clone)]
pub struct AppState {
    pub table: Arc<ArcSwap<RoutingTable>>,
    pub admin_token: Arc<String>,
    /// Serializes admin mutations only; never held on the data-plane read path.
    pub write_lock: Arc<tokio::sync::Mutex<()>>,
}

impl AppState {
    pub fn new(table: RoutingTable, admin_token: impl Into<String>) -> Self {
        Self {
            table: Arc::new(ArcSwap::from_pointee(table)),
            admin_token: Arc::new(admin_token.into()),
            write_lock: Arc::new(tokio::sync::Mutex::new(())),
        }
    }

    pub fn load_table(&self) -> arc_swap::Guard<Arc<RoutingTable>> {
        self.table.load()
    }

    pub fn store_table(&self, table: RoutingTable) {
        self.table.store(Arc::new(table));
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
            listeners: vec![],
            admin: Default::default(),
            routes: vec![Route {
                id: "r1".into(),
                uri: "/api/*".into(),
                methods: vec!["GET".into()],
                upstream_id: "u1".into(),
                plugins: vec![],
                priority: 0,
                timeout: None,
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
            }],
        }
    }

    #[test]
    fn builds_and_matches_wildcard() {
        let table = RoutingTable::build(&sample_config()).unwrap();
        let route = table
            .match_route("/api/v1/hello", &http::Method::GET)
            .expect("match");
        assert_eq!(route.id, "r1");
        assert!(table
            .match_route("/api/v1/hello", &http::Method::POST)
            .is_none());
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
}
