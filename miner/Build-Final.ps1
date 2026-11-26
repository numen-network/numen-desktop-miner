$ErrorActionPreference = 'Stop'
Set-Location $PSScriptRoot
$env:CARGO_TARGET_DIR = Join-Path $env:LOCALAPPDATA 'NumenBuild/v501final'
cargo build --release -p numen-miner -p numen-harness --locked
if ($LASTEXITCODE -ne 0) { throw "Build failed ($LASTEXITCODE)" }
Write-Host 'Build complete. Run Start-Final.ps1 or Calibrate.ps1.'
