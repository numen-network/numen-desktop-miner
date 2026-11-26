param([Parameter(Mandatory=$true)][string]$NodeZip,[string]$MinerExe="$env:LOCALAPPDATA\NumenBuild\v502compact\release\numen-miner.exe")
$ErrorActionPreference='Stop'
$root=Split-Path $PSScriptRoot -Parent
$dest=Join-Path $root 'desktop/bin'
if (!(Test-Path $MinerExe)) { throw "Missing miner: $MinerExe" }
$tmp=Join-Path $env:TEMP ([guid]::NewGuid().ToString())
try {
 Expand-Archive $NodeZip $tmp
 $node=Get-ChildItem $tmp -Recurse -Filter numen.exe | Select-Object -First 1
 if (!$node) { throw 'numen.exe not found in ZIP' }
 New-Item -ItemType Directory -Force $dest | Out-Null
 foreach ($f in @('numen.exe','mainnet-raw.json','libgcc_s_seh-1.dll','libstdc++-6.dll','libwinpthread-1.dll')) { Copy-Item (Join-Path $node.DirectoryName $f) $dest -Force }
 Copy-Item $MinerExe (Join-Path $dest 'numen-miner.exe') -Force
 Copy-Item (Join-Path $root 'node/LICENSE') (Join-Path $dest 'NODE-LICENSE.txt') -Force
 Copy-Item (Join-Path $root 'miner/LICENSE') (Join-Path $dest 'MINER-LICENSE.txt') -Force
} finally { if (Test-Path $tmp) { Remove-Item $tmp -Recurse -Force } }
