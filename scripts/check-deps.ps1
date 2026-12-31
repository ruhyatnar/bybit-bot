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
Check "sqlx" "sqlx --version"
"UI (WASM):"
$targets = (rustup target list --installed 2>$null)
if ($targets -contains "wasm32-unknown-unknown") {
  "  OK   wasm32-unknown-unknown"
} else {
  "  --   wasm32-unknown-unknown belum terpasang (rustup target add wasm32-unknown-unknown)"
}
$wb = "target/tools/bin/wasm-bindgen.exe"
if (-not (Test-Path $wb)) { $wb = "wasm-bindgen" }
$cli = $null
try {
  $ver = (& $wb --version 2>$null | Select-Object -First 1)
  if ($LASTEXITCODE -eq 0 -and $ver) { $cli = ($ver -split '\s+')[1] }
} catch {}
$lock = $null
if (Test-Path "Cargo.lock") {
  $lines = Get-Content "Cargo.lock"
  for ($i = 0; $i -lt $lines.Length - 1; $i++) {
    if ($lines[$i] -eq 'name = "wasm-bindgen"') {
      if ($lines[$i + 1] -match 'version = "([^"]+)"') { $lock = $Matches[1] }
      break
    }
  }
}
if (-not $cli) {
  $want = if ($lock) { $lock } else { "0.2.130" }
  "  --   wasm-bindgen CLI belum terpasang (cargo install wasm-bindgen-cli --version $want --locked)"
} elseif (-not $lock) {
  "  --   wasm-bindgen CLI $cli; crate wasm-bindgen tidak ditemukan di Cargo.lock"
} elseif ($cli -eq $lock) {
  "  OK   wasm-bindgen CLI $cli sama dengan Cargo.lock"
} else {
  "  --   wasm-bindgen CLI $cli beda dari Cargo.lock $lock; pasang versi yang sama"
}
"Sistem:"
"  CPU core: $env:NUMBER_OF_PROCESSORS"
"  RAM (GB): {0:N0}" -f ((Get-CimInstance Win32_ComputerSystem).TotalPhysicalMemory / 1GB)
