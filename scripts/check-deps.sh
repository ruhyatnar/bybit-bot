#!/usr/bin/env bash
# Cek dependensi untuk macOS, Linux, dan WSL. Tidak memasang apa pun.
check() { local name="$1"; shift; local out; if out=$("$@" 2>&1); then printf '  OK   %-16s %s\n' "$name" "${out%%$'\n'*}"; else printf '  --   %-16s belum terpasang\n' "$name"; fi; }
echo "Wajib:"
check git git --version
check claude claude --version
check rustc rustc --version
check cargo cargo --version
check cc cc --version
check clang clang --version
check uv uv --version
echo "Opsional:"
check docker docker --version
check compose docker compose version
check cargo-leptos cargo leptos --version
check sqlx sqlx --version
check lld ld.lld --version
echo "Sistem:"
uname -sm
command -v nproc >/dev/null && echo "  CPU core: $(nproc)"
df -h . | tail -1 | awk '{print "  disk kosong di folder ini: " $4}'
