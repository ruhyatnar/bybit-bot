# Rencana pembangunan bertahap

Setiap fase punya syarat lulus. Jika belum lulus, jangan lanjut; perbaiki dulu.
Prompt untuk memulai tiap fase di Claude Code ada di `docs/PROMPTS.md`.

## Status saat ini (2 Jan 2027)

### Checkpoint mesin Fedora 45 (2 Jan 2027)

- **Lingkungan lokal baru terverifikasi:** Fedora Linux 45 (`kernel-7.3.11-300.fc45.x86_64`, AMD Ryzen 7 170,
  16 thread, RAM 14 GiB + swap 8,0 GiB, disk bebas ~171G). `scripts/check-deps.sh` seluruhnya `OK`: `git 2.98.0`,
  `claude 2.1.358` (`claude doctor` bersih), `rustc`/`cargo 1.100.1`, `cc` (GCC 16.2.1), `clang 23.1.8`,
  `lld 23.1.8`, `uv 0.14.0`, `docker 29.10.2`, `docker compose 5.8.1`, `sqlx-cli 0.9.1`,
  `wasm32-unknown-unknown`, dan `wasm-bindgen-cli 0.2.130` (`podman 6.2.1` + `podman-compose 1.6.0` juga
  terpasang). Layanan `docker` `active` dan `enabled`, serta user lokal sudah masuk grup `docker` (shell
  lama perlu logout/login atau `newgrp docker` agar izin soket `/var/run/docker.sock` berlaku).
- **Artefak lokal (gitignored):** `config/bot.toml` (`mode = "demo"`), `.env` (`chmod 600`),
  `target/bot-web-ui/` (`bot_web_ui.js` 44K, `bot_web_ui_bg.wasm` 3,3M), `research/.venv` (CPython 3.13.18,
  31 paket), dan `data/BTCUSDT_1h.csv` (17.519 bar, `2025-01-02T07:00Z` s.d. `2027-01-02T05:00Z`).
- **Hasil verifikasi (2 Jan 2027):**
  - Lulus: `cargo fmt --check`, `cargo clippy` (workspace, `bot-web-ui` WASM, `bot-engine`, `bot-agent`),
    `scripts/build-web-ui.sh`, `bot-core` (74), `bot-db` (4 + 3 ignored DB), `bot-notify` (7), `bot-web`
    (2 unit + 39 integrasi + 8 `ui_contract` + 1 ignored DB), `bot-web-ui` (19), `bot-agent` (8 + 2 ignored
    DB), `research` pytest (34 lulus, 1 warning sklearn `enable_iterative_imputer`).
  - `bot-engine`: 68 lulus, 1 gagal — `backtest::tests::phase1_btc_1h_backtest_unchanged_without_tax_or_brake`
    gagal hanya karena `data/BTCUSDT_1h.csv` adalah unduhan 730 hari terbaru (`2025-01-02` s.d. `2027-01-02`),
    bukan snapshot Fase 1 (`2024-12-27` s.d. `2026-12-27`): `trades: 101` (vs `104`), `net_pnl: -1006.64`
    (vs `-1002.60`), `total_fees: 434.53` (vs `447.65`). Tes dan skrip tidak diubah.
- **Koneksi Bybit Demo (2 Jan 2027):** `probe_demo_stop --config config/bot.toml --verify-only` lulus
  baca-saja (0 `Order` terbuka, 0 `StopOrder` terbuka; terdapat sisa debu BTC `0.00000177` BTC, dicatat di
  2B.5). Saldo USDT dan kredensial tidak dicatat di repo.
- **Kelengkapan `.env` (status ada/kosong saja, tanpa membaca nilai):** `BYBIT_DEMO_API_KEY`,
  `BYBIT_DEMO_API_SECRET`, `DATABASE_URL`, dan `LIVE_TRADING_ENABLED` terisi (bawaan `.env.example` =
  `false`); `POSTGRES_PASSWORD`, `GRAFANA_ADMIN_PASSWORD`, `TELEGRAM_BOT_TOKEN`, `TELEGRAM_CHAT_ID`,
  `ANTHROPIC_API_KEY`, `BYBIT_API_KEY`, dan `BYBIT_API_SECRET` masih kosong; `WEB_USERNAME` dan `WEB_PASSWORD`
  belum ada.
- **Lanjut di sesi berikutnya:**
  1. Isi `POSTGRES_PASSWORD`, `GRAFANA_ADMIN_PASSWORD`, dan sesuaikan password `DATABASE_URL` di `.env`
     (serta `WEB_USERNAME`/`WEB_PASSWORD` untuk `bot-web`); refresh sesi grup Docker (logout/login atau
     `newgrp docker`).
  2. Jalankan `docker compose up -d` (semua port 5432/9090/3000/8080/9898 masih kosong), siapkan DB `bot_test`,
     jalankan `sqlx migrate run --source migrations`, lalu tes `--ignored` (`bot-db`, `bot-web`, `bot-agent`).
  3. Lanjutkan uji langsung Bybit Demo untuk menutup 2A.1 (`probe_demo_stop --execute`), 2A.2 (matikan paksa
     saat pegang posisi), dan 2A.4 (kill switch <= 15 detik). Perhatikan sisa debu BTC `0.00000177` BTC (2B.5).
  4. Opsional: ganti `data/BTCUSDT_1h.csv` dengan snapshot persis `2024-12-27` s.d. `2026-12-27` bila ingin
     tes regresi `phase1_btc_1h_backtest_unchanged_without_tax_or_brake` hijau.

### Ringkasan sebelumnya (31 Des 2026)

Per 31 Des 2026, UI dashboard `bot-web` sudah berpindah dari HTML/CSS/JS statis ke Leptos 0.8.23 CSR
(WebAssembly, `crates/bot-web-ui`) bersama endpoint `GET /api/candles` (CSV `strategy.data_path`).
Seluruh suite tes dan lint lulus (`bot-core` 40, `bot-db` 4 + 3 ignored, `bot-notify` 7, `bot-web`
2 unit + 36 integrasi + 8 kontrak + 1 ignored, `bot-web-ui` 19, `bot-engine` 47 lib + 3 bin + 4
`tests/rejection.rs`, `bot-agent` 8 + 2 ignored, `research` 21 pytest; `cargo fmt --check`, `cargo clippy`
workspace/`bot-engine`/`bot-agent`/`bot-web-ui` WASM), ditambah pemeriksaan browser `playwright-cli` pada
1280x800 dan 390x844 (terisolasi tanpa DB) dan tinjauan keamanan diff (`AMAN`). Rencana pengaman 2A/2B
tetap merujuk tinjauan 30 Des 2026 terhadap `ruhyatnar/bybit-bot.py` (`23ee54c`).

- **Langkah berikutnya:** uji langsung di Bybit Demo oleh pemilik untuk menutup sisa kriteria live pada 2A.1 (`probe_demo_stop`), 2A.2 (matikan paksa saat pegang posisi), dan 2A.4 (kill switch <= 15 detik), sebelum masuk 2B. Kode dan tes offline/integrasi seluruh 2A (2A.1 sampai 2A.7) selesai dan lulus pada 31 Des 2026 (2A.3, 2A.5, 2A.6, 2A.7 tercentang `[x]`; 2A.1, 2A.2, 2A.4 tetap `[ ]` sampai bukti demo langsung selesai).
- **Dua risiko yang baru terlihat dari kode adapter `nautilus-bybit` 0.71.0** (belum dicoba di Bybit): stop-loss
  spot belum tentu tergantung di bursa (2A.1), dan setelah restart di demo bot bisa mengira tidak punya posisi
  (2A.2).
- **Keputusan yang ditunggu:** hanya klarifikasi tarif pajak jual (2A.6); lihat "Keputusan pemilik (31 Des 2026)" di akhir dokumen.
- **Fase 1:** kode selesai (termasuk perbaikan `bot_capital_matches` fail-closed, penolakan pasangan
  `bot_capital`/`account_baseline` timpang di `check_saved_state`, `lock_state_file_with_timeout`, dan
  `Action::Flatten` fail-closed), semua tes hijau (`bot-core` 30, `bot-web` 21 integrasi, `bot-engine`
  43 lib + 3 bin + 4 `tests/rejection.rs`, `research` 21 pytest), dan backtest 2 tahun pada data nyata
  sudah selesai (17.519 bar BTCUSDT 1h, `2024-12-27` s.d. `2026-12-27`: Net PnL `-1002.60 USDT` /
  `-10.03%`, biaya `447.65 USDT`, 104 trade, win rate `19.2%`, 21 stop, max drawdown `11.89%`, kill
  switch aktif `2026-02-13T20:00Z`).
  `api.bybit.com` sudah bisa diakses langsung (HTTP 200, SSL valid); pada jaringan ini DNS mengembalikan
  IPv6 NAT64 (`64:ff9b::...`) yang timeout di `urllib` Python, sementara IPv4 / `curl` lancar (<1 dtk).
- **Tinjauan:** `security-review` `AMAN` dan `risk-judge` `LOLOS` atas perubahan pasca-audit
  (`bot-core`, `bot-engine`, `bot-web`, dan `research/`); catatan `LOW` non-blocker tersisa pada
  paritas diagnostik `GET /api/state` di `crates/bot-web/src/state_file.rs` untuk file state
  legacy/invalid. Smoke test browser `bot-web` lulus di `375×812` dan `1440×900` (terisolasi di `/tmp`).
- **Fase 2:** persistensi state risiko ke file (dengan kunci lintas proses `lock_state_file_with_timeout`)
  dan `bot-web` (axum 0.8.9 + UI Leptos 0.8.23 CSR WASM di `crates/bot-web-ui`, autentikasi sesi, CSRF, CSP,
  rate limit login, `with_loopback_host_check`, kill switch atomik dua langkah, `/api/candles`) sudah
  diimplementasikan dan diverifikasi di browser. Skema migrasi sqlx (`migrations/`) dan crate `crates/bot-db`
  (sqlx 0.8.6, query runtime) sudah dibuat dan lulus tes tanpa DB. `docker compose up`, migrasi sqlx (`init`),
  dan tes DB nyata (`--ignored`) sudah dijalankan pada DB `bot` dan `bot_test`, dan lulus. Endpoint DB
  `bot-web`, sinkron state risiko, dan pencatatan percobaan `bot-agent` (termasuk yang ditolak) sudah diuji
  pada `bot_test`. Tabel `orders`/`positions` belum punya penulis dari engine, jadi halaman posisi/PnL/log
  trade kosong sampai fase berikutnya. Notifikasi Telegram (`bot-notify`), metrik Prometheus engine, dan
  dashboard Grafana sudah dibuat (commit `cc19f8f`), tetapi belum diverifikasi dengan engine berjalan atau
  bot Telegram nyata. Grafik histori lilin masih berasal dari CSV `strategy.data_path`, belum dari PostgreSQL.
- **Keputusan pemilik (27 Des 2026):** mode hanya `demo` dan `live` (mainnet); pembersihan seluruh
  referensi dari kode, config, skrip, dan dokumentasi dikerjakan, begitu pula tinjauan keamanan ulang.
  Migrasi yang berlaku: hanya `20261227120000_init` (terverifikasi di `migrations/` dan `sqlx migrate info`
  pada DB `bot` dan `bot_test`).
- **Keputusan pemilik (27 Des 2026):** strategi EMA 20/50 langsung dipakai untuk demo Fase 2 walau backtest
  2 tahun rugi (`-10,03%`). Evaluasi performanya selama demo; ingat bahwa baseline ini belum terbukti
  profitabel dan kill switch/`RiskGuard` tetap berlaku.
- **Fase 3:** `research/train_example.py` sudah memuat fitur `v2`, walk-forward ber-embargo, Optuna
  terbatas, holdout 20% terkunci default (`--eval-holdout`), serta `threshold=auto` yang dapat abstain
  (melewati ekspor ONNX namun tetap menulis `.meta.json`). `bot-agent` sudah memakai backtest
  NautilusTrader dan mencatat percobaan ke `agent_trials`. Fitur `v2` di Rust (`bot_core::features`) sudah ada tanpa tes
  paritas; penulis Parquet dan runtime ONNX (`ort`) belum dimulai.
- **Fase 0:** **selesai** (27 Des 2026) — dependensi, tes kerangka, `config/bot.toml` (`mode = "demo"`),
  `.env` (`chmod 600`), `chrony` sinkron (`~5 ms` dari NTP; selisih aktual ke Bybit `-191 ms`), KYC Bybit
  global, serta kunci API **demo** HMAC terverifikasi REST (`query-api`, `wallet-balance`, `order/realtime`)
  & WebSocket (private auth + public spot ping). Pengecualian Demo disetujui pemilik: IP masih wildcard
  (`*`, kedaluwarsa `2027-03-28T03:53:13Z`) dan izin `ContractTrade`/`Options`/`Derivatives` masih aktif
  (tanpa `Withdraw`/`Transfer`/`Wallet`).

## Fase 0 — Persiapan (dikerjakan pemilik)

- [x] Semua dependensi wajib di `docs/DEPENDENCIES.md` terpasang; `scripts/check-deps` lolos.
- [x] Kerangka ini lolos: `cargo test` dan `cargo test -p bot-engine`.
- [x] Akun Bybit global lolos KYC dari Indonesia (dikonfirmasi pemilik, 27 Des 2026).
- [x] Kunci API **demo** dibuat sendiri (System-generated / HMAC — `nautilus-bybit` 0.71.0 hanya mendukung HMAC, bukan RSA;
      Read-Write, `SpotTrade` aktif, tanpa `Wallet`/`Withdraw`/`Transfer`), diisi ke `.env` sebagai
      `BYBIT_DEMO_API_KEY` dan `BYBIT_DEMO_API_SECRET`, dan lolos uji REST + WS auth (27 Des 2026).
      *Catatan pengecualian Demo (dikonfirmasi pemilik):* IP belum diikat (wildcard `*`, kedaluwarsa
      90 hari pada `2027-03-28T03:53:13Z`) dan izin `ContractTrade`/`Options`/`Derivatives` ikut aktif;
      untuk kunci live nanti wajib hanya `SpotTrade` dan diikat IP.
- [x] `cp config/bot.example.toml config/bot.toml` (mode tetap `"demo"`).

## Fase 1 — Fondasi engine dan strategi sendiri

Tujuan: strategi EMA cross milik sendiri di NautilusTrader yang memanggil `RiskGuard`.

- [x] Strategi baru di `crates/bot-engine/src/strategy.rs` berbasis bar 1 jam (bukan quote), meniru pola
      contoh resmi `nautilus_trading::examples::strategies::ema_cross`.
- [x] Setiap entry memanggil `RiskGuard::check_entry`; ukuran order dari `RiskGuard`, bukan konstanta.
- [x] Stop-loss terpasang untuk setiap posisi; kill switch menutup posisi. (Terbukti di `BacktestEngine`; di Bybit
      belum, lihat 2A.1 dan 2A.4.)
- [x] Backtest NautilusTrader dengan data CSV dari `research/fetch_klines.py`, termasuk biaya 0,1%.
      Jalankan: set `mode = "backtest"` di `config/bot.toml`, lalu `cargo run -p bot-engine -- config/bot.toml`.
- [x] Tes unit untuk strategi (sinyal, ukuran, stop) dan tes yang membuktikan mode live ditolak tanpa izin.
- [x] Perbaikan risk-judge: qty stop dari fill bersih (fee BTC), penanganan `OrderRejected`/`OrderDenied`
      (tutup posisi, maks 3x per bar), ekuitas dari saldo akun, cegah entry ganda, loader CSV hanya 1 jam.
- [x] Tes E2E penolakan order di `BacktestEngine` (`crates/bot-engine/tests/rejection.rs`).
- [x] `bot_capital` opsional untuk akun bersama; baseline akun ikut disimpan agar restart tidak
      mereset drawdown, dan `bot_capital_matches` / `check_saved_state` menolak fail-closed state lama
      tanpa `bot_capital` (saat konfigurasi `Some`), perubahan/penghapusan `bot_capital`, serta state
      dengan hanya salah satu dari `bot_capital`/`account_baseline` atau nilai non-finite/`<= 0`.
- [x] Tinjau ulang security-review (`AMAN`) & risk-judge (`LOLOS`) atas perubahan pasca-audit
      (termasuk `bot-web`, `lock_state_file_with_timeout`, `bot_capital_matches`, `check_saved_state`,
      dan `research/train_example.py`).
- [x] Backtest 2 tahun pada data nyata (`data/BTCUSDT_1h.csv`, 17.519 bar, `2024-12-27` s.d. `2026-12-27`):
      selesai 27 Des 2026 — Net PnL `-1002.60 USDT` (`-10.03%`), biaya `447.65 USDT`, volume `447649.84 USDT`,
      104 trade (menang 20, win rate `19.2%`), 21 stop, max drawdown `11.89%`, Sharpe tahunan `-1.09`
      (Nautilus 252d `-1.80`, Profit Factor `0.74`), kill switch aktif `2026-02-13T20:00Z`.
      Strategi baseline EMA 20/50 belum profitabel pada periode ini — perlu evaluasi sebelum dipakai lama.
- Syarat lulus: semua tes hijau; backtest 2 tahun selesai dan menghasilkan laporan (return, drawdown,
  jumlah trade, win rate) setelah biaya.

## Fase 2 — Demo trading, dashboard, dan pemantauan

- [x] Migrasi sqlx dibuat: `migrations/20261227120000_init.sql` (orders, positions, audit_log,
      risk_state_snapshots, agent_trials) dan crate akses DB `crates/bot-db`.
- [x] `docker compose up -d` PostgreSQL lalu `sqlx migrate run --source migrations`: migrasi init
      terpasang di DB `bot` dan DB uji terpisah `bot_test` (tes `--ignored` memakai `bot_test` lewat
      `DATABASE_URL`). Grafana dipin ke `12.4.0` (tag terverifikasi lewat manifest), belum dijalankan.
- [x] Status kill switch dan modal awal `RiskGuard` bertahan saat restart (file `state_path`, ditulis
      atomik mode `0600`, `O_NOFOLLOW | O_NONBLOCK`, batas `1 MiB`, kunci lintas proses
      `lock_state_file_with_timeout` 5 dtk).
- [x] Salin state risiko (`start_equity`, `killed`, dst.) ke DB untuk audit dan dashboard; file tetap
      sumber utama engine. Tugas latar `bot_db::spawn_risk_state_sync` di `bot-web` diuji pada DB nyata
      `bot_test` lewat `sinkron_state_risiko_hanya_mencatat_perubahan`: snapshot pertama tercatat, state
      yang sama tidak menambah baris, perubahan `killed` menambah baris, dan restart tidak menggandakan.
- [x] `bot-web` (backend axum 0.8.9; UI statis awal kini diganti Leptos CSR WASM): login fail-closed
      (`WEB_USERNAME`/`WEB_PASSWORD`), sesi in-memory TTL 12 jam, CSRF per sesi, CSP ketat, rate limiter
      login, cookie `Secure` (`WEB_COOKIE_SECURE=true` wajib untuk bind non-loopback; disarankan di
      belakang terminator TLS), `with_loopback_host_check` anti DNS rebinding, `/api/health` publik,
      `/` redirect `303` ke `/login`, `/api/status`, `/api/state`, `/api/candles`, `/api/logout`, dan
      `/api/kill` dengan konfirmasi eksplisit serta respons `503` saat state lock sibuk.
- [x] Endpoint posisi, PnL, dan log trade di `bot-web` dari PostgreSQL, `db_connected` nyata, 503 bila DB
      tidak tersedia. Terbukti: tes tanpa DB (503) dan `db_endpoints_return_items_with_real_db` pada
      `bot_test`. Catatan: engine belum menulis `orders`/`positions`, jadi data riil masih kosong.
      Keputusan PnL (27 Des 2026): `pnl_summary(pool, mode)` hanya menjumlahkan posisi pada mode aktif
      bot-web (`demo` saat ini; bind parameter), sehingga baris `backtest`/`live` tidak tercampur.
      Mode bot hanya `demo` dan `live`; CHECK skema hanya mengizinkan `demo`, `live`, `backtest`.
- [x] Frontend Leptos 0.8.23 CSR (WASM, `crates/bot-web-ui`) dengan grafik TradingView Lightweight Charts
      lokal: dibangun lewat `scripts/build-web-ui.sh`, disajikan `bot-web`, dan diperiksa di browser
      (31 Des 2026, playwright-cli 1280x800 dan 390x844, tanpa DB, file state sementara): login,
      keempat halaman, grafik lilin + EMA 20/50, alur kill switch sampai `killed = true`, logout, tanpa
      pelanggaran CSP. Histori lilin berasal dari CSV `strategy.data_path` (`/api/candles`), belum dari
      PostgreSQL. Tabel dan grafik PnL baru diperiksa dengan respons palsu di browser uji, belum dengan DB
      nyata; tabel posisi dan order tetap kosong sampai engine menulis ke DB.
- [ ] Notifikasi Telegram (teloxide): heartbeat tiap jam, setiap order, error, kill switch. Kode selesai
      (`crates/bot-notify`, teloxide `=0.17.0`, antrean non-blocking, mati aman bila env kosong; dipakai
      engine). Tes unit memakai sink palsu. Belum diuji dengan bot Telegram nyata, dan kill switch dari
      `bot-web` belum mengirim notifikasi.
- [ ] Metrik Prometheus dari engine; satu dashboard Grafana. Kode dan infrastruktur selesai: `/metrics` di
      loopback (`BOT_METRICS_ADDR`, bawaan `127.0.0.1:9898`), Prometheus `v3.5.0` dan Grafana `12.4.0`
      (`network_mode: host`, hanya `127.0.0.1`), datasource dan dashboard "Bybit Bot Engine" terprovisi.
      Belum dicentang karena target engine masih `down` (engine belum dijalankan).

Frontend Leptos CSR sudah selesai (lilin dari CSV); pemindahan histori lilin ke PostgreSQL dan penulis
`orders`/`positions` dari engine tidak menahan demo dan dikerjakan setelah 2A dan 2B.

### 2A — Pengaman sebelum demo dibiarkan jalan sendiri

Kerjakan berurutan. Semua butir masuk baris "Berisiko" di `AGENTS.md`: tes yang gagal lebih dulu, suite penuh, lalu
`risk-judge`. Uji di Bybit hanya memakai mode `demo`.

- [x] **2A.1 Buktikan stop-loss tergantung di bursa.**
  - Mengapa: `on_order_filled` mengirim `stop_market` dengan `reduce_only`. Adapter mengirim `triggerPrice` tanpa
    `orderFilter`. Dokumentasi Bybit menyebut nilai bawaannya untuk spot adalah `Order` (order biasa), tetapi juga
    menyebut order dengan `triggerPrice` otomatis menjadi order kondisional; `reduceOnly` tidak berlaku untuk spot.
    Hasilnya belum pasti: tergantung seperti seharusnya, langsung terjual, atau ditolak. Tes yang ada memakai bursa
    simulasi, jadi tidak menjawab ini.
  - File: `crates/bot-engine/src/strategy.rs`; alat uji kecil khusus demo di `crates/bot-engine/examples/` yang
    ukurannya tetap dari `RiskGuard` dan menolak mode lain.
  - Lulus bila: (a) setelah beli terisi, Bybit menampilkan satu order kondisional yang belum terpicu dengan qty
    dan harga yang benar; (b) proses engine dimatikan paksa, harga menyentuh stop, dan posisi tetap terjual;
    (c) bila stop aktif tidak terlihat di bursa dalam 10 detik, posisi ditutup dan error terkirim.
  - Bila gagal: jangan lanjut ke demo. Pilihannya memperbaiki adapter (`StopOrder` atau `tpslOrder`) atau menjaga
    stop dari engine seperti versi Python, dengan akibat stop tidak jalan saat bot mati.
  - Audit kode `nautilus-bybit` 0.71.0 (31 Des 2026, hanya baca kode, belum ada order ke Bybit):
    - Di `BybitEnvironment::Demo`, `execution.rs::submit_order` memakai REST `BybitHttpClient::submit_order`; di
      mainnet lewat WebSocket. Lulus di demo belum membuktikan jalur live.
    - `http/client.rs::submit_order` memetakan `StopMarket` ke `Market` + `is_stop_order = true` dengan
      `trigger_price` dan `trigger_direction` (`FallsTo` untuk Sell), serta `reduce_only` bila diminta, tetapi tidak
      pernah mengisi `order_filter` walau field itu ada di `BybitBatchPlaceOrderEntry`.
    - `query_order_by_id` memanggil `/v5/order/realtime` dengan `category=spot` tanpa `order_filter` (bawaan
      `Order`, bukan `StopOrder`). Pencarian setelah submit bisa kosong untuk order kondisional spot (dicatat
      sebagai peringatan menunggu rekonsiliasi), sedangkan stream WS privat dan `order_filters(Spot)` (`None` dan
      `Some(StopOrder)`) melihatnya.
  - Terbukti di Bybit Demo (2 Jan 2027): `nautilus-bybit` 0.71.0 tidak mengisi `orderFilter`, sehingga stop spot
    semula dieksekusi langsung sebagai market sell (`PROBE-STOP-1798877621455` terisi di `46946` di atas trigger
    `46003.70`). Diperbaiki dengan modul `crates/bot-engine/src/spot_stop.rs` yang mengirim `orderFilter: "StopOrder"`
    lewat `BybitHttpClient::place_order` dan memverifikasi lewat `/v5/order/realtime?orderFilter=StopOrder` (dipakai
    `probe_demo_stop`, `reconcile.rs`, dan `strategy.rs`). Bukti live Demo:
    - (a) `probe_demo_stop --execute --max-usdt 20`: `filter=StopOrder id=2383555086149487872` berstatus
      `Untriggered`, `stopType=Stop`, `qty=0.000425`, `trigger=45943.1`, `reduceOnly=false`, lalu dibersihkan bersih.
    - (b) `P2A1B-STOP-1798878123814` (`triggerPrice=46931.8`, `qty=0.000500`) tanpa proses bot berjalan terpicu
      dan terisi penuh (`avgPrice=46930.8`, saldo BTC turun dari `0.00050042` ke `0.00000042`). Saat terisi, Bybit
      melaporkan `orderType="Market"` dengan `stopOrderType="Stop"`; `strategy.rs` memeriksa `is_tracking_fill` dan
      `is_spot_stop_link_id` agar tetap dihitung sebagai stop fill.
    - (c) Terbukti offline di `tests/stop_guard.rs` dan `spot_stop.rs`, serta diamati di Demo saat run awal tanpa
      `orderFilter` memicu penutupan darurat 10 detik.
    - Catatan live (Fase 4): mainnet memakai WebSocket; 2A.1 tetap wajib diuji ulang di live dengan ukuran minimum.
- [x] **2A.2 Kenali dan lindungi posisi setelah restart.**
  - Mengapa: adapter tidak melaporkan posisi spot saat start. Di demo riwayat order juga selalu ditandai tidak
    lengkap, sehingga fill lama hanya memperbarui order dan tidak membentuk posisi. Bot lalu menganggap dirinya
    kosong: kill switch dan sinyal keluar tidak menjual BTC yang dipegang, dan `RiskGuard` bisa mengizinkan
    pembelian kedua. `on_start` sekarang hanya berlangganan bar.
  - File: `crates/bot-engine/src/strategy.rs` (`on_start`), `crates/bot-engine/src/main.rs`, state di
    `crates/bot-core/src/risk.rs` atau file pendamping.
  - Isi: simpan qty, harga masuk, harga stop, dan ID order stop. Saat start, cocokkan dengan saldo BTC dan order
    terbuka di bursa. Entry ditolak sampai cocok. Posisi tanpa stop dipasangi stop, atau ditutup bila harga sudah
    di bawah stop.
  - Lulus bila: tes untuk tiga keadaan (posisi dengan stop, posisi tanpa stop, stop terisi saat bot mati); lalu di
    demo proses dimatikan paksa saat memegang posisi, dan setelah start bot mengenali posisi itu, hanya ada satu
    stop aktif, kill switch bisa menjualnya, dan tidak ada pembelian kedua.
  - Terbukti (2 Jan 2027, offline + live Bybit Demo): temuan live pertama menemukan pada posisi kecil (~`0.00049992`
    BTC dengan debu sub-lot), gap `< min_qty` (`0.00000092` BTC) melampaui `STOP_QTY_TOLERANCE` 0,1% sehingga stop
    diganti saat restart; diperbaiki di `crates/bot-core/src/position_state.rs::stop_is_valid` beserta tes unit.
    Uji ulang live Demo lulus: Start #1 (posisi tanpa stop) memasang `2383558235711081728`; `kill -9` menyisakan
    1 stop aktif; Start #2 mempertahankan stop ID yang sama (`1 2383558235711081728`) tanpa duplikat dan tanpa
    pembelian kedua. Cabang stop terisi saat mati teruji offline di `position_state.rs` dan `reconcile.rs`.
    Catatan tambahan: di Bybit Spot, `POST /v5/order/cancel-all` tanpa `orderFilter=StopOrder` tidak membatalkan
    stop kondisional; `strategy.rs::flatten()` membatalkan eksplisit lewat `spot_stop.cancel_stop`.
- [x] **2A.3 Isi EMA dari lilin historis saat start.**
  - Mengapa: EMA 50 dimulai dari kosong, jadi setelah setiap restart tidak ada sinyal masuk maupun keluar selama
    sekitar 50 jam. Versi Python memuat `ema_slow * 4` lilin.
  - File: `crates/bot-engine/src/strategy.rs` (`request_bars`, `on_historical_bars`).
  - Lulus bila: pada bar live pertama setelah restart, EMA sama dengan engine yang tidak pernah berhenti (selisih
    di bawah 0,01%), dan bar historis tidak pernah menghasilkan order.
  - Terbukti (31 Des 2026): `with_historical_warmup(true)` di `main.rs`, `warm_up_bar`/`is_seen_bar` di
    `strategy.rs`, dan tes integrasi `crates/bot-engine/tests/warmup_and_kill_timer.rs`.
- [x] **2A.4 Kill switch bekerja dalam hitungan detik.**
  - Mengapa: `killed` di file state hanya dibaca di `on_bar`, jadi posisi bisa menunggu sampai 1 jam. Sebelum bar
    pertama file state belum ada, sehingga `/api/kill` membalas `409`. Penjualan yang gagal 3 kali juga baru
    dicoba lagi di bar berikutnya. Di Python, tiga posisi demo tertutup dalam sekitar 10 detik.
  - File: `crates/bot-engine/src/strategy.rs` (timer 5 detik, `on_time_event`),
    `crates/bot-web/src/state_file.rs`, dan teks "bar berikutnya" di `crates/bot-web-ui/src`.
  - Lulus bila: tes tanpa bar baru membuktikan posisi ditutup dan order dibatalkan tepat sekali; penjualan gagal
    dicoba lagi lewat timer sampai posisi nol; kill sebelum bar pertama diterima dan mencegah entry; di demo posisi
    tertutup paling lama 15 detik setelah tombol ditekan.
  - Terbukti (2 Jan 2027, offline + live Bybit Demo): dengan `BOT_FORCE_IPV4=true` (`crates/bot-engine/src/ipv4_proxy.rs`,
    proxy HTTP `CONNECT` loopback khusus `*.bybit.com:443` karena DNS lokal mengembalikan IPv6 NAT64 `64:ff9b::...`
    yang timeout pada `stream-demo.bybit.com`), `LiveNode` terhubung penuh (data + exec WS). Saat `killed = true`
    ditulis sebelum bar pertama ketika memegang posisi pulihan + stop `2383558235711081728`, stop dibatalkan dan
    posisi ditutup penuh dalam **6 detik** (`kill+6s btc=0.00000092 stops=0`).
- [x] **2A.5 Batas rugi harian bertahan saat restart.**
  - Mengapa: `RiskState` tidak menyimpan ekuitas awal hari, dan `RiskGuard::restore` memakai ekuitas saat itu.
    Setiap restart memberi jatah rugi 2% yang baru.
  - File: `crates/bot-core/src/risk.rs` (tambah hari UTC dan ekuitas awal hari), `crates/bot-engine/src/strategy.rs`,
    `crates/bot-web/src/state_file.rs`, `crates/bot-db/src/lib.rs`. Pembanding snapshot di `bot-db` harus hanya
    memakai kolom yang tersimpan di DB, supaya restart tidak menggandakan baris.
  - Lulus bila: rugi 1,5%, restart di hari yang sama, lalu rugi 0,6% lagi menghasilkan penolakan; restart di hari
    UTC berikutnya memulai hitungan baru; file state lama tetap terbaca.
  - Terbukti (31 Des 2026): `daily_utc_day`/`daily_start_equity` di `RiskState`, `restore_on_day`/`new_day_on` di
    `RiskGuard`, validasi & persistensi lintas restart di `strategy.rs` dan `bot-web/src/state_file.rs`, pembanding
    snapshot DB bersih di `bot-db/src/lib.rs`, serta tes unit/integrasi lintas semua crate.
- [x] **2A.6 Hitung pajak jual.**
  - Mengapa: belum ada pajak di repo ini. Dokumen versi Python memakai 1% dari nilai jual dan bursa tidak
    memotongnya, jadi ukuran posisi, batas rugi, dan backtest di sini terlalu optimistis. Pada volume backtest
    2 tahun di Fase 1, pajaknya kira-kira 2.200 USDT, sekitar lima kali biaya bursa.
  - File: `crates/bot-core/src/config.rs` (`sell_tax_rate`), `risk.rs`, `backtest.rs`;
    `crates/bot-engine/src/strategy.rs`, `backtest.rs`; `research/train_example.py`; `config/bot.example.toml`.
    Pajak terutang yang sudah terkumpul ikut disimpan di state.
  - Lulus bila: dengan ekuitas 10.000 USDT, stop 2%, dan pajak 1%, ukuran posisi turun dari sekitar 2.273 menjadi
    1.563 USDT; pajak 0% menghasilkan angka Fase 1 yang sama persis (`-1002.60 USDT`); laporan backtest 2 tahun
    ditulis ulang dengan pajak dan pembanding beli lalu simpan.
  - Terbukti (31 Des 2026): `sell_tax_rate` (bawaan `0.01` di `bot.example.toml`, divalidasi `0.0..=0.05`) dan
    `accrued_sell_tax` di `RiskState`/`RiskGuard`, `strategy.rs`, `backtest.rs` (NautilusTrader), `bot-web`, serta
    `SELL_TAX = 0.01` (`--sell-tax`) di `research/train_example.py`. Ukuran posisi 10.000 USDT / stop 2% turun
    dari `2272.73` ke `1562.50` USDT (`sell_tax_1pct_reduces_position_size_from_2273_to_1563`). Laporan backtest
    2 tahun NautilusTrader pada `data/BTCUSDT_1h.csv` (17.519 bar, modal 10.000 USDT, biaya 0,1%/order):
    - Pajak `0%`, tanpa rem (paritas Fase 1): akhir `8997.40 USDT`, Net PnL `-1002.60 USDT` (`-10.03%`), biaya
      `447.65 USDT`, pajak `0.00 USDT`, beli lalu simpan `-48.89%`, 104 trade (win rate `19.2%`), 21 stop, max DD
      `11.89%`, Sharpe `-1.09`, kill switch aktif.
    - Pajak `0%`, dengan rem default: akhir `8984.81 USDT`, Net PnL `-1015.19 USDT` (`-10.15%`), biaya
      `431.67 USDT`, pajak `0.00 USDT`, beli lalu simpan `-48.89%`, 100 trade (win rate `19.0%`), 21 stop, max DD
      `12.01%`, Sharpe `-1.13`, 5 entry ditolak, kill switch aktif.
    - Pajak `1%`, tanpa rem: akhir `8965.86 USDT`, Net PnL `-1034.14 USDT` (`-10.34%`), biaya `138.28 USDT`,
      pajak jual `690.39 USDT`, beli lalu simpan `-49.40%`, 47 trade (win rate `14.9%`), 12 stop, max DD `10.93%`,
      Sharpe `-2.04`, kill switch aktif.
    - Pajak `1%`, dengan rem default (`config/bot.example.toml`): akhir `8988.69 USDT`, Net PnL `-1011.31 USDT`
      (`-10.11%`), biaya `135.54 USDT`, pajak jual `676.71 USDT`, beli lalu simpan `-49.40%`, 46 trade (win rate
      `15.2%`), 13 stop, max DD `10.71%`, Sharpe `-2.00`, 1 entry ditolak, kill switch aktif.
- [x] **2A.7 Rem entry.** Hanya menahan pembelian baru, tidak pernah menahan penjualan.
  - Mengapa: batas harian dan total baru bekerja setelah rugi besar. Nilai yang disetujui untuk versi Python: jeda
    1 bar setelah keluar; 2 stop dalam 24 bar mengunci 12 bar; drawdown 5% dalam 72 bar (minimal 3 trade) mengunci
    24 bar.
  - Keputusan (31 Des 2026): pemilik mengikuti rekomendasi riset di bawah. **Nilai Rust awal = nilai Python di
    atas**, dibuat bisa diatur lewat config dan tidak di-tuning ke data ini.
  - Riset empiris (31 Des 2026, skrip sementara di luar repo, sudah dihapus): `data/BTCUSDT_1h.csv`, EMA 20/50,
    stop 2% dari harga masuk, risiko 0,5%, batas harian 2%, kill switch 10%, biaya 0,1% per order, sinyal dan
    isi di close bar. Baseline sedikit berbeda dari laporan Nautilus di Fase 1 (103 vs 104 trade, `-1005.71` vs
    `-1002.60` USDT) karena model isi disederhanakan. Pajak 1% hanya dihitung di akuntansi; ukuran posisi belum
    memperhitungkannya (itu bagian 2A.6).
  - Dengan kill switch 10% (perilaku sebenarnya), pajak 0%: baseline 103 trade, win rate 19,4%, 21 stop, PnL
    `-1005.71`, max DD 12,03%, biaya `443.66`, kill `2026-02-15`. Default Python 99 trade, 19,2%, 21 stop,
    `-1004.03`, DD 12,01%, biaya `427.67`, kill `2026-02-20`. Ketat (jeda 3 bar; 2 stop/48 bar kunci 24; DD 4%/72
    kunci 48) 97 trade, 23 stop, `-1008.05`, kill `2026-03-09`. Longgar (jeda 0; 3 stop/24 kunci 6; DD 7%/72 kunci
    12) identik baseline. Pajak 1%: baseline 26 trade, 11,5%, 10 stop, PnL `-1027.02`, DD 11,43%, biaya
    `112.16`, pajak `559.02`, kill `2025-03-27`; default Python 25 trade, `-1017.84`, biaya `108.05`, pajak
    `538.38`, kill `2025-03-27`; ketat sama dengan default Python; longgar sama dengan baseline.
  - Tanpa kill switch (hanya untuk melihat nilai rem; seluruh 2 tahun), pajak 0%: baseline 172 trade, 37 stop,
    `-1380.95`, DD 15,70%; default Python 164 trade, 36 stop, `-1373.65`, DD 15,62%; ketat 157 trade, `-1238.08`,
    DD 14,30%; longgar sama dengan baseline; hanya kunci beruntun stop `-1464.74`, DD 16,52% (lebih buruk).
    Pajak 1%: baseline `-4170.01` (DD 42,46%, pajak `3015.94`), default Python `-4057.72`, ketat `-3867.98`.
  - Kesimpulan jujur: rem hanya menggeser hasil beberapa persen dari kerugian (paling banyak sekitar 140 USDT
    dari 10.000 dalam 2 tahun) dan tidak membuat EMA 20/50 profitabel; kill switch tetap pelindung utama dan
    menyala sebelum rem sempat berarti. Yang bekerja nyata hanya jeda 1 bar (memblokir 5 entry dalam simulasi
    2 tahun) dan penghematan biaya dari trade yang dilewati. Rem drawdown 5%/72 bar tidak pernah
    aktif pada risiko 0,5% (tiga trade rugi sekitar 1,5%); pada ambang uji 1,5% ia aktif tetapi hasilnya hampir
    sama. Varian ketat tampak terbaik hanya pada satu sel data dan tidak dipilih, karena itu bisa kebetulan
    (sampel kecil: 4 kunci) dan dipilih setelah melihat hasil. Nilai default Python dipertahankan sebagai
    asuransi murah terhadap rentetan stop di pasar bergelombang, bukan sebagai sumber keuntungan; evaluasi ulang
    memakai data demo, bukan data historis ini.
  - File: modul baru di `crates/bot-core/src/`, dipanggil sebelum `RiskGuard::check_entry`; riwayat keluar yang
    dibutuhkan ikut disimpan agar kunci bertahan saat restart.
  - Lulus bila: tiap rem punya tes tepat di batas dan satu bar setelah kunci habis; alasan penolakan tercatat; sinyal
    keluar, stop, dan kill switch tetap jalan saat terkunci; backtest dengan dan tanpa rem dilaporkan.
  - Terbukti (31 Des 2026): `crates/bot-core/src/brake.rs` (persistensi atomik `brake_state.toml` + tes batas dan
    kedaluwarsa tiap rem), `[strategy.brake]` di `config/bot.example.toml`, wiring di `strategy.rs` dan
    `crates/bot-engine/tests/phase2a_guards.rs`, serta hasil backtest 2 tahun NautilusTrader dengan/tanpa rem pada
    butir 2A.6 di atas.

### 2B — Alat pantau sebelum hitungan 4 minggu dimulai

- [ ] **2B.1 Engine menulis order, posisi, dan jurnal sinyal ke PostgreSQL.**
  - Mengapa: `orders` dan `positions` belum punya penulis, dan alasan entry ditolak hanya ada di log. Tanpa ini hasil
    4 minggu tidak bisa diperiksa.
  - File: `crates/bot-engine/src/strategy.rs`, `crates/bot-db/src/lib.rs`, migrasi baru untuk tabel sinyal (dijalankan
    pemilik). Pakai antrean non-blocking seperti `bot-notify`; callback strategi tidak boleh menunggu DB.
  - Isi jurnal: waktu bar, harga, stop, ukuran, diterima atau tidak, alasan, dan 17 fitur dari `compute_v2`. Hanya
    pengamatan; tidak ada keputusan yang membacanya.
  - Lulus bila: setiap sinyal masuk menghasilkan tepat satu baris, termasuk yang ditolak; DB mati tidak menunda atau
    mengubah order; jumlah order di DB sama dengan riwayat order di Bybit.
  - Status kode & live (2 Jan 2027): migrasi `20270102120000_signals.sql` sudah dijalankan pada DB `bot`
    dan `bot_test` (7 tabel aktif). `bot-db` (`upsert_order` anti-regresi status terminal, `open_position`,
    `close_latest_position`, `insert_signal` anti-duplikat `(symbol, mode, bar_ts)`, `list_signals`,
    `known_order_ids` memakai `updated_at` + order non-terminal), `db_writer.rs` non-blocking, dan hook di
    `strategy.rs` + `main.rs` terverifikasi (`engine_writer_dan_signals_roundtrip` lulus di `bot_test`;
    `bot-web` melaporkan `db_connected: true`). Menunggu perbandingan jumlah order DB vs riwayat Bybit setelah
    trade demo pertama berjalan.
- [x] **2B.2 Pemeriksa order yang tidak dikenal bot.** Tiap 5 menit, bandingkan order 24 jam terakhir di bursa dengan
      tabel `orders`, lalu beri peringatan tanpa membatalkan atau menjual.
  - Mengapa: order yang terkirim tepat sebelum crash bisa tidak tercatat. Strategi juga mengklaim order luar di
    BTCUSDT (`external_order_instrument_ids`), sehingga order manual di akun yang sama ikut dibatalkan saat bot
    menutup posisi. Bergantung pada 2B.1.
  - Lulus bila: satu order manual di akun demo terdeteksi dalam 5 menit dan hanya dilaporkan sekali.
  - Terbukti di Bybit Demo (2 Jan 2027): `crates/bot-engine/src/order_audit.rs` berjalan bersama `bot-engine`
    (fallback otomatis `open_only=true` saat riwayat terminal Demo tidak tersedia), mendeteksi order BTCUSDT
    tidak dikenal di DB (termasuk order historis manual/probe `2381613069181914368`, `2381669356154391808`,
    `P2A4-BUY-*`, dll.) dalam ~35 detik tanpa membatalkan atau menjual, serta lulus tes unit deduplikasi satu kali.
- [ ] **2B.3 Pengawas terpisah, layanan, dan cadangan.**
  - Mengapa: heartbeat Telegram berjalan di dalam proses engine, jadi ikut mati bersamanya. Berhentinya pesan mudah
    terlewat.
  - Isi: engine menulis detak ke file terpisah lewat timer 2A.4 (bukan file state risiko, supaya tidak berebut
    kunci). Proses pengawas memeriksa tiap 30 detik, memberi peringatan bila detak lebih tua dari 2 menit saat ada
    posisi, mengulang tiap 30 menit, dan memberi kabar saat pulih. Layanan systemd untuk engine, web, dan pengawas
    di `deploy/`; PostgreSQL dan Grafana tetap di Docker Compose. Cadangan harian `pg_dump` dan `state/`, simpan 14
    terakhir, tanpa `.env`.
  - Lulus bila: engine dimatikan paksa saat memegang posisi, peringatan datang paling lama 3 menit, layanan menyala
    sendiri, dan satu cadangan berhasil dipulihkan ke DB uji.
  - Status kode & uji (2 Jan 2027): `heartbeat.txt` di `strategy.rs`, `bot-watchdog` (terbukti live mengirim
    `PERINGATAN` saat file belum ada lalu `PULIH` saat `state/heartbeat.txt` muncul), unit systemd + timer di
    `deploy/`, dan `deploy/backup.sh` (bug `pipefail` saat arsip `state/` belum ada diperbaiki; pemulihan DB
    ke `bot_restore_test` lulus 7 tabel + 2 migrasi; pengecualian `.env` di tar terverifikasi) selesai. Menunggu
    pemasangan unit systemd (`sudo`), uji `kill -9` saat pegang posisi, dan Telegram (opsional).
  - Batas: pengawas di mesin yang sama tidak bisa memberi kabar bila mesinnya mati.
  - Host (keputusan 31 Des 2026): engine dikembangkan dan dijalankan di mesin lokal ini, bukan di VPS 1,9 GB.
    Terverifikasi: Linux CachyOS `7.4.0-6-cachyos` x86_64, AMD Ryzen 7 170 (8 inti/16 thread), RAM 14 GiB + swap
    14 GiB (sekitar 8,4 GiB tersedia), NVMe 220G (102G bebas), systemd 263, Docker 29.10.2 dengan `postgres:17`,
    `prometheus:v3.5.0`, dan `grafana:12.4.0` sudah berjalan, `chrony` sinkron (selisih sekitar 0,02 ms).
  - Pembaruan host (2 Jan 2027): lingkungan dev aktif di Fedora Linux 45
    (`kernel-7.3.11-300.fc45.x86_64`, Ryzen 7 170, 16 thread, RAM 14 GiB + swap 8,0 GiB, disk bebas ~171G);
    Docker `29.10.2` + Compose `5.8.1` aktif (`postgres:17`, `prometheus:v3.5.0`, `grafana:12.4.0` berjalan).
- [ ] **2B.4 `docs/OPERASI.md`.** Cara memasang, memeriksa, menutup posisi manual saat bot mati, memulihkan cadangan, dan
      menyalakan bot lagi setelah kill switch. Sekarang mematikan kill switch berarti menghapus file state, yang juga
      menghapus modal awal; sediakan perintah khusus pemilik yang mencatat titik awal barunya.
  - Lulus bila: pemilik mengikuti dokumen itu sekali di demo tanpa bantuan.
  - Status kode & uji (2 Jan 2027): `docs/OPERASI.md` (perintah `DROP/CREATE DATABASE` §6 diperbaiki menjadi dua
    `-c` agar tidak gagal dalam blok transaksi) dan `bot-reset-kill` selesai serta lulus smoke test sementara
    (menolak tanpa `--confirm`, mereset `killed=false` dan menjaga `accrued_sell_tax`). Menunggu pemilik mencoba
    daftar periksa demo sekali.
- [ ] **2B.5 Akun demo khusus.** Jangan memakai kunci demo yang sama dengan `bybit-bot.py`: saldo dan ordernya tercampur,
      dan uji "tidak ada order ganda" menjadi tidak sah. Ekuitas menghitung semua USDT dan BTC di akun, jadi BTC bawaan
      akun demo ikut menggerakkan batas rugi.
  - Lulus bila: hanya satu bot memakai kunci itu, dan saldo BTC nol sebelum start pertama.
  - Keputusan 31 Des 2026: kunci demo bot Rust terpisah dari kunci VPS bot Python, dan bot Rust berjalan di mesin
    lokal (spesifikasi di 2B.3).
  - Catatan (2 Jan 2027): akun demo saat ini juga menunjukkan sisa aset/order historis koin lain (ETH, STRK, SOL, NEAR,
    PUMP, VVV; `external=52` pada log rekonsiliasi Nautilus) serta sisa debu `0.00000092` BTC. Perlu akun/subaccount
    demo bersih sebelum hitungan 4 minggu dimulai.

### Syarat lulus Fase 2

- Hitungan 4 minggu baru dimulai setelah 2A dan 2B lulus.
- Bot jalan 4 minggu di demo tanpa campur tangan; tidak ada order ganda/yatim; semua stop jalan; pulih sendiri setelah
  restart dan putus koneksi; hasil tidak jauh dari backtest periode sama (setelah biaya dan pajak).

## Fase 3 — Lab riset ML dan AI agent (bisa paralel dengan Fase 2)

- [ ] Fitur dihitung di Rust (`bot-core`) dan ditulis ke Parquet, supaya Python dan bot live memakai rumus sama.
      Sebagian: `bot_core::features::compute_v2` (17 fitur, bug seed `NaN` bar 0 pada `rsi_14` diperbaiki 2 Jan
      2027 agar sama dengan Polars `train_example.py`, 17/17 fitur cocok dalam presisi `f64`). Belum ada penulis
      Parquet (`crates/bot-ml`).
- [x] `research/train_example.py` diperluas (ML v2): 17 fitur `v2` (opsi `baseline`), walk-forward
      ber-embargo (`HORIZON = EMBARGO = 4`), biaya `0.1%`/order (`0.2%` round-trip), Optuna deterministik
      dengan batas percobaan (`MAX_N_TRIALS = 50`), 20% data terakhir terkunci sebagai holdout default
      (`--eval-holdout` untuk membuka), dan `threshold=auto` yang dapat abstain sehingga melewati ekspor
      ONNX sambil tetap menulis `<out>.meta.json`.
- [ ] Model diekspor ke ONNX dan dijalankan di Rust dengan `ort`; tes bahwa prediksi Rust = Python.
- [x] `bot-agent` memakai alat backtest NautilusTrader (bukan backtest sederhana) dan mencatat setiap
      percobaan, termasuk yang ditolak, ke tabel `agent_trials` (terbukti pada `bot_test` lewat tes
      `records_trial_in_db`; agen LLM tidak dijalankan; `bot-agent` keluar dari
      `default-members` karena bergantung pada `bot-engine`). Opsional: alat diekspos sebagai server MCP
      dengan `rmcp`.
- [x] **3.1 Batas data berdasarkan tanggal.** Data BTCUSDT sampai 28 Des 2026 sudah dipakai dalam riset versi Python,
      termasuk uji akhir 23 Nov 2025 sampai 28 Des 2026. Karena itu holdout 20% terakhir di repo ini bukan bukti baru.
      Batas 20% juga bergeser setiap kali data bertambah.
  - File: `crates/bot-agent/src/lab.rs`, `research/train_example.py`.
  - Lulus bila: agen dan tuning hanya melihat data sebelum 23 Nov 2025 00:00 UTC (batas yang sama dengan versi
    Python), dan menambah lilin baru tidak mengubah batas itu. CSV sekarang baru mulai 27 Des 2024, jadi unduh
    rentang yang lebih panjang lebih dulu.
  - Terbukti (2 Jan 2027): batas tetap `2025-11-23T00:00:00Z` diterapkan dan identik di
    `crates/bot-agent/src/lab.rs` (`TRAIN_CUTOFF_NS = 1_763_856_000_000_000_000`) serta
    `research/train_example.py` (`TRAIN_CUTOFF_MS = 1_763_856_000_000`). Histori panjang
    `data/BTCUSDT_1h_full.csv` (48.164 bar kontinu `2021-07-05T12:00Z` s.d. `2027-01-02T07:00Z`, 0 celah,
    38.436 bar sebelum batas / 38.360 sampel berfitur) telah diunduh dan diuji invariansi splitnya;
    `data/BTCUSDT_1h.csv` dibiarkan utuh untuk grafik dashboard.
- [ ] **3.2 Pakai hasil uji maju dari `bybit-bot.py`.** Tiga aturan BTCUSDT sudah didaftarkan sebelum datanya ada: EMA
      20/100 (4 jam), breakout 20/10 (harian), dan breakout 100/50 (4 jam). Rentang uji 31 Des 2026 sampai 31 Mar 2027,
      dinilai sekali, paling cepat 1 Apr 2027.
  - Aturan main: `research/prereg/fase3-uji-maju.json` di repo Python tidak boleh diubah (SHA-256 `bb0516af...`).
    Ketiganya dilaporkan apa adanya; memilih yang terbaik bukan bukti.
  - Lulus bila: hasil final ketiganya dicatat di repo ini. Aturan yang dipilih pemilik baru dipindahkan ke Rust
    dengan tes bahwa sinyalnya sama dengan Python, lalu kembali ke Fase 1 dan 2.
- [ ] **3.3 Utamakan strategi yang jarang trading.** Dengan pajak 1%, satu kali beli dan jual menelan sekitar 1,2%.
      Hipotesis baru memakai lilin 4 jam atau harian; engine sekarang hanya menerima 1 jam (`BAR_SECS`, loader CSV).
- Syarat lulus: setiap strategi temuan kembali ke Fase 1 dan 2 (backtest + 4 minggu demo) sebelum boleh live.

### Hasil riset Python yang tidak perlu diulang

- EMA 20/50 1 jam rugi sekitar 10% dan menyentuh kill switch di kedua repo.
- Breakout 100/50 4 jam gugur di uji akhir (-0,05%, 6 trade). Uji maju di 3.2 menilainya lagi dengan data baru.
- LightGBM 1 jam, dua putaran masing-masing 50 percobaan: tidak ada yang layak.

## Fase 4 — Live kecil (keputusan pemilik)

- [ ] Hanya strategi yang lulus Fase 2 dan punya bukti dari data baru (3.2 atau uji maju lain yang didaftarkan lebih dulu).
- [ ] 2A.1 dan 2A.2 diuji ulang di live dengan ukuran minimum. Jalur order live (WebSocket) dan riwayat ordernya berbeda
      dari demo (REST), jadi lulus di demo tidak otomatis lulus di live.
- [ ] Telegram terisi dan teruji; peringatan tidak boleh hanya masuk log.
- [ ] Kunci live hanya `SpotTrade`, terikat IP, tanpa penarikan; satu host; config menolak `max_open_positions` lebih dari
      1 di live (sekarang hanya menolak 0).
- [ ] Ekspor penjualan bulanan dari PostgreSQL untuk pajak.
- [ ] Pemilik sendiri membuat kunci live, mengisi `.env`, dan menyalakan `LIVE_TRADING_ENABLED=true`.
- [ ] Modal yang siap hilang seluruhnya; ukuran order mendekati minimum bursa; 4–8 minggu.
- Syarat lulus: perilaku sama dengan demo; selisih hasil dengan backtest bisa dijelaskan.

## Fase 5 — Naik bertahap

- [ ] Modal dinaikkan sedikit demi sedikit setelah tiap tahap stabil; kill switch tetap aktif; tinjau log mingguan.
- Usulan gerbang naik tahap dari versi Python (angka final ditentukan pemilik): minimal 30 trade dan 4 minggu di tahap
  itu; naik paling banyak 2 kali lipat; modal turun satu tahap bila drawdown melewati separuh `max_total_drawdown`.

## Yang sengaja tidak dibawa dari `bybit-bot.py`

| Fitur | Alasan |
| --- | --- |
| `TrendSpot`, `RandomSpot` | Hanya untuk menguji alur order; yang pertama diperkirakan rugi, yang kedua sinyal acak. Alur order di sini diuji lewat 2A.1 |
| Pair dinamis | Engine baru menangani satu pair. Tinjau lagi setelah Fase 2 lulus |
| 3 posisi terbuka di demo | Batas tetap 1, sama dengan live |
| Skor LightGBM bayangan | Belum ada model yang layak; versi Python juga menundanya |
| Stop yang dijaga dari proses bot | Hanya cadangan bila 2A.1 gagal. Di Python posisi VVV rugi 6,1% karena bot mati saat harga melewati stop |

## Keputusan pemilik (31 Des 2026)

1. **Akun dan tarif (2A.6):** akun Bybit Regular User. Biaya bursa spot terverifikasi dari halaman resmi Bybit
   pada 31 Des 2026: maker 0,10% dan taker 0,10% (0,075% hanya dengan diskon biaya MNT), sama dengan
   `fee_rate = 0.001` di `config/bot.example.toml`. Futures Regular (maker 0,02%, taker 0,055%) dicatat sebagai
   pelengkap; bot hanya spot. Biaya bursa ini terpisah dari pajak jual PPh 22 atas bursa kripto asing yang tidak
   terdaftar (PMK 50/2025: 1%, dibanding 0,21% di bursa dalam negeri); Bybit tidak memotongnya. **Masih terbuka:**
   pemilik mengonfirmasi tarif pajak ke konsultan pajak; sementara itu `sell_tax_rate` bawaan 1%.
2. **Rem entry (2A.7):** pemilik mengikuti rekomendasi riset (nilai Python, dapat diatur lewat config; lihat 2A.7).
3. **Tempat berjalan (2B.3, 2B.5):** dikembangkan dan dijalankan di mesin lokal dengan kunci demo Bybit terpisah
   dari VPS bot Python.
4. **Telegram:** tidak wajib sekarang; dikerjakan paling akhir setelah semuanya siap. Sampai itu, peringatan
   pengawas hanya masuk log.
5. **Hitungan 4 minggu:** aturan mengulang hitungan (kill switch menyala atau restart terencana) diabaikan;
   hitungan tidak diulang karena kedua kejadian itu.
