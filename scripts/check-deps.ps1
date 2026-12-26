# Cek dependensi untuk Windows PowerShell. Tidak memasang apa pun.
function Check($name, $cmd) {
  try { $out = (Invoke-Expression $cmd 2>&1 | Select-Object -First 1); if ($LASTEXITCODE -ne 0 -and -not $out) { throw } ; "  OK   {0,-16} {1}" -f $name, $out }
  catch { "  --   {0,-16} belum terpasang" -f $name }
}
"Wajib:"
Check "git" "git --version"
Check "claude" "claude --version"
Check "rustc" "rustc --version"
Check "cargo" "cargo --version"
Check "clang" "clang --version"
Check "nasm" "nasm -v"
Check "uv" "uv --version"
"Opsional:"
Check "docker" "docker --version"
Check "cargo-leptos" "cargo leptos --version"
Check "sqlx" "sqlx --version"
"Sistem:"
"  CPU core: $env:NUMBER_OF_PROCESSORS"
"  RAM (GB): {0:N0}" -f ((Get-CimInstance Win32_ComputerSystem).TotalPhysicalMemory / 1GB)
