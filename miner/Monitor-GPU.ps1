$ErrorActionPreference='Stop'
Set-Location $PSScriptRoot
& nvidia-smi -i 0 --query-gpu=timestamp,pstate,clocks.gr,clocks.mem,power.draw,temperature.gpu,utilization.gpu --format=csv -l 1 | Tee-Object -FilePath gpu-monitor.csv
