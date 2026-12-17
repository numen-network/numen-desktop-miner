const path = require('node:path');
async function open(d, run, initialClock = 2100) {
    if (process.platform !== 'win32')
        throw Error('AMD Windows control only');
    const m = String(d.bus).match(/(?:^|:)([\da-f]{2}):([\da-f]{2})\.0$/i);
    if (!m)
        throw Error('AMD PCI mapping unavailable');
    const script = path.join(__dirname, 'amd-clock.ps1').replace('app.asar' + path.sep, 'app.asar.unpacked' + path.sep);
    const call = async (action, extra = []) => run('powershell.exe', ['-NoProfile', '-NonInteractive', '-File', script, '-Bus', String(parseInt(m[1], 16)), '-Device', String(parseInt(m[2], 16)), '-Action', action, ...extra], { windowsHide: true, timeout: 20000 });
    const p = JSON.parse((await call('probe')).stdout);
    if (!Number.isInteger(p.min) || !Number.isInteger(p.max) || p.min > p.max || p.min > initialClock || !p.original)
        throw Error('AMD clock range unavailable');
    const max = Math.min(p.max, p.current);
    if (max < p.min)
        throw Error('Invalid AMD current range');
    return { min: p.min, max, initial: Math.min(initialClock, max), set: async (v) => {
            if (!Number.isInteger(v) || v < p.min || v > max)
                throw Error('AMD clock outside session range');
            await call('set', ['-MHz', String(v)]);
        }, restore: () => call('restore', ['-Original', p.original]) };
}
module.exports = { open };
