use std::fs::File;
use std::io::BufReader;
use std::time::Duration;

use anyhow::{anyhow, Context};
use bytes::Bytes;
use http::{
    header, HeaderMap, HeaderName, HeaderValue, Request, Response, StatusCode, Uri, Version,
};
use http_body_util::BodyExt;
use hyper_rustls::{ConfigBuilderExt, HttpsConnector};
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use pulsegw_core::{PeerState, Scheme, TimeoutConfig, UpstreamRuntime};
use pulsegw_plugins::{full_body, BoxBody, BoxError};
use tracing::{debug, warn};

pub type HttpClient = Client<HttpsConnector<HttpConnector>, BoxBody>;

const HOP_BY_HOP: &[&str] = &[
    "connection",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "te",
    "trailers",
    "transfer-encoding",
    "upgrade",
    "proxy-connection",
];

pub fn ensure_crypto_provider() {
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
}

pub fn build_client() -> HttpClient {
    build_client_with_connect_timeout(Duration::from_millis(5_000))
}

pub fn build_client_with_connect_timeout(connect_timeout: Duration) -> HttpClient {
    build_http_client(connect_timeout, None)
        .expect("default HTTPS client should build without client identity")
}

/// Build an HTTP client, optionally presenting a client certificate for upstream mTLS.
pub fn build_http_client(
    connect_timeout: Duration,
    client_identity: Option<(&str, &str)>,
) -> anyhow::Result<HttpClient> {
    ensure_crypto_provider();
    let mut http = HttpConnector::new();
    http.set_nodelay(true);
    http.set_connect_timeout(Some(connect_timeout));
    http.enforce_http(false);

    let https = if let Some((cert_path, key_path)) = client_identity {
        let certs = {
            let file = File::open(cert_path)
                .with_context(|| format!("opening upstream client cert {cert_path}"))?;
            let mut reader = BufReader::new(file);
            let certs: Vec<_> = rustls_pemfile::certs(&mut reader)
                .collect::<Result<Vec<_>, _>>()
                .with_context(|| format!("parsing upstream client cert {cert_path}"))?;
            if certs.is_empty() {
                return Err(anyhow!("no certificates found in {cert_path}"));
            }
            certs
        };
        let key = {
            let file = File::open(key_path)
                .with_context(|| format!("opening upstream client key {key_path}"))?;
            let mut reader = BufReader::new(file);
            rustls_pemfile::private_key(&mut reader)
                .context("parsing upstream client key PEM")?
                .ok_or_else(|| anyhow!("no private key found in {key_path}"))?
        };
        let tls = rustls::ClientConfig::builder()
            .with_webpki_roots()
            .with_client_auth_cert(certs, key)
            .context("building rustls ClientConfig with client auth")?;
        hyper_rustls::HttpsConnectorBuilder::new()
            .with_tls_config(tls)
            .https_or_http()
            .enable_http1()
            .enable_http2()
            .wrap_connector(http)
    } else {
        hyper_rustls::HttpsConnectorBuilder::new()
            .with_webpki_roots()
            .https_or_http()
            .enable_http1()
            .enable_http2()
            .wrap_connector(http)
    };

    Ok(Client::builder(TokioExecutor::new())
        .pool_idle_timeout(pool_idle_timeout())
        .pool_max_idle_per_host(pool_max_idle_per_host())
        .build(https))
}

/// Idle keep-alive connections retained per upstream host.
/// Override with `PULSEGW_POOL_MAX_IDLE_PER_HOST` (default 64).
pub fn pool_max_idle_per_host() -> usize {
    std::env::var("PULSEGW_POOL_MAX_IDLE_PER_HOST")
        .ok()
        .and_then(|v| v.parse().ok())
        .filter(|&n| n > 0)
        .unwrap_or(64)
}

/// How long an idle pooled connection is kept.
/// Override with `PULSEGW_POOL_IDLE_TIMEOUT_SECS` (default 90).
pub fn pool_idle_timeout() -> Duration {
    let secs = std::env::var("PULSEGW_POOL_IDLE_TIMEOUT_SECS")
        .ok()
        .and_then(|v| v.parse().ok())
        .filter(|&n: &u64| n > 0)
        .unwrap_or(90);
    Duration::from_secs(secs)
}

pub fn strip_hop_by_hop(headers: &mut HeaderMap) {
    strip_hop_by_hop_with(headers, false);
}

/// Strip hop-by-hop headers. When `preserve_grpc` is set, keep `te` / `trailers`
/// so gRPC over HTTP/2 can negotiate trailers correctly.
pub fn strip_hop_by_hop_with(headers: &mut HeaderMap, preserve_grpc: bool) {
    for name in HOP_BY_HOP {
        if preserve_grpc && (*name == "te" || *name == "trailers") {
            continue;
        }
        headers.remove(*name);
    }
    if let Some(conn) = headers.get(header::CONNECTION).cloned() {
        if let Ok(v) = conn.to_str() {
            for part in v.split(',') {
                let name = part.trim();
                if !name.is_empty() {
                    if let Ok(hn) = HeaderName::from_bytes(name.as_bytes()) {
                        headers.remove(hn);
                    }
                }
            }
        }
    }
}

pub fn is_grpc_request(headers: &HeaderMap) -> bool {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| ct.starts_with("application/grpc"))
}

pub fn inject_forward_headers(
    headers: &mut HeaderMap,
    client_addr: Option<&str>,
    forwarded_proto: &str,
) {
    if let Some(addr) = client_addr {
        match headers.entry(HeaderName::from_static("x-forwarded-for")) {
            http::header::Entry::Vacant(e) => {
                if let Ok(v) = HeaderValue::from_str(addr) {
                    e.insert(v);
                }
            }
            http::header::Entry::Occupied(mut e) => {
                let current = e.get().to_str().unwrap_or("").to_string();
                let merged = if current.is_empty() {
                    addr.to_string()
                } else {
                    format!("{current}, {addr}")
                };
                if let Ok(v) = HeaderValue::from_str(&merged) {
                    e.insert(v);
                }
            }
        }
    }
    if let Ok(v) = HeaderValue::from_str(forwarded_proto) {
        headers.insert(HeaderName::from_static("x-forwarded-proto"), v);
    }
}

/// Forward a (possibly streaming) request body to the selected peer.
pub async fn forward_request(
    client: &HttpClient,
    upstream: &UpstreamRuntime,
    peer: &PeerState,
    req: Request<BoxBody>,
    client_addr: Option<&str>,
    route_timeout: Option<&TimeoutConfig>,
    forwarded_proto: &str,
    host_override: Option<&str>,
) -> Result<Response<BoxBody>, ForwardError> {
    forward_request_with(
        client,
        upstream,
        peer,
        req,
        client_addr,
        route_timeout,
        forwarded_proto,
        host_override,
        false,
    )
    .await
}

pub async fn forward_request_with(
    client: &HttpClient,
    upstream: &UpstreamRuntime,
    peer: &PeerState,
    mut req: Request<BoxBody>,
    client_addr: Option<&str>,
    route_timeout: Option<&TimeoutConfig>,
    forwarded_proto: &str,
    host_override: Option<&str>,
    preserve_grpc: bool,
) -> Result<Response<BoxBody>, ForwardError> {
    let timeout_cfg = route_timeout
        .cloned()
        .unwrap_or_else(|| upstream.timeout.clone());

    strip_hop_by_hop_with(req.headers_mut(), preserve_grpc);
    inject_forward_headers(req.headers_mut(), client_addr, forwarded_proto);

    let authority = host_override
        .map(str::to_string)
        .unwrap_or_else(|| peer.node.authority());
    req.headers_mut().insert(
        header::HOST,
        HeaderValue::from_str(&authority).map_err(|e| ForwardError::InvalidHost(e.to_string()))?,
    );

    let path_and_query = req
        .uri()
        .path_and_query()
        .map(|pq| pq.as_str())
        .unwrap_or("/");

    let connect_authority = peer.node.authority();
    let uri_str = format!(
        "{}://{}{}",
        upstream.scheme.as_str(),
        connect_authority,
        path_and_query
    );
    let uri: Uri = uri_str
        .parse()
        .map_err(|e: http::uri::InvalidUri| ForwardError::InvalidUri(e.to_string()))?;
    *req.uri_mut() = uri;

    // Client may speak HTTP/2 to the TLS listener (ALPN). Cleartext `http://`
    // upstreams are HTTP/1.1 only unless this is intentional h2c (gRPC preserve).
    if upstream.scheme == Scheme::Http && !preserve_grpc {
        *req.version_mut() = Version::HTTP_11;
    }

    debug!(
        upstream = %upstream.id,
        peer = %authority,
        method = %req.method(),
        version = ?req.version(),
        connect_ms = timeout_cfg.connect_ms,
        request_ms = timeout_cfg.request_ms,
        "forwarding request"
    );

    // Honor connect_ms by capping the overall wait when connect is tighter than request.
    // Full request/response stream is bounded by request_ms.
    let overall = Duration::from_millis(timeout_cfg.request_ms.max(timeout_cfg.connect_ms));

    let fut = client.request(req);
    let result = tokio::time::timeout(overall, fut).await;

    match result {
        Ok(Ok(resp)) => {
            let (parts, body) = resp.into_parts();
            let boxed = body
                .map_err(|e| -> BoxError { Box::new(e) })
                .boxed();
            let mut out = Response::from_parts(parts, boxed);
            strip_hop_by_hop_with(out.headers_mut(), preserve_grpc);
            Ok(out)
        }
        Ok(Err(e)) => {
            warn!(error = %e, peer = %authority, "upstream request failed");
            Err(ForwardError::Hyper(e.to_string()))
        }
        Err(_) => {
            warn!(peer = %authority, "upstream request timed out");
            Err(ForwardError::Timeout)
        }
    }
}

pub fn error_response(status: StatusCode, msg: &str) -> Response<BoxBody> {
    let body = format!(r#"{{"error":"{msg}"}}"#);
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json")
        .body(full_body(Bytes::from(body)))
        .expect("valid response")
}

/// 503 with `Retry-After` for temporary capacity / upstream unavailability.
pub fn unavailable_response(msg: &str, retry_after_secs: u64) -> Response<BoxBody> {
    let secs = retry_after_secs.max(1);
    let body = format!(r#"{{"error":"{msg}"}}"#);
    Response::builder()
        .status(StatusCode::SERVICE_UNAVAILABLE)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::RETRY_AFTER, secs.to_string())
        .body(full_body(Bytes::from(body)))
        .expect("valid response")
}

/// Local resource exhaustion often surfaces as connect failures under load.
pub fn is_local_overload_error(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    lower.contains("os error 49")
        || lower.contains("os error 55")
        || lower.contains("can't assign requested address")
        || lower.contains("address not available")
        || lower.contains("no buffer space")
        || lower.contains("too many open files")
        || lower.contains("resource temporarily unavailable")
}

#[derive(Debug, thiserror::Error)]
pub enum ForwardError {
    #[error("invalid host: {0}")]
    InvalidHost(String),
    #[error("invalid uri: {0}")]
    InvalidUri(String),
    #[error("hyper error: {0}")]
    Hyper(String),
    #[error("body error: {0}")]
    Body(String),
    #[error("upstream timeout")]
    Timeout,
}

#[cfg(test)]
mod tests {
    use super::{is_local_overload_error, unavailable_response};
    use http::StatusCode;
    use http_body_util::BodyExt;

    #[test]
    fn detects_local_overload_errors() {
        assert!(is_local_overload_error("client error (Connect): Can't assign requested address (os error 49)"));
        assert!(is_local_overload_error("No buffer space available (os error 55)"));
        assert!(!is_local_overload_error("connection refused"));
    }

    #[tokio::test]
    async fn unavailable_sets_retry_after() {
        let resp = unavailable_response("no healthy upstream peers", 3);
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(
            resp.headers().get(http::header::RETRY_AFTER).unwrap(),
            "3"
        );
        let body = resp.into_body().collect().await.unwrap().to_bytes();
        assert!(String::from_utf8_lossy(&body).contains("no healthy"));
    }
}
