'use strict';
// The npm package's launcher, with this Node standing in for the program:  node --test packages/npm/test.js
const assert = require('node:assert/strict');
const { spawnSync } = require('node:child_process');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { test } = require('node:test');

const launcher = path.join(__dirname, 'entomatica.js');
const run = (bin, ...args) => spawnSync(process.execPath, [launcher, ...args], { encoding: 'utf8', env: { ...process.env, ENTOMATICA_NPM_BIN: bin } });

function execTmpRoot() {
  if (process.platform === 'win32') return os.tmpdir();
  for (const base of [os.tmpdir(), '/var/tmp', __dirname]) {
    const probe = path.join(base, `.ento-x-${process.pid}-${Date.now()}`);
    try {
      fs.writeFileSync(probe, '', { mode: 0o755 });
      let ok = true;
      try { fs.accessSync(probe, fs.constants.X_OK); } catch { ok = false; }
      fs.rmSync(probe, { force: true });
      if (ok) return base;
    } catch { /* try next */ }
  }
  return os.tmpdir();
}

test('the launcher passes on what it is given and how the program ended, and says so where there is none', (t) => {
  const bin = fs.mkdtempSync(path.join(execTmpRoot(), 'entomatica-npm-'));
  t.after(() => fs.rmSync(bin, { recursive: true, force: true }));
  const none = run(bin, '--version');
  assert.equal(none.status, 1);
  assert.match(none.stderr, /has no program for/);

  const folder = path.join(bin, `${process.platform}-${process.arch}`);
  fs.mkdirSync(folder);
  const program = path.join(folder, process.platform === 'win32' ? 'entomatica.exe' : 'entomatica');
  fs.copyFileSync(process.execPath, program);
  if (process.platform !== 'win32') fs.chmodSync(program, 0o644); // a package manager that dropped it
  const some = run(bin, '-e', 'console.log(process.argv[1]); process.exit(7)', 'two words');
  assert.deepEqual([some.stdout.trim(), some.status], ['two words', 7]);
});
