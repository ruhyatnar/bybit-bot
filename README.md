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
| `CLAUDE.md` | Aturan proyek yang dibaca Claude Code otomatis |
| `docs/ARCHITECTURE.md` | Arsitektur, pilihan stack, aturan risiko |
| `docs/BUILD_PLAN.md` | Fase 0–5 dengan syarat lulus |
| `docs/PROMPTS.md` | Prompt siap tempel untuk tiap fase |
| `docs/DEPENDENCIES.md` | Apa yang dipasang di Windows, macOS, Linux, dan cara mengeceknya |
| `crates/bot-core` | Konfigurasi, RiskGuard, indikator, backtest sederhana (teruji) |
| `crates/bot-engine` | Engine NautilusTrader + adapter Bybit (mode demo) |
| `crates/bot-web` | Server axum dengan `/api/health` dan `/api/status` |
| `crates/bot-agent` | Agen riset Rig + Claude yang hanya bisa menjalankan backtest |
| `research/` | Lab Python: unduh lilin Bybit, fitur, walk-forward LightGBM, ekspor ONNX |
| `.claude/settings.json` | Izin Claude Code: tes boleh jalan, `.env` tidak boleh dibaca |

## Status hukum

Bybit global tidak diawasi OJK, dan Infobank (23 Jun 2026) melaporkan Bybit Fintech Limited masuk
daftar Satgas PASTI. Per 27 Des 2026, pemilik mengonfirmasi akun Bybit global miliknya sudah lolos
KYC; ketersediaan umum tetap bergantung kebijakan Bybit.
