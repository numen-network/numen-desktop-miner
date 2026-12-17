const fs = require('node:fs'), path = require('node:path');
const bin = path.resolve(__dirname, '../desktop/bin');
const missing = ['numen.exe', 'numen-miner.exe', 'mainnet-raw.json', 'NODE-LICENSE.txt', 'MINER-LICENSE.txt'].filter(n => !fs.existsSync(path.join(bin, n)));
if (missing.length) {
    console.error('Missing runtime: ' + missing.join(', ') + '. Run install.ps1.');
    process.exitCode = 1;
}
if (!missing.length) {
    try {
        const v = require('node:child_process').execFileSync(path.join(bin, 'numen-miner.exe'), ['--version'], { encoding: 'utf8', timeout: 5000 });
        if (!v.split(/\s+/).includes(require('../package.json').version))
            throw Error('Wrong miner version');
    }
    catch (e) {
        console.error(e.message + '; run install.ps1');
        process.exitCode = 1;
    }
}
