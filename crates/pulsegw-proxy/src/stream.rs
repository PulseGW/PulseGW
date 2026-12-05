//! L4 TCP stream proxy (byte tunnel to an upstream peer).

use std::time::Duration;

use pulsegw_core::{AppState, ListenerConfig};
use tokio::io::copy_bidirectional;
use tokio::net::{TcpListener, TcpStream};
use tracing::{info, warn};

use crate::forward::ensure_crypto_provider;

/// Accept raw TCP connections and tunnel them to `listener.upstream_id`.
pub async fn serve_tcp_listener(state: AppState, listener: ListenerConfig) -> anyhow::Result<()> {
    ensure_crypto_provider();

    let upstream_id = listener
        .upstream_id
        .clone()
        .ok_or_else(|| anyhow::anyhow!("tcp listener {} requires upstream_id", listener.address))?;

    let addr: std::net::SocketAddr = listener
        .address
        .parse()
        .map_err(|e| anyhow::anyhow!("invalid tcp listener address {}: {e}", listener.address))?;

    let tcp = TcpListener::bind(addr).await?;
    info!(%addr, upstream = %upstream_id, "tcp stream proxy listening");

    loop {
        let (client, remote) = tcp.accept().await?;
        let state = state.clone();
        let upstream_id = upstream_id.clone();
        tokio::spawn(async move {
            if let Err(e) = tunnel_one(state, &upstream_id, client, remote).await {
                warn!(error = %e, %remote, "tcp tunnel failed");
            }
        });
    }
}

async fn tunnel_one(
    state: AppState,
    upstream_id: &str,
    mut client: TcpStream,
    remote: std::net::SocketAddr,
) -> anyhow::Result<()> {
    let table = state.load_table();
    let upstream = table
        .upstreams
        .get(upstream_id)
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("upstream {upstream_id} missing"))?;
    drop(table);

    let peer = upstream
        .pick_peer()
        .map_err(|e| anyhow::anyhow!("no healthy peers: {e}"))?;
    peer.acquire();

    let timeout = Duration::from_millis(upstream.timeout.connect_ms.max(5_000));
    let connect = TcpStream::connect(peer.node.address());
    let mut upstream_stream = match tokio::time::timeout(timeout, connect).await {
        Ok(Ok(s)) => s,
        Ok(Err(e)) => {
            peer.mark_failure(
                upstream
                    .health_check
                    .as_ref()
                    .map(|h| h.unhealthy_threshold)
                    .unwrap_or(3),
            );
            peer.circuit_on_failure(upstream.circuit_breaker.as_ref());
            peer.release();
            return Err(e.into());
        }
        Err(_) => {
            peer.mark_failure(
                upstream
                    .health_check
                    .as_ref()
                    .map(|h| h.unhealthy_threshold)
                    .unwrap_or(3),
            );
            peer.circuit_on_failure(upstream.circuit_breaker.as_ref());
            peer.release();
            return Err(anyhow::anyhow!("tcp connect timeout to {}", peer.node.authority()));
        }
    };

    let _ = client.set_nodelay(true);
    let _ = upstream_stream.set_nodelay(true);

    match copy_bidirectional(&mut client, &mut upstream_stream).await {
        Ok((up, down)) => {
            peer.mark_success(
                upstream
                    .health_check
                    .as_ref()
                    .map(|h| h.unhealthy_threshold)
                    .unwrap_or(3),
                upstream
                    .health_check
                    .as_ref()
                    .map(|h| h.healthy_threshold)
                    .unwrap_or(2),
            );
            peer.circuit_on_success(upstream.circuit_breaker.as_ref());
            peer.release();
            tracing::debug!(%remote, up, down, peer = %peer.node.authority(), "tcp tunnel closed");
            Ok(())
        }
        Err(e) => {
            peer.mark_failure(
                upstream
                    .health_check
                    .as_ref()
                    .map(|h| h.unhealthy_threshold)
                    .unwrap_or(3),
            );
            peer.circuit_on_failure(upstream.circuit_breaker.as_ref());
            peer.release();
            Err(e.into())
        }
    }
}
