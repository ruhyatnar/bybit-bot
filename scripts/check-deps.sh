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
check sqlx sqlx --version
check lld ld.lld --version
echo "UI (WASM):"
if rustup target list --installed 2>/dev/null | grep -qx wasm32-unknown-unknown; then
  echo "  OK   wasm32-unknown-unknown"
else
  echo "  --   wasm32-unknown-unknown belum terpasang (rustup target add wasm32-unknown-unknown)"
fi
wb=target/tools/bin/wasm-bindgen; [ -x "$wb" ] || wb=wasm-bindgen
cli=$("$wb" --version 2>/dev/null | awk '{print $2}')
lock=$(awk '/^name = "wasm-bindgen"$/{getline; gsub(/[^0-9.]/,"",$0); print; exit}' Cargo.lock 2>/dev/null)
if [ -z "$cli" ]; then
  echo "  --   wasm-bindgen CLI belum terpasang (cargo install wasm-bindgen-cli --version ${lock:-0.2.130} --locked)"
elif [ -z "$lock" ]; then
  echo "  --   wasm-bindgen CLI $cli; crate wasm-bindgen tidak ditemukan di Cargo.lock"
elif [ "$cli" = "$lock" ]; then
  echo "  OK   wasm-bindgen CLI $cli sama dengan Cargo.lock"
else
  echo "  --   wasm-bindgen CLI $cli beda dari Cargo.lock $lock; pasang versi yang sama"
fi
echo "Sistem:"
uname -sm
command -v nproc >/dev/null && echo "  CPU core: $(nproc)"
df -h . | tail -1 | awk '{print "  disk kosong di folder ini: " $4}'
