# Prompt untuk Claude Code

Buka terminal di folder proyek, jalankan `claude`, lalu tempel prompt fase yang sedang dikerjakan.
Claude Code membaca `CLAUDE.md` secara otomatis. Mulai sesi baru untuk tiap fase.

## Mulai: periksa kerangka

```
Baca CLAUDE.md, docs/ARCHITECTURE.md, dan docs/BUILD_PLAN.md. Jalankan cargo test, lalu
cargo test -p bot-engine, lalu di research/ jalankan uv sync dan uv run pytest. Laporkan hasilnya
dalam bahasa Indonesia, dan sebutkan dependensi yang belum terpasang di komputer ini menurut
docs/DEPENDENCIES.md. Jangan mengubah kode dulu.
```

## Fase 1

```
Kerjakan Fase 1 di docs/BUILD_PLAN.md. Mulai dengan membaca contoh resmi strategi ema_cross dan
backtest di NautilusTrader 0.71.0 (crate nautilus-trading dan nautilus-backtest), lalu buat
rencana singkat sebelum menulis kode. Strategi wajib memakai bar 1 jam dan memanggil
bot_core::risk::RiskGuard untuk setiap entry. Tulis tes dulu. Jangan menyentuh mode live.
Berhenti dan tunjukkan hasil backtest setelah biaya saat selesai.
```

## Fase 2

```
Kerjakan butir 2A yang belum dicentang di docs/BUILD_PLAN.md, satu per satu dan berurutan mulai dari 2A.1.
Baca kode adapter nautilus-bybit yang terpasang sebelum mengubah jalur order. Tulis tes yang gagal lebih dulu,
lalu tunjukkan hasil syarat lulusnya. Uji di Bybit hanya di mode demo dan hanya setelah saya setujui. Berhenti
setelah setiap butir. Jangan menyentuh mode live atau melonggarkan batas risiko.
```

## Fase 3

```
Kerjakan Fase 3 di docs/BUILD_PLAN.md. Pindahkan perhitungan fitur ke bot-core dan tulis ke
Parquet, perluas research/train_example.py dengan walk-forward, embargo, biaya, dan Optuna dengan
batas 50 percobaan. Ekspor model ke ONNX dan muat di Rust dengan crate ort, dengan tes bahwa
prediksi Rust sama dengan Python. Agen di bot-agent hanya boleh memanggil backtest dan tidak boleh
melihat data uji akhir (batas tanggal di butir 3.1).
```

## Kapan pun ada error

```
Tes ini gagal: <tempel output>. Cari penyebabnya dulu dan jelaskan, baru perbaiki. Jangan
mematikan tes atau melemahkan aturan risiko untuk membuatnya lolos.
```
