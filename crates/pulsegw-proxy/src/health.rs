use std::sync::Arc;
use std::time::Duration;

use http::{Request, StatusCode};
use pulsegw_core::{AppState, PeerState, UpstreamRuntime};
use pulsegw_metrics::record_circuit_open;
use pulsegw_plugins::full_body;
use tracing::{debug, warn};

use crate::forward::{build_client, build_http_client, HttpClient};

/// Spawn active health-check loops for all upstreams that configure them.
pub fn spawn_health_checkers(state: AppState) {
    let default_client = build_client();
    tokio::spawn(async move {
        // Periodically refresh peer list from latest table snapshot.
        loop {
            let table = state.load_table();
            let upstreams: Vec<Arc<UpstreamRuntime>> =
                table.upstreams.values().cloned().collect();
            drop(table);

            for upstream in upstreams {
                if let Some(ref hc) = upstream.health_check {
                    let client = match upstream.mtls_client_identity() {
                        Some((cert, key)) => build_http_client(
                            Duration::from_millis(5_000),
                            Some((cert, key)),
                        )
                        .unwrap_or_else(|e| {
                            warn!(error = %e, upstream = %upstream.id, "health mTLS client failed");
                            default_client.clone()
                        }),
                        None => default_client.clone(),
                    };
                    for peer in &upstream.peers {
                        probe_peer(&client, &upstream, peer, hc.path.as_str(), hc.expected_status)
                            .await;
                    }
                }
            }

            // Use the minimum configured interval, floored at 1s.
            let sleep_ms = {
                let table = state.load_table();
                table
                    .upstreams
                    .values()
                    .filter_map(|u| u.health_check.as_ref().map(|h| h.interval_ms))
                    .min()
                    .unwrap_or(5_000)
                    .max(1_000)
            };
            tokio::time::sleep(Duration::from_millis(sleep_ms)).await;
        }
    });
}

async fn probe_peer(
    client: &HttpClient,
    upstream: &UpstreamRuntime,
    peer: &Arc<PeerState>,
    path: &str,
    expected_status: u16,
) {
    let uri = format!(
        "{}://{}{}",
        upstream.scheme.as_str(),
        peer.node.authority(),
        path
    );
    let req = match Request::builder()
        .method("GET")
        .uri(&uri)
        .body(full_body(""))
    {
        Ok(r) => r,
        Err(e) => {
            warn!(error = %e, "invalid health-check request");
            return;
        }
    };

    let hc = upstream.health_check.as_ref();
    let unhealthy = hc.map(|h| h.unhealthy_threshold).unwrap_or(3);
    let healthy = hc.map(|h| h.healthy_threshold).unwrap_or(2);

    match tokio::time::timeout(Duration::from_secs(3), client.request(req)).await {
        Ok(Ok(resp)) => {
            let ok =
                resp.status() == StatusCode::from_u16(expected_status).unwrap_or(StatusCode::OK);
            if ok {
                peer.mark_success(unhealthy, healthy);
                peer.circuit_on_success(upstream.circuit_breaker.as_ref());
                debug!(peer = %peer.node.authority(), "health check ok");
            } else {
                peer.mark_failure(unhealthy);
                if peer.circuit_on_failure(upstream.circuit_breaker.as_ref()) {
                    record_circuit_open(&upstream.id);
                }
                warn!(
                    peer = %peer.node.authority(),
                    status = %resp.status(),
                    "health check bad status"
                );
            }
        }
        Ok(Err(e)) => {
            peer.mark_failure(unhealthy);
            if peer.circuit_on_failure(upstream.circuit_breaker.as_ref()) {
                record_circuit_open(&upstream.id);
            }
            warn!(peer = %peer.node.authority(), error = %e, "health check error");
        }
        Err(_) => {
            peer.mark_failure(unhealthy);
            if peer.circuit_on_failure(upstream.circuit_breaker.as_ref()) {
                record_circuit_open(&upstream.id);
            }
            warn!(peer = %peer.node.authority(), "health check timeout");
        }
    }
}
