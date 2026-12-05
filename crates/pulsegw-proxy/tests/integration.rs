//! Integration tests: mock upstream + proxy + admin hot-reload.

use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use http::{Request, Response, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use hyper_util::server::conn::auto::Builder as AutoBuilder;
use pulsegw_admin::{serve_admin, AdminApp};
use pulsegw_config::load_from_yaml;
use pulsegw_core::{AppState, Route, RoutingTable, Upstream, UpstreamNode};
use pulsegw_proxy::ProxyServer;
use tokio::net::TcpListener;

async fn bind_ephemeral() -> (TcpListener, SocketAddr) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    (listener, addr)
}

async fn spawn_echo_upstream() -> SocketAddr {
    let (listener, addr) = bind_ephemeral().await;
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            let io = TokioIo::new(stream);
            tokio::spawn(async move {
                let svc = service_fn(|req: Request<Incoming>| async move {
                    let path = req.uri().path().to_string();
                    if path == "/health" {
                        return Ok::<_, Infallible>(
                            Response::builder()
                                .status(200)
                                .body(Full::new(Bytes::from_static(b"ok")))
                                .unwrap(),
                        );
                    }
                    let (parts, body) = req.into_parts();
                    let bytes = body.collect().await.unwrap().to_bytes();
                    let body = format!(
                        "method={} path={} body_len={}",
                        parts.method,
                        parts.uri.path(),
                        bytes.len()
                    );
                    Ok::<_, Infallible>(Response::new(Full::new(Bytes::from(body))))
                });
                let _ = AutoBuilder::new(hyper_util::rt::TokioExecutor::new())
                    .serve_connection(io, svc)
                    .await;
            });
        }
    });
    addr
}

fn yaml_for(upstream_port: u16, proxy_port: u16, admin_port: u16) -> String {
    format!(
        r#"
listeners:
  - address: "127.0.0.1:{proxy_port}"
admin:
  address: "127.0.0.1:{admin_port}"
  token: "test-token"
upstreams:
  - id: echo
    nodes:
      - host: 127.0.0.1
        port: {upstream_port}
routes:
  - id: echo-route
    uri: /echo/*
    methods: [GET, POST]
    upstream_id: echo
    plugins:
      - name: logging
        enabled: true
        config: {{}}
"#
    )
}

async fn http_get(uri: &str) -> (StatusCode, String) {
    let client = hyper_util::client::legacy::Client::builder(hyper_util::rt::TokioExecutor::new())
        .build_http();
    let req = Request::builder()
        .uri(uri)
        .body(Full::new(Bytes::new()))
        .unwrap();
    let resp = client.request(req).await.unwrap();
    let status = resp.status();
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    (status, String::from_utf8_lossy(&body).into_owned())
}

async fn admin_request(
    method: &str,
    uri: &str,
    token: &str,
    body: Option<String>,
) -> (StatusCode, String) {
    let client = hyper_util::client::legacy::Client::builder(hyper_util::rt::TokioExecutor::new())
        .build_http();
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header("Authorization", format!("Bearer {token}"));
    if body.is_some() {
        builder = builder.header("Content-Type", "application/json");
    }
    let req = builder
        .body(Full::new(Bytes::from(body.unwrap_or_default())))
        .unwrap();
    let resp = client.request(req).await.unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

#[tokio::test]
async fn proxy_forwards_to_upstream() {
    let up = spawn_echo_upstream().await;
    let (proxy_listener, proxy_addr) = bind_ephemeral().await;
    let (admin_listener, admin_addr) = bind_ephemeral().await;
    let yaml = yaml_for(up.port(), proxy_addr.port(), admin_addr.port());
    let cfg = load_from_yaml(&yaml).unwrap();
    let table = RoutingTable::build(&cfg).unwrap();
    let state = AppState::new(table, cfg.admin.token.clone());

    // Serve using already-bound listeners by spawning accept loops manually via serve on addr.
    // Drop listeners so ports are free for ProxyServer / admin bind.
    drop(proxy_listener);
    drop(admin_listener);
    tokio::time::sleep(Duration::from_millis(50)).await;

    let proxy_state = state.clone();
    let admin_state = state.clone();
    tokio::spawn(async move {
        ProxyServer::new(proxy_state)
            .serve(proxy_addr)
            .await
            .unwrap();
    });
    tokio::spawn(async move {
        serve_admin(
            AdminApp {
                state: admin_state,
                metrics: None,
            },
            admin_addr,
        )
        .await
        .unwrap();
    });
    tokio::time::sleep(Duration::from_millis(100)).await;

    let (status, body) = http_get(&format!("http://{proxy_addr}/echo/hello")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("path=/echo/hello"), "body={body}");

    let (status, _) = http_get(&format!("http://{proxy_addr}/missing")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, health) = admin_request(
        "GET",
        &format!("http://{admin_addr}/admin/health"),
        "test-token",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(health.contains("\"status\":\"ok\""));
}

#[tokio::test]
async fn admin_hot_reload_adds_route() {
    let up = spawn_echo_upstream().await;
    let (proxy_listener, proxy_addr) = bind_ephemeral().await;
    let (admin_listener, admin_addr) = bind_ephemeral().await;
    drop(proxy_listener);
    drop(admin_listener);
    tokio::time::sleep(Duration::from_millis(50)).await;

    let yaml = yaml_for(up.port(), proxy_addr.port(), admin_addr.port());
    let cfg = load_from_yaml(&yaml).unwrap();
    let table = RoutingTable::build(&cfg).unwrap();
    let state = AppState::new(table, "test-token");

    tokio::spawn({
        let state = state.clone();
        async move {
            ProxyServer::new(state).serve(proxy_addr).await.unwrap();
        }
    });
    tokio::spawn({
        let state = state.clone();
        async move {
            serve_admin(
                AdminApp {
                    state,
                    metrics: None,
                },
                admin_addr,
            )
            .await
            .unwrap();
        }
    });
    tokio::time::sleep(Duration::from_millis(100)).await;

    let (status, _) = http_get(&format!("http://{proxy_addr}/v2/item")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let route = Route {
        id: "v2".into(),
        uri: "/v2/*".into(),
        methods: vec!["GET".into()],
        upstream_id: "echo".into(),
        plugins: vec![],
        priority: 5,
        timeout: None,
    };
    let (status, _) = admin_request(
        "POST",
        &format!("http://{admin_addr}/admin/routes"),
        "test-token",
        Some(serde_json::to_string(&route).unwrap()),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, body) = http_get(&format!("http://{proxy_addr}/v2/item")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("path=/v2/item"), "body={body}");
}

#[tokio::test]
async fn api_key_plugin_short_circuits() {
    let up = spawn_echo_upstream().await;
    let cfg_yaml = format!(
        r#"
listeners:
  - address: "127.0.0.1:0"
admin:
  address: "127.0.0.1:0"
  token: "t"
upstreams:
  - id: echo
    nodes:
      - host: 127.0.0.1
        port: {port}
routes:
  - id: secure
    uri: /secure/*
    methods: [GET]
    upstream_id: echo
    plugins:
      - name: api-key-auth
        enabled: true
        config:
          keys: ["good-key"]
"#,
        port = up.port()
    );
    // Override listener with real ephemeral ports.
    let (proxy_listener, proxy_addr) = bind_ephemeral().await;
    drop(proxy_listener);
    tokio::time::sleep(Duration::from_millis(30)).await;

    let mut cfg = load_from_yaml(&cfg_yaml).unwrap();
    cfg.listeners[0].address = proxy_addr.to_string();
    let table = RoutingTable::build(&cfg).unwrap();
    let state = AppState::new(table, "t");

    tokio::spawn(async move {
        ProxyServer::new(state).serve(proxy_addr).await.unwrap();
    });
    tokio::time::sleep(Duration::from_millis(80)).await;

    let client = hyper_util::client::legacy::Client::builder(hyper_util::rt::TokioExecutor::new())
        .build_http();
    let req = Request::builder()
        .uri(format!("http://{proxy_addr}/secure/x"))
        .body(Full::new(Bytes::new()))
        .unwrap();
    let resp = client.request(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

    let req = Request::builder()
        .uri(format!("http://{proxy_addr}/secure/x"))
        .header("X-API-Key", "good-key")
        .body(Full::new(Bytes::new()))
        .unwrap();
    let resp = client.request(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
}

#[tokio::test]
async fn circuit_breaker_opens_after_failures() {
    use pulsegw_core::{CircuitBreakerConfig, PeerState};

    let peer = Arc::new(PeerState::new(
        UpstreamNode {
            host: "127.0.0.1".into(),
            port: 1,
            weight: 1,
        },
        0,
    ));
    let cfg = CircuitBreakerConfig {
        failure_threshold: 3,
        success_threshold: 1,
        open_ms: 60_000,
    };
    assert!(peer.circuit_allows(Some(&cfg)));
    peer.circuit_on_failure(Some(&cfg));
    peer.circuit_on_failure(Some(&cfg));
    peer.circuit_on_failure(Some(&cfg));
    assert!(!peer.circuit_allows(Some(&cfg)));
}

#[test]
fn routing_table_rejects_duplicate_route() {
    let up = Upstream {
        id: "u".into(),
        nodes: vec![UpstreamNode {
            host: "127.0.0.1".into(),
            port: 9,
            weight: 1,
        }],
        scheme: Default::default(),
        lb: Default::default(),
        health_check: None,
        circuit_breaker: None,
    };
    let route = Route {
        id: "r".into(),
        uri: "/a".into(),
        methods: vec![],
        upstream_id: "u".into(),
        plugins: vec![],
        priority: 0,
        timeout: None,
    };
    let cfg = pulsegw_core::GatewayConfig {
        listeners: vec![pulsegw_core::ListenerConfig {
            address: "0.0.0.0:1".into(),
        }],
        admin: Default::default(),
        routes: vec![route.clone(), route],
        upstreams: vec![up],
    };
    assert!(RoutingTable::build(&cfg).is_err());
}
