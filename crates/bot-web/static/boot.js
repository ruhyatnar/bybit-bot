// Impor dinamis: impor statis yang 404 membatalkan seluruh modul sehingga pesan gagal tak bisa tampil.
try {
  const { default: init } = await import("/ui/bot_web_ui.js");
  await init({ module_or_path: "/ui/bot_web_ui_bg.wasm" });
} catch {
  const status = document.getElementById("boot-status");
  if (status) {
    status.textContent =
      "Antarmuka belum dibangun atau gagal dimuat. Jalankan scripts/build-web-ui.sh lalu muat ulang halaman.";
  }
}
