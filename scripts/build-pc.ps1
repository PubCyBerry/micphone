$ErrorActionPreference = "Stop"
$repoRoot = Split-Path -Parent $PSScriptRoot
Set-Location $repoRoot

if (Test-Path "$env:USERPROFILE\.cargo\bin") {
    $env:PATH = "$env:USERPROFILE\.cargo\bin;$env:PATH"
}

Write-Host "[1/2] Compiling MicPhone PC Receiver (Zero-Dep Rust + x86_64 SSE2 Assembly)..."
cargo build --release -p micphone-pc

New-Item -ItemType Directory -Force -Path "$repoRoot\dist" | Out-Null
Copy-Item -Force "$repoRoot\target\release\micphone-pc.exe" "$repoRoot\dist\micphone-pc.exe"

$sizeKb = [Math]::Round((Get-Item "$repoRoot\dist\micphone-pc.exe").Length / 1KB, 1)
Write-Host "[2/2] Built dist\micphone-pc.exe ($sizeKb KB)"
