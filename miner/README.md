# Numen Windows Solo Miner 5.0.2 — compact display

Uses the original uploaded upstream modern/legacy PTX and HIP code objects, original geometry source, and v5 adaptive duty/power/temperature controller. No experimental PTX or CUDA Graph live path; no cudarc registry patch required. Solo WS/WSS only, no developer fee. Pool-related dormant upstream modules remain in source but endpoint parser rejects pool URLs.

## Windows

Install Rust and MSVC C++ Build Tools if not already installed. Stop other miners. In PowerShell:

```powershell
powershell -ExecutionPolicy Bypass -File .\Build-Final.ps1
powershell -ExecutionPolicy Bypass -File .\Test-Final.ps1
powershell -ExecutionPolicy Bypass -File .\Start-Final.ps1 -Duty 40 -Power 35 -Batch 5760
```

Default target 67 C, pause 70 C, resume 63 C. `-TargetTemp`, `-TempStop`, `-TempStart`, `-Duty`, `-Power`, `-Batch`, `-Clock` configurable. Power 0 disables software power feedback, batch 0 uses upstream automatic sizing. Clock omitted means driver-managed. Power is a soft target, not a hardware cap. Existing Rust temperature input range 40–85 C and emergency cutoff min(stop+5,85) remain safety constraints. Pipeline queues two launches only at adaptive duty >=80%; otherwise one. `-Serial` forces one. No `-Experimental` or `-Graphs` in this release.

## Compact display

The normal table shows Device, Speed (60-second rolling rate), Duty, Accepted, Rejected, Temp and Power. Candidate counters remain in the API and candidate/error logs remain enabled. To restore verbose task and CUDA timing logs, set `$env:RUST_LOG = "info,numen_miner::rpc=debug,numen_miner::gpu=debug"` before starting; remove it with `Remove-Item Env:RUST_LOG` to restore defaults. Mining and controller logic are unchanged from 5.0.1.

## Candidate diagnostics

GPU hits = returned candidates (not all device hits if multiple per batch); Filtered = failed canonical replay or target; Sent = handed to RPC submitter; RPC errors = request failures; Dropped = no attached link; Accepted/Rejected = node response. API includes these counters. A valid canonical work value is used for the seal, using the full 256-bit nonce. Node controls rewards. No difficulty changes are made to live mining.

Offline self-test uses the actual CUDA kernel with one lane and full nonzero upper nonce limbs, checks difficulty-one readback, exact-target acceptance, zero-target rejection and reports exact canonical matches. It never connects to the node. At least one exact match required, not proof of production retention. `cargo test -p numen-miner` additionally exercises mock candidate routing and controller logic. Retention script reports direct agreement and theoretical neighbor coverage; neighbor recovery is NOT active in the original live kernel. The original first-hit-only buffer remains, with a warning for multiple hits.

## Validation status

Source-only. No Rust toolchain or physical GPU was available in the packaging environment, so compilation, self-test, live node acceptance and performance are not certified. DiffPool rc162 archive contains Linux binaries and documentation, not CUDA/Rust source; no DiffPool binary or proprietary implementation is included. Original upstream approximate GPU calculations can miss canonical candidates. A block cannot be guaranteed in any fixed time.
