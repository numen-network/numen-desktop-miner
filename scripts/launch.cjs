const { spawnSync } = require('node:child_process');
const path = require('node:path');
const r = spawnSync(require('electron'), [path.resolve(__dirname, '..')], { stdio: 'inherit' });
process.exit(r.status ?? 1);
