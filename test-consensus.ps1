param([ValidateRange(1,10000)][int]$Count=16,[int]$Device=0,[switch]$Cpu)
$ErrorActionPreference='Stop'
Set-Location $PSScriptRoot
$exe=Join-Path $PSScriptRoot 'desktop\bin\numen-miner.exe'
if (!(Test-Path $exe)) { throw 'Run install.ps1 first' }
if (Get-Process numen-miner -ErrorAction SilentlyContinue) { throw 'Stop mining first' }
$v=& $exe --version
if ($v -notmatch ([regex]::Escape((Get-Content .\package.json -Raw | ConvertFrom-Json).version) + '(?=\s|$)')) { throw 'Build current version first' }
if ($Cpu) { & $exe self-test --cpu --count $Count }
else { & $exe self-test --device $Device --count $Count }
if ($LASTEXITCODE -ne 0) { throw 'Consensus parity test failed or interrupted; inspect output' }
