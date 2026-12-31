# Dependensi komputer

Diperiksa 31 Des 2026. Jalankan `scripts/check-deps.sh` (macOS, Linux, WSL) atau
`scripts/check-deps.ps1` (Windows PowerShell) untuk melihat apa yang sudah terpasang.

## Perangkat keras

| | Minimal | Disarankan |
| --- | --- | --- |
| RAM | 8 GB | 16 GB (kompilasi NautilusTrader memakai banyak memori) |
| Ruang disk kosong | 15 GB | 25 GB (toolchain ~1,5 GB, folder `target` ~5 GB debug + rilis, data dan Docker) |
| CPU | 4 core 64-bit (x64 atau ARM64) | 8 core |
| Internet | Wajib | — |

Pembanding: di mesin uji 4 core/16 GB, `cargo build --release -p bot-engine` pertama kali butuh ~4 menit
dan `cargo check` ~1 menit.

## Sistem operasi

| OS | Status | Catatan |
| --- | --- | --- |
| Linux x64/ARM64 (Ubuntu 22.04+ disarankan) | Didukung penuh | Paling mudah |
| macOS Apple Silicon (M1 ke atas), macOS 13+ | Didukung | NautilusTrader hanya mencantumkan macOS ARM64; Mac Intel tidak tercantum, pakai VM Linux atau VPS |
| Windows 10 1809+/11 x64 | Didukung | **Saran: pakai WSL 2 (Ubuntu)** dan ikuti langkah Linux. Jika native Windows, perlu MSVC, Clang, dan NASM (lihat di bawah) |

## Wajib

| Alat | Untuk apa | Cek |
| --- | --- | --- |
| Git | Menyimpan kode, dipakai Claude Code | `git --version` |
| Claude Code | Membangun proyek bersama Claude | `claude --version`, `claude doctor` |
| Rust 1.100.1 (rustup) | Bahasa utama; versi dikunci di `rust-toolchain.toml` | `rustc --version`, `cargo --version` |
| Compiler C/C++ + linker | Dibutuhkan crate kripto (aws-lc-rs) dan NautilusTrader | Linux/macOS: `cc --version`; Windows: `cl` di Developer PowerShell |
| Clang | Disyaratkan panduan build NautilusTrader | `clang --version` |
| uv | Mengelola Python dan paket lab riset | `uv --version` |
| Python 3.12–3.14 | Lab riset ML (uv bisa memasangnya) | `uv run python --version` |
| Akun Claude berbayar (Pro, Max, Ultra, Team, Enterprise) atau Console | Login Claude Code; paket gratis tidak termasuk | login saat `claude` pertama kali |

## Opsional (dibutuhkan mulai fase tertentu)

| Alat | Fase | Untuk apa | Cek |
| --- | --- | --- | --- |
| Docker Desktop / Docker Engine + Compose | 2 | PostgreSQL dan Grafana | `docker --version`, `docker compose version` |
| Target `wasm32-unknown-unknown` + wasm-bindgen-cli 0.2.130 | 2 | Membangun UI Leptos; versi CLI harus sama dengan crate `wasm-bindgen` di `Cargo.lock` | `rustup target list --installed`, `wasm-bindgen --version` |
| sqlx-cli 0.9.x | 2 | Migrasi database | `sqlx --version` |
| VS Code + ekstensi rust-analyzer | semua | Editor | — |
| Kunci API Anthropic | 3 | Agen riset `bot-agent` (berbayar per pemakaian) | — |
| Tailscale | 2 | Membuka dashboard dari ponsel tanpa membuka port ke internet | `tailscale version` |
| lld (Linux) | semua | Linker lebih cepat, disarankan NautilusTrader | `ld.lld --version` |

## Langkah pemasangan

### Linux (Ubuntu/Debian) dan WSL 2

```bash
sudo apt update
sudo apt install -y build-essential pkg-config git curl clang lld
# Rust (rustup). Toolchain 1.100.1 terpasang otomatis saat cargo pertama kali dijalankan di folder proyek.
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
source "$HOME/.cargo/env"
# uv dan Python
curl -LsSf https://astral.sh/uv/install.sh | sh
uv python install 3.13
# Claude Code (installer resmi)
curl -fsSL https://claude.ai/install.sh | bash
```

Windows + WSL 2: di PowerShell (sebagai Administrator) jalankan `wsl --install`, restart, buka Ubuntu,
lalu jalankan semua perintah di atas di dalam Ubuntu. Simpan proyek di dalam sistem file Linux
(`~/bybit-bot`), bukan di `/mnt/c`, supaya kompilasi jauh lebih cepat.

### macOS (Apple Silicon)

```bash
xcode-select --install                     # compiler, clang, git
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
source "$HOME/.cargo/env"
curl -LsSf https://astral.sh/uv/install.sh | sh
uv python install 3.13
curl -fsSL https://claude.ai/install.sh | bash   # atau: brew install --cask claude-code
```

### Windows native (tanpa WSL)

1. **Visual Studio Build Tools 2022**: pilih workload "Desktop development with C++", lalu di
   Visual Studio Installer > Modify centang "C++ Clang tools for Windows". Ini memberi MSVC dan Clang.
2. **Rust**: unduh `rustup-init.exe` dari https://rustup.rs dan jalankan.
3. **NASM**: aws-lc-rs butuh NASM untuk build x64 di Windows. Pasang NASM dan tambahkan ke PATH,
   atau set `AWS_LC_SYS_PREBUILT_NASM=1` sebelum `cargo build` untuk memakai NASM prebuilt.
4. **Git for Windows** (disarankan agar Claude Code bisa memakai Bash): https://git-scm.com/downloads/win
5. **uv** (PowerShell): `irm https://astral.sh/uv/install.ps1 | iex`, lalu `uv python install 3.13`.
6. **Claude Code** (PowerShell): `irm https://claude.ai/install.ps1 | iex`, atau `winget install Anthropic.ClaudeCode`.
7. Tambahkan Clang ke PATH bila `clang --version` belum jalan
   (`C:\Program Files\Microsoft Visual Studio\2022\BuildTools\VC\Tools\Llvm\x64\bin`).

### Tambahan Fase 2 (semua OS)

```bash
rustup target add wasm32-unknown-unknown
cargo install wasm-bindgen-cli --version 0.2.130 --locked   # harus sama dengan crate wasm-bindgen
cargo install sqlx-cli --no-default-features --features rustls,postgres --locked
```

Crate UI (`crates/bot-web-ui`, di luar `default-members`): `leptos` 0.8.23 (fitur `csr`), `wasm-bindgen`
`=0.2.130` (dipin agar sama dengan CLI), `web-sys` 0.3.107, `js-sys` 0.3.107, `gloo-net` 0.8.0 (fetch),
`serde` 1.0.230, `serde_json` 1.0.157, `serde-wasm-bindgen` 0.6.5 (data grafik). Aset vendor lokal di
`crates/bot-web/static/vendor/`: Lightweight Charts 5.4.0 (Apache-2.0) dan Fira Sans 400/600 (SIL OFL 1.1),
lengkap dengan berkas lisensi.

Docker: Linux pakai Docker Engine + plugin Compose dari docs.docker.com; macOS dan Windows pakai
Docker Desktop (di Windows membutuhkan WSL 2).

## Perbedaan antar OS yang perlu diketahui

- **NautilusTrader** mendukung Linux x64/ARM64, macOS ARM64, dan Windows x64 dengan Rust 1.100.1.
  Mac Intel tidak tercantum.
- **aws-lc-rs** (kriptografi TLS di NautilusTrader): Linux/macOS cukup compiler C; Windows x64 butuh MSVC
  dan NASM; CMake tidak dibutuhkan untuk build biasa.
- **Claude Code** di Windows native tidak mendukung sandboxing; WSL 2 mendukung.
- **LightGBM** di macOS kadang butuh `brew install libomp` jika muncul error OpenMP saat import.
- **Jalur file**: contoh perintah memakai `/`; di PowerShell tetap jalan untuk cargo dan uv.

## Pemeriksaan akhir

```bash
cargo test && cargo test -p bot-engine
cd research && uv sync && uv run pytest
claude doctor
```
