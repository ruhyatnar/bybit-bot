<!-- setup-claude:mulai sha=e48b85658240 (ditulis oleh skrip setup; bila isinya Anda edit, tidak akan ditimpa) -->
@AGENTS.md

## Alat yang dipakai otomatis

- **Mencari kode:** `codegraph_explore` sebelum Grep atau Read.
- **API library:** Context7 sebelum menulis pemanggilan API library yang belum dipakai di file itu. Ikuti versi yang terpasang di proyek.
- **Setelah edit:** perbaiki diagnostik language server yang baru muncul. Abaikan error lama di luar perubahan.
- **Delegasi:** `Explore` bila pencarian butuh lebih dari 3 file, `test-runner` untuk suite penuh, `risk-judge` untuk baris Berisiko. Selain itu kerjakan sendiri. Jangan menjalankan lebih dari 2 subagent sekaligus.
- **Hasil `risk-judge`:** perbaiki temuan yang valid, uji lagi, lalu minta penilaian ulang paling banyak sekali. Jika masih `PERBAIKI`, berhenti dan laporkan.
- **Ponytail** aktif dalam mode lite. Aturan keselamatan dan tes di file ini selalu didahulukan atas kode yang lebih pendek.
- **Melihat tampilan web:** skill `playwright-cli`, hanya terhadap server lokal atau uji, tidak pernah ke produksi.
- **anti-slop:** hanya untuk perubahan tampilan yang besar atau bila saya minta (`antislop` dan `antislop-ui`). Ikuti design system proyek bila ada.
- **security-guidance** meninjau commit otomatis. Tangani temuannya sebelum push.

## Skill Superpowers

- Baris Sedang: `superpowers:systematic-debugging` untuk bug, `superpowers:test-driven-development` untuk perilaku baru.
- Baris Besar: `superpowers:brainstorming`, `superpowers:writing-plans`, lalu `superpowers:executing-plans` di sesi ini.
- Tabel ukuran di AGENTS.md didahulukan atas ajakan skill untuk selalu brainstorming. Jangan memakai subagent-driven-development atau dispatching-parallel-agents kecuali saya minta.
<!-- setup-claude:selesai -->
