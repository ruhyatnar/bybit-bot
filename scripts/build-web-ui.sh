#!/usr/bin/env bash
# Membangun UI Leptos (WebAssembly) ke target/bot-web-ui. Jalankan dari root repo.
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/.."

OUT=target/bot-web-ui
WASM=target/wasm32-unknown-unknown/release/bot_web_ui.wasm

BINDGEN=wasm-bindgen
if [ -x target/tools/bin/wasm-bindgen ]; then
  BINDGEN=target/tools/bin/wasm-bindgen
fi

if ! command -v "$BINDGEN" >/dev/null 2>&1 && [ ! -x "$BINDGEN" ]; then
  echo "wasm-bindgen CLI tidak ditemukan. Pasang versi yang sama dengan crate di Cargo.lock:" >&2
  echo "  cargo install wasm-bindgen-cli --version <versi di Cargo.lock> --locked --root target/tools" >&2
  exit 1
fi

if ! rustup target list --installed 2>/dev/null | grep -qx wasm32-unknown-unknown; then
  echo "Target wasm32-unknown-unknown belum terpasang. Jalankan: rustup target add wasm32-unknown-unknown" >&2
  exit 1
fi

locked=$(awk '/^name = "wasm-bindgen"$/ {getline; gsub(/[^0-9.]/, "", $0); print; exit}' Cargo.lock)
cli=$("$BINDGEN" --version | awk '{print $2}')
if [ -z "$locked" ] || [ "$cli" != "$locked" ]; then
  echo "Versi wasm-bindgen CLI ($cli) harus sama dengan crate di Cargo.lock ($locked)." >&2
  echo "Pasang yang cocok: cargo install wasm-bindgen-cli --version $locked --locked --root target/tools" >&2
  exit 1
fi

cargo build -p bot-web-ui --target wasm32-unknown-unknown --release

rm -rf "$OUT"
"$BINDGEN" --target web --no-typescript --out-dir "$OUT" "$WASM"

# LC_ALL=C: urutan sort tidak bergantung pada locale.
files=$(ls -A "$OUT" | LC_ALL=C sort | tr '\n' ' ')
if [ "$files" != "bot_web_ui.js bot_web_ui_bg.wasm " ]; then
  echo "Keluaran wasm-bindgen tidak sesuai harapan (hanya bot_web_ui.js dan bot_web_ui_bg.wasm): $files" >&2
  exit 1
fi

echo "UI dibangun: $OUT"
