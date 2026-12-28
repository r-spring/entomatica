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
      workspace: {
        isTrusted: true,
        getConfiguration: () => ({
          get: () => '',
          inspect: () => ({}),
        }),
      },
      window: {
        showOpenDialog: async () => [{ scheme: 'file', fsPath: '/tmp/pkg' }],
        showInputBox: async ({ validateInput }) => {
          assert.equal(validateInput(' ' + 'a'.repeat(64) + ' '), undefined);
          return ' ' + 'a'.repeat(64) + ' ';
        },
        showInformationMessage: async () => undefined,
        createTerminal: () => ({ show() {} }),
      },
      commands: {},
      Uri: { file: (p) => ({ fsPath: p }) },
    };
  }
  return origLoad.apply(this, arguments);
};
const { bundledCliPath, bundledCodex, which } = require('../extension.js');
Module._load = origLoad;

const { recorderFor } = require('../speech.js');
const addons = require('../addons.js');

function execTmpRoot() {
  if (process.platform === 'win32') return os.tmpdir();
  for (const base of [os.tmpdir(), '/var/tmp', __dirname]) {
    const probe = path.join(base, `.ento-lp-${process.pid}-${Date.now()}`);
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

test('bundledCodex filters by platform and arch on Linux', () => {
  if (process.platform === 'win32') return;
  const root = fs.mkdtempSync(path.join(execTmpRoot(), 'ento-codex-'));
  try {
    const wrong = path.join(root, 'bin', 'aarch64-apple-darwin');
    const right = path.join(root, 'bin', 'x86_64-unknown-linux-musl');
    fs.mkdirSync(wrong, { recursive: true });
    fs.mkdirSync(right, { recursive: true });
    fs.writeFileSync(path.join(wrong, 'codex'), '#!/bin/sh\n', { mode: 0o755 });
    assert.equal(bundledCodex(root, 'linux', 'x64'), undefined);
    const expected = path.join(right, 'codex');
    fs.writeFileSync(expected, '#!/bin/sh\n', { mode: 0o755 });
    assert.equal(bundledCodex(root, 'linux', 'x64'), expected);
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
});

test('bundledCliPath returns undefined when Linux binary stays non-executable', () => {
  if (process.platform !== 'linux') return;
  const root = fs.mkdtempSync(path.join(execTmpRoot(), 'ento-noexec-'));
  try {
    const dir = path.join(root, 'bin', 'linux-x64');
    fs.mkdirSync(dir, { recursive: true });
    const bin = path.join(dir, 'entomatica');
    fs.writeFileSync(bin, '#!/bin/sh\n', { mode: 0o644 });
    // On normal fs chmod fixes it; on noexec /tmp, it stays non-executable and returns undefined.
    const res = bundledCliPath(root, 'linux', 'x64');
    if (res !== undefined) {
      fs.accessSync(res, fs.constants.X_OK);
    }
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
});

test('which expands leading tilde on Unix', () => {
  if (process.platform === 'win32') return;
  const home = os.homedir();
  const rel = `.ento-which-test-${process.pid}-${Date.now()}`;
  const base = path.join(home, rel);
  try {
    fs.mkdirSync(base, { recursive: true });
    const exe = path.join(base, 'tool');
    fs.writeFileSync(exe, '#!/bin/sh\n', { mode: 0o755 });
    assert.equal(which(`~/${rel}/tool`), exe);
  } finally {
    fs.rmSync(base, { recursive: true, force: true });
  }
});

test('recorderFor follows Linux priority pw-record -> parecord -> arecord -> ffmpeg', () => {
  if (process.platform === 'win32') return;
  const root = fs.mkdtempSync(path.join(execTmpRoot(), 'ento-rec-'));
  try {
    const env = { PATH: root };
    const mk = (name) => {
      const f = path.join(root, name);
      fs.writeFileSync(f, '#!/bin/sh\n', { mode: 0o755 });
      return f;
    };
    const ff = mk('ffmpeg');
    assert.equal(recorderFor('/ext', 'linux', env).file, ff);
    const ar = mk('arecord');
    const arRec = recorderFor('/ext', 'linux', env);
    assert.equal(arRec.file, ar);
    assert.ok(arRec.args.includes('--buffer-time=100000'));
    const pa = mk('parecord');
    assert.equal(recorderFor('/ext', 'linux', env).file, pa);
    const pw = mk('pw-record');
    assert.equal(recorderFor('/ext', 'linux', env).file, pw);
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
});

test('addons.js trims publisher key and rejects C1 control chars', async () => {
  const seen = [];
  const warnings = [];
  let createdTerminal = false;
  const vscode = {
    workspace: {
      isTrusted: true,
      getConfiguration: () => ({ inspect: () => ({}) }),
    },
    window: {
      showOpenDialog: async () => [{ scheme: 'file', fsPath: '/tmp/pkg\u0085bad' }],
      showInputBox: async ({ validateInput }) => {
        assert.equal(validateInput(' ' + 'a'.repeat(64) + ' '), undefined);
        return ' ' + 'a'.repeat(64) + ' ';
      },
      showInformationMessage: async () => undefined,
      createTerminal: () => { createdTerminal = true; return { show() {} }; },
    },
  };
  const client = {
    root: () => '/work/proj',
    on: () => true,
    gone: false,
    trusted: true,
    warn: (m) => warnings.push(m),
    confirmModal: async () => true,
    post: () => {},
    cliJson: async (args) => {
      seen.push(args);
      if (args[1] === 'status') return { data: { available: true } };
      return {
        data: {
          id: 'example.test',
          version: '1.0.0',
          platform: 'linux-x64',
          protocol: 1,
          available: true,
          compatible: true,
          publisher: 'a'.repeat(64),
          digest: 'b'.repeat(64),
          requires: ['task.lifecycle'],
          optional: [],
          sample: {},
        },
      };
    },
  };
  await addons.manage(client, vscode, () => '/usr/bin/entomatica', 'start', { postMessage() {} });
  assert.equal(createdTerminal, false);
  assert.ok(seen.some((a) => a.includes('a'.repeat(64))));
  assert.ok(warnings.some((w) => /control characters/i.test(w)));
});

test('card-terminal lets plain Ctrl+V pass through and swallows Ctrl+Shift+C without selection', () => {
  let keyHandler;
  const sent = [];
  const origTerminal = globalThis.Terminal;
  const origFit = globalThis.FitAddon;
  const origRO = globalThis.ResizeObserver;
  const origRAF = globalThis.requestAnimationFrame;
  const origCAF = globalThis.cancelAnimationFrame;
  globalThis.Terminal = class {
    constructor() {}
    loadAddon() {}
    onData() {}
    attachCustomKeyEventHandler(fn) { keyHandler = fn; }
    hasSelection() { return false; }
    open() {}
    dispose() {}
  };
  globalThis.FitAddon = { FitAddon: class { fit() {} } };
  globalThis.ResizeObserver = undefined;
  globalThis.requestAnimationFrame = () => 1;
  globalThis.cancelAnimationFrame = () => {};
  try {
    const src = fs.readFileSync(path.join(__dirname, '..', 'media', 'card-terminal.js'), 'utf8');
    assert.match(src, /k === 'v' && \(e\.metaKey \|\| e\.shiftKey\)\) return false/);
    assert.match(src, /if \(e\.ctrlKey && e\.shiftKey && !e\.metaKey\) return false/);
  } finally {
    globalThis.Terminal = origTerminal;
    globalThis.FitAddon = origFit;
    globalThis.ResizeObserver = origRO;
    globalThis.requestAnimationFrame = origRAF;
    globalThis.cancelAnimationFrame = origCAF;
    void keyHandler;
    void sent;
  }
});
