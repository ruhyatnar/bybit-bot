# Panduan Operasi (`bybit-bot`)

Dokumen ini adalah panduan operasional harian untuk menjalankan `bybit-bot` di mode **demo** (dan
menjadi dasar persiapan live). Jangan pernah membaca, mencetak, atau menyimpan isi `.env` ke git.

## 1. Prasyarat & Instalasi

1. Cek dependensi mesin:
   ```bash
   bash scripts/check-deps.sh
   ```
2. Salin konfigurasi contoh lalu sesuaikan (default tetap `mode = "demo"`):
   ```bash
   cp config/bot.example.toml config/bot.toml
   cp .env.example .env && chmod 600 .env
   ```
3. Isi variabel yang diperlukan di `.env` (`BYBIT_DEMO_API_KEY`, `BYBIT_DEMO_API_SECRET`,
   `POSTGRES_PASSWORD`, `GRAFANA_ADMIN_PASSWORD`, `DATABASE_URL`, `WEB_USERNAME`, `WEB_PASSWORD`,
   serta opsional `TELEGRAM_BOT_TOKEN` & `TELEGRAM_CHAT_ID`).
4. Bangun UI WASM dan biner release:
   ```bash
   bash scripts/build-web-ui.sh
   cargo build --release -p bot-core -p bot-notify -p bot-web -p bot-engine
   ```
5. Jalankan layanan pendukung (PostgreSQL, Prometheus, Grafana — seluruhnya dibatasi ke `127.0.0.1`):
   ```bash
   docker compose up -d
   ```
6. Jalankan migrasi SQLx secara eksplisit (oleh pemilik):
   ```bash
   set -a; . ./.env; set +a
   sqlx migrate run --source migrations
   ```

> **Catatan Fedora 45 / jaringan NAT64:** bila DNS lokal mengembalikan IPv6 `64:ff9b::...` yang
> timeout pada `stream-demo.bybit.com`, jalankan `bot-engine` dengan `BOT_FORCE_IPV4=true` untuk
> mengaktifkan proxy `CONNECT` loopback khusus IPv4 (`*.bybit.com:443`).

## 2. Layanan systemd (Opsional / Produksi Lokal)

Salin file unit dari `deploy/` setelah menyesuaikan path `/opt/bybit-bot`:

```bash
sudo cp deploy/bot-engine.service deploy/bot-web.service deploy/bot-watchdog.service \
        deploy/bybit-bot-backup.service deploy/bybit-bot-backup.timer /etc/systemd/system/
sudo systemctl daemon-reload
sudo systemctl enable --now bot-engine bot-web bot-watchdog bybit-bot-backup.timer
```

Catatan: `bot-watchdog` membaca `state/heartbeat.txt` (terpisah dari `state/risk_state.toml`) setiap
30 detik, memberi peringatan bila detak lebih tua dari 2 menit saat ada posisi terbuka, mengulang tiap
30 menit, dan mengirim kabar saat pulih.

## 3. Pemeriksaan Kesehatan Harian

1. Status container DB & pemantauan:
   ```bash
   docker compose ps
   ```
2. Endpoint lokal:
   - Dashboard: `http://127.0.0.1:8080/api/health`
   - Metrik engine: `http://127.0.0.1:9898/metrics`
   - Prometheus: `http://127.0.0.1:9090`
   - Grafana: `http://127.0.0.1:3000`
3. Verifikasi saldo & order terbuka di Bybit Demo (baca-saja):
   ```bash
   set -a; . ./.env; set +a
   cargo run -p bot-engine --example probe_demo_stop -- --config config/bot.toml --verify-only
   ```
   Pastikan `Order` dan `StopOrder` sesuai dengan posisi bot (maksimal 1 stop aktif saat memegang BTC).
4. Cek detak engine:
   ```bash
   cat state/heartbeat.txt
   ```
   Format: `<unix_secs> <in_position:0|1> <killed:0|1>`.
5. Cek log layanan / error:
   - `journalctl -u bot-engine -n 100 --no-pager` (bila memakai systemd)
   - `journalctl -u bot-watchdog -n 50 --no-pager`

## 4. Menutup Posisi Secara Manual Saat Bot Mati

1. Hentikan proses `bot-engine` agar tidak berbenturan dengan aksi manual.
2. Periksa saldo dan order terbuka (`Order` dan `StopOrder`):
   ```bash
   set -a; . ./.env; set +a
   cargo run -p bot-engine --example probe_demo_stop -- --config config/bot.toml --verify-only
   ```
3. Untuk demo, perintah pembersihan akan membatalkan semua order terbuka (`Order` **dan** `StopOrder`)
   lalu menjual sisa BTC yang >= `minOrderAmt` (5 USDT):
   ```bash
   cargo run -p bot-engine --example probe_demo_stop -- --config config/bot.toml --cleanup
   ```
   *(Di live, lakukan penutupan manual lewat UI/aplikasi Bybit: batalkan order stop kondisional terlebih
   dahulu, lalu jual posisi spot dengan order market.)*
4. Verifikasi ulang dengan `--verify-only` bahwa tidak ada stop tertinggal dan saldo BTC nol/debu.
5. Jika posisi sudah benar-benar kosong di bursa, hapus `state/position_state.toml` sebelum restart
   agar rekonsiliasi startup bersih.

> **Penting:** `POST /v5/order/cancel-all` tanpa `orderFilter=StopOrder` pada Bybit Spot **tidak**
> membatalkan order stop kondisional. Selalu periksa `orderFilter=StopOrder`.

## 5. Reset Kill Switch (Dengan Titik Awal Ekuitas Baru)

Jangan menghapus `state/risk_state.toml` karena tindakan itu juga menghapus `accrued_sell_tax`.
Gunakan perintah khusus pemilik:

1. Pastikan posisi di bursa sudah flat dan penyebab kill switch sudah dipahami/diperbaiki.
2. Hentikan `bot-engine`.
3. Jalankan `bot-reset-kill` dengan ekuitas awal baru (USDT):
   ```bash
   cargo run -p bot-core --bin bot-reset-kill -- \
     --config config/bot.toml --equity <EKUITAS_BARU_USDT> --confirm
   ```
   Bila `bot_capital` aktif di `config/bot.toml`, tambahkan `--account-equity <SALDO_AKUN_USDT>`.
   Perintah ini mencetak state lama, menyimpan `accrued_sell_tax`, mengatur `killed = false`, dan
   memulai ulang titik awal harian pada hari UTC saat ini secara atomik.
4. Jalankan kembali `bot-engine`.

## 6. Cadangan & Pemulihan (Backup / Restore)

1. Membuat cadangan manual (mengambil `pg_dump` dan `state/`, **tidak** menyertakan `.env`, menyimpan
   14 arsip terbaru di `./backups`):
   ```bash
   bash deploy/backup.sh
   ```
2. Menguji pemulihan ke database uji (tanpa menimpa DB `bot` utama):
   ```bash
   set -a; . ./.env; set +a
   docker compose exec -T postgres psql -U bot -d postgres -c "DROP DATABASE IF EXISTS bot_restore_test;"
   docker compose exec -T postgres psql -U bot -d postgres -c "CREATE DATABASE bot_restore_test;"
   gunzip -c backups/bot-<TIMESTAMP>.sql.gz | docker compose exec -T postgres psql -U bot -d bot_restore_test
   docker compose exec -T postgres psql -U bot -d bot_restore_test -c "\dt"
   ```
3. Pemulihan penuh `state/` (hentikan `bot-engine` dan `bot-web` terlebih dahulu):
   ```bash
   tar -xzf backups/state-<TIMESTAMP>.tar.gz -C .
   ```

## 7. Daftar Periksa Uji Pemilik di Demo (2B.4)

- [ ] Jalankan `--verify-only` dan baca `state/heartbeat.txt`.
- [ ] Aktifkan kill switch dari dashboard (`bot-web`), pastikan bot menutup posisi <= 15 detik.
- [ ] Jalankan `bot-reset-kill --confirm` dengan ekuitas baru, pastikan `accrued_sell_tax` tetap ada.
- [ ] Jalankan `bash deploy/backup.sh` dan pulihkan satu arsip ke `bot_restore_test`.
