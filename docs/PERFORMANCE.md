# PulseGW — Performans iş listesi

Bu doküman, localhost yük testlerinden çıkan bulgulara göre **ne zaman** performans işi açılacağını, **nasıl** ölçüleceğini ve **hangi** iyileştirmelerin yapılacağını tanımlar.

İlgili: [`BENCHMARKS.md`](./BENCHMARKS.md) · bench config: [`configs/gateway.bench.yaml`](../configs/gateway.bench.yaml)

---

## 1. Mevcut baseline (2026-03)

Ortam: macOS laptop, release binary, keep-alive HTTP/1.1 echo upstream (`127.0.0.1:9000`), `gateway.bench.yaml` (plugin yok, config watch kapalı).

| Senaryo | RPS | HTTP 200 | p50 | p99 |
|---------|-----|----------|-----|-----|
| Gateway `oha -z 30s -c 50` | ~54k | %100 | ~0.86 ms | ~2.2 ms |
| Direct echo `oha -z 10s -c 50` | ~146k | %100 | ~0.25 ms | ~2.1 ms |
| Gateway warm-up `c=50` | ~59k | %100 | ~0.79 ms | ~2.0 ms |

**Yorum:** Plugin’siz proxy, laptop’ta ~50–60k RPS ve p99 ~2 ms ile Faz 1–2 hedefiyle uyumlu (`p99 overhead` ≈ birkaç yüz µs–1 ms bandı). **Acil performans sprint’i gerekmiyor.**

### Yanlış ölçüm tuzakları (öğrenilenler)

| Hata | Belirti | Doğru yaklaşım |
|------|---------|----------------|
| Örnek config’te rate-limit açık | Binlerce **429**, oha “success %100” | `gateway.bench.yaml` veya rate-limit `enabled: false` |
| Python `BaseHTTP` (HTTP/1.0) echo | Port tükenmesi, **502**, `os error 49` | Keep-alive’li hızlı echo (hyper / benzeri) |
| Aynı makinede `c=200+` | **502**, `No buffer space` (os 55), process düşmesi | `c=50–100` veya ayrı load generator host |
| Logging + auth + rate-limit hep açık | “Gateway yavaş” sanısı | Önce çıplak proxy, sonra plugin matrisini ayrı ölç |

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
- [ ] `BENCHMARKS.md` içinde bench config + “rate-limit kapalı / keep-alive echo” notunu resmi reçete yapmak
- [ ] Opsiyonel: repo içi küçük `bins/pulsegw-echo` veya `make bench-echo` (geçici `/tmp` binary yerine)
- [ ] Bench sonuçlarını release / PR’a yapıştırılabilir kısa şablon (RPS, p50/p99, status dağılımı, commit SHA, makine)

### P1 — Yüksek concurrency kararlılığı

Gözlem: `oha -z 30s -c 200` gateway üzerinden çok sayıda **502** üretti; direct echo aynı concurrency’de daha dayanıklıydı. Sonrasında macOS `os error 55` ile stack düştü.

- [ ] 502’leri ayır: upstream connect fail vs timeout vs circuit open vs proxy bug
- [ ] Client keep-alive / upstream pool (`pool_max_idle_per_host` vb.) davranışını yük altında doğrula
- [ ] Circuit breaker’ın bench’te yanlış “open” kalıp kalmadığını kontrol et (veya bench config’te CB’yi bilinçli kapat)
- [ ] Linux VM / ayrı generator host ile aynı senaryoyu tekrarla (macOS ephemeral port / buffer limitini ele)
- [ ] Kabul: hedef concurrency’de **%99.9+ HTTP 200** (veya bilinen limit + backpressure 503), connection reset ≈ 0

### P1 — Plugin maliyet matrisi

Her satır için aynı `oha` reçetesi (`-z 30s -c 50`), yalnız ilgili plugin açık:

| Senaryo | Beklenen | Not |
|---------|----------|-----|
| plugins: [] | baseline | `gateway.bench.yaml` |
| logging | RPS ↓, p99 ↑ | I/O / format maliyeti |
| cors | küçük overhead | |
| rate-limit (yüksek eşik) | RPS ≈ baseline | Limit tavanı değil, plugin maliyeti |
| rate-limit (düşük eşik) | çoğunluk 429 | Davranış doğrulama, throughput değil |
| api-key-auth | orta | |
| jwt-auth (HS256 / RS256) | daha yüksek | |
| WASM / Lua (varsa) | ayrı satır | |

- [ ] Tabloyu doldur ve `docs/PERFORMANCE.md` §1 altına “plugin matrix” ekle
- [ ] Hot path’te gereksiz clone/alloc gösteren yerleri matrix sonrası düzelt

### P2 — Pool, backpressure, observability

- [ ] Upstream idle pool boyutunu (ve gerekirse config’ten) yük profiline göre ayarla / dokümante et
- [ ] Aşırı yükte anlamlı durum kodu (503 + Retry-After) vs bağlantı kopması
- [ ] Bench sırasında `/admin/metrics` scrape: RPS, upstream latency, circuit open, error counter
- [ ] Sustained soak: 10–15 dk `c=50`, RSS / FD sızıntısı yok

### P2 — Karşılaştırma ve iletişim

- [ ] Aynı makinede direct upstream vs gateway overhead’ini release notunda tek cümleyle belirt
- [ ] “Yüksek performans” iddiasını yalnızca ölçülen senaryoya bağla (HTTP/1.1, plugin’siz, localhost, c=50)

### P3 — Protokol / TLS / çok instance

- [ ] TLS listener bench (terminasyon maliyeti)
- [ ] HTTP/2 / gRPC senaryosu
- [ ] 2+ gateway replica + LB (yatay ölçek doğrulama)
- [ ] CPU flamegraph; gereksiz work’ü kaldır

---

## 5. Tekrarlanabilir reçete (adil throughput)

```bash
# 1) Keep-alive echo (örnek: hyper tabanlı küçük binary) → 127.0.0.1:9000
#    GET /health → 200, diğer path’ler → 200 kısa body

# 2) Gateway
cargo build --release -p pulsegw
./target/release/pulsegw \
  --config configs/gateway.bench.yaml \
  --config-watch-secs 0

# 3) Warm-up + ölçüm
oha -z 5s  -c 50 http://127.0.0.1:8080/echo/hello
oha -z 30s -c 50 --latency-correction http://127.0.0.1:8080/echo/hello

# 4) Upstream baseline (overhead için)
oha -z 10s -c 50 --latency-correction http://127.0.0.1:9000/echo/hello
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
