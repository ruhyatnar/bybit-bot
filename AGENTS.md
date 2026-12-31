<!-- setup-claude:mulai sha=0286bbd4164b (ditulis oleh skrip setup; bila isinya Anda edit, tidak akan ditimpa) -->
# bybit-bot

Bahasa utama: Rust, Python, Shell. Jawab dalam bahasa yang saya pakai.

## Aturan yang tidak boleh dilanggar

- Jangan membaca, mencetak, atau meng-commit rahasia (`.env`, kunci, token, sertifikat, `secrets/`).
- Jangan deploy, publish, menjalankan migrasi, atau menghapus data tanpa saya minta.
- Jangan melemahkan tes, validasi, atau pemeriksaan keamanan agar sesuatu lolos.

## Ukur tugas dulu

Tentukan ukurannya sendiri sebelum mulai, tanpa subagent dan tanpa bertanya:

| Ukuran | Ciri | Cara kerja |
| --- | --- | --- |
| Kecil | 1-2 file, perilaku jelas, bukan area berisiko | Langsung kerjakan, jalankan tes terkait |
| Sedang | Bug yang belum jelas sebabnya, atau 3-5 file | Reproduksi dengan tes yang gagal, baru perbaiki |
| Besar | Fitur lintas modul atau desain belum pasti | Tulis rencana singkat, minta persetujuan, kerjakan bertahap |
| Berisiko | Autentikasi, izin, pembayaran, data, migrasi, deploy | Tes yang gagal lebih dulu, suite penuh, lalu tinjau ulang `git diff` |

## Mencari dan memeriksa

- Cari simbol atau teks dulu, lalu baca bagian yang perlu saja.
- Cek dokumentasi resmi sebelum memakai API library yang belum dipakai di file itu; ikuti versi yang terpasang.
- Setelah edit, perbaiki error compiler, linter, atau language server yang baru muncul.
- Sebelum merge perubahan di area Berisiko, sarankan tinjauan keamanan.

## Verifikasi

```bash
cargo fmt --check                                        # Format
cargo clippy --all-targets -- -D warnings                # Lint
cargo test                                               # Tes
(cd research && uv run python -m pytest -q --tb=short)   # Tes (research)
```

Jangan menyatakan selesai sebelum menjalankan pemeriksaan yang sesuai dan melihat hasilnya.

## Gaya kerja

- Kode paling sederhana yang benar. Pakai ulang fungsi yang ada; tanpa abstraksi atau dependensi baru yang tidak diminta.
- Ikuti konvensi kode yang sudah ada.
- Komentar hanya untuk alasan atau batasan yang tidak terlihat dari kode.
- Ubah hanya yang perlu. Perbarui dokumentasi bila perilaku atau konfigurasi berubah.
- Laporan akhir singkat: apa yang berubah, hasil tes, dan risiko yang tersisa.
<!-- setup-claude:selesai -->

## Verifikasi tambahan (bot-engine, bot-agent, bot-web-ui)

`bot-engine` dan `bot-agent` tidak masuk `default-members`, jadi perintah workspace di atas tidak mencakupnya:

```bash
cargo clippy -p bot-engine --all-targets -- -D warnings  # Lint bot-engine
cargo test -p bot-engine                                 # Tes bot-engine
cargo clippy -p bot-agent --all-targets -- -D warnings   # Lint bot-agent (bergantung pada bot-engine)
cargo test -p bot-agent                                  # Tes bot-agent
```

`bot-web-ui` juga di luar `default-members` (target WASM):

```bash
cargo clippy -p bot-web-ui --target wasm32-unknown-unknown -- -D warnings  # Lint bot-web-ui (WASM)
cargo test -p bot-web-ui                                                   # Tes logika murni bot-web-ui
bash scripts/build-web-ui.sh                                               # Bangun UI ke target/bot-web-ui
```

Tes `bot-db` yang butuh PostgreSQL di-`#[ignore]`; jalankan hanya setelah DB siap (oleh pemilik):

```bash
DATABASE_URL=... cargo test -p bot-db -- --ignored       # Tes DB nyata
```
