param([ValidateRange(1,128)][int]$Count=16)
$ErrorActionPreference='Stop'
Set-Location $PSScriptRoot
$exe=Join-Path $env:LOCALAPPDATA 'NumenBuild/v501final/release/numen-miner.exe'
if (!(Test-Path $exe)) { throw 'Run Build-Final.ps1 first' }
if (Get-Process numen-miner -ErrorAction SilentlyContinue) { throw 'Stop other miners first' }
& $exe self-test --device 0 --count $Count
if ($LASTEXITCODE -ne 0) { throw 'Self-test failed; do not start mining until diagnosed' }
