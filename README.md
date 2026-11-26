# Numen Desktop Miner — Electron preview
Windows x64 solo mining GUI. Node and miner Rust sources are retained. No Python desktop runtime. The existing node cross-build CI uses Python for a build-time compatibility patch only.

## Local development
Install Node.js 22. From this directory run `npm install` and `npm run dev` (builds UI and launches Electron). To enable real mining, stage the previously compiled binaries:

```powershell
powershell -ExecutionPolicy Bypass -File .\scripts\Prepare-Local.ps1 -NodeZip "$HOME\Downloads\NumenNode.zip"
```
Adjust ZIP path; optionally pass `-MinerExe` with the full v5.0.2 executable path. Stop other node/miner processes before starting. Existing node data path defaults to `%LOCALAPPDATA%\Numen\node`; verify it in Node settings. Do not run two nodes on the same database. `npm run dist` creates Windows installer and portable EXE after staging binaries. GitHub Actions builds both Rust components and packages Electron.

## Preview limitations
No Windows runtime test performed. CPU clock is Windows CIM reported, not per-core instantaneous frequency. AMD clock telemetry is not implemented. Rewards lists observed finalized authored blocks only, using the PoW digest format; actual payout and historical backfill are not implemented. Windows process termination is not a verified graceful node shutdown; back up node data before testing. Clock reset is attempted on normal stop, not guaranteed after forced application termination. Existing miner safety logic is unchanged. No private keys requested. Dependencies are not lockfile-pinned yet. Existing component licenses are in node/LICENSE and miner/LICENSE; GUI license in desktop/LICENSE.
