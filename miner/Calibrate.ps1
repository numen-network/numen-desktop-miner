param([ValidateRange(1,100)][int]$Duty=40,[uint32]$Power=35,[ValidateRange(90,600)][int]$Seconds=180)
$ErrorActionPreference='Stop'
Set-Location $PSScriptRoot
$exe=Join-Path $env:LOCALAPPDATA 'NumenBuild/v501final/release/numen-miner.exe'
if (!(Test-Path $exe)) { throw 'Build first' }
if (Get-Process numen-miner -ErrorAction SilentlyContinue) { throw 'Stop other miners first' }
Remove-Item Env:NUMEN_NO_NVML,Env:NUMEN_SERIAL_CUDA,Env:NUMEN_ADA_PTX -ErrorAction SilentlyContinue
$ret=$null
if (Test-Path retention.json) { $r=Get-Content retention.json -Raw | ConvertFrom-Json; if ($r.Kernel -eq (Get-FileHash $exe).Hash -and $r.Ptx -eq (Get-FileHash "miner/ptx/modern.ptx").Hash) { $ret=[double]$r.Rate } }
if (Get-NetTCPConnection -LocalPort 4068 -State Listen -ErrorAction SilentlyContinue) { throw 'API port 4068 is busy' }
$rows=@()
foreach ($b in @(1440,2880,5760,8640,11520)) {
  Write-Host "Testing batch $b"
  $p=Start-Process -FilePath $exe -ArgumentList @('bench','--devices','0','--batch',"$b",'--intensity',"$Duty",'--target-temp','67','--target-power',"$Power",'--temp-stop','70','--temp-start','63') -PassThru -NoNewWindow
  $samples=@(); $bad=$false
  try {
    for ($i=0;$i -lt $Seconds;$i+=2) {
      Start-Sleep -Seconds 2
      if ($p.HasExited) { $bad=$true; break }
      try { $s=Invoke-RestMethod 'http://127.0.0.1:4068/summary' -TimeoutSec 2 } catch { if ($i -ge 10) { $bad=$true; break }; continue }
      $g=$s.devices | Select-Object -First 1
      if (!$g -or $null -eq $g.temp -or $null -eq $g.power) { if ($i -ge 10) { $bad=$true; break }; continue }
      if ($g.temp -ge 75) { $bad=$true; break }
      if ($i -ge 60) { $samples+= $g }
    }
  } finally { if (!$p.HasExited) { Stop-Process -Id $p.Id; $p.WaitForExit() } }
  if (!$bad -and $samples.Count -ge 10) {
    $h=($samples | Measure-Object recent_hashrate -Average).Average; $w=($samples | Measure-Object power -Average).Average
    if ($w -gt 0 -and $w -le $Power -and $h -gt 0) { $rows += [pscustomobject]@{Batch=$b;Duty=$Duty;Power=$Power;Hashrate=$h;MeanWatts=$w;RawPerW=$h/$w;EffectiveHashrate=$(if ($null -ne $ret) {$h*$ret});EffectivePerW=$(if ($null -ne $ret) {$h*$ret/$w})} }
  }
  Start-Sleep -Seconds 20
}
if (!$rows.Count) { throw 'No safe valid test; no profile saved.' }
$rows | Export-Csv calibration.csv -NoTypeInformation
$best=$rows | Sort-Object Hashrate -Descending | Select-Object -First 1
$best | ConvertTo-Json | Set-Content profile.json
$rows | Format-Table -AutoSize
Write-Host "Selected batch $($best.Batch). Retention is optional; raw speed ranking assumes equal retention across batches."
