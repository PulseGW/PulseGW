//! Minimal WebSocket / HTTP Upgrade tunnel (HTTP/1.1).

use std::time::Duration;

use anyhow::{anyhow, Context};
use bytes::Bytes;
use http::{header, HeaderMap, HeaderValue, Method, Request, StatusCode, Uri};
use http_body_util::Empty;
use hyper::upgrade::Upgraded;
use hyper_util::rt::TokioIo;
use pulsegw_core::{PeerState, Scheme};
use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;
use tracing::{debug, warn};

use crate::forward::{inject_forward_headers, strip_hop_by_hop};

pub fn is_upgrade_request(headers: &HeaderMap) -> bool {
    headers
        .get(header::UPGRADE)
        .and_then(|v| v.to_str().ok())
        .map(|v| !v.is_empty())
        .unwrap_or(false)
}

/// Perform upstream upgrade handshake; returns client 101 headers + upstream upgraded IO.
pub async fn handshake_upstream_upgrade(
    scheme: Scheme,
    peer: &PeerState,
    method: &Method,
    uri: &Uri,
    mut headers: HeaderMap,
    client_addr: Option<&str>,
    forwarded_proto: &str,
    timeout: Duration,
) -> anyhow::Result<(HeaderMap, Upgraded)> {
    if scheme != Scheme::Http {
        return Err(anyhow!(
            "websocket upgrade currently supports http upstreams only"
        ));
    }

    let upgrade_val = headers.get(header::UPGRADE).cloned();
    let connection_val = headers.get(header::CONNECTION).cloned();
    let ws_key = headers.get(header::SEC_WEBSOCKET_KEY).cloned();
    let ws_version = headers.get(header::SEC_WEBSOCKET_VERSION).cloned();
    let ws_protocol = headers.get(header::SEC_WEBSOCKET_PROTOCOL).cloned();
    strip_hop_by_hop(&mut headers);
    if let Some(v) = upgrade_val {
        headers.insert(header::UPGRADE, v);
    }
    if let Some(v) = connection_val {
        headers.insert(header::CONNECTION, v);
    } else {
        headers.insert(header::CONNECTION, HeaderValue::from_static("Upgrade"));
    }
    if let Some(v) = ws_key {
        headers.insert(header::SEC_WEBSOCKET_KEY, v);
    }
    if let Some(v) = ws_version {
        headers.insert(header::SEC_WEBSOCKET_VERSION, v);
    }
    if let Some(v) = ws_protocol {
        headers.insert(header::SEC_WEBSOCKET_PROTOCOL, v);
    }
    inject_forward_headers(&mut headers, client_addr, forwarded_proto);

    let authority = peer.node.authority();
    headers.insert(
        header::HOST,
        HeaderValue::from_str(&authority).context("invalid host")?,
    );

    let path_and_query = uri.path_and_query().map(|pq| pq.as_str()).unwrap_or("/");

    let tcp = tokio::time::timeout(timeout, TcpStream::connect(peer.node.address()))
        .await
        .context("connect timeout")?
        .context("tcp connect")?;
    let io = TokioIo::new(tcp);
    let (mut sender, conn) = hyper::client::conn::http1::handshake(io)
        .await
        .context("http1 handshake")?;
    tokio::spawn(async move {
        let _ = conn.with_upgrades().await;
    });

    let out_uri: Uri = format!("http://{authority}{path_and_query}")
        .parse()
        .context("uri")?;
    let outbound = Request::builder()
        .method(method.clone())
        .uri(out_uri)
        .body(Empty::<Bytes>::new())
        .context("build upgrade req")?;
    let (mut out_parts, empty) = outbound.into_parts();
    out_parts.headers = headers;
    let outbound = Request::from_parts(out_parts, empty);

    let resp = tokio::time::timeout(timeout, sender.send_request(outbound))
        .await
        .context("upgrade request timeout")?
        .context("upgrade request")?;

    if resp.status() != StatusCode::SWITCHING_PROTOCOLS {
        return Err(anyhow!("upstream returned {} for upgrade", resp.status()));
    }

    let mut client_headers = HeaderMap::new();
    copy_upgrade_headers(resp.headers(), &mut client_headers);
    let upgraded = hyper::upgrade::on(resp)
        .await
        .context("upstream upgrade")?;
    Ok((client_headers, upgraded))
}

fn copy_upgrade_headers(src: &HeaderMap, dst: &mut HeaderMap) {
    for name in [
        header::UPGRADE,
        header::CONNECTION,
        header::SEC_WEBSOCKET_ACCEPT,
        header::SEC_WEBSOCKET_PROTOCOL,
        header::SEC_WEBSOCKET_EXTENSIONS,
    ] {
        if let Some(v) = src.get(&name) {
            dst.insert(name, v.clone());
        }
    }
}

/// Bridge two upgraded connections.
pub async fn bridge_upgraded(a: Upgraded, b: Upgraded) {
    let mut a = TokioIo::new(a);
    let mut b = TokioIo::new(b);
    match tokio::io::copy_bidirectional(&mut a, &mut b).await {
        Ok((a_to_b, b_to_a)) => {
            debug!(a_to_b, b_to_a, "upgrade tunnel closed");
            let _ = a.shutdown().await;
            let _ = b.shutdown().await;
        }
        Err(e) => warn!(error = %e, "upgrade tunnel error"),
    }
}
