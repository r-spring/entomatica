'use strict';
const assert = require('node:assert/strict');
const cp = require('node:child_process');
const { EventEmitter } = require('node:events');
const fs = require('node:fs');
const Module = require('node:module');
const os = require('node:os');
const path = require('node:path');
const { PassThrough } = require('node:stream');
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
const { linuxUserBinDirs, pidAlive, killPidTree } = require('../host/helpers.js');
Module._load = origLoad;

const { inside, isLinuxZombie, relayAnnounced } = require('../host-util.js');
const { recorderFor } = require('../speech.js');
const addons = require('../addons.js');
const grokPanel = require('../grok-panel.js');
const ct = require('../card-terminal.js');
const { resolveEditorCli } = require('../scripts/install-local.js');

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

test('bundledCliPath genuinely returns undefined when Linux binary stays non-executable (PKG-9a)', (t) => {
  if (process.platform !== 'linux') return;
  const root = fs.mkdtempSync(path.join(execTmpRoot(), 'ento-noexec-'));
  t.after(() => fs.rmSync(root, { recursive: true, force: true }));
  const dir = path.join(root, 'bin', 'linux-x64');
  fs.mkdirSync(dir, { recursive: true });
  const bin = path.join(dir, 'entomatica');
  fs.writeFileSync(bin, '#!/bin/sh\n', { mode: 0o644 });

  // Simulate a read-only extension dir where chmodSync fails with EACCES/EROFS.
  const origChmod = fs.chmodSync;
  fs.chmodSync = () => { throw Object.assign(new Error('EROFS'), { code: 'EROFS' }); };
  t.after(() => { fs.chmodSync = origChmod; });

  assert.equal(bundledCliPath(root, 'linux', 'x64'), undefined);
});

test('which expands leading tilde using isolated HOME and discovers Linux user bin fallbacks (PKG-9b, VSC-5)', (t) => {
  if (process.platform === 'win32') return;
  const fakeHome = fs.mkdtempSync(path.join(execTmpRoot(), 'ento-fake-home-'));
  t.after(() => fs.rmSync(fakeHome, { recursive: true, force: true }));

  const mkExec = (...segs) => {
    const file = path.join(fakeHome, ...segs);
    fs.mkdirSync(path.dirname(file), { recursive: true });
    fs.writeFileSync(file, '#!/bin/sh\n', { mode: 0o755 });
    return file;
  };

  // Tilde expansion uses isolated env.HOME without touching real $HOME.
  const tildeTool = mkExec('custom-tools', 'my-tool');
  assert.equal(which('~/custom-tools/my-tool', { PATH: '', HOME: fakeHome }), tildeTool);

  // Relative slash paths are rejected without an explicit cwd (never relying on extension host process.cwd()).
  assert.equal(which('./custom-tools/my-tool', { PATH: '', HOME: fakeHome }), undefined);
  assert.equal(which('./custom-tools/my-tool', { PATH: '', HOME: fakeHome }, undefined, { cwd: fakeHome }), tildeTool);

  // Linux user bin fallbacks match src/provider.rs + nvm/fnm/mise/asdf/pnpm/nix.
  const localBin = mkExec('.local', 'bin', 'ento-local-only');
  const voltaBin = mkExec('.volta', 'bin', 'ento-volta-only');
  const bunBin = mkExec('.bun', 'bin', 'ento-bun-only');
  const claudeBin = mkExec('.claude', 'local', 'ento-claude-only');
  const agyBin = mkExec('.gemini', 'antigravity-cli', 'bin', 'ento-agy-only');
  const miseBin = mkExec('.local', 'share', 'mise', 'shims', 'ento-mise-only');
  const nvmOld = mkExec('.nvm', 'versions', 'node', 'v18.12.0', 'bin', 'ento-nvm-only');
  const nvmNew = mkExec('.nvm', 'versions', 'node', 'v22.14.0', 'bin', 'ento-nvm-only');
  const fnmBin = mkExec('.local', 'share', 'fnm', 'aliases', 'default', 'bin', 'ento-fnm-only');
  void nvmOld;

  const env = { PATH: '', HOME: fakeHome };
  assert.equal(which('ento-local-only', env), localBin);
  assert.equal(which('ento-volta-only', env), voltaBin);
  assert.equal(which('ento-bun-only', env), bunBin);
  assert.equal(which('ento-claude-only', env), claudeBin);
  assert.equal(which('ento-agy-only', env), agyBin);
  assert.equal(which('ento-mise-only', env), miseBin);
  assert.equal(which('ento-nvm-only', env), nvmNew, 'prefers newest nvm node semver');
  assert.equal(which('ento-fnm-only', env), fnmBin);

  const fallbackDirs = linuxUserBinDirs(env);
  for (const expected of [
    path.join(fakeHome, '.local', 'bin'),
    path.join(fakeHome, '.cargo', 'bin'),
    path.join(fakeHome, '.npm-global', 'bin'),
    path.join(fakeHome, '.volta', 'bin'),
    path.join(fakeHome, '.bun', 'bin'),
    path.join(fakeHome, '.local', 'share', 'pnpm'),
    path.join(fakeHome, '.asdf', 'shims'),
    path.join(fakeHome, '.nix-profile', 'bin'),
    path.posix.join('/', 'home', 'linuxbrew', '.linuxbrew', 'bin'),
    '/snap/bin',
    '/usr/local/bin',
  ]) {
    assert.ok(fallbackDirs.includes(expected), `expected ${expected} in linuxUserBinDirs`);
  }
});

test('inside() rejects escapes and handles ..name filenames properly for allowSelf false/true (VSC-1)', async () => {
  const base = path.resolve('/tmp/ento-base-repo');
  assert.equal(inside(base, '/etc/passwd'), false);
  assert.equal(inside(base, '/etc/passwd', true), false);
  assert.equal(inside(base, path.join(base, '..', 'escape')), false);
  assert.equal(inside(base, path.join(base, '..', 'escape'), true), false);
  assert.equal(inside(base, path.join(base, '..')), false);
  assert.equal(inside(base, path.join(base, '..'), true), false);
  assert.equal(inside(base, base, false), false);
  assert.equal(inside(base, base, true), true);
  assert.equal(inside(base, path.join(base, 'sub', 'file.js'), false), true);
  assert.equal(inside(base, path.join(base, '..foo'), false), true);
  assert.equal(inside(base, path.join(base, '..foo'), true), true);

  // grokPanel.applyWrites must now reject writes outside ENTOMATICA_HOME.
  await assert.rejects(
    () => grokPanel.applyWrites(
      { vscode: {}, fs: {}, home: base },
      [{ op: 'writeFile', path: '/etc/passwd', content: 'nope' }],
    ),
    /outside Entomatica/,
  );
});

test('grokPanel.connectGrokPanel rejects an executable directory on Linux (VSC-12)', async (t) => {
  if (process.platform === 'win32') return;
  const root = fs.mkdtempSync(path.join(execTmpRoot(), 'ento-grok-dir-'));
  t.after(() => fs.rmSync(root, { recursive: true, force: true }));
  const binDir = path.join(root, 'bin');
  const home = path.join(root, 'home');
  fs.mkdirSync(path.join(binDir, 'entomatica-grok'), { recursive: true });
  const cli = path.join(binDir, 'entomatica');
  fs.writeFileSync(cli, '#!/bin/sh\n', { mode: 0o755 });

  const errors = [];
  const vscode = {
    extensions: { getExtension: () => ({}) },
    workspace: { getConfiguration: () => ({ inspect: () => ({}) }) },
    window: {
      showErrorMessage: (m) => errors.push(m),
      showWarningMessage: async () => { throw new Error('should not prompt when binary is a directory'); },
      showInformationMessage: () => {},
    },
  };
  const ok = await grokPanel.connectGrokPanel({ vscode, fs, home, cli, windows: false, version: '0.34.3', log: () => {} });
  assert.equal(ok, false);
  assert.ok(errors.some((e) => /entomatica-grok was not found/.test(e)));
});

test('CardTerminalSession.close() uses endChild default SIGKILL escalation on Linux (VSC-10)', async () => {
  if (process.platform === 'win32') return;
  const child = new EventEmitter();
  child.stdout = new PassThrough();
  child.stderr = new PassThrough();
  child.stdin = new PassThrough();
  child.exitCode = null;
  child.signalCode = null;
  child.killed = false;
  const signals = [];
  child.kill = (sig) => {
    signals.push(sig || 'SIGTERM');
    if (sig === 'SIGKILL') {
      child.signalCode = 'SIGKILL';
      child.emit('close', null);
    }
  };
  // Force immediate kill path when stdin.end throws, then check SIGKILL timer escalation.
  child.stdin.end = () => { throw new Error('broken'); };

  const session = new ct.CardTerminalSession({ cli: 'entomatica', id: 5, spawn: () => child });
  session.start();
  session.close();
  assert.deepEqual(signals, ['SIGTERM']);
  // Wait just past the 1500ms escalation grace window.
  await new Promise((r) => setTimeout(r, 1700));
  assert.deepEqual(signals, ['SIGTERM', 'SIGKILL']);
});

test('Linux zombie detection, pidAlive, relayAnnounced, and pgid-leader killPidTree (VSC-11)', async (t) => {
  if (process.platform !== 'linux') return;

  // isLinuxZombie detects Z and X states and ignores running S/R states.
  const fakeProc = (state) => ({
    readFileSync: (p) => {
      if (p === '/proc/4242/stat') return `4242 (entomatica-codex) ${state} 1 4242 4242 0 -1 0`;
      throw Object.assign(new Error('ENOENT'), { code: 'ENOENT' });
    },
  });
  assert.equal(isLinuxZombie(4242, fakeProc('Z')), true);
  assert.equal(isLinuxZombie(4242, fakeProc('X')), true);
  assert.equal(isLinuxZombie(4242, fakeProc('S')), false);

  // relayAnnounced rejects a zombie relay process on Linux.
  const relayDir = fs.mkdtempSync(path.join(os.tmpdir(), 'ento-relay-z-'));
  t.after(() => fs.rmSync(relayDir, { recursive: true, force: true }));
  const sockPath = path.join(relayDir, 'r-test.sock');
  fs.writeFileSync(sockPath, '');
  const annFile = path.join(relayDir, `${process.pid}.json`);
  fs.writeFileSync(annFile, JSON.stringify({ window: process.pid, relay: process.pid, name: sockPath, token: 'tok' }));
  const zFs = {
    readFileSync: (p, enc) => (p === `/proc/${process.pid}/stat` ? `${process.pid} (node) Z 1 1 1 0 -1 0` : fs.readFileSync(p, enc)),
    existsSync: (p) => fs.existsSync(p),
    statSync: (p) => fs.statSync(p),
  };
  assert.equal(relayAnnounced(relayDir, process.pid, 0, { fs: zFs }), false);

  // pidAlive returns true for live self and false for nonexistent PID.
  assert.equal(pidAlive(process.pid), true);
  assert.equal(pidAlive(99999999), false);

  // killPidTree cleanly terminates a detached Linux process-group leader and its child.
  const child = cp.spawn('/bin/sh', ['-c', 'sleep 30 & wait'], { detached: true, stdio: 'ignore' });
  t.after(() => { try { process.kill(-child.pid, 'SIGKILL'); } catch {} });
  await new Promise((r) => setTimeout(r, 80));
  assert.equal(pidAlive(child.pid), true);
  const killed = await killPidTree(child.pid);
  assert.equal(killed, true);
  await new Promise((r) => {
    if (child.exitCode !== null || child.signalCode !== null) return r();
    child.once('exit', () => r());
    setTimeout(r, 500);
  });
  assert.equal(pidAlive(child.pid), false);
});

test('install-local.js resolveEditorCli checks VSCODE_CLI, code, then codium (PKG-7)', () => {
  const mkCheck = (present) => (cand) => present.has(cand);
  assert.deepEqual(
    resolveEditorCli({ VSCODE_CLI: '/custom/editor', PATH: '/usr/bin' }, 'linux', mkCheck(new Set(['/custom/editor']))),
    { cli: '/custom/editor', source: 'VSCODE_CLI' },
  );
  assert.deepEqual(
    resolveEditorCli({ PATH: '/usr/bin' }, 'linux', mkCheck(new Set(['/usr/bin/code', '/usr/bin/codium']))),
    { cli: '/usr/bin/code', source: 'code' },
  );
  assert.deepEqual(
    resolveEditorCli({ PATH: '/usr/bin' }, 'linux', mkCheck(new Set(['/usr/bin/codium']))),
    { cli: '/usr/bin/codium', source: 'codium' },
  );
  const missing = resolveEditorCli({ PATH: '/usr/bin' }, 'linux', mkCheck(new Set()));
  assert.match(missing.error, /Neither `code` nor `codium`/);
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

test('addons.js v2 rejects C1 control chars, canonicalizes symlinks, and blocks workspaceRemoteValue', async () => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'ento-addon-v2-'));
  try {
    const proj = path.join(root, 'proj');
    const insidePkg = path.join(proj, 'pkg');
    const outsidePkg = path.join(root, 'outside-pkg');
    const linkInside = path.join(root, 'link-to-inside');
    const linkOutside = path.join(root, 'link-to-outside');
    fs.mkdirSync(insidePkg, { recursive: true });
    fs.mkdirSync(outsidePkg, { recursive: true });
    if (process.platform !== 'win32') {
      fs.symlinkSync(insidePkg, linkInside);
      fs.symlinkSync(outsidePkg, linkOutside);
    }

    const mkHarness = (chosenPath, inspectOverride = {}) => {
      const seen = [];
      const warnings = [];
      const errors = [];
      const vscode = {
        workspace: {
          isTrusted: true,
          getConfiguration: () => ({ inspect: () => inspectOverride }),
        },
        window: {
          showOpenDialog: async () => [{ scheme: 'file', fsPath: chosenPath }],
          showInformationMessage: async () => undefined,
        },
      };
      const client = {
        root: () => proj,
        on: () => true,
        gone: false,
        trusted: true,
        warn: (m) => warnings.push(m),
        err: (m) => errors.push(m),
        confirmModal: async () => true,
        post: () => {},
        cliJson: async (args) => {
          seen.push(args);
          return {
            data: {
              id: 'example.test',
              name: 'Example',
              version: '1.0.0',
              unsigned: true,
              requires: [],
              optional: [],
            },
          };
        },
      };
      const webview = { postMessage: (m) => { if (m?.error) errors.push(m.error); } };
      return { vscode, client, webview, seen, warnings, errors };
    };

    // 1. C1 control character in path is rejected before invoking CLI.
    const c1 = mkHarness(path.join(root, 'pkg\u0085bad'));
    await addons.manage(c1.client, c1.vscode, () => '/usr/bin/entomatica', { action: 'install' }, c1.webview);
    assert.equal(c1.seen.length, 0);
    assert.ok(c1.warnings.some((w) => /control characters/i.test(w)));

    // 2. workspaceRemoteValue on entomatica.path blocks add-on management.
    const remote = mkHarness(outsidePkg, { workspaceRemoteValue: '/some/override' });
    await addons.manage(remote.client, remote.vscode, () => '/usr/bin/entomatica', { action: 'install' }, remote.webview);
    assert.equal(remote.seen.length, 0);
    assert.ok(remote.errors.some((e) => /workspace override/i.test(e)));

    // 3. Symlink pointing inside the project is rejected after realpath canonicalization.
    if (process.platform !== 'win32') {
      const inLink = mkHarness(linkInside);
      await addons.manage(inLink.client, inLink.vscode, () => '/usr/bin/entomatica', { action: 'install' }, inLink.webview);
      assert.equal(inLink.seen.length, 0);
      assert.ok(inLink.warnings.some((w) => /outside this project/i.test(w)));

      // 4. Symlink pointing outside the project passes the canonicalized real path to CLI.
      const outLink = mkHarness(linkOutside);
      await addons.manage(outLink.client, outLink.vscode, () => '/usr/bin/entomatica', { action: 'install' }, outLink.webview);
      assert.deepEqual(outLink.seen, [['addons', 'install', fs.realpathSync(outsidePkg)], ['addons', 'list']]);
    }
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
});
