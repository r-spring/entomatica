'use strict';
// The npm package's launcher, with this Node standing in for the program:  node --test packages/npm/test.js
const assert = require('node:assert/strict');
const { spawnSync } = require('node:child_process');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { test } = require('node:test');

const launcher = path.join(__dirname, 'entomatica.js');
const packer = path.join(__dirname, 'pack.js');
const run = (bin, ...args) => spawnSync(process.execPath, [launcher, ...args], { encoding: 'utf8', env: { ...process.env, ENTOMATICA_NPM_BIN: bin } });
const PROGRAMS = ['entomatica', 'entomatica-claude', 'entomatica-codex', 'entomatica-grok'];

function writeFakeBins(root, platforms) {
  for (const [platform, ext] of Object.entries(platforms)) {
    const dir = path.join(root, platform);
    fs.mkdirSync(dir, { recursive: true });
    for (const name of PROGRAMS) {
      const file = path.join(dir, name + ext);
      fs.writeFileSync(file, `fake-${platform}-${name}\n`);
      if (process.platform !== 'win32') fs.chmodSync(file, 0o644);
    }
  }
}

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

test('pack.js supports optional linux-arm64, enforces --require-arm64, and sets executable bits', (t) => {
  const work = fs.mkdtempSync(path.join(os.tmpdir(), 'entomatica-npm-pack-test-'));
  t.after(() => fs.rmSync(work, { recursive: true, force: true }));

  // 1. x64-only local invocation remains backwards compatible (cpu: ['x64'])
  const x64Bins = path.join(work, 'bins-x64');
  const x64Out = path.join(work, 'out-x64');
  writeFakeBins(x64Bins, { 'win32-x64': '.exe', 'linux-x64': '' });
  const x64Res = spawnSync(process.execPath, [packer, x64Bins, x64Out], { encoding: 'utf8' });
  assert.equal(x64Res.status, 0, x64Res.stderr);
  const x64Tgz = fs.readdirSync(x64Out).find((f) => f.endsWith('.tgz'));
  assert.ok(x64Tgz, 'expected x64 tarball');
  const x64Extract = path.join(work, 'extract-x64');
  fs.mkdirSync(x64Extract);
  const x64Untar = spawnSync('tar', ['-xzf', path.join(x64Out, x64Tgz), '-C', x64Extract], { encoding: 'utf8' });
  assert.equal(x64Untar.status, 0, x64Untar.stderr);
  const x64Pkg = JSON.parse(fs.readFileSync(path.join(x64Extract, 'package', 'package.json'), 'utf8'));
  assert.deepEqual(x64Pkg.cpu, ['x64']);
  assert.equal(fs.existsSync(path.join(x64Extract, 'package', 'bin', 'linux-arm64')), false);

  // 2. --require-arm64 rejects missing linux-arm64 binaries
  const reqFail = spawnSync(process.execPath, [packer, '--require-arm64', x64Bins, path.join(work, 'out-fail')], { encoding: 'utf8' });
  assert.notEqual(reqFail.status, 0);
  assert.match(reqFail.stderr, /Missing release binary:.*linux-arm64/);

  // 3. Full matrix (win32-x64 + linux-x64 + linux-arm64) emits cpu: ['x64', 'arm64'] and 0755 on Linux binaries
  const fullBins = path.join(work, 'bins-full');
  const fullOut = path.join(work, 'out-full');
  writeFakeBins(fullBins, { 'win32-x64': '.exe', 'linux-x64': '', 'linux-arm64': '' });
  const fullRes = spawnSync(process.execPath, [packer, '--require-arm64', fullBins, fullOut], { encoding: 'utf8' });
  assert.equal(fullRes.status, 0, fullRes.stderr);
  const fullTgz = fs.readdirSync(fullOut).find((f) => f.endsWith('.tgz'));
  assert.ok(fullTgz, 'expected multi-arch tarball');
  const fullExtract = path.join(work, 'extract-full');
  fs.mkdirSync(fullExtract);
  const fullUntar = spawnSync('tar', ['-xzf', path.join(fullOut, fullTgz), '-C', fullExtract], { encoding: 'utf8' });
  assert.equal(fullUntar.status, 0, fullUntar.stderr);
  const fullPkg = JSON.parse(fs.readFileSync(path.join(fullExtract, 'package', 'package.json'), 'utf8'));
  assert.deepEqual(fullPkg.cpu, ['x64', 'arm64']);
  for (const plat of ['linux-x64', 'linux-arm64']) {
    for (const name of PROGRAMS) {
      const p = path.join(fullExtract, 'package', 'bin', plat, name);
      assert.ok(fs.existsSync(p), `missing ${plat}/${name}`);
      if (process.platform !== 'win32') {
        assert.notEqual(fs.statSync(p).mode & 0o111, 0, `${plat}/${name} must be executable`);
      }
    }
  }
});
