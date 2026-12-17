# Numen Desktop Miner v2.0

Official open-source desktop mining application for Numen Network, designed for Windows x64.

Mine with your CPU, GPU, or both. Run Solo and Pool mining simultaneously, dynamically allocate your GPU hashrate, and manage your hardware with advanced thermal protection and adaptive frequency control.

**Zero developer fees. Full control over your hardware.**

## Downloads

Download the latest version from the official GitHub Releases page:

https://github.com/numen-network/numen-desktop-miner/releases/latest

| Edition | Description |
|---|---|
| Windows Setup | Standard Windows installation |
| Windows Portable | Run without installation |
| SHA256SUMS.txt | Verify download integrity |

The executables are currently unsigned. Windows SmartScreen may display a security warning. Verify the SHA256 checksum before running the software.

## Key Features

- CPU-only, GPU-only, and combined CPU + GPU mining
- NVIDIA CUDA support
- AMD HIP support
- Multi-GPU mining
- Solo, Pool, and Multi-Remote mining
- Simultaneous Solo and Pool mining
- Dynamic GPU hashrate allocation without restarting the miner
- Live mining configuration
- Individual GPU profiles
- Adaptive GPU frequency management
- Automatic thermal protection and recovery
- Integrated Numen Node
- Local node management and synchronization
- Real-time mining and network statistics
- GPU temperature, frequency, power, and hashrate monitoring, where supported
- Zero developer fees
- Open-source software

## Flexible Mining Modes

Choose how to use your hardware:

- **CPU Only:** Mine using your processor.
- **GPU Only:** Mine using one or multiple supported graphics cards.
- **CPU + GPU:** Mine using your processor and graphics cards simultaneously.

### Simultaneous Solo & Pool Mining

Mine Solo and Pool simultaneously using the same GPU.

Dynamically distribute your available GPU hashrate between Solo and Pool mining without stopping or restarting the miner.

## System Requirements

- Windows 10 or Windows 11 (64-bit)
- Compatible x64 processor
- Compatible NVIDIA or AMD GPU for GPU mining
- Up-to-date GPU drivers
- Administrator privileges

Intel GPU and OpenCL mining are not currently supported.

## Getting Started

1. Download the Setup or Portable edition.
2. Install or launch the application.
3. Review and accept the terms of use.
4. Configure your mining reward wallet.
5. Select your mining devices.
6. Configure your preferred mining mode.
7. Start mining.

For Solo mining, start the local Numen Node and wait for synchronization.

For Pool mining, configure your mining pool and worker.

## GPU Management and Thermal Protection

GPU duty and batch size are manually configurable. Adaptive control dynamically adjusts GPU frequency.

| Parameter | Default | Supported range |
|---|---:|---:|
| Operating temperature | 75°C | 50–80°C |
| Thermal protection | 80°C | 55–85°C |

The thermal protection temperature must be at least 5°C above the operating temperature.

When the thermal protection threshold is reached, mining pauses on the affected GPU. Automatic recovery requires sufficient cooling.

Hardware monitoring and clock control capabilities depend on the GPU model and driver support.

Always monitor hardware temperatures and ensure adequate cooling.

## Building from Source

### Build Requirements

- Windows x64
- Node.js and npm
- Rust stable MSVC
- Visual Studio C++ Build Tools
- Git
- Compatible GPU drivers

The installation script installs the pinned GPU Rust nightly toolchain and builds the required GPU kernels.

If the required Numen Node executable is missing, the installation script attempts to download and verify the matching official runtime.

### Clone the Repository

```powershell
git clone https://github.com/numen-network/numen-desktop-miner.git
cd numen-desktop-miner
```

### Build and Run

```powershell
.\install.ps1 -Fast
```

For subsequent launches:

```powershell
npm start
```

To rebuild the application:

```powershell
.\update.ps1 -Fast
```

### Build Distribution Packages

Create an optimized release build:

```powershell
.\install.ps1
```

Close the application after it launches, then run:

```powershell
npm run dist
```

The Windows Setup and Portable executables are generated in the `release/` directory.

## Testing

Run desktop controller tests:

```powershell
npm test
```

Run GPU consensus tests:

```powershell
.\test-consensus.ps1 -Count 16 -Device 0
```

Run CPU consensus tests:

```powershell
.\test-consensus.ps1 -Count 16 -Cpu
```

Consensus tests require a built miner. GPU tests require compatible hardware.

Rust workspace tests can be executed after building the required GPU kernels:

```powershell
cargo test --manifest-path miner/Cargo.toml --workspace --locked
```

## Repository Layout

| Directory | Description |
|---|---|
| `desktop/` | Electron application, user interface, GPU profiles and node integration |
| `miner/` | Rust workspace, mining engine, GPU kernels and diagnostics |
| `scripts/` | Launch scripts and runtime preparation |
| `tests/` | Desktop controller tests |

## Security and Responsibility

Mining involves sustained hardware utilization, electricity consumption, and heat generation.

Users are responsible for their hardware configuration, cooling, operating conditions, and compliance with applicable regulations.

Review the terms of use and disclaimer presented at application startup.

## License

Numen Desktop Miner is open-source software.

See the following files for licensing information and usage conditions:

- `LICENSE`
- `TERMS_OF_USE.md`
- `DISCLAIMER.md`
- `THIRD_PARTY_LICENSES.md`

Review binary provenance and third-party license obligations before redistribution.

## Official Links

- Website: https://numen-network.org
- Explorer: https://explorer.numen-network.org
- Wallet: https://wallet.numen-network.org
- GitHub: https://github.com/numen-network
- Telegram: https://t.me/numen_network
- X: https://x.com/NumenOnchain

---

**Your hardware. Your hashrate. Your mining strategy.**

**Built for the Numen community.**
