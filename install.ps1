param([switch]$Fast)
$ErrorActionPreference='Stop'
Set-Location $PSScriptRoot
if (!(Test-Path .\desktop\bin\numen.exe)) { throw "Missing node runtime. Extract the matching runtime archive into this project first." }
$env:CARGO_TARGET_DIR = Join-Path $env:LOCALAPPDATA 'NumenBuild\v2.0'
$features = @()
if ($env:NUMEN_HIP_LEGACY -eq '1') { $features = @('--no-default-features') }
$gpuToolchain = (Get-Content .\miner\scripts\gpu-toolchain.txt -Raw).Trim()
Write-Host "GPU Rust toolchain: $gpuToolchain"
if (!(Test-Path (Join-Path $env:USERPROFILE ".rustup\toolchains\$gpuToolchain-x86_64-pc-windows-msvc"))) {
 rustup toolchain install $gpuToolchain --profile minimal --component rust-src --component llvm-tools-preview --component llvm-bitcode-linker
 if ($LASTEXITCODE -ne 0) { throw 'Rust nightly setup failed' }
}
node .\miner\scripts\build-kernels.cjs all
if ($LASTEXITCODE -ne 0) { throw 'GPU kernel build failed' }
$profile = if ($Fast) { 'fast' } else { 'release' }
cargo build --manifest-path .\miner\Cargo.toml --profile $profile --locked -p numen-miner @features
if ($LASTEXITCODE -ne 0) { throw 'Miner build failed' }
$src = Join-Path $env:CARGO_TARGET_DIR (Join-Path $profile 'numen-miner.exe')
$dst = Join-Path $PSScriptRoot 'desktop\bin\numen-miner.exe'
$v = & $src --version
if ($LASTEXITCODE -ne 0 -or $v -notmatch ([regex]::Escape((Get-Content .\package.json -Raw | ConvertFrom-Json).version) + '(?=\s|$)')) { throw 'Wrong compiled miner version' }
$h = & $src --help | Out-String
if ($LASTEXITCODE -ne 0 -or $h -notmatch '--desktop-profiles') { throw 'Missing profile support' }
Copy-Item $src $dst -Force
if ((Get-FileHash $src).Hash -ne (Get-FileHash $dst).Hash) { throw 'Miner hash mismatch' }
& $dst --version
if ($LASTEXITCODE -ne 0) { throw 'Installed miner failed' }
$lockHash=(Get-FileHash .\package-lock.json).Hash
$stamp='.\node_modules\.numen-lock'
if (!(Test-Path .\node_modules\electron\dist\electron.exe) -or !(Test-Path $stamp) -or (Get-Content $stamp -Raw).Trim() -ne $lockHash) {
 npm ci
 if ($LASTEXITCODE -ne 0) { throw 'npm ci failed' }
 Set-Content $stamp $lockHash -Encoding ASCII
}
if (!(Test-Path .\node_modules\electron\dist\electron.exe)) {
 $version = node -p "require('./node_modules/electron/package.json').version"
 $zip = Get-ChildItem "$env:LOCALAPPDATA\electron\Cache" -Recurse -Filter "electron-v$version-win32-x64.zip" -ErrorAction SilentlyContinue | Select-Object -First 1
 if (!$zip) { throw 'Electron installation incomplete; no matching cache ZIP' }
 Expand-Archive $zip.FullName .\node_modules\electron\dist -Force
 Set-Content .\node_modules\electron\path.txt 'electron.exe' -NoNewline -Encoding ASCII
}
& .\desktop\bin\numen.exe --version
if ($LASTEXITCODE -ne 0) { throw 'Node executable failed' }
& .\desktop\bin\numen-miner.exe devices
if ($LASTEXITCODE -ne 0) { throw 'GPU detection failed' }
# Remove only the retired sensor component from previous versions.
foreach ($old in @('desktop\bin\sensors','sensors')) {
 $oldPath = Join-Path $PSScriptRoot $old
 if (Test-Path -LiteralPath $oldPath) { Remove-Item -LiteralPath $oldPath -Recurse -Force }
}
npm run dev

