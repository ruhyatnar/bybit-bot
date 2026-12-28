# Rencana pembangunan bertahap

Setiap fase punya syarat lulus. Jika belum lulus, jangan lanjut; perbaiki dulu.
Prompt untuk memulai tiap fase di Claude Code ada di `docs/PROMPTS.md`.

## Status saat ini (27 Des 2026)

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
  dan backend `bot-web` + UI statis HTML/CSS/JS (autentikasi sesi, CSRF, CSP, rate limit login,
  `with_loopback_host_check`, kill switch atomik dua langkah) sudah diimplementasikan. Skema migrasi sqlx
  (`migrations/`) dan crate `crates/bot-db` (sqlx 0.8.6, query runtime) sudah dibuat dan lulus tes tanpa DB.
  `docker compose up`, migrasi sqlx (`init`), dan tes DB nyata (`--ignored`) sudah
  dijalankan pada DB `bot` dan `bot_test`, dan lulus. Endpoint DB `bot-web`, sinkron state risiko, dan
  pencatatan percobaan `bot-agent` (termasuk yang ditolak) sudah diuji pada `bot_test`. Tabel `orders`/`positions` belum punya penulis dari engine,
  jadi halaman posisi/PnL/log trade kosong sampai fase berikutnya. Notifikasi Telegram (`bot-notify`),
  metrik Prometheus engine, dan dashboard Grafana sudah dibuat (commit `cc19f8f`), tetapi belum
  diverifikasi dengan engine berjalan atau bot Telegram nyata. Frontend Leptos WASM dan grafik histori
  belum dimulai.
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
- [x] Stop-loss terpasang untuk setiap posisi; kill switch menutup posisi.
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
- [x] `bot-web` (backend axum 0.8.9 + UI statis HTML/CSS/JS offline-safe): login fail-closed
      (`WEB_USERNAME`/`WEB_PASSWORD`), sesi in-memory TTL 12 jam, CSRF per sesi, CSP ketat, rate limiter
      login, cookie `Secure` (`WEB_COOKIE_SECURE=true` wajib untuk bind non-loopback; disarankan di
      belakang terminator TLS), `with_loopback_host_check` anti DNS rebinding, `/api/health` publik,
      `/` redirect `303` ke `/login`, `/api/status`, `/api/state`, `/api/logout`, dan `/api/kill`
      dengan konfirmasi eksplisit serta respons `503` saat state lock sibuk.
- [x] Endpoint posisi, PnL, dan log trade di `bot-web` dari PostgreSQL, `db_connected` nyata, 503 bila DB
      tidak tersedia. Terbukti: tes tanpa DB (503) dan `db_endpoints_return_items_with_real_db` pada
      `bot_test`. Catatan: engine belum menulis `orders`/`positions`, jadi data riil masih kosong.
      Keputusan PnL (27 Des 2026): `pnl_summary(pool, mode)` hanya menjumlahkan posisi pada mode aktif
      bot-web (`demo` saat ini; bind parameter), sehingga baris `backtest`/`live` tidak tercampur.
      Mode bot hanya `demo` dan `live`; CHECK skema hanya mengizinkan `demo`, `live`, `backtest`.
- [ ] Frontend Leptos (`cargo-leptos` WASM) dengan grafik TradingView Lightweight Charts yang memuat
      histori dari PostgreSQL (saat ini baru tersedia adapter offline-safe lokal tanpa CDN).
- [ ] Notifikasi Telegram (teloxide): heartbeat tiap jam, setiap order, error, kill switch. Kode selesai
      (`crates/bot-notify`, teloxide `=0.17.0`, antrean non-blocking, mati aman bila env kosong; dipakai
      engine). Tes unit memakai sink palsu. Belum diuji dengan bot Telegram nyata, dan kill switch dari
      `bot-web` belum mengirim notifikasi.
- [ ] Metrik Prometheus dari engine; satu dashboard Grafana. Kode dan infrastruktur selesai: `/metrics` di
      loopback (`BOT_METRICS_ADDR`, bawaan `127.0.0.1:9898`), Prometheus `v3.5.0` dan Grafana `12.4.0`
      (`network_mode: host`, hanya `127.0.0.1`), datasource dan dashboard "Bybit Bot Engine" terprovisi.
      Belum dicentang karena target engine masih `down` (engine belum dijalankan).
- Syarat lulus: bot jalan 4 minggu di demo tanpa campur tangan; tidak ada order ganda/yatim; semua stop
  jalan; pulih sendiri setelah restart dan putus koneksi; hasil tidak jauh dari backtest periode sama.

## Fase 3 — Lab riset ML dan AI agent (bisa paralel dengan Fase 2)

- [ ] Fitur dihitung di Rust (`bot-core`) dan ditulis ke Parquet, supaya Python dan bot live memakai rumus sama.
      Sebagian: `bot_core::features::compute_v2` (17 fitur, tes unit lulus). Belum ada penulis Parquet
      (`crates/bot-ml`) dan tes paritas terhadap Python.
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
- Syarat lulus: setiap strategi temuan kembali ke Fase 1 dan 2 (backtest + 4 minggu demo) sebelum boleh live.

## Fase 4 — Live kecil (keputusan pemilik)

- [ ] Pemilik sendiri membuat kunci live, mengisi `.env`, dan menyalakan `LIVE_TRADING_ENABLED=true`.
- [ ] Modal yang siap hilang seluruhnya; ukuran order mendekati minimum bursa; 4–8 minggu.
- Syarat lulus: perilaku sama dengan demo; selisih hasil dengan backtest bisa dijelaskan.

## Fase 5 — Naik bertahap

- [ ] Modal dinaikkan sedikit demi sedikit setelah tiap tahap stabil; kill switch tetap aktif; tinjau log mingguan.
