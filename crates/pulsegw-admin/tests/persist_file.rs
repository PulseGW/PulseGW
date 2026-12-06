use std::net::SocketAddr;
use std::time::Duration;

use pulsegw_admin::{serve_admin, AdminApp, AdminSurface};
use pulsegw_core::{
    AdminConfig, AdminPersistConfig, AdminScimConfig, AppState, GatewayConfig, ListenerConfig,
    RoutingTable,
};
use tempfile::tempdir;

async fn spawn_with_paths(persist_path: &str, scim_path: &str) -> SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener);

    let cfg = GatewayConfig {
        listeners: vec![ListenerConfig {
            address: "127.0.0.1:0".into(),
            tls: None,
            protocol: Default::default(),
            upstream_id: None,
        }],
        admin: AdminConfig {
            address: addr.to_string(),
            token: "test-token".into(),
            oidc: None,
            rbac: None,
            gitops: None,
            ha: None,
            saml: None,
            scim: Some(AdminScimConfig {
                token: "scim-secret".into(),
                base_path: "/scim/v2".into(),
                persist_path: Some(scim_path.into()),
            }),
            license: None,
            persist: Some(AdminPersistConfig {
                backend: "file".into(),
                path: Some(persist_path.into()),
                postgres_url: None,
            }),
            cors_origins: vec![],
        },
        tenants: vec![],
        routes: vec![],
        upstreams: vec![],
        consumers: vec![],
    };
    let table = RoutingTable::build(&cfg).unwrap();
    let state = AppState::from_gateway(table, &cfg, None);
    tokio::spawn(async move {
        serve_admin(AdminApp::new(state, None), addr, AdminSurface::Full)
            .await
            .unwrap();
    });
    tokio::time::sleep(Duration::from_millis(80)).await;
    addr
}

#[tokio::test]
async fn file_persist_survives_restart() {
    let dir = tempdir().unwrap();
    let persist = dir.path().join("config-versions.json");
    let scim = dir.path().join("scim.json");
    let persist_s = persist.to_str().unwrap();
    let scim_s = scim.to_str().unwrap();

    let addr = spawn_with_paths(persist_s, scim_s).await;
    let client = reqwest::Client::new();
    let base = format!("http://{addr}");

    let res = client
        .post(format!("{base}/scim/v2/Users"))
        .header("Authorization", "Bearer scim-secret")
        .json(&serde_json::json!({"userName":"bob@corp","active":true}))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 201);

    let status: serde_json::Value = client
        .get(format!("{base}/admin/config"))
        .header("Authorization", "Bearer test-token")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(status["backend"], "file");
    assert!(status["version"].as_u64().unwrap() >= 1);
    assert!(persist.exists());
    assert!(scim.exists());

    // Second process loads history + SCIM.
    let addr2 = spawn_with_paths(persist_s, scim_s).await;
    let base2 = format!("http://{addr2}");
    let status2: serde_json::Value = client
        .get(format!("{base2}/admin/config"))
        .header("Authorization", "Bearer test-token")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(status2["backend"], "file");
    assert!(status2["version"].as_u64().unwrap() >= 1);

    let users: serde_json::Value = client
        .get(format!("{base2}/scim/v2/Users"))
        .header("Authorization", "Bearer scim-secret")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(users["totalResults"], 1);
}
