param([ValidateRange(1,100)][int]$Duty=40,[uint32]$Power=35,[uint32]$Batch=5760,[string]$Url='ws://127.0.0.1:9944',[uint32]$Clock=0,[uint32]$TargetTemp=67,[uint32]$TempStop=70,[uint32]$TempStart=63,[switch]$Serial)
$ErrorActionPreference='Stop'
Set-Location $PSScriptRoot
if ($Url -notmatch '^wss?://') { throw 'Solo node WebSocket URL required' }
$exe=Join-Path $env:LOCALAPPDATA 'NumenBuild/v501final/release/numen-miner.exe'
if (!(Test-Path $exe)) { throw 'Run Build-Final.ps1 first' }
Remove-Item Env:NUMEN_NO_NVML,Env:NUMEN_ADA_PTX,Env:NUMEN_CUDA_GRAPH,Env:NUMEN_SERIAL_CUDA -ErrorAction SilentlyContinue
if ($Serial) { $env:NUMEN_SERIAL_CUDA='1' }
$a=@('--url',$Url,'--devices','0','--intensity',"$Duty",'--target-temp',"$TargetTemp",'--target-power',"$Power",'--temp-stop',"$TempStop",'--temp-start',"$TempStart")
if ($Batch -gt 0) { $a+=@('--batch',"$Batch") }
$locked=$false
try {
    if ($Clock -gt 0) {
        & nvidia-smi -i 0 -lgc "$Clock,$Clock"
        if ($LASTEXITCODE -ne 0) { throw 'Clock lock unsupported or administrator permission required. Run without -Clock.' }
        $locked=$true
    }
    & $exe @a
    if ($LASTEXITCODE -ne 0) { throw "Miner failed ($LASTEXITCODE)" }
} finally {
    if ($locked) { & nvidia-smi -i 0 -rgc }
    Remove-Item Env:NUMEN_SERIAL_CUDA -ErrorAction SilentlyContinue
}

