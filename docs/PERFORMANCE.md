# PulseGW — Performans iş listesi

Bu doküman, localhost yük testlerinden çıkan bulgulara göre **ne zaman** performans işi açılacağını, **nasıl** ölçüleceğini ve **hangi** iyileştirmelerin yapılacağını tanımlar.

İlgili: [`BENCHMARKS.md`](./BENCHMARKS.md) · bench config: [`configs/gateway.bench.yaml`](../configs/gateway.bench.yaml)

---

## 1. Mevcut baseline (2026-03 / güncelleme 2026-12)

Ortam: macOS laptop, release binary, `pulsegw-echo` keep-alive (`127.0.0.1:9000`), `gateway.bench.yaml` (plugin / HC / CB yok, config watch kapalı).

| Senaryo | RPS | HTTP 200 | p50 | p99 |
|---------|-----|----------|-----|-----|
| Gateway `oha -z 30s -c 50` (eski) | ~54k | %100 | ~0.86 ms | ~2.2 ms |
| Gateway `oha -z 5s -c 50` (2026-12) | ~49k | %100 | ~0.84 ms | ~3.2 ms |
| Gateway `oha -z 10s -c 200` (2026-12, HC kapalı) | ~55k | %100 | ~3.2 ms | ~10 ms |
| Direct echo `oha -z 10s -c 50` | ~146k | %100 | ~0.25 ms | ~2.1 ms |

**Yorum:** Plugin’siz proxy, laptop’ta ~50–60k RPS ve `c=50` p99 ~2–3 ms ile Faz 1–2 hedefiyle uyumlu. `c=200` artık peer black-hole üretmiyor; kısa burst’te görülen 502’ler `upstream connect error` (OS ephemeral port). Kapasite iddiası için ayrı load host şart.

### Plugin cost matrix (2026-12)

Ortam: Apple M2, release, `pulsegw-echo`, `oha -z 15s -c 50 --latency-correction`, tek plugin açık. CPU karşılaştırması için `RUST_LOG=error` (logging satırı hariç: `info`). Reçete: `make bench-plugins` → [`scripts/bench-plugin-matrix.sh`](../scripts/bench-plugin-matrix.sh).

| Senaryo | RPS | p50 | p99 | vs baseline_end |
|---------|-----|-----|-----|-----------------|
| baseline (ilk) | ~58.6k | 0.80 ms | 1.85 ms | −9% (ısınma) |
| cors | ~59.1k | 0.78 ms | 2.08 ms | ≈ noise |
| rate-limit (1e6 rps eşik) | ~64.4k | 0.74 ms | 1.53 ms | ≈ baseline |
| api-key-auth | ~64.7k | 0.74 ms | 1.56 ms | ≈ baseline |
| jwt-auth HS256 | ~61.9k | 0.77 ms | 1.59 ms | ≈ −4% |
| **logging** (`RUST_LOG=info`) | **~41.6k** | **1.16 ms** | **2.17 ms** | **≈ −36% RPS** |
| baseline_end (kontrol) | ~64.7k | 0.74 ms | 1.51 ms | referans |

**Yorum:** CORS / yüksek eşikli rate-limit / api-key / HS256 JWT bu laptop’ta ölçüm gürültüsü içinde (~±10% sıra/ısınma). Asıl maliyet **logging plugin + info log I/O**. Prod’da request log’u sampling veya `debug` seviyesine çekmek throughput’u korur. WASM/Lua bu koşuda ölçülmedi.


### Sustained soak (2026-12)

`make bench-soak` / `scripts/bench-soak.sh`, Apple M2, `gateway.bench.yaml`, `c=50`, `RUST_LOG=error`.

| Koşu | Süre | RPS | HTTP 200 | upstream_errors | circuit_open | RSS | FD |
|------|------|-----|----------|-----------------|--------------|-----|-----|
| smoke | ~90s | ~57.4k | %100 (5.16M) | 0 → 0 | 0 → 0 | 31→73 MB (ısınma sonrası düz) | ~67→56 |

**Yorum:** Metrics scrape çalışıyor; error/circuit sayaçları flat. RSS ilk saniyelerde allocator ısınmasıyla yükselip plateau oluyor — sızıntı belirtisi yok. Tam kapasite kanıtı için `SOAK_Z=10m` (veya 15m) aynı script.


### TLS / HTTP/2 bench (2026-12)

`make bench-tls` → `configs/gateway.bench.tls.yaml` (`:8443` TLS → cleartext echo). Self-signed certs in `certs/bench/` (gitignored).

| Senaryo | RPS | p50 | p99 | HTTP 200 |
|---------|-----|-----|-----|----------|
| HTTPS/1.1 (TLS terminate) | ~60.0k | 0.79 ms | 1.73 ms | %100 |
| HTTPS/2 (`oha --http2`) | ~57.2k | 0.83 ms | 1.69 ms | %100 |
| Cleartext reference | ~57–65k | ~0.7–0.8 ms | ~1.5–2 ms | %100 |

**Yorum:** Bu laptop’ta TLS terminasyon maliyeti ölçüm gürültüsü içinde. Fix: client H2 (ALPN) → cleartext `http://` upstream artık zorunlu HTTP/1.1 (`UserUnsupportedVersion` 502 giderildi); gRPC/`preserve_grpc` h2c istisnası.


### vs Apache APISIX local smoke (2026-12)

`make bench-vs-apisix` — host PulseGW + Docker APISIX 3.11 (`apache/apisix:3.11.0-debian` standalone YAML) → same `pulsegw-echo`. Apple M2, `oha -z 15s -c 50 --latency-correction`, `RUST_LOG=error`.

| Senaryo | RPS | p50 | p99 | HTTP 200 |
|---------|-----|-----|-----|----------|
| Direct echo (host) | ~136.8k | 0.24 ms | 2.66 ms | %100 |
| PulseGW host `:8080` | ~53.9k | 0.84 ms | 2.22 ms | %100 |
| APISIX Docker → host echo | ~16.5k | 2.64 ms | 9.08 ms | %100 |
| APISIX Docker → nginx (same docker net) | ~22.9k | 1.42 ms | 11.3 ms | %100 |

**Fair Docker (ikisi de container, aynı network + nginx echo):** `make bench-vs-apisix-docker`

| Senaryo | RPS | p50 | p99 | HTTP 200 |
|---------|-----|-----|-----|----------|
| Direct nginx (Docker publish `:9000`) | ~37.4k | 1.24 ms | 2.80 ms | %100 |
| PulseGW Docker `:8080` | ~26.8k | 1.63 ms | 5.84 ms | %100 |
| APISIX Docker `:9080` | ~21.3k | 1.69 ms | 11.9 ms | %100 |

**Yorum:** Host-vs-Docker uçurumu abartılıydı. Aynı Docker network’te PulseGW hâlâ önde (~%25 RPS), fark çok daha küçük; p99 da PulseGW’de daha iyi. macOS Docker Desktop port-publish tavanı herkese uygulanıyor — Linux bare-metal iddiası değil.


### Horizontal scale smoke (2026-12)

`make bench-replicas` — 2× PulseGW (`:8081`/`:8082`) + `pulsegw-echo lb` on `:8080`, shared echo upstream, one laptop.

| Senaryo | RPS | p50 | p99 | HTTP 200 |
|---------|-----|-----|-----|----------|
| replica r1 alone | ~59.0k | 0.80 ms | 1.69 ms | %100 |
| replica r2 alone | ~60.6k | 0.79 ms | 1.62 ms | %100 |
| LB → r1+r2 | ~42.5k | 1.09 ms | 3.10 ms | %100 |

**Yorum:** Tek makinede LB RPS **2× olmaz** (paylaşılan CPU + ekstra hop + tek echo). Doğrulanan: her iki replica sağlıklı 200 döner; yatay ölçek kapasitesi için ayrı host’larda replica + gerçek LB gerekir.

### Profiling

See [Profiling](./src/profiling.md) (`samply record` on release binary, `RUST_LOG=error`). Flamegraph CI’da koşmaz.

### Yanlış ölçüm tuzakları (öğrenilenler)

| Hata | Belirti | Doğru yaklaşım |
|------|---------|----------------|
| Örnek config’te rate-limit açık | Binlerce **429**, oha “success %100” | `gateway.bench.yaml` veya rate-limit `enabled: false` |
| Python `BaseHTTP` (HTTP/1.0) echo | Port tükenmesi, **502**, `os error 49` | Keep-alive’li hızlı echo (hyper / benzeri) |
| Aynı makinede `c=200+` | **502**, `No buffer space` (os 55), process düşmesi | `c=50–100` veya ayrı load generator host |
| Logging + auth + rate-limit hep açık | “Gateway yavaş” sanısı | Önce çıplak proxy, sonra `make bench-plugins` |
| Matrix’i `RUST_LOG=info` ile koşmak | Sıra etkisi, ters sonuçlar | CPU için `error`; logging satırını ayrı `info` |

---

## 2. İlkeler

1. **Hot path’e remote I/O / lock ekleme** (Enterprise backlog ile aynı).
2. Performans iddiası = **tekrarlanabilir bench + metrik**, pazarlama cümlesi değil.
3. Önce **doğru ölç**, sonra optimize et; regressyon için CI smoke yeterli, kapasite için ayrı job.
4. Prod varsayılanı (auth, rate-limit, logging) ile “max RPS” benchmark’ını karıştırma.

---

## 3. Öncelik matrisi

| Öncelik | Konu | Ne zaman |
|---------|------|----------|
| **P0** | Adil bench harness’i dokümante + tekrarlanabilir | Şimdi (bu doküman + bench config) |
| **P1** | Yüksek concurrency’de 502 kök neden analizi | Tek instance’da 100k+ RPS / sert SLA iddiası veya prod’da benzer 502 |
| **P1** | Plugin maliyet matrisi (logging, rate-limit, JWT, CORS, WASM/Lua) | Plugin’li route’lar prod’a çıkmadan |
| **P2** | Upstream connection pool ayarları / backpressure | P1 502 analizi pool’a işaret ederse |
| **P2** | Ayrı load host + multi-core soak (5–15 dk) | Release notuna “throughput” yazılacaksa |
| **P3** | HTTP/2, TLS, gRPC bench senaryoları | O protokoller prod trafiğinin çoğunluğuysa |
| **P3** | Flamegraph / `perf` / Instruments hot path | P1 sonrası net CPU bottleneck görülürse |

---

## 4. Yapılacak işler (checklist)

### P0 — Ölçüm altyapısı

- [x] Plugin’siz bench config: `configs/gateway.bench.yaml`
- [x] Keep-alive echo ile localhost baseline kaydı (bu doküman §1)
- [x] `BENCHMARKS.md` içinde bench config + “rate-limit kapalı / keep-alive echo” resmi reçete
- [x] Repo içi `bins/pulsegw-echo` + `make bench-echo` / `make bench-gateway`
- [x] Bench sonuç şablonu (`BENCHMARKS.md` → Result template)
- [x] CI `bench-smoke` Python echo → `pulsegw-echo` (keep-alive)

### P1 — Yüksek concurrency kararlılığı

Gözlem: `oha -z 30s -c 200` gateway üzerinden çok sayıda **502** üretti; direct echo aynı concurrency’de daha dayanıklıydı. Sonrasında macOS `os error 55` ile stack düştü.

- [x] 502 gövde/log ayrımı: `upstream connect error` / `upstream timeout` (504) / `all upstream circuits open` / `no healthy upstream peers` / `upstream invalid target`
- [x] Kök neden (macOS `c=200`): önce `upstream connect error` (ephemeral port / `os error 49`), ardından eski davranışta 3 passive failure → peer unhealthy → kaskad `no healthy upstream peers`
- [x] Düzeltme: request/TCP path’te `mark_failure` yalnızca `health_check` tanımlıysa; bench config’te HC/CB yok
- [ ] Client keep-alive / upstream pool (`pool_max_idle_per_host=64`) davranışını ayrı generator host’ta doğrula
- [x] Bench config’te circuit breaker yok (`gateway.bench.yaml`)
- [ ] Linux VM / ayrı generator host ile aynı senaryoyu tekrarla (macOS ephemeral port / buffer limitini ele)
- [ ] Kabul: hedef concurrency’de **%99.9+ HTTP 200** (veya bilinen limit + backpressure 503), connection reset ≈ 0

**Not:** Aynı makinede `c=200` hâlâ OS port limitine çarpabilir; bu durumda 502 gövdesi artık `upstream connect error` olmalı (peer black-hole değil). Kapasite iddiası için ayrı load host şart.

### P1 — Plugin maliyet matrisi

Ölçüm: `make bench-plugins` (`scripts/bench-plugin-matrix.sh`). Sonuçlar §1 “Plugin cost matrix”.

- [x] Tablo dolduruldu (baseline, cors, rate-limit yüksek, api-key, jwt HS256, logging)
- [x] Hot path: route match öncesi `path`/`method`/`host` `String` alloc kaldırıldı (`server.rs`)
- [ ] rate-limit düşük eşik (429 davranışı) — throughput değil, smoke
- [ ] jwt RS256 / JWKS ve WASM/Lua satırları
- [x] Logging `sample_rate` (0.0–1.0, deterministik 1-in-N); katalog + docs

### P2 — Pool, backpressure, observability

- [x] Upstream idle pool: `PULSEGW_POOL_MAX_IDLE_PER_HOST` (default 64), `PULSEGW_POOL_IDLE_TIMEOUT_SECS` (default 90)
- [x] Aşırı yükte 503 + `Retry-After`: no healthy peers / circuits open; local overload connect (`os error 49/55` vb.) → `upstream overloaded`
- [x] Bench sırasında `/admin/metrics` scrape: `make bench-soak` / `scripts/bench-soak.sh` (requests, upstream_errors, circuit_open + RSS/FD)
- [x] Sustained soak reçetesi: `make bench-soak` (`SOAK_Z=10m`, `c=50`); smoke için `SOAK_Z=90s`

### P2 — Karşılaştırma ve iletişim

- [x] Overhead cümlesi: localhost plugin’siz `c=50`’de gateway ~50–65k RPS / p99 ~1–2 ms; direct echo ~146k RPS — iddia yalnızca bu senaryoya bağlı
- [x] “Yüksek performans” = ölçülen senaryo (HTTP/1.1, plugin’siz, `pulsegw-echo`, localhost, `c=50`); `c=200` laptop OS limiti ürün kapasitesi değildir

### P3 — Protokol / TLS / çok instance

- [x] TLS listener bench: `make bench-tls` / `configs/gateway.bench.tls.yaml` (§1 tablo)
- [x] HTTP/2 client → cleartext upstream: version downgrade fix + bench satırı; tam gRPC upstream bench ayrı (h2 end-to-end)
- [x] 2+ gateway replica + LB smoke: `make bench-replicas` (`pulsegw-echo lb`)
- [x] CPU profiling reçetesi: `docs/src/profiling.md` (`samply`); CI flamegraph yok

---

## 5. Tekrarlanabilir reçete (adil throughput)

```bash
# 1) Keep-alive echo → 127.0.0.1:9000
make bench-echo

# 2) Gateway (ayrı terminal)
make bench-gateway

# 3) Warm-up + ölçüm
oha -z 5s  -c 50 http://127.0.0.1:8080/echo/hello
oha -z 30s -c 50 --latency-correction http://127.0.0.1:8080/echo/hello

# 4) Upstream baseline (overhead için)
make bench-direct
# veya: oha -z 10s -c 50 --latency-correction http://127.0.0.1:9000/echo/hello
```

**Raporla:** commit SHA, OS/CPU, oha sürümü, RPS, p50/p99, status code dağılımı, hata satırları (`os error 49/55` varsa geçersiz say).

CI’deki kısa `oha` smoke kapasite iddiası değildir; sadece regressyon / ayakta kalma kontrolüdür.

---

## 6. Bilinçli olarak şimdi yapılmayanlar

- Genel “her şeyi hızlandır” refaktörü
- Hot path’e telemetri/remote policy ekleyerek latency’yi bozmak
- macOS laptop `c=200` sonucunu ürün limiti ilan etmek
- Enterprise P0 (RBAC, audit, secrets…) işlerini perf sprint’ine ertelemek — **ürün engeli şu an performans değil**

---

## 7. Kabul kriterleri (özet)

| Seviye | Kriter |
|--------|--------|
| Baseline koruma | Plugin’siz localhost `c=50`: p99 gateway overhead makul (hedef ~1–2 ms bandı); success ≈ %100 200 |
| Yüksek yük | Belirlenen concurrency’de 502/reset kök nedeni anlaşılmış ve düzeltilmiş veya limit dokümante |
| Plugin | Matrix ölçülmüş; pahalı plugin’ler dokümante / opsiyonel |
| Regressyon | CI smoke 200’lerde %100 success (mevcut) |

Bu checklist tamamlanmadan “X RPS’e dayanır” iddiası release notuna yazılmamalı.
