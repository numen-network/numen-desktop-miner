const ENDPOINT = 'https://rpc.numen-network.org/';
function height(header) {
    if (typeof header?.number !== 'string' || !/^0x[0-9a-f]+$/i.test(header.number))
        throw Error('Invalid block header');
    const n = Number(header.number);
    if (!Number.isSafeInteger(n) || n < 0)
        throw Error('Invalid block height');
    return n;
}
async function networkHeight(fetcher = fetch) {
    const r = await fetcher(ENDPOINT, { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'chain_getHeader', params: [] }), signal: AbortSignal.timeout(3000) });
    if (!r.ok)
        throw Error('Network RPC HTTP ' + r.status);
    const j = await r.json();
    if (j.error || j.id !== 1)
        throw Error('Network RPC error');
    return height(j.result);
}
function syncStatus(h, local, peer, remote) { const valid = n => Number.isSafeInteger(n) && n >= 0; const target = valid(remote) ? Math.max(remote, valid(peer) ? peer : 0) : null; const synced = !h.isSyncing && h.peers > 0 && valid(local) && (target !== null ? local >= target - 3 : valid(peer) && local >= peer - 3); return { height: local, highest: target, networkHeight: valid(remote) ? remote : null, synced, node: synced ? 'Synced' : 'Synchronizing' }; }
module.exports = { height, networkHeight, syncStatus };
