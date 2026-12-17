// Manual duty, fixed user batch, temperature-controlled clock.
class Adaptive {
    constructor({ run, log, locked}) { Object.assign(this, { run, log, locked}); this.items = []; this.pending = Promise.resolve(); this.generation = 0; }
    async add(d, p) { const x = { d, p, status: 'Adaptive', samples: [], direction: 1, misses: 0, clock: 0, best: null, at: Date.now() }; if (d.backend !== 'CUDA')
        throw Error('Adaptive requires NVIDIA'); const opts = { windowsHide: true, timeout: 5000 }; const r = await this.run('nvidia-smi', ['--query-gpu=uuid,pci.bus_id,index', '--format=csv,noheader'], opts); const matches = r.stdout.trim().split(/\r?\n/).map(l => l.split(',').map(v => v.trim())).filter(v => v[1]?.toLowerCase().endsWith(String(d.bus).toLowerCase())); if (matches.length !== 1)
        throw Error('PCI mapping unavailable'); [x.id, , x.index] = matches[0]; const q = await this.run('nvidia-smi', ['-i', x.id, '-q', '-d', 'SUPPORTED_CLOCKS'], opts); x.clocks = [...new Set([...q.stdout.matchAll(/Graphics\s*:\s*(\d+)\s*MHz/g)].map(v => +v[1]))].sort((a, b) => a - b); if (!x.clocks.length)
        throw Error('No supported clocks'); x.ceiling = x.clocks.at(-1); x.floor = x.clocks.includes(180) ? 180 : x.clocks[0]; x.clock = x.clocks.filter(v => v <= Math.min(p.initialClock || 1800, x.ceiling)).at(-1); if (!x.clock)
        throw Error('No supported initial clock at or below configured initial MHz'); await this.run('nvidia-smi', ['-i', x.id, '-lgc', `${x.floor},${x.clock}`], opts); this.locked.add(x.id); x.checked=Date.now(); this.items.push(x); this.log(`GPU ${d.id}: Adaptive initial ${x.clock} MHz`); }
    snapshot() { return this.items.map(x => ({ gpu: x.d.id, status: x.status, target: x.clock || null, best: x.best?.clock || null })); }
    async clear() { this.generation++; const items = this.items; this.items = []; await this.pending.catch(() => { }); for (const x of items)
        if (x.amd)
            try {
                await x.amd.restore();
            }
            catch (e) {
                this.log("AMD restore failed: " + e.message);
            } }
    tick(summary, hardware) { if (this.inFlight)
        return this.pending; this.inFlight = true; const generation = this.generation; this.pending = this.pending.catch(() => { }).then(async () => { for (const x of this.items) {
        if (generation !== this.generation)
            return;
        try {
            await this.step(x, summary, hardware, generation);
        }
        catch (e) {
            x.status = 'Clock control error: ' + e.message;
            this.log(`GPU ${x.d.id}: ${x.status}`);
            throw e;
        }
    } }).finally(() => { this.inFlight = false; }); return this.pending; }
    async addAMD(d, p) { const amd = await require('./amd-clock.cjs').open(d, this.run, p.initialClock || 1800); const x = { d, p, amd, clock: amd.initial, ceiling: amd.max, at: Date.now(), samples: [] }; try {
        await amd.set(x.clock);
    }
    catch (e) {
        await amd.restore().catch(() => { });
        throw e;
    } this.items.push(x); this.log('AMD initial ' + x.clock + ' MHz'); }
    addDriver(d, p) { this.items.push({ d, p, status: 'Adaptive', clock: 0, at: Date.now(), samples: [] }); }
    async applyProfile(x, p, summary) {
        const m=summary.devices.find(d=>d.name===`gpu${x.d.id}`);
        const batch=Math.min(1000000,Math.round(x.d.defaultBatch*(p.batchFactor||1)));
        if(!m || batch>m.batch_capacity || batch<Math.max(1,Math.floor(m.batch_capacity/8))) throw Error(`GPU ${x.d.id}: batch outside allocated capacity`);
        const duty=p.duty;
        if(!Number.isInteger(duty) || duty<10 || duty>100 || duty%5) throw Error("Invalid manual duty");
        if(p.initialClock!==x.p.initialClock) {
            if(x.amd) { const clock=Math.max(x.amd.min,Math.min(p.initialClock,x.amd.max)); await x.amd.set(clock); x.clock=clock; }
            else if(x.id && x.clocks) { const clock=x.clocks.filter(v=>v<=p.initialClock).at(-1); if(!clock) throw Error('Unsupported clock'); await this.run('nvidia-smi',['-i',x.id,'-lgc',`${x.floor ?? x.clocks[0]},${clock}`],{windowsHide:true,timeout:5000}); x.clock=clock; }
            else throw Error(`GPU ${x.d.id}: driver clock control unavailable`);
        }
        const r=await fetch('http://127.0.0.1:4068/tune',{method:'POST',headers:{'content-type':'application/json','x-numen-token':this.token},body:JSON.stringify({device:m.name,duty,batch,profile:[p.resume,p.target,p.protect,p.stop,duty]}),signal:AbortSignal.timeout(2000)});
        if(!r.ok) throw Error('Live profile API '+r.status);
        x.p=p; x.batch=batch; x.duty=duty; x.checked=Date.now(); x.lastTemp=m.temp;
        this.log(`GPU ${x.d.id}: live profile applied, duty ${duty}%, batch ${batch}`);
    }
    async step(x, s, hw, g) {
        const m=s?.devices?.find(d=>d.name===`gpu${x.d.id}`);
        if (!m || !Number.isFinite(m.temp)) return;
        if (m.paused) {
            x.status = m.status === 'SENSOR ERROR' ? 'Sensor Error' : 'Cooling Down';
            if (!x.cooling && m.status !== 'STARTING') {
                const min=x.amd?Math.max(600,x.amd.min):x.clocks.find(v=>v>=600)??x.clocks[0];
                const restart=Math.max(min,Math.min(x.clock-300,x.p.initialClock||1800));
                const initial=x.amd?Math.min(restart,x.amd.max):x.clocks.filter(v=>v<=restart).at(-1);
                if (!initial) throw Error('No safe restart clock');
                if(x.amd) await x.amd.set(initial); else await this.run('nvidia-smi',['-i',x.id,'-lgc',`${x.floor ?? x.clocks[0]},${initial}`],{windowsHide:true,timeout:5000});
                x.clock=initial; x.cooling=true;
            }
            return;
        }
        if(x.cooling){x.cooling=false;x.checked=Date.now();x.lastTemp=undefined;}
        x.status='Mining';
        const now=Date.now();
        const previous=x.lastTemp; const elapsed=(now-(x.lastTempAt??now))/1000;
        x.lastTemp=m.temp; x.lastTempAt=now;
        const rising=previous!==undefined && elapsed>0 && (m.temp-previous)/elapsed>=0.5;
        if (m.temp<x.p.target && (rising || m.temp>=x.p.target-2)) return;
        if (m.temp >= x.p.stop) return; // independent Rust shutdown
        if (now-(x.checked??x.at??now)<(m.temp>=x.p.target?1000:10000)) return;
        x.checked=now;
        const rate=Number(m.display_hashrate);
        if(Number.isFinite(rate) && rate>0 && (!x.best || rate>x.best.rate)) x.best={clock:x.clock,rate};
        const direction=m.temp>=x.p.target || m.temp>=x.p.protect ? -1 : m.temp<x.p.target ? 1 : 0;
        if(!direction || g!==this.generation) return;
        const min=x.amd?Math.max(600,x.amd.min):x.clocks.find(v=>v>=600)??x.clocks[0];
        const max=Math.min(3900,x.ceiling);
        const desired=Math.max(min,Math.min(max,x.clock+direction*150));
        let next=desired;
        if(!x.amd) {
            const candidates=x.clocks.filter(v=>v>=min && v<=max && (direction>0?v>x.clock:v<x.clock));
            if(!candidates.length) return;
            next=candidates.reduce((a,b)=>Math.abs(b-desired)<Math.abs(a-desired)?b:a);
        }
        if(next===x.clock) return;
        if(x.amd) await x.amd.set(next);
        else await this.run('nvidia-smi',['-i',x.id,'-lgc',`${x.floor ?? x.clocks[0]},${next}`],{windowsHide:true,timeout:5000});
        x.clock=next; x.status=direction>0?'Increasing Clock':'Reducing Clock';
        this.log(`GPU ${x.d.id}: ${next} MHz, duty ${x.duty ?? x.p.duty}%, temperature ${m.temp} C`);
    }
}
module.exports = { Adaptive };
