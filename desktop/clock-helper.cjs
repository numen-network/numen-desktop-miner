// Session-scoped elevated helper. Only fixed NVIDIA clock operations are accepted.
const { execFile } = require('node:child_process');
const { promisify } = require('node:util');
const run = promisify(execFile), net = require('node:net'), crypto = require('node:crypto'), path = require('node:path');
const ps = path.join(process.env.SystemRoot || 'C:\\Windows', 'System32', 'WindowsPowerShell', 'v1.0', 'powershell.exe');
let socket, opening, queue = Promise.resolve();
async function connect() {
    if (socket && !socket.destroyed)
        return socket;
    if (opening)
        return opening;
    opening = new Promise((resolve, reject) => {
        const token = crypto.randomBytes(32).toString('hex');
        const name = 'numen-clock-' + crypto.randomBytes(24).toString('hex');
        const server = net.createServer();
        let done = false;
        const timer = setTimeout(() => finish(Error('Clock helper consent or connection timed out')), 90000);
        function finish(e, s) {
            if (done)
                return;
            done = true;
            clearTimeout(timer);
            server.close();
            e ? reject(e) : resolve(s);
        }
        server.on('error', finish);
        server.on('connection', s => {
            s.setTimeout(5000, () => s.destroy());
            let buf = '';
            const auth = b => {
                buf += b.toString();
                if (buf.length > 100) {
                    s.destroy();
                    return;
                }
                if (!buf.includes('\n'))
                    return;
                if (buf.trim() !== token) {
                    s.destroy();
                    return;
                }
                s.removeListener('data', auth);
                s.setTimeout(0);
                if (done) {
                    s.destroy();
                    return;
                }
                socket = s;
                s.on('error', () => s.destroy());
                finish(null, s);
            };
            s.on('error', () => { });
            s.on('data', auth);
        });
        server.listen('\\\\.\\pipe\\' + name, () => {
            const script = `$ErrorActionPreference='Stop'
$exe=Join-Path ([Environment]::SystemDirectory) 'nvidia-smi.exe'
if(!(Test-Path -LiteralPath $exe)){ $exe=Join-Path ([Environment]::GetFolderPath('ProgramFiles')) 'NVIDIA Corporation\\NVSMI\\nvidia-smi.exe' }

$p=New-Object System.IO.Pipes.NamedPipeClientStream('.', '${name}', [System.IO.Pipes.PipeDirection]::InOut)
$p.Connect(10000)
$r=New-Object System.IO.StreamReader($p);$w=New-Object System.IO.StreamWriter($p);$w.AutoFlush=$true
$w.WriteLine('${token}');$locked=@{}
try {while($null -ne ($line=$r.ReadLine())) {try {
 if($line -eq 'acpi'){ $z=@(Get-CimInstance -Namespace root/wmi -ClassName MSAcpi_ThermalZoneTemperature -ErrorAction Stop | Where-Object {$_.Active -and $_.CurrentTemperature -gt 2731}); if(!$z.Count){throw 'No ACPI zone'}; $v=($z | Measure-Object CurrentTemperature -Maximum).Maximum / 10 - 273.15; $w.WriteLine('ACPI '+$v.ToString([Globalization.CultureInfo]::InvariantCulture)); continue }
 if(!(Test-Path -LiteralPath $exe)){throw 'NVIDIA executable not found'}
 if($line -notmatch '^(GPU-[0-9a-fA-F-]{36}) (reset|[0-9]{1,4},[0-9]{1,4})$'){throw 'Invalid clock request'}
 $id=$Matches[1];$op=$Matches[2]
 if($op -eq 'reset'){ $out=& $exe -i $id -rgc 2>&1 } else { $parts=$op.Split(',');$lo=[int]$parts[0];$v=[int]$parts[1];if($lo -lt 1 -or $lo -gt $v -or $v -gt 4000){throw 'Clock out of range'};$q=& $exe -i $id -q -d SUPPORTED_CLOCKS 2>&1;if($LASTEXITCODE -ne 0 -or (($q -join ' ') -notmatch ('Graphics\\s*:\\s*'+$v+'\\s*MHz'))){throw 'Unsupported clock'};$out=& $exe -i $id -lgc "$lo,$v" 2>&1 }
 if($LASTEXITCODE -ne 0){throw ($out -join ' ')}
 if($op -eq 'reset'){$locked.Remove($id)}else{$locked[$id]=$true}
 $w.WriteLine('OK')
 }catch{$w.WriteLine('ERR '+($_.Exception.Message -replace '[\\r\\n]',' '))}}}finally{foreach($id in $locked.Keys){& $exe -i $id -rgc | Out-Null};$p.Dispose()}`;
            const encoded = Buffer.from(script, 'utf16le').toString('base64');
            run(ps, ['-NoProfile', '-NonInteractive', '-Command', `Start-Process -FilePath '${ps.replace(/'/g, "''")}' -ArgumentList '-NoProfile -NonInteractive -EncodedCommand ${encoded}' -Verb RunAs -WorkingDirectory ([Environment]::SystemDirectory) -WindowStyle Hidden -ErrorAction Stop`], { windowsHide: true, timeout: 90000 }).catch(e => finish(Error('NVIDIA clock helper could not start. Approve the Windows administrator prompt and retry. ' + e.message)));
        });
    }).finally(() => { opening = null; });
    return opening;
}
function clockRun(exe, args, opts) {
    if (process.platform !== 'win32' || exe !== 'nvidia-smi' || !['-lgc', '-rgc'].includes(args[2]))
        return run(exe, args, opts);
    const id = args[1], m = args[3]?.match(/^(\d{1,4}),(\d{1,4})$/);
    if (args[0] !== '-i' || !/^GPU-[a-f0-9-]{36}$/i.test(id) || !(args[2] === '-rgc' ? args.length === 3 : m && Number(m[1]) >= 1 && Number(m[1]) <= Number(m[2]) && Number(m[2]) <= 4000 && args.length === 4))
        return Promise.reject(Error('Invalid clock operation'));
    const task = queue.catch(() => { }).then(async () => {
        const check = await run(ps, ['-NoProfile', '-NonInteractive', '-Command', "([Security.Principal.WindowsPrincipal] [Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)"], { windowsHide: true, timeout: 5000 });
        if (check.stdout.trim() === 'True') {
            const fs = require('node:fs');
            const sys = path.join(process.env.SystemRoot || 'C:\\Windows', 'System32', 'nvidia-smi.exe');
            const fallback = path.join(process.env.ProgramFiles || 'C:\\Program Files', 'NVIDIA Corporation', 'NVSMI', 'nvidia-smi.exe');
            return run(fs.existsSync(sys) ? sys : fallback, args, opts);
        }
        const s = await connect();
        return new Promise((resolve, reject) => {
            let buf = '';
            const timer = setTimeout(() => { s.destroy(); finish(Error('Clock helper timeout')); }, 15000);
            function finish(e) { clearTimeout(timer); s.removeListener('data', data); s.removeListener('close', closed); e ? reject(e) : resolve({ stdout: 'OK', stderr: '' }); }
            function closed() { finish(Error('Clock helper disconnected')); }
            function data(b) {
                buf += b.toString();
                if (buf.includes('\n')) {
                    const line = buf.trim();
                    finish(line === 'OK' ? null : Error(line));
                }
            }
            s.on('data', data);
            s.once('close', closed);
            s.write(id + ' ' + (m ? m[0] : 'reset') + '\n');
        });
    });
    queue = task;
    return task;
}
function readAcpi() {
    if (!socket || socket.destroyed)
        return Promise.resolve(null);
    const task = queue.catch(() => { }).then(() => new Promise((resolve, reject) => {
        const s = socket;
        if (!s || s.destroyed)
            return resolve(null);
        let buf = '';
        const timer = setTimeout(() => { s.destroy(); finish(null); }, 5000);
        function finish(v) { clearTimeout(timer); s.removeListener('data', data); s.removeListener('close', closed); resolve(v); }
        function closed() { finish(null); }
        function data(b) {
            buf += b.toString();
            if (buf.includes('\n')) {
                const m = buf.trim().match(/^ACPI ([0-9.]+)$/);
                finish(m ? Number(m[1]) : null);
            }
        }
        s.on('data', data);
        s.once('close', closed);
        s.write('acpi\n');
    }));
    queue = task;
    return task;
}
function close() { socket?.end(); }
module.exports = { clockRun, readAcpi, close };
