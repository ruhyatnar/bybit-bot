# Rencana pembangunan bertahap

Setiap fase punya syarat lulus. Jika belum lulus, jangan lanjut; perbaiki dulu.
Prompt untuk memulai tiap fase di Claude Code ada di `docs/PROMPTS.md`.

## Status saat ini (27 Des 2026)

- **Fase 1:** kode selesai, semua tes hijau (bot-core 27, bot-web 2, bot-engine 42 termasuk 3 tes E2E
  penolakan order, research 4), dan backtest 2 tahun pada data nyata sudah selesai (17.519 bar BTCUSDT 1h,
  `2024-12-27` s.d. `2026-12-27`: Net PnL `-1002.60 USDT` / `-10.03%`, biaya `447.65 USDT`, 104 trade,
  win rate `19.2%`, 21 stop, max drawdown `11.89%`, kill switch aktif `2026-02-13T20:00Z`).
  `api.bybit.com` sudah bisa diakses langsung (HTTP 200, SSL valid); pada jaringan ini DNS mengembalikan
  IPv6 NAT64 (`64:ff9b::...`) yang timeout di `urllib` Python, sementara IPv4 / `curl` lancar (<1 dtk).
- **Tinjauan:** security-review AMAN. Temuan risk-judge putaran pertama sudah diperbaiki; perubahan sesudahnya
  (state restart, `bot_capital`, tes E2E) belum ditinjau ulang. Jalankan risk-judge lagi sebelum demo.
- **Fase 2:** baru persistensi state risiko ke file. DB, dashboard, Telegram, dan metrik belum dimulai;
  migrasi dan Docker menunggu persetujuan pemilik.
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
- [x] `bot_capital` opsional untuk akun bersama; baseline akun ikut disimpan agar restart tidak mereset drawdown.
- [ ] Tinjau ulang risk-judge atas perubahan setelah `c1716ec`.
- [x] Backtest 2 tahun pada data nyata (`data/BTCUSDT_1h.csv`, 17.519 bar, `2024-12-27` s.d. `2026-12-27`):
      selesai 27 Des 2026 — Net PnL `-1002.60 USDT` (`-10.03%`), biaya `447.65 USDT`, volume `447649.84 USDT`,
      104 trade (menang 20, win rate `19.2%`), 21 stop, max drawdown `11.89%`, Sharpe tahunan `-1.09`
      (Nautilus 252d `-1.80`, Profit Factor `0.74`), kill switch aktif `2026-02-13T20:00Z`.
      Strategi baseline EMA 20/50 belum profitabel pada periode ini — perlu evaluasi sebelum dipakai lama.
- Syarat lulus: semua tes hijau; backtest 2 tahun selesai dan menghasilkan laporan (return, drawdown,
  jumlah trade, win rate) setelah biaya.

## Fase 2 — Demo trading, dashboard, dan pemantauan

- [ ] `docker compose up -d` (PostgreSQL + Grafana) dan migrasi sqlx untuk tabel order, posisi, audit.
- [x] Status kill switch dan modal awal `RiskGuard` bertahan saat restart (file `state_path`, ditulis atomik).
- [ ] Salin state risiko (`start_equity`, `killed`) ke DB untuk audit dan dashboard; file tetap sumber
      utama engine (menunggu persetujuan pemilik — direktori migrasi sqlx belum dibuat dan
      database/Docker tidak dijalankan tanpa izin eksplisit).
- [ ] `bot-web`: login sederhana, halaman status, posisi, PnL, log trade, tombol kill switch dengan konfirmasi.
- [ ] Frontend Leptos (`cargo-leptos`) dengan grafik TradingView Lightweight Charts lewat JS interop.
- [ ] Notifikasi Telegram (teloxide): heartbeat tiap jam, setiap order, error, kill switch.
- [ ] Metrik Prometheus dari engine; satu dashboard Grafana.
- Syarat lulus: bot jalan 4 minggu di demo tanpa campur tangan; tidak ada order ganda/yatim; semua stop
  jalan; pulih sendiri setelah restart dan putus koneksi; hasil tidak jauh dari backtest periode sama.

## Fase 3 — Lab riset ML dan AI agent (bisa paralel dengan Fase 2)

- [ ] Fitur dihitung di Rust (`bot-core`) dan ditulis ke Parquet, supaya Python dan bot live memakai rumus sama.
- [ ] `research/train_example.py` diperluas: walk-forward dengan embargo, biaya, Optuna dengan batas percobaan,
      20% data terakhir dikunci sebagai data uji akhir.
- [ ] Model diekspor ke ONNX dan dijalankan di Rust dengan `ort`; tes bahwa prediksi Rust = Python.
- [ ] `bot-agent` memakai alat backtest NautilusTrader (bukan backtest sederhana) dan mencatat setiap
      percobaan ke PostgreSQL. Opsional: alat diekspos sebagai server MCP dengan `rmcp`.
- Syarat lulus: setiap strategi temuan kembali ke Fase 1 dan 2 (backtest + 4 minggu demo) sebelum boleh live.

## Fase 4 — Live kecil (keputusan pemilik)

- [ ] Pemilik sendiri membuat kunci live, mengisi `.env`, dan menyalakan `LIVE_TRADING_ENABLED=true`.
- [ ] Modal yang siap hilang seluruhnya; ukuran order mendekati minimum bursa; 4–8 minggu.
- Syarat lulus: perilaku sama dengan demo; selisih hasil dengan backtest bisa dijelaskan.

## Fase 5 — Naik bertahap

- [ ] Modal dinaikkan sedikit demi sedikit setelah tiap tahap stabil; kill switch tetap aktif; tinjau log mingguan.
