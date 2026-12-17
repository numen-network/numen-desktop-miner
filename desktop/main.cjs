const { app, BrowserWindow, ipcMain, Menu, dialog, shell } = require('electron');
const { spawn, execFile } = require('node:child_process');
const fs = require('node:fs'), path = require('node:path'), os = require('node:os'), net = require('node:net');
const { promisify } = require('node:util'), rawRun = require('./clock-helper.cjs').clockRun, WS = require('ws');
async function run(...args) { try {
    return await rawRun(...args);
}
catch (e) {
    e.message = [e.message, e.stdout, e.stderr].filter(Boolean).join('\n');
    throw e;
} }
const tuning = { key: d => [d.backend, d.bus, d.name].join('|') };
const nodeSync = require('./node-sync.cjs');
const { applyAll } = require('./profiles.cjs');
const { normalizeThermal, validateThermal } = require('./thermal.cjs');
const { decodeAddress } = require('@polkadot/util-crypto');
const bin = app.isPackaged ? path.join(process.resourcesPath, 'bin') : path.join(__dirname, 'bin');
const chainSpec = path.join(bin, 'mainnet-raw.json');
const data = path.join(process.env.LOCALAPPDATA || os.homedir(), 'NumenDesktopV2Clean');
fs.mkdirSync(data, { recursive: true });
function load(n, d) { try {
    return JSON.parse(fs.readFileSync(path.join(data, n), 'utf8'));
}
catch {
    return d;
} }
function save(n, v) { const p = path.join(data, n); fs.writeFileSync(p + '.tmp', JSON.stringify(v, null, 2)); fs.renameSync(p + '.tmp', p); }
let settings = { wallet: '', soloReward: 0, mode: 'solo', pool: 'stratum+ssl://eu.rplant.xyz:17189', worker: 'desktop', threads: 0, devices: '', clockMode: 'adaptive', duty: 75, power: 0, batch: 0, clock: 0, clockDevice: 0, target: 75, protect: 80, stop: 80, resume: 72, initialClock: 1800, coreClock: 0, nodeCores: 4, cpuMiningThreads: 0, base: path.join(os.homedir(), 'NumenNodeData'), ...load('settings.json', {}) };
const recommended = { clockMode: 'adaptive', target: 75, protect: 80, stop: 80, resume: 72, duty: 75, initialClock: 1800, coreClock: 0, batch: 0, batchFactor: 1, power: 0, controlMode: 'manual' };
function migrate(p) { p = { ...p, clockMode: 'adaptive', coreClock: 0, duty: p.duty ?? 75 }; return p.protect === undefined ? { ...p, ...recommended, duty: 75 } : { initialClock: 1800, ...p, controlMode: 'manual' }; }
const resetAdaptiveDefaults = settings.adaptiveRevision !== 222;
if (resetAdaptiveDefaults) { settings = {...settings,...recommended,adaptiveRevision:222}; settings.gpuProfiles = Object.fromEntries(Object.entries(settings.gpuProfiles ?? {}).map(([k,v])=>[k,{...v,...recommended}])); }
settings = normalizeThermal(migrate(settings));
// Consent is session-only, never inherited from saved settings.
let sessionTermsAccepted = false;
delete settings.termsAccepted; delete settings.termsAcceptedAt;
settings.gpuProfiles = Object.fromEntries(Object.entries(settings.gpuProfiles ?? {}).map(([k, v]) => [k, normalizeThermal(migrate(v))]));
save("settings.json", settings);
function validateProfile(p) { validateThermal(p); integer(p.duty, 10, 100); if (p.duty % 5 !== 0) throw Error("Duty must be a multiple of 5"); if (![0.5,1,1.5,2].includes(p.batchFactor ?? 1)) throw Error("Invalid batch preset"); integer(p.coreClock ?? 0, 0, 10000); integer(p.initialClock ?? 1800, 600, 3900); integer(p.batch ?? 0, 0, 1000000); integer(p.power ?? 0, 0, 2000); }
let history = load('rewards.json', {}), node = null, miner = null, clock = null, account = null, cursor = null, busy = false, acting = false, quitting = false;
let cpuSensorBusy = false;
async function pollCpuSensor() {
    if (cpuSensorBusy || quitting)
        return;
    cpuSensorBusy = true;
    try {
        const script = `$ErrorActionPreference='Stop'; $p=Get-CimInstance Win32_PerfFormattedData_Counters_ProcessorInformation | Where-Object Name -eq '_Total'; ConvertTo-Json -InputObject @{clock=$p.ActualFrequency} -Compress`;
        const r = await run('powershell.exe', ['-NoProfile', '-NonInteractive', '-Command', script], { windowsHide: true, timeout: 5000 });
        const v = JSON.parse(r.stdout);
        state.cpuClock = Number.isFinite(v.clock) && v.clock > 0 ? v.clock : null;
        state.cpuClockAt = Date.now();
    }
    catch {
        state.cpuClock = null;
    }
    finally {
        cpuSensorBusy = false;
    }
}
function nodeThreads(s) { return integer(Number(s.nodeCores) || Math.min(4, os.cpus().length), 1, os.cpus().length); }
function cpuAllocation(s, mode = s.mode) { if (s[mode + "CpuEnabled"] === false)
    return 0; const total = os.cpus().length; const n = Number(integer(s[mode + "CpuThreads"] ?? s.cpuMiningThreads ?? 0, 0, mode === "pool" ? total : total - nodeThreads(s))); if (n && total > 63)
    throw Error('CPU allocation supports up to 63 logical processors'); return n; }
let rpcFailures = 0;
let poolProof = null;
let soloResume = null, soloReady = 0, unsyncedSince = 0;
let usage = load('mining-time.json', { solo: 0, pool: 0, total: 0 });
let sessionEnergy = 0, sessionHashes = 0;
let sessionBlockBaseline = 0;
let uptimeMs = 0, uptimeTick = null, uptimeCounts = null;
function updateUptime(summary) {
    const now = performance.now();
    const counts = (summary?.devices ?? []).reduce((a,d) => a + Number(d.scanned ?? 0), 0);
    if (miner && state.gpu === "Running" && uptimeCounts !== null && counts > uptimeCounts && uptimeTick !== null) {
        const dt = now - uptimeTick;
        if (dt > 0 && dt <= 3000) uptimeMs += dt;
    }
    uptimeTick = now; uptimeCounts = summary ? counts : null;
}
let sessionTime = 0, lastSample = null, sessionRemote = { solo: 0, pool: 0 };
function sampleTime() { const now = Date.now(), mode = state.miningMode; const summary = state.summary; const scanned = (summary?.devices ?? []).reduce((a, d) => a + Number(d.scanned ?? 0), 0); const remotes = summary?.remotes ?? []; const counts = mode === 'multi' ? [Number(remotes[0]?.scanned ?? 0), Number(remotes[1]?.scanned ?? 0)] : [mode === 'solo' ? scanned : 0, mode === 'pool' ? scanned : 0]; if (miner && state.gpu === 'Running' && ['solo', 'pool', 'multi'].includes(mode) && summary && lastSample?.mode === mode && lastSample?.pid === miner.pid) {
    const dt = now - lastSample.now;
    const solo = counts[0] > lastSample.counts[0], pool = counts[1] > lastSample.counts[1];
    if (dt > 0 && dt <= 15000 && (solo || pool)) {
        if (solo) {
            usage.solo += dt;
            sessionRemote.solo += dt;
        }
        if (pool) {
            usage.pool += dt;
            sessionRemote.pool += dt;
        }
        usage.total += dt;
        sessionTime += dt;
        sessionHashes += Math.max(0, counts[0]-lastSample.counts[0]) + Math.max(0, counts[1]-lastSample.counts[1]);
        sessionEnergy += (summary.devices ?? []).filter(d=>d.name.startsWith("gpu") && Number.isFinite(d.power)).reduce((a,d)=>a+d.power,0)*dt/3600000000;
        save('mining-time.json', usage);
    }
} lastSample = miner && summary ? { now, mode, counts, pid: miner.pid } : null; }
// Application-session counters, never persisted. Each miner run has its own baseline.
const sessionVerdicts = { found: 0, blocks: 0, soloRejected: 0, stale: 0, submitErrors: 0, accepted: 0, rejected: 0, poolFound: 0, poolStale: 0, poolErrors: 0, poolUnknown: 0 };
let verdictBaseline = { found: 0, blocks: 0, soloRejected: 0, stale: 0, submitErrors: 0, accepted: 0, rejected: 0, poolFound: 0, poolStale: 0, poolErrors: 0, poolUnknown: 0 };
function collectVerdicts(summary, mode) {
    const r = summary?.remotes;
    if (!Array.isArray(r))
        return;
    const solo = mode === 'solo' || mode === 'multi' ? r[0] : null;
    const pool = mode === 'pool' ? r[0] : mode === 'multi' ? r[1] : null;
    const next = { found: solo?.found ?? 0, blocks: solo?.accepted ?? 0, soloRejected: solo?.rejected ?? 0, stale: solo?.stale ?? 0, submitErrors: solo?.submit_errors ?? 0, accepted: pool?.accepted ?? 0, rejected: pool?.rejected ?? 0, poolFound: pool?.found ?? 0, poolStale: pool?.stale ?? 0, poolErrors: pool?.submit_errors ?? 0, poolUnknown: pool?.unknown ?? 0 };
    for (const k of Object.keys(next)) {
        if (Number.isSafeInteger(next[k]) && next[k] >= verdictBaseline[k]) {
            sessionVerdicts[k] += next[k] - verdictBaseline[k];
            verdictBaseline[k] = next[k];
        }
    }
}
let state = { sessionVerdicts, node: 'Stopped', gpu: 'Stopped', synced: false, logs: [], logStreams: { node: [], gpu: [] }, hardware: [], cpu: [], summary: null };
function log(s, kind) { const line = String(s).slice(0, 3000); state.logs.push(line); if (state.logs.length > 250)
    state.logs.shift(); if (kind && state.logStreams[kind]) {
    const a = state.logStreams[kind];
    a.push(line);
    if (a.length > 500)
        a.shift();
} }
function rpc(method, params = []) { return new Promise((resolve, reject) => { const w = new WS('ws://127.0.0.1:9944'); const t = setTimeout(() => { w.terminate(); reject(Error('RPC timeout')); }, 5000); w.on('open', () => w.send(JSON.stringify({ jsonrpc: '2.0', id: 1, method, params }))); w.on('message', b => { clearTimeout(t); w.close(); try {
    const r = JSON.parse(b);
    r.error ? reject(Error(JSON.stringify(r.error))) : resolve(r.result);
}
catch (e) {
    reject(e);
} }); w.on('error', e => { clearTimeout(t); reject(e); }); }); }
function portFree(port) { return new Promise((resolve, reject) => { const s = net.createServer(); s.once('error', () => reject(Error(`Port ${port} already in use. Stop the existing process first.`))); s.listen(port, '127.0.0.1', () => s.close(resolve)); }); }
function launch(exe, args, kind, profileEnv = {}) { const file = path.join(bin, exe); if (!fs.existsSync(file))
    throw Error('Missing runtime: ' + exe + ' — use the complete Windows release artifact (node and miner included)'); const env = { ...process.env }; for (const k of Object.keys(env))
    if (k.startsWith('NUMEN_'))
        delete env[k]; Object.assign(env, profileEnv); state.lastError = null; const p = spawn(file, args, { cwd: bin, windowsHide: true, env, stdio: ['ignore', 'pipe', 'pipe'] }); for (const stream of [p.stdout, p.stderr])
    stream.on('data', b => { const message = b.toString(); log(kind + ': ' + message, kind); if (kind === 'gpu' && message.includes('thermal shutdown at')) { p.thermalShutdown = true; state.lastError = 'Thermal shutdown: mining stopped. Manual restart required.'; } }); p.on('error', e => { log(e.message, kind); state.lastError = e.message; }); return p; }
async function stop(p) { if (!p || p.exitCode !== null || p.signalCode !== null)
    return; await new Promise(resolve => { const t = setTimeout(resolve, 5000); p.once('close', () => { clearTimeout(t); resolve(); }); p.kill(); }); }
const lockedClocks = new Set();
const adaptive = new (require('./adaptive.cjs').Adaptive)({ run, locked: lockedClocks, log: s => log(s, 'gpu') });
async function reset() { await adaptive.clear(); for (const id of [...lockedClocks]) {
    try {
        await run('nvidia-smi', ['-i', id, '-rgc'], { windowsHide: true, timeout: 5000 });
        lockedClocks.delete(id);
    }
    catch (e) {
        log('Clock reset failed for ' + id + ': ' + e.message, 'gpu');
    }
} }
async function stopGPU() { lastSample = null; soloResume = null; soloReady = 0; const p = miner; if (p) {
    try {
        const last = await (await fetch('http://127.0.0.1:4068/summary', { signal: AbortSignal.timeout(1000) })).json();
        if (miner === p)
            collectVerdicts(last, state.miningMode);
    }
    catch { }
} miner = null; await stop(p); await reset(); state.gpu = 'Stopped'; state.miningMode = null; state.summary = null; state.clockControl = []; }
async function stopNode() { if (state.miningMode !== 'pool' || quitting)
    await stopGPU(); const p = node; node = null; await stop(p); state.node = 'Stopped'; state.synced = false; state.height = null; state.highest = null; state.networkHeight = null; }
function integer(v, min, max) { const n = Number(v); if (!Number.isSafeInteger(n) || n < min || n > max)
    throw Error('Invalid numeric setting'); return String(n); }
async function detectDisplayAdapters() {
    const script = '[Console]::OutputEncoding=[System.Text.Encoding]::UTF8; ConvertTo-Json -InputObject @(Get-CimInstance Win32_VideoController | Select-Object Name,DriverVersion,Status,PNPDeviceID) -Compress';
    try {
        const r = await run('powershell.exe', ['-NoProfile', '-NonInteractive', '-Command', script], { windowsHide: true, timeout: 10000 });
        state.displayAdapters = [JSON.parse(r.stdout)].flat().filter(x => x && x.Name);
        state.adapterError = null;
    }
    catch (e) {
        state.adapterError = e.message;
    }
}
async function detectMiningDevices() { await detectDisplayAdapters(); const r = await run(path.join(bin, 'numen-miner.exe'), ['devices'], { windowsHide: true, timeout: 10000 }); state.detected = r.stdout; state.miningDevices = r.stdout.split(/\r?\n/).map(line => line.split(/[|│]/).map(x => x.trim()).filter(Boolean)).filter(c => c.length === 7 && /^\d+$/.test(c[0]) && c[3] !== 'unsupported').map(c => ({ id: Number(c[0]), name: c[1], bus: c[2], backend: /^\d+\.\d+$/.test(c[3]) ? 'CUDA' : 'HIP', memory: c[5], defaultBatch: Number(c[6]) })); return state.miningDevices; }
async function action(name, s) { if (acting)
    throw Error('Operation in progress'); acting = true; try {
    if (name === 'acceptTerms') { sessionTermsAccepted = true; return; }
    if (['startGPU','startNode','bench','tune'].includes(name) && !sessionTermsAccepted) throw Error('Accept Terms of Use first');
    if (s) { delete s.termsAccepted; delete s.termsAcceptedAt; }
    if (name === 'setRatio') {
        if (!sessionTermsAccepted) throw Error('Accept Terms of Use first');
        const percent=integer(s.percent,0,100); const key=s.key;
        const d=state.miningDevices?.find(d=>tuning.key(d)===key);
        if(key!=='cpu' && !d) throw Error('Unknown device');
        if(miner) {
            if(state.miningMode!=='multi') throw Error('Multi-Remote required');
            const r=await fetch('http://127.0.0.1:4068/ratio',{method:'POST',headers:{'content-type':'application/json','x-numen-token':adaptive.token},body:JSON.stringify({device:key==='cpu'?'cpu':`gpu${d.id}`,percent}),signal:AbortSignal.timeout(2000)});
            if(!r.ok) throw Error('Live allocation failed: '+r.status);
        }
        if(key==='cpu') settings.cpuSoloPercent=percent; else settings.remoteRatios={...settings.remoteRatios,[key]:percent};
        save('settings.json',settings); return;
    }
    if (name === 'clearLogs') {
        if (!['node', 'gpu'].includes(s?.stream))
            throw Error('Invalid log stream');
        state.logStreams[s.stream] = [];
        return;
    }
    if (name === 'stopNode')
        return await stopNode();
    if (name === 'stopGPU')
        return await stopGPU();
    if (name === 'disconnectPool') {
        if (miner)
            throw Error('Stop mining before disconnecting');
        poolProof = null;
        state.poolTest = null;
        return;
    }
    if (name === 'testPool') {
        if (miner)
            throw Error('Stop mining before testing');
        poolProof = null;
        state.poolTest = null;
        const result = await require('./pool.cjs').testPool(s.pool, s.wallet, s.worker);
        poolProof = JSON.stringify([s.pool, s.wallet, s.worker]);
        state.poolTest = { ...result, key: poolProof };
        return;
    }
    if (name === 'detect') {
        await detectMiningDevices();
        return;
    }
    if (!['startNode', 'startGPU', 'bench', 'tune', 'save'].includes(name))
        throw Error('Unknown action');
    if (s?.base !== undefined && (typeof s.base !== 'string' || !path.isAbsolute(s.base)))
        throw Error('Node data directory must be an absolute path');
    if (node && s?.base !== undefined && path.resolve(s.base) !== path.resolve(settings.base))
        throw Error('Stop the node before changing its data directory');
    if (name === 'save') {
        const { applyAllGpuProfiles, ...incoming } = s ?? {};
        let next = normalizeThermal({ ...settings, ...incoming, clock: 0, clockDevice: 0 });
        next.gpuProfiles = Object.fromEntries(Object.entries(next.gpuProfiles ?? {}).map(([k,v])=>[k,normalizeThermal({...v,protect:v.protect??next.protect,target:v.target??next.target})]));
        if (applyAllGpuProfiles) {
            const found = await detectMiningDevices();
            next = applyAll(next, found, tuning.key);
            next.gpuProfiles = Object.fromEntries(Object.entries(next.gpuProfiles).map(([k,v])=>[k,normalizeThermal({...v,target:v.target??next.target,protect:v.protect??next.protect})]));
            log('Applied All GPUs settings to ' + Object.keys(next.gpuProfiles).length + ' profiles', 'gpu');
        }
        nodeThreads(next); cpuAllocation(next, 'pool');
        if (node && nodeThreads(next) !== state.nodeCores) throw Error('Stop node before changing node threads');
        validateProfile(next);
        for (const p of Object.values(next.gpuProfiles ?? {}))
            validateProfile({ ...next, ...p });
        if (miner) {
            await adaptive.pending;
            const summary = await (await fetch('http://127.0.0.1:4068/summary', {signal: AbortSignal.timeout(2000)})).json();
            for (const x of adaptive.items) {
                const p = {...next, ...next.gpuProfiles?.[tuning.key(x.d)]};
                await adaptive.applyProfile(x, p, summary);
                for (const [k,v] of Object.entries({DUTY:p.duty,MIN_DUTY:p.duty,TEMP:p.stop,PROTECT:p.protect,OPERATING:p.target,RESUME:p.resume,BATCH:x.batch})) state.appliedProfiles[`gpu${x.d.id}_${k}`]=String(v);
            }
        }
        settings = { ...next, adaptiveRevision: 222, clockMode: 'adaptive', coreClock: 0, gpuProfiles: Object.fromEntries(Object.entries(next.gpuProfiles ?? {}).map(([k, v]) => [k, { ...v, clockMode: 'adaptive', coreClock: 0 }])) };
        save('settings.json', settings);
        log('Saved GPU profiles: ' + JSON.stringify(settings.gpuProfiles ?? {}), 'gpu');
    }
    else {
        const { gpuProfiles, duty, stop, power, batch, performance, controlMode, target, protect, resume, initialClock, coreClock, clockMode, ...rest } = s ?? {};
        settings = { ...settings, ...rest, clock: 0, clockDevice: 0 };
        save('settings.json', settings);
    }
    if (name === 'save') {
        soloResume = null;
        soloReady = 0;
        return;
    }
    if (name === 'startNode') {
        if (node)
            return;
        if (miner && (state.miningMode !== 'pool' || state.cpuMiningThreads > 0))
            throw Error('Stop mining before starting node');
        const a = decodeAddress(settings.wallet.trim());
        if (a.length !== 32)
            throw Error('Invalid wallet');
        await portFree(9944);
        if (!fs.existsSync(chainSpec))
            throw Error('Missing mainnet chain spec — npm run prepare:runtime');
        const args = ['--chain', chainSpec, '--base-path', path.resolve(settings.base), '--miner', settings.wallet.trim(), '--rpc-port', '9944', '--rpc-methods', 'Unsafe', '--node-miner', String(nodeThreads(settings))];
        account = Buffer.from(a).toString('hex');
        cursor = null;
        rpcFailures = 0;
        state.synced = false;
        state.height = null;
        state.highest = null;
        state.networkHeight = null;
        node = launch('numen.exe', args, 'node');
        const p = node;
        state.nodeCores = nodeThreads(settings);
        p.once('close', () => { if (node === p) {
            node = null;
            state.synced = false;
            state.node = 'Stopped';
            state.height = null;
            state.highest = null;
            state.networkHeight = null;
            if (state.miningMode === 'solo')
                stopGPU();
        } });
        node.rewardWallet = settings.wallet.trim();
        state.node = 'Starting';
        return;
    }
    if (miner)
        throw Error('Stop active mining first');
    await reset();
    if (['tune', 'startGPU', 'bench'].includes(name)) {
        const found = settings[settings.mode + 'GpuEnabled'] === false || settings.devices === 'none' ? [] : await detectMiningDevices();
        if (settings[settings.mode + 'GpuEnabled'] !== false && settings.devices !== '' && settings.devices !== 'none' && Array.isArray(settings.gpuKeys)) {
            const ids = found.filter(d => settings.gpuKeys.includes(tuning.key(d))).map(d => d.id);
            if (ids.length !== settings.gpuKeys.length || !ids.length)
                throw Error('Selected GPUs missing or none selected. Refresh and select again.');
            settings.devices = ids.join(',');
        }
        if ((settings.devices === 'none' || settings[settings.mode + 'GpuEnabled'] === false) && !cpuAllocation(settings))
            throw Error('Select a GPU or enable CPU mining');
    }
    if (name === 'tune')
        throw Error('Benchmark disabled in stability release');
    const mode = name === 'bench' ? 'bench' : settings.mode;
    if (mode === 'pool' && node)
        await stopNode();
    sessionBlockBaseline = sessionVerdicts.blocks;
    uptimeMs = 0; uptimeTick = null; uptimeCounts = null;
    sessionTime = 0; sessionEnergy = 0; sessionHashes = 0;
    sessionRemote = { solo: 0, pool: 0 };
    lastSample = null;
    if (!['solo', 'pool', 'multi', 'bench'].includes(mode))
        throw Error('Invalid mode');
    if (['solo', 'multi'].includes(mode) && (!node || !state.synced))
        throw Error('Start and synchronize node first');
    if (['solo', 'multi'].includes(mode) && settings.wallet.trim() !== node.rewardWallet)
        throw Error('Reward wallet changed: restart node first');
    await portFree(4068);
    const v = k => integer(settings[k], 0, 4294967295);
    if (settings.devices !== '' && settings.devices !== 'none' && !/^\d+(,\d+)*$/.test(settings.devices))
        throw Error('Select at least one supported GPU');
    const available = settings[mode + "GpuEnabled"] === false || settings.devices === 'none' ? [] : await detectMiningDevices();
    let cpuCount = cpuAllocation(settings, mode);
    if (mode === 'pool' && cpuCount && node)
        throw Error('Stop local Node before Pool CPU mining');
    if (!available.length && !cpuCount)
        throw Error('No supported mining GPUs found');
    state.cpuWarning = cpuCount ? 'CPU temperature monitoring disabled; OS/hardware protection only.' : null;
    if (settings[mode + 'GpuEnabled'] !== false && settings.devices && settings.devices !== 'none' && settings.devices.split(',').some(id => !available.some(d => String(d.id) === id)))
        throw Error('GPU selection changed. Refresh devices and select again.');
    const stopTemp = integer(Number(settings.stop), 55, 85);
    const args = ['--desktop-profiles'];
    if (!available.length || settings.devices === 'none')
        args.push('--no-gpu');
    else
        args.push('--devices', settings.devices || available.map(d => d.id).join(','));
    const ds = available.filter(d => !settings.devices || settings.devices.split(',').includes(String(d.id)));
    {
        const batches = ds.map(d => { const p = normalizeThermal({ ...settings, ...settings.gpuProfiles?.[tuning.key(d)] }); validateProfile(p); return Math.min(1000000, Math.round(d.defaultBatch * 2)); });
        if (batches.some(b => !Number.isSafeInteger(b) || b < 1 || b > 1000000))
            throw Error('Invalid batch');
        if (batches.length)
            args.push('--batch', batches.join(','));
    }
    if (mode === 'bench') {
        throw Error('Use live mining to measure performance with temperature protection');
    }
    else {
        args.push('--temp-stop', stopTemp, '--temp-start', String(settings.resume), '--target-temp', String(settings.target), '--api-port', '4068', '--report-interval', '5');
    }
    if (mode === 'bench') { }
    else if (mode === 'pool') {
        if (poolProof !== JSON.stringify([settings.pool, settings.wallet, settings.worker]))
            throw Error('Test pool connection first');
        if (decodeAddress(settings.wallet.trim()).length !== 32)
            throw Error('Invalid wallet');
        if (!/^[a-zA-Z0-9_-]{1,32}$/.test(settings.worker))
            throw Error('Invalid worker');
        args.push(...require('./pool.cjs').poolArgs(settings.pool, settings.wallet.trim(), settings.worker));
    }
    else {
        args.push('--url', 'ws://127.0.0.1:9944');
        if (mode === 'multi') {
            if (poolProof !== JSON.stringify([settings.pool, settings.wallet, settings.worker]))
                throw Error('Test pool connection first');
            const pa = require('./pool.cjs').poolArgs(settings.pool, settings.wallet.trim(), settings.worker);
            args.push('--second-url', pa[1], ...pa.slice(2));
        }
    }
    if (cpuCount)
        args.push('--cpu-threads', String(cpuCount), '--cpu-offset', String(mode === 'pool' ? 0 : nodeThreads(settings)), '--cpu-os-protection');
    state.cpuMiningThreads = cpuCount;
    log(`Mining selection: ${mode}, CPU ${cpuCount} threads, GPU ${ds.length} devices`, 'gpu');
    try {
        log('GPU thermal protection; adaptive GPU control', 'gpu');
        const profileEnv = { NUMEN_TUNE_TOKEN: require("node:crypto").randomBytes(32).toString("hex") };
        adaptive.token = profileEnv.NUMEN_TUNE_TOKEN;
        if (mode === 'multi') {
            profileEnv.NUMEN_REMOTE_cpu_PRIMARY = integer(settings.cpuSoloPercent ?? 50, 0, 100);
            for (const d of ds)
                profileEnv[`NUMEN_REMOTE_gpu${d.id}_PRIMARY`] = integer(settings.remoteRatios?.[tuning.key(d)] ?? 50, 0, 100);
        }
        if (mode === 'solo') {
            log('Solo: bounded GPU pipeline; stale work tracked', 'gpu');
        }
        for (const d of ds) {
            const p = normalizeThermal({ ...settings, ...settings.gpuProfiles?.[tuning.key(d)], mode });
            p.clockMode = 'adaptive';
            p.initialClock = p.initialClock || 1800;
            p.duty = p.duty ?? 75;
            p.coreClock = 0;
            p.power = 0;
            validateProfile(p);
            {
                try {
                    if (d.backend === 'CUDA')
                        await adaptive.add(d, p);
                    else if (d.backend === 'HIP')
                        await adaptive.addAMD(d, p);
                    else
                        throw Error('Fixed clock backend unavailable');
                }
                catch (e) {
                    throw Error('Fixed clock unavailable: ' + e.message);
                }
            }
            const batch = Math.min(1000000, Math.round(d.defaultBatch * (p.batchFactor || 1)));
            const item = adaptive.items.find(x => x.d.id === d.id); if(item) { item.batch = batch; item.duty = p.duty; item.checked = undefined; }
            for (const [k, v] of Object.entries({ BATCH: batch, DUTY: p.duty, MIN_DUTY: p.duty, TEMP: p.stop, PROTECT: p.protect, OPERATING: p.target, RESUME: p.resume, POWER: 0, MANUAL: 0, ADAPTIVE: 1 }))
                profileEnv[`NUMEN_PROFILE_gpu${d.id}_${k}`] = String(v);
        }
        if (mode === 'solo' || mode === 'multi') {
            try { const t = await run('w32tm.exe', ['/query', '/status'], { windowsHide: true, timeout: 5000 }); log('Windows Time status: ' + t.stdout.trim(), 'gpu'); }
            catch (e) { log('Windows Time status unavailable; verify system clock synchronization.', 'gpu'); }
        }
        const check = await run(path.join(bin, 'numen-miner.exe'), ['--version'], { windowsHide: true, timeout: 5000 });
        if (!check.stdout.split(/\s+/).includes(require('../package.json').version))
            throw Error('Wrong miner version. Run install.ps1');
        state.appliedProfiles = Object.fromEntries(Object.entries(profileEnv).filter(([k]) => k !== 'NUMEN_TUNE_TOKEN').map(([k, v]) => [k.replace('NUMEN_PROFILE_', ''), v]));
        log('Applied launch profiles: ' + JSON.stringify(state.appliedProfiles), 'gpu');
        verdictBaseline = { found: 0, blocks: 0, soloRejected: 0, stale: 0, submitErrors: 0, accepted: 0, rejected: 0, poolFound: 0, poolStale: 0, poolErrors: 0, poolUnknown: 0 };
        for (const x of adaptive.items) { x.checked = Date.now(); x.lastTemp = undefined; }
        miner = launch('numen-miner.exe', args, 'gpu', profileEnv);
        sessionTime = 0; lastSample = null;
        const p = miner;
        p.once('close', () => { if (miner === p) {
            miner = null;
            state.gpu = 'Stopped';
            soloResume = null; soloReady = 0;
            state.miningMode = null;
            state.summary = null;
            state.clockControl = [];
            reset();
        } });
        state.gpu = 'Running';
        state.miningMode = mode;
        unsyncedSince = 0;
    }
    catch (e) {
        await reset();
        throw e;
    }
}
finally {
    acting = false;
} }
let tuneBusy = false;
let tuneFailures = 0;
async function pollTune() { if (tuneBusy || !miner || acting || quitting)
    return; tuneBusy = true; const active = miner; try {
    const summary = await (await fetch('http://127.0.0.1:4068/summary', { signal: AbortSignal.timeout(1000) })).json();
    if (miner !== active || acting || quitting)
        return;
    updateUptime(summary);
    await adaptive.tick(summary, state.hardware);
    tuneFailures = 0;
    state.clockControl = adaptive.snapshot();
    state.miningUptime = sessionTime;
}
catch (e) {
    uptimeTick = null; uptimeCounts = null;
    if (miner === active && !acting && !quitting && ++tuneFailures >= 5) {
        log('Adaptive failed: ' + e.message, 'gpu');
        await stopGPU();
    }
}
finally {
    tuneBusy = false;
} }
async function poll() { if (busy || quitting)
    return; busy = true; try {
    const hw = await Promise.allSettled([run('nvidia-smi', ['--query-gpu=index,name,clocks.gr,clocks.mem,temperature.gpu,power.draw,utilization.gpu,memory.used,memory.total,pci.bus_id', '--format=csv,noheader,nounits'], { windowsHide: true, timeout: 3000 }), run('powershell.exe', ['-NoProfile', '-NonInteractive', '-Command', 'ConvertTo-Json -InputObject @(Get-CimInstance Win32_Processor | Select-Object Name,CurrentClockSpeed,LoadPercentage,NumberOfCores,NumberOfLogicalProcessors,MaxClockSpeed) -Compress'], { windowsHide: true, timeout: 5000 })]);
    state.hardware = hw[0].status === 'fulfilled' ? hw[0].value.stdout.trim().split(/\r?\n/).map(x => x.split(',').map(y => y.trim())) : [];
    try {
        state.cpu = [JSON.parse(hw[1].value.stdout)].flat();
        const now = os.cpus();
        if (state.cpuTicks) {
            state.coreLoads = now.map((c, i) => { const prev = state.cpuTicks[i]; if (!prev)
                return null; const total = Object.keys(c.times).reduce((a, k) => a + c.times[k] - prev.times[k], 0); return total > 0 ? Math.round(100 * (1 - (c.times.idle - prev.times.idle) / total)) : null; });
            state.systemCpu = state.coreLoads.filter(x => x !== null).reduce((a, b) => a + b, 0) / Math.max(1, state.coreLoads.filter(x => x !== null).length);
        }
        state.cpuTicks = now;
        if (node) {
            try {
                const r = await run("powershell.exe", ["-NoProfile", "-NonInteractive", "-Command", `(Get-Process -Id ${node.pid} -ErrorAction Stop).TotalProcessorTime.TotalSeconds.ToString([Globalization.CultureInfo]::InvariantCulture)`], { windowsHide: true, timeout: 3000 });
                const t = Date.now(), v = Number(r.stdout.trim());
                if (state.nodeSample?.pid === node.pid && t > state.nodeSample.t)
                    state.nodeCpu = Math.max(0, Math.min(100, 100 * (v - state.nodeSample.v) / ((t - state.nodeSample.t) / 1000) / now.length));
                state.nodeSample = { pid: node.pid, t, v };
            }
            catch {
                state.nodeCpu = null;
            }
        }
        else {
            state.nodeCpu = null;
            state.nodeSample = null;
        }
    }
    catch {
        state.cpu = [];
    }
    if (node) {
        const activeNode = node;
        try {
            const [h, s, f, local, remote] = await Promise.all([rpc('system_health'), rpc('system_syncState'), rpc('chain_getFinalizedHead'), rpc('chain_getHeader'), nodeSync.networkHeight().catch(() => null)]);
            const final = nodeSync.height(await rpc('chain_getHeader', [f]));
            if (node !== activeNode)
                return;
            Object.assign(state, nodeSync.syncStatus(h, nodeSync.height(local), s.highestBlock, remote), { final });
            rpcFailures = 0;
            if (state.synced && account) {
                try {
                    if (cursor === null)
                        cursor = final;
                    for (let n = cursor + 1; n <= Math.min(final, cursor + 15); n++) {
                        const hash = await rpc('chain_getBlockHash', [n]);
                        const header = await rpc('chain_getHeader', [hash]);
                        if (header.digest.logs.some(x => x.toLowerCase() === '0x06706f775f80' + account)) {
                            if (!history[hash]) { history[hash] = { height: n, hash, account, observed: new Date().toISOString() }; log(`Finalized wallet-authored block #${n} ${hash}`, 'node'); }
                            save('rewards.json', history);
                        }
                        cursor = n;
                    }
                }
                catch (e) {
                    log('Reward scan: ' + e.message, 'node');
                }
            }
        }
        catch (e) {
            if (node !== activeNode)
                return;
            state.highest = null;
            state.networkHeight = null;
            rpcFailures++;
            log('RPC status failure ' + rpcFailures + ': ' + e.message, 'node');
            if (rpcFailures >= 3) {
                state.synced = false;
                state.node = 'RPC waiting';
            }
        }
    }
    if (miner) {
        try {
            const activeMiner = miner;
            const summary = await (await fetch('http://127.0.0.1:4068/summary', { signal: AbortSignal.timeout(2000) })).json();
            if (miner === activeMiner) {
                state.summary = summary;
                collectVerdicts(summary, state.miningMode);
            }
        }
        catch {
            state.summary = null;
        }
    }
}
finally {
    try {
        sampleTime();
    }
    catch (e) {
        log("Mining time: " + e.message, "gpu");
    }
    busy = false;
} }
ipcMain.handle('chooseNodeFolder', async (event, current) => { if (node || acting)
    throw Error('Stop the node before changing its data directory'); const options = { title: 'Select existing Numen node data directory', properties: ['openDirectory'] }; if (typeof current === 'string' && path.isAbsolute(current) && fs.existsSync(current))
    options.defaultPath = current; const win = BrowserWindow.fromWebContents(event.sender); const r = win ? await dialog.showOpenDialog(win, options) : await dialog.showOpenDialog(options); return r.canceled ? null : r.filePaths[0]; });
ipcMain.handle('openNodeFolder', async (_, folder) => { if (typeof folder !== 'string' || !path.isAbsolute(folder) || !fs.existsSync(folder) || !fs.statSync(folder).isDirectory())
    throw Error('Select an existing directory first'); const err = await shell.openPath(folder); if (err)
    throw Error(err); });
ipcMain.handle('get', () => ({ ...state, usage, uptimeMs, sessionTime, sessionEnergy, sessionHashes, sessionRemote, soloStats: { dailyEstimate: sessionRemote.solo > 0 && Number.isFinite(Number(settings.soloReward)) && Number(settings.soloReward) > 0 ? (sessionVerdicts.blocks - sessionBlockBaseline) * 86400000 / sessionRemote.solo * Number(settings.soloReward) : null, blocksPerHour: sessionRemote.solo > 0 ? (sessionVerdicts.blocks - sessionBlockBaseline) * 3600000 / sessionRemote.solo : null, secondsPerBlock: sessionVerdicts.blocks > sessionBlockBaseline ? sessionRemote.solo / 1000 / (sessionVerdicts.blocks - sessionBlockBaseline) : null }, finalizedMined: account ? Object.values(history).filter(r => r.account === account).length : null, settings: {...settings, termsAccepted: sessionTermsAccepted ? '2.0-2' : null}, rewards: Object.values(history).filter(r => !account || r.account === account), threads: os.cpus().length, nodeCores: node ? state.nodeCores : null }));
ipcMain.handle('action', (_, n, s) => action(n, s));
if (!app.requestSingleInstanceLock())
    app.quit();
else
    app.whenReady().then(() => { Menu.setApplicationMenu(null); const w = new BrowserWindow({ icon: path.join(__dirname, 'assets', 'numen.ico'), autoHideMenuBar: true, width: 1100, height: 760, minWidth: 800, minHeight: 600, backgroundColor: '#10151e', webPreferences: { preload: path.join(__dirname, 'preload.cjs'), contextIsolation: true, nodeIntegration: false, sandbox: true } }); w.webContents.setWindowOpenHandler(() => ({ action: 'deny' })); w.webContents.on('will-navigate', e => e.preventDefault()); w.loadFile(path.join(__dirname, 'web', 'index.html')); setInterval(poll, 5000); setInterval(pollTune, 1000); setInterval(pollCpuSensor, 10000); pollCpuSensor(); poll(); detectMiningDevices().catch(e => log('GPU detection: ' + e.message, 'gpu')); });
app.on('window-all-closed', () => app.quit());
app.on('before-quit', e => { if (!quitting) {
    e.preventDefault();
    quitting = true;
    stopNode().finally(() => { require('./clock-helper.cjs').close(); app.quit(); });
} });
