use std::collections::BTreeSet;
use std::net::ToSocketAddrs;
use std::time::Duration;

use pulsegw_core::{AppState, DiscoveryConfig, DiscoveryType, RoutingTable, UpstreamNode};
use tracing::{debug, warn};

/// Spawn DNS discovery loops that refresh upstream peers in the routing table.
pub fn spawn_discovery_watchers(state: AppState) {
    tokio::spawn(async move {
        loop {
            let targets: Vec<(String, DiscoveryConfig)> = {
                let table = state.load_table();
                table
                    .upstreams
                    .values()
                    .filter_map(|u| {
                        u.discovery
                            .as_ref()
                            .map(|d| (u.id.clone(), d.clone()))
                    })
                    .collect()
            };

            for (id, disc) in targets {
                match resolve_discovery(&disc).await {
                    Ok(nodes) if !nodes.is_empty() => {
                        if let Err(e) = apply_discovered_nodes(&state, &id, nodes).await {
                            warn!(upstream = %id, error = %e, "discovery apply failed");
                        }
                    }
                    Ok(_) => {
                        debug!(upstream = %id, name = %disc.name, "discovery returned no addresses");
                    }
                    Err(e) => {
                        warn!(upstream = %id, name = %disc.name, error = %e, "discovery resolve failed");
                    }
                }
            }

            let sleep_ms = {
                let table = state.load_table();
                table
                    .upstreams
                    .values()
                    .filter_map(|u| u.discovery.as_ref().map(|d| d.refresh_ms))
                    .min()
                    .unwrap_or(5_000)
                    .max(1_000)
            };
            tokio::time::sleep(Duration::from_millis(sleep_ms)).await;
        }
    });
}

async fn resolve_discovery(disc: &DiscoveryConfig) -> Result<Vec<UpstreamNode>, String> {
    match disc.kind {
        DiscoveryType::Dns => resolve_dns(disc).await,
    }
}

async fn resolve_dns(disc: &DiscoveryConfig) -> Result<Vec<UpstreamNode>, String> {
    let name = disc.name.clone();
    let port = disc.port;
    let addrs = tokio::task::spawn_blocking(move || {
        // lookup_host needs a socket addr form; append port for ToSocketAddrs.
        (name.as_str(), port)
            .to_socket_addrs()
            .map(|iter| iter.map(|a| a.ip().to_string()).collect::<BTreeSet<_>>())
    })
    .await
    .map_err(|e| format!("dns join: {e}"))?
    .map_err(|e| format!("dns lookup: {e}"))?;

    Ok(addrs
        .into_iter()
        .map(|host| UpstreamNode {
            host,
            port,
            weight: 1,
        })
        .collect())
}

async fn apply_discovered_nodes(
    state: &AppState,
    upstream_id: &str,
    nodes: Vec<UpstreamNode>,
) -> Result<(), String> {
    let _guard = state.write_lock.lock().await;
    let table = state.load_table();
    let Some(current) = table.upstreams.get(upstream_id) else {
        return Ok(());
    };

    let current_set: BTreeSet<(String, u16)> = current
        .peers
        .iter()
        .map(|p| (p.node.host.clone(), p.node.port))
        .collect();
    let new_set: BTreeSet<(String, u16)> = nodes
        .iter()
        .map(|n| (n.host.clone(), n.port))
        .collect();
    if current_set == new_set {
        return Ok(());
    }

    let mut cfg = state.current_gateway_config();
    let Some(up) = cfg.upstreams.iter_mut().find(|u| u.id == upstream_id) else {
        return Ok(());
    };
    // Keep discovery config; replace nodes with resolved peers.
    up.nodes = nodes;

    let new_table =
        RoutingTable::build_preserving(&cfg, Some(table.as_ref())).map_err(|e| e.to_string())?;
    state.store_table(new_table);
    debug!(upstream = %upstream_id, "discovery peers updated");
    Ok(())
}
