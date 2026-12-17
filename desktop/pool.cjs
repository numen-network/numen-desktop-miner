function poolArgs(pool, wallet, worker) {
    const m = /^(http|stratum\+ssl|stratum\+tcp):\/\/([a-zA-Z0-9.-]+):(\d{1,5})\/?$/.exec(pool.trim());
    if (!m || +m[3] < 1 || +m[3] > 65535)
        throw Error('Invalid pool URL');
    const base = `${m[1]}://${m[2]}:${m[3]}`;
    return m[1] === 'http' ? ['--url', `${base}/rpc/${encodeURIComponent(wallet)}/${encodeURIComponent(worker)}`] : ['--url', base, '--user', m[2].toLowerCase() === 'numen.pool.axehub.app' ? wallet : `${wallet}.${worker}`];
}
module.exports = { poolArgs };
const net = require('node:net'), tls = require('node:tls');
async function testPool(pool, wallet, worker) {
    if (require('@polkadot/util-crypto').decodeAddress(wallet.trim()).length !== 32)
        throw Error('Invalid wallet');
    if (!/^[a-zA-Z0-9_-]{1,32}$/.test(worker))
        throw Error('Invalid worker');
    const args = poolArgs(pool, wallet.trim(), worker), url = new URL(args[1]), start = Date.now();
    if (url.protocol === 'http:') {
        const r = await fetch(url, { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'mining_getTask', params: [] }), signal: AbortSignal.timeout(10000) });
        if (!r.ok)
            throw Error('HTTP ' + r.status);
        const j = await r.json();
        if (j.error || !j.result)
            throw Error('Pool did not return a mining task');
        return { latency: Date.now() - start, status: 'Mining task received' };
    }
    return new Promise((resolve, reject) => { const opts = { host: url.hostname, port: Number(url.port) }; const secure = url.protocol === 'stratum+ssl:'; const sock = secure ? tls.connect({ ...opts, servername: url.hostname }) : net.connect(opts); let buf = '', done = false; const finish = (e) => { if (done)
        return; done = true; clearTimeout(timer); sock.destroy(); e ? reject(e) : resolve({ latency: Date.now() - start, status: 'Authorized' }); }; const timer = setTimeout(() => finish(Error('Pool login timeout')), 12000); const send = (id, method, params) => sock.write(JSON.stringify({ id, method, params }) + '\n'); sock.on(secure ? 'secureConnect' : 'connect', () => send(0, 'mining.subscribe', ['numen-miner'])); sock.on('error', finish); sock.on('close', () => finish(Error('Pool closed connection'))); sock.on('data', chunk => { buf += chunk.toString(); if (buf.length > 1048576)
        return finish(Error('Pool response too large')); let i; while ((i = buf.indexOf('\n')) >= 0) {
        const line = buf.slice(0, i);
        buf = buf.slice(i + 1);
        try {
            const j = JSON.parse(line);
            if (j.id === 0) {
                if (j.error || !Array.isArray(j.result))
                    return finish(Error('Subscription refused'));
                send(1, 'mining.authorize', [args[3], 'x']);
            }
            else if (j.id === 1) {
                return finish(j.error || j.result !== true ? Error('Pool authorization refused') : null);
            }
        }
        catch (e) {
            return finish(e);
        }
    } }); });
}
module.exports.testPool = testPool;
