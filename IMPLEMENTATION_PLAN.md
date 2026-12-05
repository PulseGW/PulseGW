# PulseGW — IMPLEMENTATION_PLAN

## Karar: Proxy Çekirdeği

**Seçim: `tokio` + `hyper 1.x` + `tower` (+ `axum` control plane)**

Pingora’yı elemek için kısa gerekçe:
- APISIX benzeri **dinamik plugin pipeline**, Admin API ve ileride WASM/`mlua` için Tower/trait zinciri çok daha doğal; Pingora’nın `ProxyHttp` modeli bu esnekliği kısıtlar.
- Control Plane (`axum`) ile Data Plane aynı runtime/type ekosistemini paylaşır; hot-reload (`arc-swap`) ve `matchit` entegrasyonu sürtünmesiz.
- Pingora bağlantı havuzu/HTTP2’de avantajlı olsa da Phase 1–4’te hyper + `hyper-util` client ile aynı hedefe ulaşılır; Phase 5 AI/WASM uyumu Hyper tarafında daha sağlıklı.

Edition: **2024** (workspace root `Cargo.toml`).

---

## 1. Cargo Workspace ve Klasör Yapısı

```text
PulseGW/
├── Cargo.toml                 # workspace
├── IMPLEMENTATION_PLAN.md
├── configs/
│   └── gateway.example.yaml
├── crates/
│   ├── pulsegw-core/          # domain types, AppState, Router, Upstream
│   ├── pulsegw-config/        # YAML/JSON load + validate
│   ├── pulsegw-proxy/         # hyper server, forward, LB, health, circuit
│   ├── pulsegw-admin/         # axum Admin API (control plane)
│   ├── pulsegw-plugins/       # Plugin trait + built-ins
│   └── pulsegw-metrics/       # tracing + Prometheus
└── bins/
    └── pulsegw/               # binary: proxy + admin bootstrap
```

**Crate bağımlılık yönü (acyclic):**

```mermaid
flowchart TD
  bin[pulsegw bin]
  admin[pulsegw-admin]
  proxy[pulsegw-proxy]
  plugins[pulsegw-plugins]
  metrics[pulsegw-metrics]
  config[pulsegw-config]
  core[pulsegw-core]

  bin --> admin
  bin --> proxy
  bin --> config
  admin --> core
  admin --> config
  proxy --> plugins
  proxy --> core
  proxy --> metrics
  plugins --> core
  plugins --> metrics
  config --> core
```

**Kritik bağımlılıklar (kök/workspace):** `tokio`, `hyper`, `hyper-util`, `http`, `http-body-util`, `tower`, `matchit`, `arc-swap`, `serde`, `serde_yaml`, `serde_json`, `axum`, `governor`, `tracing`, `tracing-subscriber`, `metrics` / `metrics-exporter-prometheus`, `thiserror`, `anyhow`, `uuid`, `jsonwebtoken` (JWT plugin), `reqwest` veya hyper client (health check).

---

## 2. Temel Veri Modelleri (Structs & Traits)

### 2.1 Domain (`pulsegw-core`)

```rust
pub type RouteId = String;
pub type UpstreamId = String;

pub struct Route {
    pub id: RouteId,
    pub uri: String,
    pub methods: Vec<Method>,
    pub upstream_id: UpstreamId,
    pub plugins: Vec<PluginConfig>,
    pub priority: i32,
    pub timeout: Option<TimeoutConfig>,
}

pub struct Upstream {
    pub id: UpstreamId,
    pub nodes: Vec<UpstreamNode>,
    pub scheme: Scheme,
    pub lb: LbAlgorithm,
    pub health_check: Option<HealthCheckConfig>,
    pub circuit_breaker: Option<CircuitBreakerConfig>,
}

pub struct GatewayConfig {
    pub listeners: Vec<ListenerConfig>,
    pub admin: AdminConfig,
    pub routes: Vec<Route>,
    pub upstreams: Vec<Upstream>,
}
```

### 2.2 Runtime Router (lock-free okuma)

```rust
pub struct RoutingTable {
    pub matcher: matchit::Router<RouteId>,
    pub routes: HashMap<RouteId, Arc<Route>>,
    pub upstreams: HashMap<UpstreamId, Arc<UpstreamRuntime>>,
}

pub struct AppState {
    pub table: Arc<ArcSwap<RoutingTable>>,
}
```

Hot-reload kuralı: **okuma yolu asla `Mutex`/`RwLock` tutmaz.** Admin update → yeni `RoutingTable` kur → `table.store(Arc::new(new))`. Inflight istekler eski `Arc` snapshot’ında kalır.

### 2.3 Plugin Trait (`pulsegw-plugins`)

```rust
#[async_trait]
pub trait Plugin: Send + Sync {
    fn name(&self) -> &str;

    async fn on_request(
        &self,
        ctx: &mut ProxyContext,
        req: &mut Request<Body>,
    ) -> Result<PluginAction, PluginError>;

    async fn on_response(
        &self,
        ctx: &mut ProxyContext,
        res: &mut Response<Body>,
    ) -> Result<(), PluginError>;
}

pub enum PluginAction {
    Continue,
    ShortCircuit(Response<Body>),
}
```

---

## 3. Veri Akışı (Request Lifecycle)

1. Accept + parse (`hyper`)
2. `AppState.table.load()` → immutable snapshot
3. `matchit` ile route; method filtresi
4. Route plugin zinciri `on_request`
5. Upstream seçimi (RR / WRR + health + circuit)
6. Outbound: Host rewrite, hop-by-hop header strip, timeout
7. Response plugin zinciri + Prometheus metrics
8. Client’a yaz

Control Plane (ayrı port): bearer token ile `/admin/routes`, `/admin/upstreams` → validate → `arc_swap.store`.

---

## 4. Fazlar ve Milestone Görev Listesi

### Faz 1 — MVP Reverse Proxy + Routing
- Workspace + `pulsegw` binary
- `GatewayConfig` serde + örnek YAML
- `RoutingTable` builder (`matchit`)
- Hyper HTTP/1.1 listener; path/method match; 404
- Hyper client forward; timeout; header manipülasyonu

### Faz 2 — Admin API + Hot-Reload
- `axum` Admin CRUD
- Admin auth: static bearer token
- `arc-swap` reload; orphan upstream validate

### Faz 3 — LB + Dayanıklılık
- Round-Robin / Weighted RR
- Passive + active health checks
- Circuit breaker (Closed → Open → HalfOpen)

### Faz 4 — Plugin Pipeline
- Trait + factory registry
- Built-ins: JWT, API Key, Rate Limit, CORS, Access Log

### Faz 5 — V2 Genişletilebilirlik
- WasmPlugin / LuaPlugin adapter iskeleti
- wasmtime + Proxy-Wasm araştırma notu

---

## 5. Lock-Free / Concurrency Kuralları

- Routing okuma: yalnızca `ArcSwap::load`
- LB sayaçları: `AtomicUsize`
- Health/circuit: atomics; peer başına `Arc<PeerState>`
- Rate limit: `governor` in-memory; Redis trait interface-only
- Admin yazma: `tokio::sync::Mutex` yalnızca write path
- Body: streaming forward

---

## 6. Test ve Benchmark Stratejisi

**Birim:** router match, WRR, circuit state machine, config validate  
**Entegrasyon:** YAML boot → proxy → mock upstream; Admin CRUD → hot-reload  
**Yük:** `oha -z 30s -c 200` ve `wrk -t4 -c200 -d30s`  
**CI:** `cargo test --workspace`

Başarı kriterleri (Faz 1–2): gateway overhead p99 < ~1–2ms (aynı makine); hot-reload sırasında dropped connection = 0.

---

## 7. Proje Adı

**PulseGW** (`pulsegw` binary / `pulsegw-*` crates).

---

## 8. Enterprise fazları (Faz 6+)

Faz 1–5 tamamlandı / üretim iskeleti ayakta. Kurumsal adoption backlog’u ayrı tutulur:

→ **[ENTERPRISE_BACKLOG.md](./ENTERPRISE_BACKLOG.md)** — epic/issue kırılımı, Admin API şeması, Q1–Q4 yol haritası.

Kısa özet:

| Faz | Epic’ler | Odak |
|-----|----------|------|
| 6 | E1 RBAC · E2 Audit · E3 Config Store · E4 Secrets | Yönetişim / compliance temeli |
| 7 | E5 Tenancy · E6 Quotas · E7 GitOps approval | Self-service platform |
| 8 | E8 WAF · E9 AI FinOps · E10 HA CP | Güvenlik + AI farklılaşması |
| 9+ | E11 SAML/SCIM · E12 Compliance · E13 Air-gap/LTS | RFP / satış paketleri |
