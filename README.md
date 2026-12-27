# Bot trading Bybit (Rust) — paket awal untuk Claude Code

Kerangka bot spot untuk Bybit global dengan Rust, dashboard web, dan lab riset ML/AI agent.
Mode bawaan **demo**; live trading ditolak kecuali Anda sendiri menyalakannya.
Ini bukan nasihat keuangan, dan tidak ada strategi yang dijamin untung.

## Mulai dalam 5 langkah

1. Pasang dependensi di `docs/DEPENDENCIES.md`, lalu jalankan `scripts/check-deps.sh`
   (atau `scripts/check-deps.ps1` di Windows).
2. Ekstrak folder ini, buka terminal di dalamnya, lalu: `git init && git add . && git commit -m "kerangka awal"`.
3. Cek kerangka: `cargo test`, `cargo test -p bot-engine`, lalu `cd research && uv sync && uv run pytest`.
4. Salin konfigurasi: `cp config/bot.example.toml config/bot.toml` dan `cp .env.example .env`.
   Isi kunci **demo** di `.env` sendiri; jangan tempel ke chat.
5. Jalankan `claude` di folder ini dan tempel prompt "Mulai" dari `docs/PROMPTS.md`.

## Isi

| Path | Isi |
| --- | --- |
| `AGENTS.md` | Aturan proyek yang dibaca agen otomatis |
| `docs/ARCHITECTURE.md` | Arsitektur, pilihan stack, aturan risiko |
| `docs/BUILD_PLAN.md` | Fase 0–5 dengan syarat lulus |
| `docs/PROMPTS.md` | Prompt siap tempel untuk tiap fase |
| `docs/DEPENDENCIES.md` | Apa yang dipasang di Windows, macOS, Linux, dan cara mengeceknya |
| `crates/bot-core` | Konfigurasi, RiskGuard, indikator, backtest sederhana (teruji) |
| `crates/bot-engine` | Engine NautilusTrader + adapter Bybit (mode demo) |
| `crates/bot-web` | Server axum 0.8.9: autentikasi sesi, CSRF, CSP, rate limit login, loopback host check, kill switch atomik, UI statis HTML/JS |
| `crates/bot-agent` | Agen riset Rig + Claude yang hanya bisa menjalankan backtest |
| `research/` | Lab Python: unduh lilin Bybit, fitur v2, walk-forward ber-embargo, Optuna, holdout terkunci 20%, ekspor ONNX + `.meta.json` |
| `.claude/settings.json` | Izin Claude Code: tes boleh jalan, `.env` tidak boleh dibaca |

## Dashboard web (`bot-web`)

Backend axum (`crates/bot-web/src/lib.rs`, `auth.rs`, `state_file.rs`) saat ini menyajikan UI statis
HTML/CSS/JS offline-safe (`crates/bot-web/static/*`) tanpa CDN; kompilasi frontend Leptos WASM belum
dijalankan karena toolchain belum terpasang. Fitur keamanan yang aktif:

- **Autentikasi fail-closed & sesi:** kredensial diverifikasi dengan SHA-256 + perbandingan
  konstan-waktu (`subtle::ConstantTimeEq`); sesi in-memory TTL 12 jam (maks 64 sesi) memakai cookie
  `bybit_bot_session` dengan atribut `HttpOnly; SameSite=Strict` (ditambah `; Secure` bila diaktifkan).
- **CSRF per sesi & pembatasan request:** endpoint mutasi (`POST /api/kill`, `POST /api/logout`)
  wajib `Content-Type: application/json` dan header `x-csrf-token` valid; batas body 8 KiB, timeout 15 dtk.
- **Rate limiter login & header keamanan:** maks 5 login gagal per 15 menit (`429` + `Retry-After`),
  CSP ketat (`default-src 'none'; script-src 'self'; style-src 'self'; ...; frame-ancestors 'none'`),
  `X-Frame-Options: DENY`, `X-Content-Type-Options: nosniff`, `Referrer-Policy: no-referrer`, dan
  `Cache-Control: no-store` untuk respons dinamis (`no-cache` untuk `/static/*`).
- **Anti DNS rebinding:** `with_loopback_host_check` menolak header `Host`/URI authority yang kosong,
  ganda, tidak valid, atau selain `localhost`, `127.0.0.1`, atau `[::1]` dengan `403` saat bind loopback
  tanpa cookie `Secure`.
- **Kill switch lintas proses:** `POST /api/kill` meminta `{"confirm":true}` dan mengunci file state
  memakai `lock_state_file_with_timeout` (5 dtk); bila kunci sibuk mengembalikan `503`.

### Kontrak endpoint

| Endpoint | Autentikasi | Ringkasan perilaku |
| --- | --- | --- |
| `GET /api/health` | Publik | `200` `{"ok": true}` |
| `GET /login`, `GET /static/*` | Publik | Halaman login dan aset statis tertanam |
| `POST /api/login` | Publik | `200` + `Set-Cookie` + `csrf_token`; `400`/`401`/`415`/`429`/`500` |
| `GET /` | Sesi | `303` redirect ke `/login` bila belum login; HTML dashboard bila sudah login |
| `GET /api/status` | Sesi | `mode`, `symbol`, `timeframe`, `live_trading` (`401` bila belum login) |
| `GET /api/state` | Sesi | Info sesi/CSRF, ringkasan risiko/strategi, status & isi `risk_state`, `db_connected: false` (`401`) |
| `POST /api/kill` | Sesi + CSRF | Aktifkan `killed = true` atomik (`400`/`401`/`403`/`409`/`415`/`422`/`500`/`503`) |
| `POST /api/logout` | Sesi + CSRF | Hapus sesi dan cookie (`Max-Age=0`) (`401`/`403`/`415`) |

Header `Host`/URI authority yang kosong, ganda, tidak valid, atau non-loopback ditolak `403` pada semua
rute saat `with_loopback_host_check` aktif.

### Variabel lingkungan (`bot-web`)

| Variabel | Bawaan | Perilaku |
| --- | --- | --- |
| `WEB_USERNAME` | `admin` | Nama pengguna login; tidak boleh kosong setelah trim |
| `WEB_PASSWORD` | *(wajib)* | Kata sandi login; wajib diisi dan minimal 8 karakter |
| `WEB_ADDR` | `127.0.0.1:8080` | Alamat bind `host:port`; non-loopback ditolak bila `WEB_ALLOW_NON_LOOPBACK` bukan `true` |
| `WEB_ALLOW_NON_LOOPBACK` | `false` | Hanya `true`/`false`; izinkan bind selain loopback bila `true` |
| `WEB_COOKIE_SECURE` | `false` | Hanya `true`/`false`; tambahkan atribut cookie `Secure`. **Wajib `true`** saat bind non-loopback |

Untuk akses non-loopback, wajib set `WEB_COOKIE_SECURE=true` dan jalankan `bot-web` di belakang
terminator TLS (reverse proxy HTTPS) karena server sendiri hanya mendengarkan HTTP.

## Status hukum

Bybit global tidak diawasi OJK, dan Infobank (23 Jun 2026) melaporkan Bybit Fintech Limited masuk
daftar Satgas PASTI. Per 27 Des 2026, pemilik mengonfirmasi akun Bybit global miliknya sudah lolos
KYC; ketersediaan umum tetap bergantung kebijakan Bybit.
