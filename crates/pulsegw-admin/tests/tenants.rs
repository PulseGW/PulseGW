use std::net::SocketAddr;
use std::time::Duration;

use pulsegw_admin::{AdminApp, AdminSurface};
use pulsegw_core::{
    AdminConfig, AppState, GatewayConfig, ListenerConfig, Route, RoutingTable, Upstream,
    UpstreamNode,
};
use tokio::net::TcpListener;

async fn spawn_admin() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener);
    tokio::time::sleep(Duration::from_millis(20)).await;

    let cfg = GatewayConfig {
        listeners: vec![ListenerConfig {
            address: "127.0.0.1:0".into(),
            tls: None,
            protocol: Default::default(),
            upstream_id: None,
        }],
        admin: AdminConfig {
            address: format!("127.0.0.1:{}", addr.port()),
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
    };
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

#[tokio::test]
async fn create_tenant_and_scoped_route() {
    let addr = spawn_admin().await;
    let client = reqwest::Client::new();
    let base = format!("http://{addr}");

    let res = client
        .post(format!("{base}/admin/tenants"))
        .header("Authorization", "Bearer test-token")
        .json(&serde_json::json!({
            "id": "payments",
            "display_name": "Payments",
            "members": [{"subject": "alice@corp", "role": "operator"}]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status().as_u16(), 200, "{}", res.text().await.unwrap());

    let route = serde_json::json!({
        "id": "checkout",
        "uri": "/checkout",
        "methods": ["GET"],
        "hosts": [],
        "upstream_id": "echo",
        "plugins": [],
        "priority": 1,
        "timeout": null,
        "tenant": "payments"
    });
    let res = client
        .post(format!("{base}/admin/routes"))
        .header("Authorization", "Bearer test-token")
        .json(&route)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status().as_u16(), 200, "{}", res.text().await.unwrap());

    let res = client
        .get(format!("{base}/admin/routes?tenant=payments"))
        .header("Authorization", "Bearer test-token")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status().as_u16(), 200);
    let routes: Vec<serde_json::Value> = res.json().await.unwrap();
    assert!(routes.iter().any(|r| r["id"] == "checkout"));
    assert!(routes.iter().all(|r| r["tenant"] == "payments"));

    let res = client
        .get(format!("{base}/admin/me"))
        .header("Authorization", "Bearer test-token")
        .send()
        .await
        .unwrap();
    let me: serde_json::Value = res.json().await.unwrap();
    assert_eq!(me["role"], "superadmin");
    assert!(me["tenants"]
        .as_array()
        .unwrap()
        .iter()
        .any(|t| t == "payments"));
}
