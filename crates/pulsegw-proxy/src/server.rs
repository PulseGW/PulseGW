use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::Arc;

use http::{Request, Response, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use hyper_util::server::conn::auto::Builder as AutoBuilder;
use pulsegw_core::AppState;
use pulsegw_metrics::{record_request, record_upstream_error, record_upstream_latency};
use pulsegw_plugins::{
    run_request_plugins, run_response_plugins, PluginRegistry, ProxyContext,
};
use tokio::net::TcpListener;
use tracing::{error, info, warn};

use crate::forward::{
    build_client, error_response, forward_request, BoxBody, ForwardError, HttpClient,
};
use crate::health::spawn_health_checkers;

#[derive(Clone)]
pub struct ProxyServer {
    state: AppState,
    client: HttpClient,
    plugins: PluginRegistry,
}

impl ProxyServer {
    pub fn new(state: AppState) -> Self {
        Self {
            state,
            client: build_client(),
            plugins: PluginRegistry::with_builtins(),
        }
    }

    pub fn with_plugins(mut self, plugins: PluginRegistry) -> Self {
        self.plugins = plugins;
        self
    }

    /// Bind and serve the data-plane listener. Also starts health checkers.
    pub async fn serve(self, addr: SocketAddr) -> anyhow::Result<()> {
        let listener = TcpListener::bind(addr).await?;
        info!(%addr, "proxy listening");
        spawn_health_checkers(self.state.clone());

        loop {
            let (stream, remote) = listener.accept().await?;
            let io = TokioIo::new(stream);
            let this = self.clone();
            tokio::spawn(async move {
                let service = service_fn(move |req| {
                    let this = this.clone();
                    async move { this.handle(req, Some(remote)).await }
                });
                if let Err(e) = AutoBuilder::new(hyper_util::rt::TokioExecutor::new())
                    .serve_connection(io, service)
                    .await
                {
                    error!(error = %e, "connection error");
                }
            });
        }
    }

    async fn handle(
        &self,
        req: Request<Incoming>,
        remote: Option<SocketAddr>,
    ) -> Result<Response<BoxBody>, Infallible> {
        Ok(self.handle_inner(req, remote).await)
    }

    async fn handle_inner(
        &self,
        req: Request<Incoming>,
        remote: Option<SocketAddr>,
    ) -> Response<BoxBody> {
        let start = std::time::Instant::now();
        let method = req.method().clone();
        let path = req.uri().path().to_string();

        // Buffer inbound body (MVP). Streaming can be added later.
        let (parts, body) = req.into_parts();
        let bytes = match body.collect().await {
            Ok(c) => c.to_bytes(),
            Err(e) => {
                warn!(error = %e, "failed to read body");
                return error_response(StatusCode::BAD_REQUEST, "invalid body");
            }
        };
        let mut req = Request::from_parts(parts, Full::new(bytes));

        let table = self.state.load_table();
        let Some(route) = table.match_route(&path, &method) else {
            return error_response(StatusCode::NOT_FOUND, "route not found");
        };

        let Some(upstream) = table.upstreams.get(&route.upstream_id).cloned() else {
            return error_response(StatusCode::BAD_GATEWAY, "upstream missing");
        };

        let plugin_chain = match self.plugins.create_chain(&route.plugins) {
            Ok(c) => c,
            Err(e) => {
                warn!(error = %e, "plugin chain build failed");
                return error_response(StatusCode::INTERNAL_SERVER_ERROR, "plugin error");
            }
        };

        let mut ctx = ProxyContext::new(Arc::clone(&route));

        match run_request_plugins(&plugin_chain, &mut ctx, &mut req).await {
            Ok(Some(short)) => {
                record_request(&route.id, short.status().as_u16(), start.elapsed().as_secs_f64());
                return short;
            }
            Ok(None) => {}
            Err(e) => {
                warn!(error = %e, "plugin request phase error");
                return error_response(StatusCode::INTERNAL_SERVER_ERROR, "plugin error");
            }
        }

        let peer = match upstream.pick_peer() {
            Ok(p) => p,
            Err(e) => {
                warn!(error = %e, "no healthy peers");
                record_upstream_error(&upstream.id);
                return error_response(StatusCode::BAD_GATEWAY, "no healthy upstream peers");
            }
        };
        ctx.peer = Some(Arc::clone(&peer));

        let client_addr = remote.map(|a| a.ip().to_string());
        let up_start = std::time::Instant::now();
        let result = forward_request(
            &self.client,
            &upstream,
            &peer,
            req,
            client_addr.as_deref(),
            route.timeout.as_ref(),
        )
        .await;

        let hc = upstream.health_check.as_ref();
        let unhealthy = hc.map(|h| h.unhealthy_threshold).unwrap_or(3);
        let healthy = hc.map(|h| h.healthy_threshold).unwrap_or(2);

        let mut response = match result {
            Ok(resp) => {
                let status = resp.status();
                if status.is_server_error() {
                    peer.mark_failure(unhealthy);
                    peer.circuit_on_failure(upstream.circuit_breaker.as_ref());
                    record_upstream_error(&upstream.id);
                } else {
                    peer.mark_success(unhealthy, healthy);
                    peer.circuit_on_success(upstream.circuit_breaker.as_ref());
                }
                record_upstream_latency(&upstream.id, up_start.elapsed().as_secs_f64());
                resp
            }
            Err(ForwardError::Timeout) => {
                peer.mark_failure(unhealthy);
                peer.circuit_on_failure(upstream.circuit_breaker.as_ref());
                record_upstream_error(&upstream.id);
                error_response(StatusCode::GATEWAY_TIMEOUT, "upstream timeout")
            }
            Err(e) => {
                peer.mark_failure(unhealthy);
                peer.circuit_on_failure(upstream.circuit_breaker.as_ref());
                record_upstream_error(&upstream.id);
                warn!(error = %e, "forward failed");
                error_response(StatusCode::BAD_GATEWAY, "upstream error")
            }
        };

        if let Err(e) = run_response_plugins(&plugin_chain, &mut ctx, &mut response).await {
            warn!(error = %e, "plugin response phase error");
        }

        record_request(
            &route.id,
            response.status().as_u16(),
            start.elapsed().as_secs_f64(),
        );
        response
    }
}

/// Convenience helper used by integration tests.
pub async fn serve_proxy(state: AppState, addr: SocketAddr) -> anyhow::Result<()> {
    ProxyServer::new(state).serve(addr).await
}
