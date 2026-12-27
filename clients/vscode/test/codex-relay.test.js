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

function folders(t) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'entomatica-relay-'));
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
