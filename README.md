# Numen Desktop Miner v2.0

Windows x64 desktop mining application for Numen Network. Supports CPU mining, NVIDIA CUDA and AMD HIP, Solo, Pool and Multi-Remote mining, local node management, live allocation controls, per-GPU profiles and network statistics. No developer fee. Intel/OpenCL mining is not supported.

## Build requirements

- Windows x64, Node.js and npm, Rust stable MSVC, Visual Studio C++ Build Tools and Git.
- Compatible GPU drivers. The build script installs the pinned GPU Rust nightly toolchain and builds GPU kernels.
- Matching Windows node runtime (`desktop/bin/numen.exe`). The full source bundle includes it; a Git checkout requires the separate runtime bundle.

## Build and run

From the project root in PowerShell:

```powershell
.\install.ps1 -Fast
```

Use `npm start` for subsequent launches or `./update.ps1 -Fast` to rebuild. For distribution, run `./install.ps1` without `-Fast`, close the application and run `npm run dist`. Installer and portable executables are written to `release/`.

## Mining and safety

Configure your reward wallet and devices. For Solo, start the local node and wait for synchronization. For Pool, configure the pool and worker. Multi-Remote supports live allocation controls. GPU duty and batch are manual; adaptive control adjusts the clock. Default operating temperature is 75°C and thermal protection is 80°C. Operating temperature is limited to 50–80°C and protection to 55–85°C, at least 5°C above operating temperature. Thermal protection pauses the affected GPU; automatic recovery requires cooling. Hardware and driver support for clock control varies. Read the terms presented at each launch and monitor hardware temperatures.

## Tests

```powershell
npm test
.\test-consensus.ps1 -Count 16 -Device 0
.\test-consensus.ps1 -Count 16 -Cpu
```

Consensus tests require a built miner; GPU tests require compatible hardware. Rust workspace tests can be run with `cargo test --manifest-path miner/Cargo.toml --workspace --locked` after building the required kernels.

## Repository layout

- `desktop/` — Electron application, UI, profiles and node integration.
- `miner/` — Rust workspace, GPU kernels, diagnostics and build tooling.
- `scripts/` — launch and runtime checks.
- `tests/` — desktop controller tests.

See LICENSE, TERMS_OF_USE.md and THIRD_PARTY_LICENSES.md. Review binary provenance and dependency license obligations before public redistribution.
