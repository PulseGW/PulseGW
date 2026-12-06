use std::net::SocketAddr;
use std::time::Duration;

use pulsegw_admin::{serve_admin, AdminApp, AdminSurface};
use pulsegw_core::{
    AdminConfig, AppState, GatewayConfig, ListenerConfig, RoutingTable, Tenant, TenantAiPolicy,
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
            id: "ai".into(),
            display_name: "AI".into(),
            labels: Default::default(),
            members: vec![],
            quotas: TenantQuota::default(),
            ai_policy: TenantAiPolicy::default(),
        }],
        routes: vec![],
        upstreams: vec![],
        consumers: vec![],
    };
    let table = RoutingTable::build(&cfg).unwrap();
    let state = AppState::from_gateway(table, &cfg, None);
    // Seed usage.
    state.ai_usage.record("ai", "bob", "gpt-4o-mini", 1000, 200, 3);
    state.ai_usage.record_cache(true);
    state.ai_usage.record_cache(false);

    tokio::spawn(async move {
        serve_admin(AdminApp::new(state, None), addr, AdminSurface::Full)
            .await
            .unwrap();
    });
    tokio::time::sleep(Duration::from_millis(80)).await;
    addr
}

#[tokio::test]
async fn ai_policy_and_usage_export() {
    let addr = spawn_admin().await;
    let client = reqwest::Client::new();
    let base = format!("http://{addr}");
    let auth = |req: reqwest::RequestBuilder| req.header("Authorization", "Bearer test-token");

    let policy = TenantAiPolicy {
        allow_models: vec!["gpt-4o-mini".into()],
        deny_providers: vec![],
        daily_token_budget: Some(5_000_000),
        daily_cost_budget_cents: Some(20_000),
        redact_patterns: vec!["email".into()],
        ..Default::default()
    };
    let res = auth(client.put(format!("{base}/admin/tenants/ai/ai-policy")))
        .json(&policy)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200, "{}", res.text().await.unwrap_or_default());

    let res = auth(client.get(format!("{base}/admin/tenants/ai/ai-policy")))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let got: TenantAiPolicy = res.json().await.unwrap();
    assert_eq!(got.allow_models, vec!["gpt-4o-mini".to_string()]);
    assert_eq!(got.daily_token_budget, Some(5_000_000));

    let res = auth(client.get(format!("{base}/admin/usage/ai?tenant=ai")))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let body: serde_json::Value = res.json().await.unwrap();
    assert!(body["items"].as_array().unwrap().iter().any(|i| i["model"] == "gpt-4o-mini"));
    assert!(body["cache"]["hits"].as_u64().unwrap() >= 1);

    let res = auth(client.get(format!("{base}/admin/usage/ai/export?format=csv&tenant=ai")))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let csv = res.text().await.unwrap();
    assert!(csv.contains("day,tenant,consumer,model"));
    assert!(csv.contains("gpt-4o-mini"));
}
