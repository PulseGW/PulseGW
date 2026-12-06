use std::net::SocketAddr;
use std::time::Duration;

use pulsegw_admin::{serve_admin, AdminApp, AdminSurface};
use pulsegw_core::{
    hash_api_key, AdminConfig, AppState, GatewayConfig, ListenerConfig, RoutingTable, Tenant,
    TenantQuota,
};

async fn spawn_admin() -> SocketAddr {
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
            scim: None,
            license: None,
            persist: None,
            cors_origins: vec![],
        },
        tenants: vec![Tenant {
            id: "acme".into(),
            display_name: "Acme".into(),
            labels: Default::default(),
            members: vec![],
            quotas: TenantQuota::default(),
            ai_policy: Default::default(),
        }],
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
async fn tenant_quotas_and_consumer_key_lifecycle() {
    let addr = spawn_admin().await;
    let client = reqwest::Client::new();
    let base = format!("http://{addr}");
    let auth = |req: reqwest::RequestBuilder| req.header("Authorization", "Bearer test-token");

    let quotas = TenantQuota {
        qps: Some(50),
        concurrent: Some(10),
        monthly_requests: Some(1_000_000),
        ai_tokens_per_day: Some(500_000),
    };
    let res = auth(client.put(format!("{base}/admin/tenants/acme/quotas")))
        .json(&quotas)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let got: TenantQuota = res.json().await.unwrap();
    assert_eq!(got.qps, Some(50));

    let res = auth(client.get(format!("{base}/admin/tenants/acme/quotas")))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);

    let res = auth(client.post(format!("{base}/admin/consumers")))
        .json(&serde_json::json!({
            "username": "bob",
            "api_key": "legacy-bob",
            "labels": {},
            "tenant": "acme"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);

    let res = auth(client.post(format!("{base}/admin/consumers/bob/keys")))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 201);
    let created: serde_json::Value = res.json().await.unwrap();
    let key_id = created["key_id"].as_str().unwrap().to_string();
    let api_key = created["api_key"].as_str().unwrap().to_string();
    assert!(api_key.starts_with("pgw_"));
    assert_eq!(created["prefix"].as_str().unwrap(), &api_key[..8]);

    let res = auth(client.get(format!("{base}/admin/consumers")))
        .send()
        .await
        .unwrap();
    let consumers: Vec<serde_json::Value> = res.json().await.unwrap();
    let bob = consumers.iter().find(|c| c["username"] == "bob").unwrap();
    assert_eq!(bob["api_key"], "***");
    assert_eq!(bob["keys"][0]["id"], key_id);
    assert_eq!(bob["keys"][0]["key_hash"], "***");
    assert!(bob["keys"][0]["revoked_at"].is_null());

    // Hash matches what we would index.
    assert_eq!(hash_api_key(&api_key).len(), 64);

    let res = auth(
        client.post(format!(
            "{base}/admin/consumers/bob/keys/{key_id}/revoke"
        )),
    )
    .send()
    .await
    .unwrap();
    assert_eq!(res.status(), 200);
    let revoked: serde_json::Value = res.json().await.unwrap();
    assert!(revoked["revoked_at"].is_string());

    let res = auth(client.post(format!("{base}/admin/consumers/bob/keys")))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 201);
    let second: serde_json::Value = res.json().await.unwrap();
    let second_id = second["key_id"].as_str().unwrap();

    let res = auth(client.post(format!(
        "{base}/admin/consumers/bob/keys/{second_id}/rotate"
    )))
    .send()
    .await
    .unwrap();
    assert_eq!(res.status(), 201);
    let rotated: serde_json::Value = res.json().await.unwrap();
    assert_ne!(rotated["key_id"], second_id);
    assert!(rotated["api_key"].as_str().unwrap().starts_with("pgw_"));
}
