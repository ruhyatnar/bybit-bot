# Arsitektur

Riset (ML dan AI agent) terpisah dari jalur live. Hanya engine yang boleh mengirim order, dan
setiap order lewat manajer risiko.

```
Bybit V5 (api.bybit.com / api-demo.bybit.com)
   │  WebSocket: harga, status order      REST: lilin historis, saldo, order
   ▼
bot-engine (NautilusTrader LiveNode + adapter Bybit)
   ├─ data feed  →  strategi (Rust)  →  bot_core::risk::RiskGuard  →  manajer order
   ├─ rekonsiliasi order/posisi saat start
   └─ log (tracing), metrik (Prometheus), notifikasi (Telegram)
          │
          ▼
PostgreSQL (order, posisi, audit, hasil eksperimen)   Parquet (data historis, fitur)
          │                                                 │
          ▼                                                 ▼
bot-web (axum 0.8.9 REST + UI statis HTML/JS;     research/ (Python: Polars, LightGBM, Optuna)
         target frontend Leptos belum aktif)      bot-agent (Rig + Claude, hanya backtest)
                                                  model → ONNX (bila tidak abstain) → Rust via ort
```

## Lapisan dan pilihan

| Lapisan | Pilihan | Alasan | Alternatif |
| --- | --- | --- | --- |
| Engine + koneksi Bybit | NautilusTrader 0.71.0 (`nautilus-bybit`, `nautilus-live`) | Adapter Bybit berstatus stabil, mode Live (mainnet)/Demo, kode sama untuk backtest dan live | Klien sendiri (`reqwest` + `tokio-tungstenite`), `rs_bybit` |
| Risiko | `bot_core::risk` | Aturan risiko terpisah dari strategi, diuji unit | Modul risiko bawaan NautilusTrader sebagai lapisan kedua |
| Data riset | Parquet + Polars/DuckDB | Cepat, satu format untuk Rust dan Python | QuestDB |
| Data operasional | PostgreSQL + sqlx 0.8.6 | Andal, mudah dicadangkan | SQLite untuk awal |
| ML | Latih di Python, jalankan ONNX di Rust (`ort`) | Ekosistem ML Python jauh lebih lengkap | linfa, burn, candle |
| AI agent | Rig 0.47.2 + Claude, alat lewat MCP (`rmcp`) bila perlu | Pustaka agen Rust paling banyak dipakai, mendukung Anthropic | Panggil API model langsung |
| Web | axum 0.8.9 + UI statis HTML/CSS/JS offline-safe (hook adapter TradingView Lightweight Charts lokal); target Leptos 0.8 | Backend & proteksi keamanan di Rust; kompilasi Leptos WASM belum dijalankan karena toolchain belum terpasang | React/SvelteKit + TypeScript |
| Operasional | Docker Compose, tracing, Prometheus + Grafana, teloxide | Sederhana untuk satu VPS | systemd |

Tidak dipakai sebagai inti: **barter-rs** (untuk Bybit hanya data publik, eksekusi baru Binance dan
simulasi, README-nya menyebut bukan untuk produksi) dan **Freqtrade** (Python; tetap boleh dipakai
sebagai pembanding cepat di lab riset).

## Aturan risiko (nilai awal di `config/bot.example.toml`)

| Aturan | Nilai | Perilaku |
| --- | --- | --- |
| Risiko per trade | 0,5% | Ukuran posisi dari jarak ke stop, termasuk biaya dua sisi |
| Rugi harian | 2% | Tidak membuka posisi baru sampai hari berikutnya (UTC) |
| Rugi total | 10% | Kill switch: tutup posisi, berhenti, kirim notifikasi |
| Posisi terbuka | 1 | Sinyal baru diabaikan |
| Data basi | > 2 interval | Tidak trading |
| Biaya | 0,1% per order | Bybit spot non-VIP |

## Konfigurasi strategi (`[strategy]`)

Spot BTCUSDT, long-only, EMA cross pada bar 1 jam. Semua kunci opsional; bagian yang hilang memakai nilai
bawaan, dan nilai tak masuk akal ditolak saat konfigurasi dimuat.

| Kunci | Bawaan | Arti |
| --- | --- | --- |
| `ema_fast` / `ema_slow` | 20 / 50 | Periode EMA; `0 < ema_fast < ema_slow` |
| `stop_loss_pct` | 0.02 | Stop-loss di bawah harga masuk; `0 < nilai < 1` |
| `max_data_age_intervals` | 2 | Bar lebih tua dari ini (x interval) tidak boleh dipakai masuk; minimal 1 |
| `initial_balance` | 10000.0 | Modal awal backtest (USDT); harus > 0 |
| `data_path` | `data/BTCUSDT_1h.csv` | CSV dari `research/fetch_klines.py` (kolom `ts,open,high,low,close,volume`, ts dalam ms) |
| `state_path` | `state/risk_state.toml` | Modal awal dan status kill switch RiskGuard (demo/live), bertahan saat restart. Ditulis atomik (file sementara unik mode `0600`, cek ulang non-symlink, `sync_all`, rename, fsync direktori induk) dengan batas ukuran `1 MiB` dan penolakan symlink/FIFO (`O_NOFOLLOW \| O_NONBLOCK`). Akses tulis bersama `bot-web` diserialkan dengan kunci lintas proses `lock_state_file_with_timeout` pada `.{nama}.lock` (timeout bawaan 5 dtk, polling 25 ms, `try_lock`, `LockError::Busy`). File rusak atau tidak bisa ditulis = trading berhenti. Hapus hanya untuk sengaja mereset batas risiko. |
| `bot_capital` | *(kosong)* | Opsional (demo/live); modal bot dalam USDT agar dana pribadi di akun yang sama tidak membesar-besarkan batas risiko (`> 0` dan berhingga). Jika diisi, ekuitas yang masuk ke `RiskGuard` dibatasi ke `min(ekuitas_akun, bot_capital + (ekuitas_akun - ekuitas_bar_pertama))` (minimal 0), dan semua entry ditolak jika ekuitas awal akun < `bot_capital`. `bot_capital_matches` memaksa kecocokan eksak antara nilai tersimpan dan konfigurasi: state lama tanpa `bot_capital` (saat konfigurasi `Some`), perubahan nilai, penghapusan `bot_capital`, maupun state yang hanya memiliki salah satu dari `bot_capital`/`account_baseline` (atau `account_baseline <= 0`/non-finite) ditolak fail-closed agar drawdown historis tidak ter-reset. Tidak dipakai backtest. |

> **Perilaku `Action::Flatten`:** saat `state_write_blocked` aktif, file state gagal dimuat/korup, `bot_capital_matches` gagal, atau kill switch aktif (`killed = true` di disk/`RiskGuard` maupun kill manual), `EmaRiskLogic` mengembalikan `Action::Flatten` bila masih ada posisi terbuka (`Action::Hold` bila datar). `EmaRiskStrategy::flatten()` menghapus `pending_stop`, membatalkan seluruh order (`cancel_all_orders`), dan menutup seluruh posisi (`close_all_positions`). Selama `check_saved_state()` atau `persist()` gagal karena disk, state di disk tidak ditimpa dan `killed` bersifat monotonik.

> **Rekomendasi subaccount:** `bot_capital` adalah pengaman tambahan untuk akun bersama, tetapi deposit/penarikan dana pribadi tetap terbaca sebagai PnL bot karena PnL dihitung dari selisih ekuitas akun. Ekuitas akun pada bar pertama ikut disimpan di `state_path`, jadi restart tidak mereset drawdown. Untuk isolasi penuh, tetap disarankan memakai **subaccount Bybit khusus bot**.

## Database (`bot-db`)

Crate kecil `crates/bot-db` (sqlx 0.8.6: `runtime-tokio`, `postgres`, `migrate`, `macros`; tanpa TLS,
`time`, atau `json`) dipakai bersama oleh `bot-web` dan `bot-agent`. Semua query runtime
`sqlx::query*` dengan `.bind()` (tanpa makro `query!`, jadi build tidak butuh DB). Pool malas
(`connect_lazy`, maks 5 koneksi, timeout 3 dtk) dari env `DATABASE_URL`; URL tidak pernah di-log.
Tabel: `orders`, `positions`, `audit_log`, `risk_state_snapshots`, `agent_trials`
(`migrations/20261227120000_init.sql`, satu-satunya migrasi yang berlaku; mode hanya `demo`, `live`, dan
`backtest`). `orders`/`positions` belum punya penulis dari engine.

**Salinan state risiko** dilakukan oleh `bot-web` (`bot_db::spawn_risk_state_sync`), bukan engine:
callback strategi Nautilus bersifat sinkron, dan I/O DB async di jalur `RiskGuard`/kill switch berisiko
memblokir atau melemahkannya. Tugas latar hanya membaca file state (`RiskState::load`, tanpa menulis),
mencatat snapshot saat nilainya berubah, dan hanya me-log error bila DB gagal; file state tetap sumber
utama. Kelemahan: snapshot hanya tercatat selama `bot-web` berjalan, dengan jeda hingga satu interval.

**Risiko:** koneksi ke PostgreSQL lokal tanpa TLS; hanya boleh ke `127.0.0.1`. Pakai TLS bila DB dipindah
ke host lain.

**Batasan angka:** kolom harga, qty, dan PnL bertipe `DOUBLE PRECISION` (sejalan dengan `f64` di
`bot-core`), jadi bisa ada selisih pembulatan kecil. Angka di DB hanya untuk tampilan dan audit; pembukuan
resmi tetap dari Bybit. Bila engine kelak memakai DB untuk pembukuan, ganti ke `NUMERIC` lewat migrasi baru.

**Migrasi** (dijalankan pemilik): `docker compose up -d postgres`, lalu dengan `DATABASE_URL` dari
lingkungan: `sqlx migrate run --source migrations`
(`cargo install sqlx-cli --no-default-features --features postgres,rustls`). `bot-web`/`bot-agent`
tidak menjalankan migrasi sendiri.

**Risiko yang diterima:**
- `bot-agent` hanya butuh `ANTHROPIC_API_KEY` dan `DATABASE_URL`, tetapi prosesnya mewarisi env shell.
  Jalankan dengan `env -i` (hanya dua variabel itu) atau `unset` semua `BYBIT_*` lebih dulu.
- Audit kill switch bersifat best-effort: kegagalan menulis audit dicatat lewat `tracing::error!` dan tidak
  membatalkan kill switch; file state selalu ditulis lebih dulu.

## Dashboard web (`bot-web`)

Backend axum (`crates/bot-web/src/lib.rs`, `auth.rs`, `state_file.rs`) saat ini menyajikan HTML/CSS/JS
statis tertanam (`crates/bot-web/static/*`) dengan hook adapter offline-safe untuk bundel lokal
TradingView Lightweight Charts (tanpa CDN). Target kompilasi Leptos WASM belum aktif. Integrasi PostgreSQL sudah aktif: `db_connected` nyata, dan
`/api/positions`, `/api/pnl`, `/api/trades`, `/api/audit` membaca DB (503 bila tidak tersedia).

### Pengaman keamanan

- **Autentikasi fail-closed:** `WEB_PASSWORD` wajib diisi (minimal 8 karakter); perbandingan username
  dan password memakai SHA-256 + `subtle::ConstantTimeEq::ct_eq` tanpa short-circuit.
- **Sesi & cookie:** token sesi acak 32 byte hex in-memory, TTL 12 jam (`SESSION_TTL_SECS = 43200`),
  batas 64 sesi aktif (eviksi sesi tertua saat penuh). Cookie `bybit_bot_session` selalu membawa
  `HttpOnly; SameSite=Strict; Path=/; Max-Age=43200`, ditambah `; Secure` saat `WEB_COOKIE_SECURE=true`.
- **CSRF per sesi:** token acak 32 byte hex per sesi diverifikasi konstan-waktu lewat header
  `x-csrf-token` pada `POST /api/kill` dan `POST /api/logout`.
- **Rate limiter login:** maksimal 5 kegagalan dalam jendela 15 menit (maks 1024 kunci; fail-closed
  bila kapasitas penuh oleh bucket yang seluruhnya terkunci dan memprioritaskan eviksi bucket yang belum
  terkunci). Pelanggaran mengembalikan `429 Too Many Requests` beserta header `Retry-After`.
- **CSP & header keamanan:** `default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self' data:; connect-src 'self'; font-src 'self'; form-action 'self'; frame-ancestors 'none'; base-uri 'none'`,
  `X-Content-Type-Options: nosniff`, `X-Frame-Options: DENY`, `Referrer-Policy: no-referrer`,
  `Permissions-Policy: camera=(), microphone=(), geolocation=()`, `Cache-Control: no-store` untuk
  respons dinamis dan `no-cache` untuk `/static/*`.
- **Batas request:** ukuran body maksimal `8 KiB` dan timeout `15 dtk` (`408 Request Timeout`).
- **Loopback host check (anti DNS rebinding):** middleware `validate_loopback_host` (diaktifkan lewat
  `with_loopback_host_check(addr.ip().is_loopback() && !cookie_secure)` di `main.rs`) menolak header
  `Host`/URI authority yang kosong, ganda, tidak valid, atau selain `localhost`, `127.0.0.1`, atau
  `[::1]` (dengan port opsional valid) dengan `403`.
- **Bind non-loopback & TLS:** `validate_bind_addr` menolak alamat non-loopback kecuali
  `WEB_ALLOW_NON_LOOPBACK=true`, dan `ensure_secure_cookie_for_bind` mewajibkan `WEB_COOKIE_SECURE=true`
  saat bind non-loopback. Karena proses hanya mendengarkan HTTP, letakkan terminator TLS (reverse proxy
  HTTPS) di depannya untuk penggunaan non-loopback.

### Kontrak endpoint

| Endpoint | Autentikasi | Kode status & perilaku |
| --- | --- | --- |
| `GET /api/health` | Publik | `200` `{"ok": true}` |
| `GET /login` | Publik | `200` halaman login HTML |
| `GET /static/styles.css`, `login.js`, `dashboard.js`, `chart-adapter.js` | Publik | `200` aset statis tertanam |
| `POST /api/login` | Publik | Wajib `Content-Type: application/json` (`415`), JSON valid (`400`); `200` + `Set-Cookie` + `csrf_token`; `401` kredensial salah; `429` + `Retry-After` rate limit; `500` gagal membuat sesi |
| `GET /` | Sesi | `303 See Other` redirect ke `/login` saat belum login; `200` dashboard HTML saat sudah login |
| `GET /api/status` | Sesi | `200` `{mode, symbol, timeframe, live_trading}`; `401` tanpa sesi valid |
| `GET /api/state` | Sesi | `200` info sesi/CSRF, konfigurasi risiko & strategi, status/isi `risk_state`, `db_connected` (ping DB maks 500 dtk; gagal atau timeout = `false`); `401` tanpa sesi valid |
| `POST /api/kill` | Sesi + CSRF | Wajib `Content-Type: application/json` (`415`), `x-csrf-token` valid (`403`), `{"confirm":true}` (`400`). Set `killed = true` atomik via `lock_state_file_with_timeout` (5 dtk). Error: `401` belum login, `409` state belum ada (`Missing`), `422` non-reguler/symlink/korup (`Unsafe`/`Corrupt`), `503` kunci sibuk (`Busy`), `500` error I/O (`Io`) |
| `POST /api/logout` | Sesi + CSRF | Wajib `Content-Type: application/json` (`415`), `x-csrf-token` valid (`403`), `401` tanpa sesi valid; `200` menghapus sesi dan cookie (`Max-Age=0`) |

Seluruh rute dapat mengembalikan `403` saat header `Host`/authority kosong, ganda, tidak valid, atau
non-loopback ketika `with_loopback_host_check` aktif, serta `408` saat melewati timeout 15 dtk.

### Variabel lingkungan (`bot-web`)

| Variabel | Bawaan | Arti |
| --- | --- | --- |
| `WEB_USERNAME` | `admin` | Username operator; ditolak bila kosong setelah trim |
| `WEB_PASSWORD` | *(wajib)* | Password operator; wajib ada dan minimal 8 karakter |
| `WEB_ADDR` | `127.0.0.1:8080` | Alamat bind `host:port`; non-loopback butuh `WEB_ALLOW_NON_LOOPBACK=true` |
| `WEB_ALLOW_NON_LOOPBACK` | `false` | Boolean ketat (`true`/`false`); selain itu startup ditolak |
| `WEB_COOKIE_SECURE` | `false` | Boolean ketat (`true`/`false`); menambahkan atribut `Secure` pada cookie. Wajib `true` bila bind non-loopback |

## Pipeline ML v2 (`research/train_example.py`)

- **Set fitur:** bawaan `"v2"` (17 fitur kausal), dengan opsi `--feature-set baseline` (6 fitur).
- **Holdout terkunci:** `HOLDOUT_FRACTION = 0.2` dipotong dari data mentah *sebelum* rekayasa fitur
  (`split_raw_holdout`) agar bar holdout tidak tersentuh selama tuning/kalibrasi. Secara default holdout
  terkunci dan hanya dievaluasi bila flag `--eval-holdout` diberikan.
- **Walk-forward & Optuna:** `HORIZON = 4`, `EMBARGO = HORIZON`, biaya `FEE = 0.001`/order (`0.2%`
  round-trip), `folds = 5`, tuning Optuna deterministik (`seed = 42`, batas `n_trials` 1–50) hanya pada
  segmen in-sample 80%.
- **`threshold=auto` & abstain:** bawaan `"auto"` mengkalibrasi threshold secara kronologis ber-embargo
  dari skor OOF internal di atas probabilitas break-even pasca-biaya. Bila tidak ada kandidat memenuhi
  `min_trades`, `pnl_sum` terbaik `<= 0`, atau data internal terlalu kecil, kalibrasi melakukan abstain
  (`threshold = 1.0`, `abstained = True`). Jika seluruh fold CV abstain (`cv_all_abstained`) atau
  kalibrasi akhir abstain (`final_abstained`), ekspor file ONNX **dilewati** (`exported = false`),
  sementara metadata `<out>.meta.json` **tetap ditulis** (memuat set fitur, threshold, status abstain,
  `exported`, parameter run, `mean_auc`, `total_trades`, dan `holdout_locked`).

## Status hukum (dicatat 26 Des 2026)

Bybit global tidak diawasi OJK. Infobank (23 Jun 2026) melaporkan Bybit Fintech Limited ada di daftar
pedagang aset kripto yang kegiatannya dihentikan Satgas PASTI. Per 27 Des 2026, pemilik mengonfirmasi
akun Bybit global miliknya sudah lolos KYC; ketersediaan umum tetap bergantung kebijakan Bybit.
