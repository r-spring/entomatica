'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const Module = require('node:module');
const os = require('node:os');
const path = require('node:path');
const test = require('node:test');

const origLoad = Module._load;
Module._load = function (request, parent, isMain) {
  if (request === 'vscode') {
    return {
      workspace: { getConfiguration: () => ({ get: () => '' }) },
      window: {},
      commands: {},
      Uri: { file: (p) => ({ fsPath: p }) },
    };
  }
  return origLoad.apply(this, arguments);
};
const { bundledCliPath } = require('../extension.js');
Module._load = origLoad;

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

test('bundledCliPath finds platform-arch binary and returns undefined when missing', () => {
  const tmp = fs.mkdtempSync(path.join(execTmpRoot(), 'em-bundled-'));
  try {
    assert.equal(bundledCliPath(tmp, 'win32', 'x64'), undefined);
    const winDir = path.join(tmp, 'bin', 'win32-x64');
    fs.mkdirSync(winDir, { recursive: true });
    const winBin = path.join(winDir, 'entomatica.exe');
    fs.writeFileSync(winBin, '');
    assert.equal(bundledCliPath(tmp, 'win32', 'x64'), winBin);

    const linDir = path.join(tmp, 'bin', 'linux-x64');
    fs.mkdirSync(linDir, { recursive: true });
    const linBin = path.join(linDir, 'entomatica');
    fs.writeFileSync(linBin, '', { mode: 0o755 });
    assert.equal(bundledCliPath(tmp, 'linux', 'x64'), linBin);
    assert.equal(bundledCliPath(tmp, 'darwin', 'arm64'), undefined);
  } finally {
    fs.rmSync(tmp, { recursive: true, force: true });
  }
});
