use std::collections::HashMap;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use http::{header, HeaderValue, Request, Response, StatusCode};
use http_body_util::BodyExt;
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use hyper_util::server::conn::auto::Builder as AutoBuilder;
use pulsegw_core::{
    AppState, ListenerConfig, ListenerProtocol, PeerPickHint, RouteMatch, UpstreamRuntime,
};
use pulsegw_metrics::{
    record_circuit_open, record_request, record_upstream_error, record_upstream_latency,
};
use pulsegw_plugins::{
    full_body, run_request_plugins, run_response_plugins, BoxBody, BoxError, PluginRegistry,
    ProxyContext,
};
use tokio::net::TcpListener;
use tokio::task::JoinSet;
use tracing::{error, info, warn};

use crate::forward::{
    build_client_with_connect_timeout, build_http_client, error_response, forward_request_with,
    is_grpc_request, is_local_overload_error, unavailable_response, ForwardError, HttpClient,
};
use crate::discovery::spawn_discovery_watchers;
use crate::health::spawn_health_checkers;
use crate::stream::serve_tcp_listener;
use crate::tls::load_tls_acceptor;
use crate::ws::{bridge_upgraded, handshake_upstream_upgrade, is_upgrade_request};

#[derive(Clone)]
pub struct ProxyServer {
    state: AppState,
    client: HttpClient,
    connect_timeout: Duration,
    mtls_clients: Arc<Mutex<HashMap<String, HttpClient>>>,
    plugins: PluginRegistry,
}

impl ProxyServer {
    pub fn new(state: AppState) -> Self {
        let plugins = PluginRegistry::with_directories(
            Arc::clone(&state.consumers),
            Arc::clone(&state.tenants),
            Arc::clone(&state.ai_usage),
        );
        let connect_timeout = Duration::from_millis(5_000);
        Self {
            state,
            client: build_client_with_connect_timeout(connect_timeout),
            connect_timeout,
            mtls_clients: Arc::new(Mutex::new(HashMap::new())),
            plugins,
        }
    }

    pub fn with_plugins(mut self, plugins: PluginRegistry) -> Self {
        self.plugins = plugins;
        self
    }

    pub fn with_connect_timeout(mut self, connect_timeout: Duration) -> Self {
        self.connect_timeout = connect_timeout;
        self.client = build_client_with_connect_timeout(connect_timeout);
        self
    }

    fn client_for(&self, upstream: &UpstreamRuntime) -> HttpClient {
        let Some((cert, key)) = upstream.mtls_client_identity() else {
            return self.client.clone();
        };
        let cache_key = format!("{cert}|{key}");
        if let Ok(cache) = self.mtls_clients.lock() {
            if let Some(hit) = cache.get(&cache_key) {
                return hit.clone();
            }
        }
        match build_http_client(self.connect_timeout, Some((cert, key))) {
            Ok(client) => {
                if let Ok(mut cache) = self.mtls_clients.lock() {
                    cache.insert(cache_key, client.clone());
                }
                client
            }
            Err(e) => {
                warn!(error = %e, upstream = %upstream.id, "upstream mTLS client build failed; using default");
                self.client.clone()
            }
        }
    }

    pub async fn serve(self, addr: SocketAddr) -> anyhow::Result<()> {
        self.serve_listeners(vec![ListenerConfig {
            address: addr.to_string(),
            tls: None,
            protocol: ListenerProtocol::Http,
            upstream_id: None,
        }])
        .await
    }

    pub async fn serve_listeners(self, listeners: Vec<ListenerConfig>) -> anyhow::Result<()> {
        if listeners.is_empty() {
            anyhow::bail!("at least one listener is required");
        }
        spawn_health_checkers(self.state.clone());
        spawn_discovery_watchers(self.state.clone());

        let mut set = JoinSet::new();
        for listener in listeners {
            let this = self.clone();
            set.spawn(async move {
                match listener.protocol {
                    ListenerProtocol::Tcp => serve_tcp_listener(this.state.clone(), listener).await,
                    ListenerProtocol::Http => this.serve_one(listener).await,
                }
            });
        }

        while let Some(joined) = set.join_next().await {
            match joined {
                Ok(Ok(())) => {}
                Ok(Err(e)) => return Err(e),
                Err(e) => return Err(anyhow::anyhow!("listener task failed: {e}")),
            }
        }
        Ok(())
    }

    async fn serve_one(self, listener: ListenerConfig) -> anyhow::Result<()> {
        let addr: SocketAddr = listener
            .address
            .parse()
            .map_err(|e| anyhow::anyhow!("invalid listener address {}: {e}", listener.address))?;

        let tcp = TcpListener::bind(addr).await?;
        let tls_acceptor = match &listener.tls {
            Some(tls) => Some(load_tls_acceptor(tls)?),
            None => None,
        };
        let forwarded_proto = if tls_acceptor.is_some() {
            "https"
        } else {
            "http"
        };

        info!(%addr, tls = tls_acceptor.is_some(), "proxy listening");

        loop {
            let (stream, remote) = tcp.accept().await?;
            let this = self.clone();
            let proto = forwarded_proto;
            match &tls_acceptor {
                Some(acceptor) => {
                    let acceptor = acceptor.clone();
                    tokio::spawn(async move {
                        let tls_stream = match acceptor.accept(stream).await {
                            Ok(s) => s,
                            Err(e) => {
                                warn!(error = %e, "tls handshake failed");
                                return;
                            }
                        };
                        let io = TokioIo::new(tls_stream);
                        let service = service_fn(move |req| {
                            let this = this.clone();
                            async move { this.handle(req, Some(remote), proto).await }
                        });
                        if let Err(e) = AutoBuilder::new(hyper_util::rt::TokioExecutor::new())
                            .serve_connection_with_upgrades(io, service)
                            .await
                        {
                            error!(error = %e, "connection error");
                        }
                    });
                }
                None => {
                    tokio::spawn(async move {
                        let io = TokioIo::new(stream);
                        let service = service_fn(move |req| {
                            let this = this.clone();
                            async move { this.handle(req, Some(remote), proto).await }
                        });
                        if let Err(e) = AutoBuilder::new(hyper_util::rt::TokioExecutor::new())
                            .serve_connection_with_upgrades(io, service)
                            .await
                        {
                            error!(error = %e, "connection error");
                        }
                    });
                }
            }
        }
    }

    async fn handle(
        &self,
        req: Request<Incoming>,
        remote: Option<SocketAddr>,
        forwarded_proto: &'static str,
    ) -> Result<Response<BoxBody>, Infallible> {
        Ok(self.handle_inner(req, remote, forwarded_proto).await)
    }

    #[tracing::instrument(
        name = "pulsegw.request",
        skip_all,
        fields(
            http.method = %req.method(),
            url.path = %req.uri().path(),
            network.peer = ?remote,
        )
    )]
    async fn handle_inner(
        &self,
        mut req: Request<Incoming>,
        remote: Option<SocketAddr>,
        forwarded_proto: &str,
    ) -> Response<BoxBody> {
        let start = std::time::Instant::now();
        let upgrade = is_upgrade_request(req.headers());

        let table = self.state.load_table();
        // Match before consuming `req` so path/method/host stay borrowed (no per-request String).
        let route = match table.match_route(
            req.uri().path(),
            req.method(),
            req.headers()
                .get(header::HOST)
                .and_then(|v| v.to_str().ok()),
        ) {
            RouteMatch::Found(r) => r,
            RouteMatch::MethodNotAllowed => {
                return error_response(StatusCode::METHOD_NOT_ALLOWED, "method not allowed");
            }
            RouteMatch::NotFound => {
                return error_response(StatusCode::NOT_FOUND, "route not found");
            }
        };

        let plugin_chain = match self.plugins.chain_for(&route.plugins) {
            Ok(c) => c,
            Err(e) => {
                warn!(error = %e, "plugin chain build failed");
                return error_response(StatusCode::INTERNAL_SERVER_ERROR, "plugin error");
            }
        };

        let mut ctx = ProxyContext::new(Arc::clone(&route));
        if let Some(addr) = remote {
            ctx.set_ext("client_ip", addr.ip().to_string());
        }

        if upgrade {
            let on_client_upgrade = hyper::upgrade::on(&mut req);
            let (parts, incoming) = req.into_parts();
            let _ = incoming.collect().await;
            let mut plugin_req =
                Request::from_parts(parts.clone(), full_body(""));
            match run_request_plugins(&plugin_chain, &mut ctx, &mut plugin_req).await {
                Ok(Some(short)) => {
                    record_request(
                        &route.id,
                        short.status().as_u16(),
                        start.elapsed().as_secs_f64(),
                    );
                    return short;
                }
                Ok(None) => {}
                Err(e) => {
                    warn!(error = %e, "plugin request phase error");
                    return error_response(StatusCode::INTERNAL_SERVER_ERROR, "plugin error");
                }
            }

            let Some(upstream) = resolve_upstream(&table, &route, &ctx) else {
                return error_response(StatusCode::BAD_GATEWAY, "upstream missing");
            };

            let hint = build_pick_hint_from_parts(&upstream, &parts.headers, &ctx, remote);
            let peer = match upstream.pick_peer_with_hint(&hint) {
                Ok(p) => p,
                Err(_) => {
                    record_upstream_error(&upstream.id);
                    return unavailability_response(&upstream);
                }
            };
            peer.acquire();
            let client_addr = remote.map(|a| a.ip().to_string());
            let timeout = Duration::from_millis(
                route
                    .timeout
                    .as_ref()
                    .map(|t| t.request_ms)
                    .unwrap_or(30_000),
            );

            match handshake_upstream_upgrade(
                upstream.scheme,
                &peer,
                &parts.method,
                &parts.uri,
                parts.headers.clone(),
                client_addr.as_deref(),
                forwarded_proto,
                timeout,
            )
            .await
            {
                Ok((headers, upstream_upgraded)) => {
                    peer.release();
                    tokio::spawn(async move {
                        match on_client_upgrade.await {
                            Ok(client_upgraded) => {
                                bridge_upgraded(client_upgraded, upstream_upgraded).await;
                            }
                            Err(e) => warn!(error = %e, "client upgrade failed"),
                        }
                    });
                    let mut resp = Response::builder()
                        .status(StatusCode::SWITCHING_PROTOCOLS)
                        .body(full_body(""))
                        .expect("101");
                    *resp.headers_mut() = headers;
                    record_request(&route.id, 101, start.elapsed().as_secs_f64());
                    return resp;
                }
                Err(e) => {
                    // Passive health flips only when active health_check is configured;
                    // otherwise transient connect failures (e.g. ephemeral-port exhaustion)
                    // would black-hole a single peer after 3 errors. Circuit breaker is separate.
                    if let Some(hc) = upstream.health_check.as_ref() {
                        peer.mark_failure(hc.unhealthy_threshold);
                    }
                    if peer.circuit_on_failure(upstream.circuit_breaker.as_ref()) {
                        record_circuit_open(&upstream.id);
                    }
                    peer.release();
                    record_upstream_error(&upstream.id);
                    warn!(error = %e, "upgrade forward failed");
                    return error_response(StatusCode::BAD_GATEWAY, "upgrade failed");
                }
            }
        }

        let (parts, incoming) = req.into_parts();
        let boxed_in: BoxBody = incoming
            .map_err(|e| -> BoxError { Box::new(e) })
            .boxed();
        let mut req = Request::from_parts(parts, boxed_in);

        match run_request_plugins(&plugin_chain, &mut ctx, &mut req).await {
            Ok(Some(short)) => {
                record_request(
                    &route.id,
                    short.status().as_u16(),
                    start.elapsed().as_secs_f64(),
                );
                return short;
            }
            Ok(None) => {}
            Err(e) => {
                warn!(error = %e, "plugin request phase error");
                return error_response(StatusCode::INTERNAL_SERVER_ERROR, "plugin error");
            }
        }

        let Some(upstream) = resolve_upstream(&table, &route, &ctx) else {
            return error_response(StatusCode::BAD_GATEWAY, "upstream missing");
        };

        let is_grpc = is_grpc_request(req.headers());
        let mut retry_times = ctx
            .get_ext("retry_times")
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or(0);
        // gRPC / streaming bodies cannot be safely buffered for retries.
        if is_grpc {
            retry_times = 0;
        }
        let retry_statuses: Vec<u16> = ctx
            .get_ext("retry_statuses")
            .map(|s| {
                s.split(',')
                    .filter_map(|p| p.trim().parse().ok())
                    .collect()
            })
            .unwrap_or_default();

        let host_override = ctx.get_ext("rewrite_host").map(str::to_string);
        let client_addr = remote.map(|a| a.ip().to_string());
        let attempts = retry_times.saturating_add(1);

        let (parts, body) = req.into_parts();

        // Stream when no retries are needed (incl. gRPC); buffer only for retry replay.
        enum BodyMode {
            Stream(BoxBody),
            Buffered(bytes::Bytes),
        }
        let mut body_mode = if attempts > 1 {
            match body.collect().await {
                Ok(c) => BodyMode::Buffered(c.to_bytes()),
                Err(e) => {
                    warn!(error = %e, "failed to read body");
                    return error_response(StatusCode::BAD_REQUEST, "invalid body");
                }
            }
        } else {
            BodyMode::Stream(body)
        };

        let mut last_error: Option<ForwardError> = None;
        let mut response = None;
        let mut chosen_peer = None;

        for attempt in 0..attempts {
            let hint = build_pick_hint_from_parts(&upstream, &parts.headers, &ctx, remote);
            let peer = match upstream.pick_peer_with_hint(&hint) {
                Ok(p) => p,
                Err(e) => {
                    let reason = upstream.unavailability_reason();
                    warn!(error = %e, reason, "no eligible peers");
                    record_upstream_error(&upstream.id);
                    return unavailability_response(&upstream);
                }
            };
            peer.acquire();
            let up_start = std::time::Instant::now();
            let attempt_req = match &mut body_mode {
                BodyMode::Buffered(bytes) => {
                    Request::from_parts(parts.clone(), full_body(bytes.clone()))
                }
                BodyMode::Stream(streamed) => {
                    let taken = std::mem::replace(streamed, full_body(bytes::Bytes::new()));
                    Request::from_parts(parts.clone(), taken)
                }
            };
            let http_client = self.client_for(&upstream);
            let result = forward_request_with(
                &http_client,
                &upstream,
                &peer,
                attempt_req,
                client_addr.as_deref(),
                route.timeout.as_ref(),
                forwarded_proto,
                host_override.as_deref(),
                is_grpc,
            )
            .await;

            let hc = upstream.health_check.as_ref();

            match result {
                Ok(resp) => {
                    let status = resp.status();
                    let retryable = !is_grpc && retry_statuses.contains(&status.as_u16());
                    if status.is_server_error() {
                        if let Some(hc) = hc {
                            peer.mark_failure(hc.unhealthy_threshold);
                        }
                        if peer.circuit_on_failure(upstream.circuit_breaker.as_ref()) {
                            record_circuit_open(&upstream.id);
                        }
                        record_upstream_error(&upstream.id);
                    } else {
                        if let Some(hc) = hc {
                            peer.mark_success(hc.unhealthy_threshold, hc.healthy_threshold);
                        }
                        peer.circuit_on_success(upstream.circuit_breaker.as_ref());
                    }
                    record_upstream_latency(&upstream.id, up_start.elapsed().as_secs_f64());
                    peer.release();

                    if retryable && attempt + 1 < attempts {
                        warn!(status = %status, attempt, "retrying after upstream status");
                        continue;
                    }
                    chosen_peer = Some(peer);
                    response = Some(resp);
                    break;
                }
                Err(e) => {
                    if let Some(hc) = hc {
                        peer.mark_failure(hc.unhealthy_threshold);
                    }
                    if peer.circuit_on_failure(upstream.circuit_breaker.as_ref()) {
                        record_circuit_open(&upstream.id);
                    }
                    record_upstream_error(&upstream.id);
                    peer.release();
                    last_error = Some(e);
                    if attempt + 1 < attempts {
                        warn!(attempt, "retrying after upstream error");
                        continue;
                    }
                }
            }
        }

        let mut response = match response {
            Some(r) => r,
            None => match last_error {
                Some(ForwardError::Timeout) => {
                    error_response(StatusCode::GATEWAY_TIMEOUT, "upstream timeout")
                }
                Some(ForwardError::Hyper(ref err)) => {
                    warn!(error = %err, "upstream connect/transport error");
                    if is_local_overload_error(err) {
                        unavailable_response("upstream overloaded", 1)
                    } else {
                        error_response(StatusCode::BAD_GATEWAY, "upstream connect error")
                    }
                }
                Some(ForwardError::InvalidHost(_)) | Some(ForwardError::InvalidUri(_)) => {
                    error_response(StatusCode::BAD_GATEWAY, "upstream invalid target")
                }
                Some(ForwardError::Body(ref err)) => {
                    warn!(error = %err, "upstream body error");
                    error_response(StatusCode::BAD_GATEWAY, "upstream body error")
                }
                None => error_response(StatusCode::BAD_GATEWAY, "upstream error"),
            },
        };

        if let Some(peer) = chosen_peer {
            ctx.peer = Some(Arc::clone(&peer));
            if upstream.lb == pulsegw_core::LbAlgorithm::StickyCookie {
                let cookie_name = upstream
                    .sticky_cookie
                    .clone()
                    .unwrap_or_else(|| "pulsegw_sticky".into());
                let secure = if forwarded_proto == "https" {
                    "; Secure"
                } else {
                    ""
                };
                let cookie = format!(
                    "{cookie_name}={}; Path=/; HttpOnly; SameSite=Lax{secure}",
                    peer.index
                );
                if let Ok(v) = HeaderValue::from_str(&cookie) {
                    response.headers_mut().append(header::SET_COOKIE, v);
                }
            }
        }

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

fn unavailability_response(upstream: &UpstreamRuntime) -> Response<BoxBody> {
    let reason = upstream.unavailability_reason();
    match upstream.unavailability_retry_after_secs() {
        Some(secs) => unavailable_response(reason, secs),
        None => error_response(StatusCode::BAD_GATEWAY, reason),
    }
}

fn resolve_upstream(
    table: &pulsegw_core::RoutingTable,
    route: &pulsegw_core::Route,
    ctx: &ProxyContext,
) -> Option<Arc<pulsegw_core::UpstreamRuntime>> {
    if let Some(override_id) = ctx.get_ext("upstream_override") {
        if let Some(up) = table.upstreams.get(override_id) {
            return Some(Arc::clone(up));
        }
        warn!(
            override_id,
            route = %route.id,
            "canary upstream_override missing; falling back to route upstream"
        );
    }
    table.upstreams.get(&route.upstream_id).cloned()
}

fn build_pick_hint_from_parts(
    upstream: &pulsegw_core::UpstreamRuntime,
    headers: &http::HeaderMap,
    ctx: &ProxyContext,
    remote: Option<SocketAddr>,
) -> PeerPickHint {
    let mut hint = PeerPickHint::default();

    if upstream.lb == pulsegw_core::LbAlgorithm::ConsistentHash {
        let key = if let Some(name) = &upstream.hash_on {
            headers
                .get(name.as_str())
                .and_then(|v| v.to_str().ok())
                .map(str::to_string)
                .or_else(|| ctx.get_ext("consumer").map(str::to_string))
                .or_else(|| remote.map(|a| a.ip().to_string()))
                .unwrap_or_default()
        } else {
            remote
                .map(|a| a.ip().to_string())
                .or_else(|| ctx.get_ext("consumer").map(str::to_string))
                .unwrap_or_default()
        };
        hint.hash_key = Some(key);
    }

    if upstream.lb == pulsegw_core::LbAlgorithm::StickyCookie {
        let cookie_name = upstream
            .sticky_cookie
            .as_deref()
            .unwrap_or("pulsegw_sticky");
        if let Some(cookie) = headers.get(header::COOKIE).and_then(|v| v.to_str().ok()) {
            for part in cookie.split(';') {
                let part = part.trim();
                if let Some(val) = part.strip_prefix(&format!("{cookie_name}=")) {
                    if let Ok(idx) = val.parse::<usize>() {
                        hint.sticky_index = Some(idx);
                    }
                }
            }
        }
    }

    hint
}

pub async fn serve_proxy(state: AppState, addr: SocketAddr) -> anyhow::Result<()> {
    ProxyServer::new(state).serve(addr).await
}
