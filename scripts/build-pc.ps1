$ErrorActionPreference = "Stop"
$repoRoot = Split-Path -Parent $PSScriptRoot
Set-Location $repoRoot

if (Test-Path "$env:USERPROFILE\.cargo\bin") {
    $env:PATH = "$env:USERPROFILE\.cargo\bin;$env:PATH"
}

Write-Host "[1/2] Compiling Soundlink PC Receiver (Zero-Dep Rust + x86_64 AVX2/SSE2 Assembly)..."
cargo build --release -p soundlink-pc
if ($LASTEXITCODE -ne 0) { throw "cargo build -p soundlink-pc failed with exit code $LASTEXITCODE" }

New-Item -ItemType Directory -Force -Path "$repoRoot\dist" | Out-Null
Copy-Item -Force "$repoRoot\target\release\soundlink-pc.exe" "$repoRoot\dist\soundlink-pc.exe"

$sizeKb = [Math]::Round((Get-Item "$repoRoot\dist\soundlink-pc.exe").Length / 1KB, 1)
Write-Host "[2/2] Built dist\soundlink-pc.exe ($sizeKb KB)"
