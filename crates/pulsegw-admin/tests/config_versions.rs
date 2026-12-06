use std::net::SocketAddr;
use std::time::Duration;

use pulsegw_admin::{AdminApp, AdminSurface};
use pulsegw_core::{
    AdminConfig, AppState, GatewayConfig, ListenerConfig, Route, RoutingTable, Upstream,
    UpstreamNode,
};
use tokio::net::TcpListener;

async fn bind_ephemeral() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener);
    tokio::time::sleep(Duration::from_millis(20)).await;
    addr
}

fn sample_config(admin_port: u16) -> GatewayConfig {
    GatewayConfig {
        listeners: vec![ListenerConfig {
            address: "127.0.0.1:0".into(),
            tls: None,
            protocol: Default::default(),
            upstream_id: None,
        }],
        admin: AdminConfig {
            address: format!("127.0.0.1:{admin_port}"),
            token: "test-token".into(),
            oidc: None,
            rbac: None,
            gitops: None,
            ha: None,
            saml: None,
            scim: None,
            license: None,
            persist: None,
            cors_origins: vec![],
        },
        tenants: vec![],
        routes: vec![Route {
            id: "echo".into(),
            uri: "/echo".into(),
            methods: vec!["GET".into()],
            hosts: vec![],
            upstream_id: "echo".into(),
            plugins: vec![],
            priority: 0,
timeout: None,
        tenant: None,
        }],
        upstreams: vec![Upstream {
            id: "echo".into(),
            nodes: vec![UpstreamNode {
                host: "127.0.0.1".into(),
                port: 9,
                weight: 1,
            }],
            scheme: Default::default(),
            lb: Default::default(),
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

async fn spawn_admin() -> SocketAddr {
    let addr = bind_ephemeral().await;
    let cfg = sample_config(addr.port());
    let table = RoutingTable::build(&cfg).unwrap();
    let state = AppState::from_gateway(table, &cfg, None);
    tokio::spawn(async move {
        pulsegw_admin::serve_admin(AdminApp::new(state, None), addr, AdminSurface::Full)
            .await
            .unwrap();
    });
    tokio::time::sleep(Duration::from_millis(80)).await;
    addr
}

async fn request(
    method: &str,
    url: &str,
    token: &str,
    body: Option<&str>,
    if_match: Option<&str>,
) -> (u16, String, Option<String>) {
    let client = reqwest::Client::new();
    let mut builder = match method {
        "GET" => client.get(url),
        "POST" => client.post(url),
        "PUT" => client.put(url),
        "DELETE" => client.delete(url),
        _ => panic!("bad method"),
    };
    builder = builder.header("Authorization", format!("Bearer {token}"));
    if let Some(v) = if_match {
        builder = builder.header("If-Match", v);
    }
    if let Some(body) = body {
        builder = builder
            .header("Content-Type", "application/json")
            .body(body.to_string());
    }
    let res = builder.send().await.unwrap();
    let status = res.status().as_u16();
    let version = res
        .headers()
        .get("x-pulsegw-config-version")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let text = res.text().await.unwrap();
    (status, text, version)
}

#[tokio::test]
async fn bootstrap_version_and_mutation_bumps() {
    let addr = spawn_admin().await;
    let base = format!("http://{addr}");

    let (status, body, _) =
        request("GET", &format!("{base}/admin/config"), "test-token", None, None).await;
    assert_eq!(status, 200, "{body}");
    let status_json: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(status_json["version"], 1);
    assert_eq!(status_json["backend"], "memory");

    let route = serde_json::json!({
        "id": "r2",
        "uri": "/r2",
        "methods": ["GET"],
        "hosts": [],
        "upstream_id": "echo",
        "plugins": [],
        "priority": 1,
        "timeout": null
    });
    let (status, body, ver) = request(
        "POST",
        &format!("{base}/admin/routes"),
        "test-token",
        Some(&route.to_string()),
        None,
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(ver.as_deref(), Some("2"));

    let (status, body, _) = request(
        "GET",
        &format!("{base}/admin/config/versions"),
        "test-token",
        None,
        None,
    )
    .await;
    assert_eq!(status, 200, "{body}");
    let list: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(list["current"], 2);
    assert!(list["items"].as_array().unwrap().len() >= 2);
}

#[tokio::test]
async fn if_match_rejects_stale() {
    let addr = spawn_admin().await;
    let base = format!("http://{addr}");

    let route = serde_json::json!({
        "id": "stale",
        "uri": "/stale",
        "methods": ["GET"],
        "hosts": [],
        "upstream_id": "echo",
        "plugins": [],
        "priority": 1,
        "timeout": null
    });
    let (status, body, _) = request(
        "POST",
        &format!("{base}/admin/routes"),
        "test-token",
        Some(&route.to_string()),
        Some("1"),
    )
    .await;
    // boot is v1; If-Match:1 should succeed and become v2
    assert_eq!(status, 200, "{body}");

    let (status, body, _) = request(
        "POST",
        &format!("{base}/admin/routes"),
        "test-token",
        Some(&route.to_string()),
        Some("1"),
    )
    .await;
    assert_eq!(status, 409, "{body}");
    assert!(body.contains("stale_version"));
}

#[tokio::test]
async fn rollback_restores_prior_snapshot() {
    let addr = spawn_admin().await;
    let base = format!("http://{addr}");

    let route = serde_json::json!({
        "id": "temp",
        "uri": "/temp",
        "methods": ["GET"],
        "hosts": [],
        "upstream_id": "echo",
        "plugins": [],
        "priority": 9,
        "timeout": null
    });
    let (status, body, _) = request(
        "POST",
        &format!("{base}/admin/routes"),
        "test-token",
        Some(&route.to_string()),
        None,
    )
    .await;
    assert_eq!(status, 200, "{body}");

    let (status, body, ver) = request(
        "POST",
        &format!("{base}/admin/config/versions/1/rollback"),
        "test-token",
        None,
        None,
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(ver.as_deref(), Some("3"));

    let (status, body, _) =
        request("GET", &format!("{base}/admin/routes"), "test-token", None, None).await;
    assert_eq!(status, 200, "{body}");
    let routes: Vec<serde_json::Value> = serde_json::from_str(&body).unwrap();
    assert!(routes.iter().all(|r| r["id"] != "temp"));
}
