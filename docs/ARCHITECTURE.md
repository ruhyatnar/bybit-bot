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
bot-web (axum REST + WebSocket) → frontend Leptos      research/ (Python: Polars, LightGBM, Optuna)
                                                        bot-agent (Rig + Claude, hanya backtest)
                                                        model → ONNX → dijalankan di Rust via ort
```

## Lapisan dan pilihan

| Lapisan | Pilihan | Alasan | Alternatif |
| --- | --- | --- | --- |
| Engine + koneksi Bybit | NautilusTrader 0.71.0 (`nautilus-bybit`, `nautilus-live`) | Adapter Bybit berstatus stabil, mode Mainnet/Demo/Testnet, kode sama untuk backtest dan live | Klien sendiri (`reqwest` + `tokio-tungstenite`), `rs_bybit` |
| Risiko | `bot_core::risk` | Aturan risiko terpisah dari strategi, diuji unit | Modul risiko bawaan NautilusTrader sebagai lapisan kedua |
| Data riset | Parquet + Polars/DuckDB | Cepat, satu format untuk Rust dan Python | QuestDB |
| Data operasional | PostgreSQL + sqlx 0.9 | Andal, mudah dicadangkan | SQLite untuk awal |
| ML | Latih di Python, jalankan ONNX di Rust (`ort`) | Ekosistem ML Python jauh lebih lengkap | linfa, burn, candle |
| AI agent | Rig 0.47.2 + Claude, alat lewat MCP (`rmcp`) bila perlu | Pustaka agen Rust paling banyak dipakai, mendukung Anthropic | Panggil API model langsung |
| Web | axum 0.8 + Leptos 0.8 + TradingView Lightweight Charts | Semua Rust, grafik tetap pustaka JS | React/SvelteKit + TypeScript |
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
| `state_path` | `state/risk_state.toml` | Modal awal dan status kill switch RiskGuard (demo/testnet/live), bertahan saat restart. File rusak atau tidak bisa ditulis = trading berhenti. Hapus hanya untuk sengaja mereset batas risiko. |
| `bot_capital` | *(kosong)* | Opsional (demo/testnet/live); modal bot dalam USDT agar dana pribadi di akun yang sama tidak membesar-besarkan batas risiko (`> 0` dan berhingga). Jika diisi, ekuitas yang masuk ke `RiskGuard` dibatasi ke `min(ekuitas_akun, bot_capital + (ekuitas_akun - ekuitas_bar_pertama))` (minimal 0), dan semua entry ditolak jika ekuitas awal akun < `bot_capital`. Tidak dipakai backtest. |

> **Rekomendasi subaccount:** `bot_capital` adalah pengaman tambahan untuk akun bersama, tetapi deposit/penarikan dana pribadi tetap terbaca sebagai PnL bot karena PnL dihitung dari selisih ekuitas akun. Ekuitas akun pada bar pertama ikut disimpan di `state_path`, jadi restart tidak mereset drawdown. Untuk isolasi penuh, tetap disarankan memakai **subaccount Bybit khusus bot**.

## Status hukum (dicatat 26 Des 2026)

Bybit global tidak diawasi OJK. Infobank (23 Jun 2026) melaporkan Bybit Fintech Limited ada di daftar
pedagang aset kripto yang kegiatannya dihentikan Satgas PASTI. Per 27 Des 2026, pemilik mengonfirmasi
akun Bybit global miliknya sudah lolos KYC; ketersediaan umum tetap bergantung kebijakan Bybit.
