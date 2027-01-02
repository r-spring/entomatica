'use strict';
// The copies of entomatica's programs that the providers' settings name (codex-relay.js), in a
// temporary folder. The programs are small text files: none is run.
const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const relay = require('../codex-relay.js');

const EXE = process.platform === 'win32' ? '.exe' : '';

function execTmpRoot() {
  if (process.platform === 'win32') return os.tmpdir();
  for (const base of [os.tmpdir(), '/var/tmp', __dirname]) {
    const probe = path.join(base, `.ento-relay-x-${process.pid}-${Date.now()}`);
    try {
      fs.writeFileSync(probe, '', { mode: 0o755 });
      let ok = true;
      try { fs.accessSync(probe, fs.constants.X_OK); } catch { ok = false; }
      fs.rmSync(probe, { force: true });
      if (ok) return base;
    } catch { /* next */ }
  }
  return os.tmpdir();
}

function folders(t) {
  const root = fs.mkdtempSync(path.join(execTmpRoot(), 'entomatica-relay-'));
  t.after(() => fs.rmSync(root, { recursive: true, force: true }));
  const home = path.join(root, 'home'), beside = path.join(root, 'beside');
  fs.mkdirSync(beside);
  const program = (name, text) => { const file = path.join(beside, name + EXE); fs.writeFileSync(file, text); return file; };
  return { home, beside, program, read: (file) => fs.readFileSync(file, 'utf8') };
}

const NAMES = ['entomatica-codex' + EXE, 'entomatica-codex.json'].sort();
// The copy runs, so it cannot be replaced, only moved aside. The other window moves it first.
const otherWindowFirst = (rename, file, home) => {
  let calls = 0;
  return (from, to) => {
    if (calls++ === 0) {
      rename(file, path.join(home, `entomatica-codex-1-in-use${EXE}`));
      throw Object.assign(new Error('EPERM: operation not permitted, rename'), { code: 'EPERM' });
    }
    return rename(from, to);
  };
};

test('two windows that bring the same copy up to date at once both end with the new one', (t) => {
  const { home, program, read } = folders(t);
  const file = relay.keepRelay(program('entomatica-codex', 'version one'), home, '1.0.0');
  const newer = program('entomatica-codex', 'version two, longer');
  const rename = fs.renameSync;
  t.after(() => { fs.renameSync = rename; });
  fs.renameSync = otherWindowFirst(rename, file, home);
  assert.equal(relay.keepRelay(newer, home, '1.0.1'), file);
  assert.equal(read(file), 'version two, longer');
  assert.deepEqual(fs.readdirSync(home).sort(), NAMES, 'nothing is left over');
});

test('so do two windows that do it without holding the editor up', async (t) => {
  const { home, program, read } = folders(t);
  const file = await relay.keepRelayAsync(program('entomatica-codex', 'version one'), home, '1.0.0');
  const newer = program('entomatica-codex', 'version two, longer');
  const [rename, later] = [fs.renameSync, fs.promises.rename];
  t.after(() => { fs.promises.rename = later; });
  const first = otherWindowFirst(rename, file, home);
  fs.promises.rename = async (from, to) => first(from, to);
  assert.equal(await relay.keepRelayAsync(newer, home, '1.0.1'), file);
  assert.equal(read(file), 'version two, longer');
  assert.deepEqual(fs.readdirSync(home).sort(), NAMES, 'nothing is left over');
});

test('callers that come while a copy is being made share it', async (t) => {
  const { home, program, read } = folders(t), from = program('entomatica-codex', 'version one');
  const copies = t.mock.method(fs.promises, 'copyFile');
  const files = await Promise.all([1, 2, 3].map(() => relay.keepRelayAsync(from, home, '1.0.0')));
  assert.equal(copies.mock.callCount(), 1);
  assert.deepEqual(files.map(read), ['version one', 'version one', 'version one']);
  await relay.keepRelayAsync(program('entomatica-codex', 'version two!'), home, '1.0.1');
  assert.equal(copies.mock.callCount(), 2);
  assert.equal(read(files[0]), 'version two!');
});

for (const keep of [relay.keepRelay, relay.keepRelayAsync]) {
  test(`${keep.name} repairs truncated copies and recognizes a release with the same size and timestamp`, async (t) => {
    const { home, program, read } = folders(t);
    const from = program('entomatica-codex', 'release A');
    const stamp = new Date('2026-01-01T00:00:00Z');
    fs.utimesSync(from, stamp, stamp);
    const file = await keep(from, home, '1.0.0');
    fs.truncateSync(file, 1);
    assert.equal(read(await keep(from, home, '1.0.0')), 'release A');
    program('entomatica-codex', 'release B');
    fs.utimesSync(from, stamp, stamp);
    assert.equal(read(await keep(from, home, '1.0.1')), 'release B');
    program('entomatica-codex', 'release A');
    assert.equal(read(await keep(from, home, '1.0.0')), 'release B', 'an older window cannot downgrade it');
  });
}

test('empty version upgrades stale staged copies while explicit lower semver stays pinned (VSC-9)', async (t) => {
  const { home, program, read } = folders(t);
  const v1 = program('entomatica-codex', 'v1-binary');
  const file = relay.keepRelay(v1, home, '0.34.0');
  assert.equal(read(file), 'v1-binary');

  // Explicit older semver does NOT downgrade.
  const older = program('entomatica-codex', 'v0-older-binary-content');
  relay.keepRelay(older, home, '0.33.0');
  assert.equal(read(file), 'v1-binary');

  // Empty version (before feed hello or poll fallback) DOES update when file changed.
  const fresh = program('entomatica-codex', 'v2-upgraded-binary-payload');
  relay.keepRelay(fresh, home, '');
  assert.equal(read(file), 'v2-upgraded-binary-payload');

  // Async path behaves identically.
  const fresh2 = program('entomatica-codex', 'v3-upgraded-async-payload-longer');
  await relay.keepRelayAsync(fresh2, home, '');
  assert.equal(read(file), 'v3-upgraded-async-payload-longer');
});

test('keepWrapperAsync and keepGrokRelayAsync resolve Linux symlinks and npm entomatica.js launchers (VSC-2)', async (t) => {
  if (process.platform === 'win32') return;
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'entomatica-relay-linux-'));
  t.after(() => fs.rmSync(root, { recursive: true, force: true }));

  // Case 1: npm global install symlink -> .../node_modules/entomatica/entomatica.js
  const npmPkg = path.join(root, 'node_modules', 'entomatica');
  const npmBinDir = path.join(npmPkg, 'bin', `${process.platform}-${process.arch}`);
  const usrBin = path.join(root, 'usr-local-bin');
  fs.mkdirSync(npmBinDir, { recursive: true });
  fs.mkdirSync(usrBin, { recursive: true });
  const launcher = path.join(npmPkg, 'entomatica.js');
  fs.writeFileSync(launcher, '#!/usr/bin/env node\n// npm launcher\n', { mode: 0o755 });
  fs.writeFileSync(path.join(npmBinDir, 'entomatica'), '#!/bin/sh\n# real-engine-npm\n', { mode: 0o755 });
  fs.writeFileSync(path.join(npmBinDir, 'entomatica-claude'), '#!/bin/sh\n# real-claude-npm\n', { mode: 0o755 });
  fs.writeFileSync(path.join(npmBinDir, 'entomatica-grok'), '#!/bin/sh\n# real-grok-npm\n', { mode: 0o755 });
  const npmSymlink = path.join(usrBin, 'entomatica');
  fs.symlinkSync(launcher, npmSymlink);

  const home1 = path.join(root, 'home-npm');
  const stagedClaude = await relay.keepWrapperAsync(npmSymlink, home1, '0.34.3');
  assert.equal(fs.readFileSync(stagedClaude, 'utf8'), '#!/bin/sh\n# real-claude-npm\n');
  assert.equal(fs.readFileSync(path.join(home1, 'bin', 'entomatica'), 'utf8'), '#!/bin/sh\n# real-engine-npm\n');

  const home2 = path.join(root, 'home-grok-npm');
  const stagedGrok = await relay.keepGrokRelayAsync(path.join(npmBinDir, 'entomatica-grok'), home2, '0.34.3', npmSymlink);
  assert.equal(fs.readFileSync(stagedGrok, 'utf8'), '#!/bin/sh\n# real-grok-npm\n');
  assert.equal(fs.readFileSync(path.join(home2, 'bin', 'entomatica'), 'utf8'), '#!/bin/sh\n# real-engine-npm\n');

  // Case 2: plain symlink ~/.local/bin/entomatica -> /opt/entomatica/entomatica
  const optDir = path.join(root, 'opt-entomatica');
  const localBin = path.join(root, 'local-bin');
  fs.mkdirSync(optDir, { recursive: true });
  fs.mkdirSync(localBin, { recursive: true });
  fs.writeFileSync(path.join(optDir, 'entomatica'), '#!/bin/sh\n# real-engine-opt\n', { mode: 0o755 });
  fs.writeFileSync(path.join(optDir, 'entomatica-claude'), '#!/bin/sh\n# real-claude-opt\n', { mode: 0o755 });
  const optSymlink = path.join(localBin, 'entomatica');
  fs.symlinkSync(path.join(optDir, 'entomatica'), optSymlink);

  const home3 = path.join(root, 'home-opt');
  const stagedOptClaude = await relay.keepWrapperAsync(optSymlink, home3, '0.34.3');
  assert.equal(fs.readFileSync(stagedOptClaude, 'utf8'), '#!/bin/sh\n# real-claude-opt\n');
  assert.equal(fs.readFileSync(path.join(home3, 'bin', 'entomatica'), 'utf8'), '#!/bin/sh\n# real-engine-opt\n');
});
