'use strict';
const fs = require('node:fs'), path = require('node:path'), { spawnSync } = require('node:child_process');
const root = path.resolve(__dirname, '..');
const toolchain = fs.readFileSync(path.join(__dirname, 'gpu-toolchain.txt'), 'utf8').trim();
if (!/^nightly-\d{4}-\d{2}-\d{2}$/.test(toolchain))
    throw Error('GPU toolchain must be date-pinned');
const rustToolchain = '+' + toolchain;
const targets = fs.readdirSync(path.join(root, 'miner/gfx')).filter(x => /^gfx[0-9a-f]+\.hsaco$/.test(x)).map(x => x.slice(0, -6));
function run(cmd, args, env = {}, capture = false) { const r = spawnSync(cmd, args, { cwd: root, env: { ...process.env, ...env }, encoding: 'utf8', stdio: capture ? ['ignore', 'pipe', 'inherit'] : 'inherit', windowsHide: true }); if (r.error)
    throw r.error; if (r.status !== 0)
    throw Error(`${cmd} failed (${r.status})`); return capture ? r.stdout.trim() : ''; }
function transformPtx(src) { let modern = src.replace(/^\s*\.(maxntid|minnctapersm) [^\r\n]*\r?\n/gm, ''); const entry = /(\.visible \.entry poscan_scan\([^)]*\)[^\n]*\n)/; if (!entry.test(modern))
    throw Error('poscan_scan missing'); modern = modern.replace(entry, '$1.maxntid 128, 1, 1\n.minnctapersm 3\n'); let legacy = modern.replaceAll('.version 7.0', '.version 6.4').replaceAll('.target sm_70', '.target sm_30').replaceAll('ld.global.nc.', 'ld.global.'); legacy = legacy.replace(/^(\s*)shf\.l\.wrap\.b32\s+(%r\d+),\s*(%r\d+),\s*(%r\d+),\s*(\d+);/gm, (_, ind, d, a, b, n) => { n = Number(n); if (n < 1 || n > 31)
    throw Error('Invalid funnel shift'); return `${ind}{ .reg .b32 t1; .reg .b32 t2; shl.b32 t1, ${b}, ${n}; shr.u32 t2, ${a}, ${32 - n}; or.b32 ${d}, t1, t2; }`; }); if (/shf\.|ld\.global\.nc/.test(legacy))
    throw Error('Unsupported legacy instructions'); return { modern, legacy }; }
function transformIr(ir) { const groups = new Set(); for (const name of ['poscan_draw', 'poscan_scan', 'poscan_finish']) {
    const m = ir.match(new RegExp(`^define amdgpu_kernel void @${name}\\(.*#(\\d+)`, 'm'));
    if (!m)
        throw Error(`Missing ${name}`);
    groups.add(m[1]);
} for (const g of groups) {
    const re = new RegExp(`^(attributes #${g} = \\{.*)\\}$`, 'm');
    if (!re.test(ir))
        throw Error(`Missing attribute group ${g}`);
    ir = ir.replace(re, (_, s) => s.replace(/"amdgpu-flat-work-group-size"="[^"]*"\s*/g, '') + ' "amdgpu-flat-work-group-size"="128,128" }');
} return ir; }
function main() {
    const mode = process.argv[2] || 'all';
    if (!['all', 'ptx', 'gfx'].includes(mode))
        throw Error('Use all, ptx or gfx');
    const legacy = process.env.NUMEN_HIP_LEGACY === '1';
    const features = [];
    for (const [key, name, def] of [['NUMEN_PRECISION_TAIL', 'precision-tail', '0'], ['NUMEN_RECOVERY_V2', 'recovery-v2', '1'], ['NUMEN_GEOMETRY_REUSE', 'geometry-reuse', '0']])
        if ((process.env[key] ?? def) === '1')
            features.push('--features', name);
    const unroll = process.env.NUMEN_UNROLL_THRESHOLD || '2000';
    if (!/^\d+$/.test(unroll))
        throw Error('Invalid unroll threshold');
    const base = [rustToolchain, 'rustc', '-p', 'numen-kernel', ...features, '--release', '-Zbuild-std=core,compiler_builtins', '-Zbuild-std-features=compiler-builtins-mem', '--crate-type', 'cdylib'];
    const build = path.resolve(process.env.NUMEN_KERNEL_TARGET_DIR || path.join(process.env.LOCALAPPDATA || root, 'NumenBuild', 'kernels171'));
    const flags = cpu => `-Ctarget-cpu=${cpu} -Cllvm-args=-unroll-threshold=${unroll}`;
    if (mode !== 'gfx') {
        const dir = path.join(build, 'ptx');
        run('cargo', [...base, '--target', 'nvptx64-nvidia-cuda'], { CARGO_TARGET_DIR: dir, RUSTFLAGS: flags('sm_70') });
        const p = transformPtx(fs.readFileSync(path.join(dir, 'nvptx64-nvidia-cuda/release/numen_kernel.ptx'), 'utf8').replace(/\r\n/g, '\n'));
        for (const [name, data] of Object.entries(p))
            fs.writeFileSync(path.join(root, 'miner/ptx', name + '.ptx'), data);
    }
    if (mode !== 'ptx' && !legacy) {
        const host = run('rustc', [rustToolchain, '-vV'], {}, true).match(/^host: (.+)$/m)[1].trim();
        const bin = path.join(run('rustc', [rustToolchain, '--print', 'sysroot'], {}, true), 'lib', 'rustlib', host, 'bin');
        const exe = n => path.join(bin, n + (process.platform === 'win32' ? '.exe' : ''));
        const out = path.join(root, 'miner/gfx-multi');
        fs.mkdirSync(out, { recursive: true });
        for (const gfx of (process.argv.length > 3 ? process.argv.slice(3) : targets)) {
            if (!targets.includes(gfx))
                throw Error('Unknown GPU target ' + gfx);
            const dir = path.join(build, gfx);
            fs.mkdirSync(dir, { recursive: true });
            const ir = path.join(dir, 'kernel.ll'), obj = path.join(dir, 'kernel.o'), blob = path.join(dir, gfx + '.hsaco');
            run('cargo', [...base, '--target', 'amdgcn-amd-amdhsa', '--', `--emit=link,llvm-ir=${ir}`], { CARGO_TARGET_DIR: dir, RUSTFLAGS: flags(gfx) });
            fs.writeFileSync(ir, transformIr(fs.readFileSync(ir, 'utf8').replace(/\r\n/g, '\n')));
            run(exe('llc'), ['-O3', '-mtriple=amdgcn-amd-amdhsa', `-mcpu=${gfx}`, '--amdhsa-code-object-version=5', '--disable-promote-alloca-to-lds', '-filetype=obj', '-o', obj, ir]);
            run(exe('rust-lld'), ['-flavor', 'gnu', '-shared', '--gc-sections', '-O1', '--strip-debug', '-o', blob, obj]);
            if (!fs.readFileSync(blob).includes(Buffer.from('poscan_scan.kd')))
                throw Error('Missing kernel in ' + gfx);
            fs.copyFileSync(blob, path.join(out, gfx + '.hsaco'));
        }
    }
}
module.exports = { transformPtx, transformIr };
if (require.main === module) {
    try {
        const crypto = require('node:crypto');
        const hash = b => crypto.createHash('sha256').update(b).digest('hex');
        const files = [];
        function walk(dir) { for (const ent of fs.readdirSync(dir, { withFileTypes: true })) {
            const p = path.join(dir, ent.name);
            if (ent.isDirectory())
                walk(p);
            else
                files.push(p);
        } }
        walk(path.join(root, 'kernel'));
        for (const n of ['Cargo.toml', 'Cargo.lock', 'scripts/build-kernels.cjs', 'scripts/gpu-toolchain.txt'])
            files.push(path.join(root, n));
        const key = hash(JSON.stringify([files.sort().map(p => [path.relative(root, p), hash(fs.readFileSync(p))]), process.argv.slice(2), ...['NUMEN_HIP_LEGACY', 'NUMEN_PRECISION_TAIL', 'NUMEN_RECOVERY_V2', 'NUMEN_GEOMETRY_REUSE', 'NUMEN_UNROLL_THRESHOLD'].map(k => process.env[k] || '')]));
        const dir = path.join(process.env.LOCALAPPDATA || root, 'NumenBuild', 'kernel-cache', key);
        const outputs = ['miner/ptx/modern.ptx', 'miner/ptx/legacy.ptx', ...(process.env.NUMEN_HIP_LEGACY === '1' ? [] : targets.map(t => 'miner/gfx-multi/' + t + '.hsaco'))];
        const manifest = path.join(dir, 'manifest.json');
        let cached = false;
        if ((process.argv[2] || 'all') === 'all' && fs.existsSync(manifest)) {
            try {
                const m = JSON.parse(fs.readFileSync(manifest));
                cached = outputs.every(n => m[n] === hash(fs.readFileSync(path.join(dir, n))));
                if (cached) {
                    for (const n of outputs) {
                        const dest = path.join(root, n);
                        fs.mkdirSync(path.dirname(dest), { recursive: true });
                        const data = fs.readFileSync(path.join(dir, n));
                        if (!fs.existsSync(dest) || hash(fs.readFileSync(dest)) !== m[n])
                            fs.writeFileSync(dest, data);
                    }
                    console.log('GPU kernels restored from verified cache');
                }
            }
            catch {
                cached = false;
            }
        }
        if (!cached) {
            main();
            if ((process.argv[2] || 'all') === 'all') {
                const m = {};
                for (const n of outputs) {
                    const data = fs.readFileSync(path.join(root, n));
                    const dest = path.join(dir, n);
                    fs.mkdirSync(path.dirname(dest), { recursive: true });
                    fs.writeFileSync(dest, data);
                    m[n] = hash(data);
                }
                fs.writeFileSync(manifest, JSON.stringify(m));
            }
        }
    }
    catch (e) {
        console.error(e.message);
        process.exitCode = 1;
    }
}
