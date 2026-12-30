#!/usr/bin/env node
'use strict';
// Runs the Entomatica program for this computer, with this terminal and what it was given.
// Its three helpers are in the same folder, where it looks for them.
const { spawn } = require('child_process');
const fs = require('fs');
const os = require('os');
const path = require('path');

const WINDOWS = process.platform === 'win32';
// ENTOMATICA_NPM_BIN is a test-only override used by packages/npm/test.js.
let binBase = path.join(__dirname, 'bin');
if (process.env.ENTOMATICA_NPM_BIN) {
  const rawOverride = process.env.ENTOMATICA_NPM_BIN.trim();
  if (/^(?:\\\\|\/\/)/.test(rawOverride)) {
    console.error('Entomatica: refusing UNC path in ENTOMATICA_NPM_BIN.');
    process.exit(1);
  }
  const resolved = path.resolve(rawOverride);
  if (!fs.existsSync(resolved) || !fs.statSync(resolved).isDirectory()) {
    console.error(`Entomatica: ENTOMATICA_NPM_BIN does not name an existing directory: ${resolved}`);
    process.exit(1);
  }
  binBase = resolved;
}
const folder = path.resolve(binBase, `${process.platform}-${process.arch}`);
const programs = ['entomatica', 'entomatica-claude', 'entomatica-codex', 'entomatica-grok'].map((name) => path.join(folder, WINDOWS ? name + '.exe' : name));

if (!fs.existsSync(programs[0])) {
  console.error(`Entomatica: this package has no program for ${process.platform} on ${process.arch}, only for 64-bit Windows (x64) and Linux (x64, arm64).`);
  console.error('Build it from source instead: https://github.com/r-spring/entomatica/blob/main/docs/reference.md#build-and-install');
  process.exit(1);
}
if (!WINDOWS) {
  for (const program of programs) {
    try {
      if (!(fs.statSync(program).mode & 0o111)) fs.chmodSync(program, 0o755);
    } catch {
      // Another user's folder: starting it says what is wrong.
    }
  }
}

const child = spawn(programs[0], process.argv.slice(2), { stdio: 'inherit' });
child.on('error', (error) => {
  console.error(`Entomatica: ${programs[0]} could not be started: ${error.message}`);
  process.exit(1);
});
// Ctrl+C reaches the program by itself in a TTY. When stdin is piped/non-TTY, forward it explicitly.
process.on('SIGINT', () => { if (!WINDOWS && !process.stdin.isTTY) child.kill('SIGINT'); });
for (const signal of ['SIGTERM', 'SIGHUP']) process.on(signal, () => WINDOWS || child.kill(signal));
child.on('exit', (code, signal) => process.exit(signal ? 128 + (os.constants.signals[signal] || 0) : code));
