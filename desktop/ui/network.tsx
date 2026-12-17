import React, { useEffect, useState } from 'react';
const endpoint = 'wss://rpc.numen-network.org';
const genesis = '0x7b7c7b93a0454cf907b400703e67691394db8558bb07d470af3d0ac510d91904';
const difficultyKey = '0x7d15dd66fbf0cbda1d3a651b5e606df259769e16105568cee9f916e870cb6e6f', timeKey = '0xf0c365c3cf59d671eb72da0e7a4113c49f1f0515f462cdcf84e0f1d6045dfcbb';
export function littleEndian(hex: string, bytes: number) { if (!new RegExp('^0x[0-9a-fA-F]{' + (bytes * 2) + '}$').test(hex))
    throw Error('Invalid SCALE storage'); return BigInt('0x' + hex.slice(2).match(/../g)!.reverse().join('')); }
function rpcSession(url: string, work: (rpc: (method: string, params?: any[]) => Promise<any>) => Promise<any>) { return new Promise<any>((resolve, reject) => { const ws = new WebSocket(url); let id = 0; const pending = new Map<number, {
    resolve: Function;
    reject: Function;
}>(); let done = false; const finish = (err: any, value?: any) => { if (done)
    return; done = true; clearTimeout(timer); for (const p of pending.values())
    p.reject(err || Error('Session closed')); pending.clear(); ws.close(); err ? reject(err) : resolve(value); }; const timer = setTimeout(() => finish(Error('RPC timeout')), 12000); ws.onerror = () => finish(Error('RPC unavailable')); ws.onclose = () => finish(Error('RPC closed')); ws.onmessage = e => { try {
    const r = JSON.parse(e.data), p = pending.get(r.id);
    if (p) {
        pending.delete(r.id);
        r.error ? p.reject(Error(r.error.message)) : p.resolve(r.result);
    }
}
catch (e) {
    finish(e);
} }; ws.onopen = () => work((method, params = []) => new Promise((resolve, reject) => { const n = ++id; pending.set(n, { resolve, reject }); ws.send(JSON.stringify({ jsonrpc: '2.0', id: n, method, params })); })).then(v => finish(null, v), finish); }); }
async function read(url: string) { return rpcSession(url, async (rpc) => { const [g, head] = await Promise.all([rpc('chain_getBlockHash', [0]), rpc('chain_getFinalizedHead')]); if (g !== genesis)
    throw Error('Wrong chain'); const header = await rpc('chain_getHeader', [head]); const height = Number(BigInt(header.number)); const oldHeight = Math.max(1, height - 100); const old = await rpc('chain_getBlockHash', [oldHeight]); const [d, t, prev, version] = await Promise.all([rpc('state_getStorage', [difficultyKey, head]), rpc('state_getStorage', [timeKey, head]), rpc('state_getStorage', [timeKey, old]), rpc('state_getRuntimeVersion', [head])]); const diff = littleEndian(d, 32), timestamp = Number(littleEndian(t, 8)), prior = Number(littleEndian(prev, 8)); const seconds = (timestamp - prior) / 1000 / (height - oldHeight); if (!(seconds > 0) || diff <= 0n || Date.now() - timestamp > 300000 || timestamp > Date.now() + 60000)
    throw Error('Stale or invalid chain data'); return { height, diff, seconds, timestamp, version: version.specVersion, source: url === endpoint ? 'Public RPC' : 'Local RPC' }; }); }
const fmt = (n: number) => new Intl.NumberFormat('en-US', { maximumFractionDigits: 2 }).format(n);
function hash(n: number) { const i = Math.min(4, Math.max(0, Math.floor(Math.log10(n) / 3))); return fmt(n / 1000 ** i) + ' ' + ['H/s', 'kH/s', 'MH/s', 'GH/s', 'TH/s'][i]; }
export default function Network({ local = false, rate }: {
    local?: boolean;
    rate?: number;
}) { const [data, setData] = useState<any>(null), [error, setError] = useState('Connecting…'); useEffect(() => { let active = true, t: any; async function poll() { try {
    let d;
    try {
        d = await read(local ? 'ws://127.0.0.1:9944' : endpoint);
    }
    catch (e) {
        if (!local)
            throw e;
        d = await read(endpoint);
    }
    if (active) {
        setData(d);
        setError('');
    }
}
catch (e) {
    if (active) {
        setData(null);
        setError(String(e));
    }
}
finally {
    if (active)
        t = setTimeout(poll, 10000);
} } poll(); return () => { active = false; clearTimeout(t); }; }, [local]); const estimated = data ? Number(data.diff) / data.seconds : 0; const metric = (name: string, value: any) => <article>
        <small>
          {name}
        </small>
        <strong>
          {value ?? '—'}
        </strong>
      </article>; return <section className="network-panel">
        <div className="control-heading">
          <h3>Network statistics</h3>
          {!data && error && <small>{error}</small>}
        </div>
        <div className="overview">
          {metric('Network hashrate (estimate)', data ? hash(estimated) : null)}
          {metric('Difficulty (finalized)', data ? data.diff.toLocaleString('en-US') : null)}
          {metric('Network height', data ? fmt(data.height) : null)}
          {metric('Average block time (100 blocks)', data ? fmt(data.seconds) + ' s' : null)}
          {metric('Network share (estimate)', data && typeof rate === 'number' && rate >= 0 ? ((rate / estimated) * 100).toPrecision(3) + '%' : null)}
        </div>
      </section>; }
