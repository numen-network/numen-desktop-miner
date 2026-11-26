param([ValidateRange(1,4096)][int]$Count=4096)
$ErrorActionPreference='Stop'
Set-Location $PSScriptRoot
$bin=Join-Path $env:LOCALAPPDATA 'NumenBuild/v501final/release'
if (Get-Process numen-miner -ErrorAction SilentlyContinue) { throw 'Stop mining first' }
$mode='stable'; $ptx=Join-Path $PSScriptRoot 'miner/ptx/modern.ptx'
Remove-Item Env:NUMEN_ADA_PTX -ErrorAction SilentlyContinue
try {
  $hash=(Get-FileHash $ptx).Hash
  & "$bin/numen-miner.exe" dump --device 0 --count $Count --out "gpu-$mode.txt"
  if ($LASTEXITCODE -ne 0) { throw 'GPU dump failed' }
  $r=& "$bin/numen-harness.exe" retention --from "gpu-$mode.txt" --attribute
  if ($LASTEXITCODE -ne 0) { throw 'Retention failed' }
  $r | Write-Host
  $m=[regex]::Match(($r -join "`n"),'matched\s+\d+\s+\(([\d.]+)%\)')
  if (!$m.Success) { throw 'Cannot parse retention' }
  $coverage=[regex]::Match(($r -join "`n"),'coverage\s+([\d.]+)%')
  $result=@{Rate=[double]::Parse($m.Groups[1].Value,[Globalization.CultureInfo]::InvariantCulture)/100; Coverage=$(if ($coverage.Success) {[double]::Parse($coverage.Groups[1].Value,[Globalization.CultureInfo]::InvariantCulture)/100} else {0}); Count=$Count; Kernel=(Get-FileHash "$bin/numen-miner.exe").Hash; Ptx=$hash; Mode=$mode}
  $result | ConvertTo-Json | Set-Content "retention-$mode.json"
  $result | ConvertTo-Json | Set-Content retention.json
} finally { Remove-Item Env:NUMEN_ADA_PTX -ErrorAction SilentlyContinue }
