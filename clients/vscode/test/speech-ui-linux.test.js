'use strict';
// Linux parity behavioral tests for Speech/Audio/Recorder and Webview UI fixes (UI-1..UI-12).
// Zero network calls, zero real microphone/provider sessions; all child scripts run disposable Node stubs.
const test = require('node:test');
const assert = require('node:assert/strict');
const cp = require('node:child_process');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');

const speech = require('../speech.js');
const speechWizard = require('../speech-wizard.js');
const drafts = require('../media/board/drafts.js');
const BoardDesign = require('../media/board/design.js');

function execTmpRoot() {
  if (process.platform === 'win32') return os.tmpdir();
  for (const base of [os.tmpdir(), '/var/tmp', __dirname]) {
    const probe = path.join(base, `.ento-speech-ui-probe-${process.pid}-${Date.now()}`);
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

const scratch = fs.mkdtempSync(path.join(execTmpRoot(), 'entomatica-speech-ui-linux-'));
test.after(() => fs.rmSync(scratch, { recursive: true, force: true, maxRetries: 5, retryDelay: 200 }));

function writeWhisperModel(filePath) {
  const buf = Buffer.alloc(64);
  buf.writeUInt32LE(speechWizard.GGML_MAGIC, 0);
  buf.writeInt32LE(51865, 4);
  buf.writeInt32LE(1500, 8);
  buf.writeInt32LE(512, 12);
  buf.writeInt32LE(448, 24);
  buf.writeInt32LE(512, 28);
  buf.writeInt32LE(80, 40);
  fs.writeFileSync(filePath, buf);
}

function writeParakeetModel(filePath) {
  const buf = Buffer.alloc(64);
  buf.writeUInt32LE(speechWizard.GGML_MAGIC, 0);
  for (const [off, val] of [[4, 8192], [12, 1024], [16, 8], [20, 24], [24, 128], [32, 512], [36, 8]]) buf.writeInt32LE(val, off);
  fs.writeFileSync(filePath, buf);
}

// ---- UI-1 & UI-2: Linux recorder chain, low-latency parecord, and runtime fallback --------------

test('UI-1 & UI-2: recordersFor returns full Linux fallback chain and parecord includes low-latency flags', () => {
  if (process.platform === 'win32') return;
  const binDir = fs.mkdtempSync(path.join(scratch, 'bins-'));
  for (const name of ['pw-record', 'parecord', 'arecord', 'ffmpeg']) {
    fs.writeFileSync(path.join(binDir, name), '#!/bin/sh\n', { mode: 0o755 });
  }
  const list = speech.recordersFor('/ext', 'linux', { PATH: binDir });
  assert.deepEqual(list.map((r) => r.name), ['pw-record', 'parecord', 'arecord', 'ffmpeg (pulse)', 'ffmpeg (alsa)']);
  const pa = list.find((r) => r.name === 'parecord');
  assert.ok(pa.args.includes('--latency-msec=100'), 'parecord sets low latency');
  assert.ok(pa.args.includes('--process-time-msec=25'), 'parecord sets process time');
  const ffAlsa = list.find((r) => r.name === 'ffmpeg (alsa)');
  assert.ok(ffAlsa.args.includes('-f') && ffAlsa.args.includes('alsa'), 'ffmpeg has alsa fallback');
});

test('UI-1: record() falls back on Linux when first recorder exits immediately, fails ENOENT, or times out silent', async () => {
  if (process.platform === 'win32') return;
  const passes = path.join(scratch, 'fallback-passes');
  const failExit = path.join(scratch, 'rec-fail.js');
  const hangSilent = path.join(scratch, 'rec-hang.js');
  const goodMic = path.join(scratch, 'rec-good.js');
  const engineScript = path.join(scratch, 'engine-echo.js');

  fs.writeFileSync(failExit, "process.stderr.write('can\\'t connect: Host is down\\n'); process.exit(1);");
  fs.writeFileSync(hangSilent, "process.on('SIGINT', () => process.exit(0)); setInterval(() => {}, 1000);");
  fs.writeFileSync(goodMic, "process.on('SIGINT', () => process.exit(0)); process.stdout.on('error', () => process.exit(0)); const chunk = Buffer.alloc(3200, 60); process.stdout.write(chunk); setInterval(() => process.stdout.write(chunk), 40);");
  fs.writeFileSync(engineScript, "const fs = require('fs'); const wav = fs.readFileSync(0); console.log(wav.toString('latin1', 0, 4) === 'RIFF' && wav.length > 44 ? 'fallback ok' : 'bad wav');");

  const opts = speech.speechSettings((k, fb) => ({ provider: 'custom', customPath: process.execPath, customArgs: [engineScript] })[k] ?? fb);

  const runWith = (recorders, extra = {}) => new Promise((resolve) => {
    let result = '';
    const rec = speech.record(opts, {
      recording: () => setTimeout(() => rec.stop(), 220),
      transcribing() {},
      text: (words) => { result = words; },
      error: (msg) => { result = 'ERR:' + msg; },
    }, { recorders, tempRoot: passes, ...extra });
    void rec.closed.then(() => resolve(result));
  });

  // 1. Immediate non-zero exit with 0 bytes -> falls back to working recorder.
  const r1 = await runWith([
    { file: process.execPath, args: [failExit], name: 'pw-record' },
    { file: process.execPath, args: [goodMic], name: 'parecord' },
  ]);
  assert.equal(r1, 'fallback ok');

  // 2. ENOENT spawn error -> falls back to working recorder.
  const r2 = await runWith([
    { file: path.join(scratch, 'does-not-exist-bin'), args: [], name: 'pw-record' },
    { file: process.execPath, args: [goodMic], name: 'arecord' },
  ]);
  assert.equal(r2, 'fallback ok');

  // 3. Startup timeout with 0 audio bytes -> terminates hung recorder cleanly and falls back.
  const r3 = await runWith([
    { file: process.execPath, args: [hangSilent], name: 'pw-record' },
    { file: process.execPath, args: [goodMic], name: 'parecord' },
  ], { startTimeoutMs: 600 });
  assert.equal(r3, 'fallback ok');

  // 4. All candidates fail -> surfaces error cleanly and leaves no temp dir.
  const r4 = await runWith([
    { file: process.execPath, args: [failExit], name: 'pw-record' },
    { file: process.execPath, args: [failExit], name: 'parecord' },
  ]);
  assert.match(r4, /^ERR:The microphone recorder stopped by itself: can't connect: Host is down$/);
  assert.deepEqual(fs.readdirSync(passes), []);
});

// ---- UI-3: Symlink traversal with cycle protection & Linux X_OK checks --------------------------

test('UI-3: speech-wizard follows symlinks, guards directory cycles, and checks X_OK on Linux', async () => {
  if (process.platform === 'win32') return;
  const root = fs.mkdtempSync(path.join(scratch, 'wiz-sym-'));
  const realBinDir = path.join(root, 'real-bin');
  const realModelDir = path.join(root, 'real-models');
  const scanDir = path.join(root, 'scan');
  const nestedDir = path.join(scanDir, 'sub');
  fs.mkdirSync(realBinDir, { recursive: true });
  fs.mkdirSync(realModelDir, { recursive: true });
  fs.mkdirSync(nestedDir, { recursive: true });

  const realExe = path.join(realBinDir, 'whisper-cli');
  const realModel = path.join(realModelDir, 'blob-1234');
  fs.writeFileSync(realExe, '#!/bin/sh\n', { mode: 0o755 });
  writeWhisperModel(realModel);

  // Symlinked binary, symlinked model, broken symlink, and cyclic directory symlink.
  const linkedExe = path.join(scanDir, 'whisper-cli');
  const linkedModel = path.join(nestedDir, 'ggml-base.en.bin');
  fs.symlinkSync(realExe, linkedExe);
  fs.symlinkSync(realModel, linkedModel);
  fs.symlinkSync(path.join(root, 'missing-target'), path.join(scanDir, 'broken-link'));
  fs.symlinkSync(scanDir, path.join(nestedDir, 'loop-back'));

  const syncFound = speechWizard.discoverLocalSpeech(scanDir, 'local', { platform: 'linux' });
  assert.equal(syncFound.ready, true);
  assert.equal(syncFound.executable, linkedExe);
  assert.equal(syncFound.models.length, 1);
  assert.equal(syncFound.models[0].path, linkedModel);

  const asyncFound = await speechWizard.discoverLocalSpeechAsync(scanDir, 'local', { platform: 'linux' });
  assert.equal(asyncFound.ready, true);
  assert.equal(asyncFound.executable, linkedExe);
  assert.equal(asyncFound.models.length, 1);

  // Non-executable binary is rejected during discovery and reports chmod +x guidance.
  const noExecDir = path.join(root, 'noexec');
  fs.mkdirSync(noExecDir, { recursive: true });
  const badBin = path.join(noExecDir, 'whisper-cli');
  const okModel = path.join(noExecDir, 'ggml-small.bin');
  fs.writeFileSync(badBin, '#!/bin/sh\n', { mode: 0o644 });
  writeWhisperModel(okModel);

  const discNoExec = await speechWizard.discoverLocalSpeechAsync(noExecDir, 'local', { platform: 'linux' });
  assert.equal(discNoExec.ready, false);
  assert.equal(discNoExec.executable, undefined);
  assert.ok(discNoExec.issues.some((m) => /chmod \+x/.test(m)), `expected chmod +x issue: ${discNoExec.issues}`);

  // When a deeper executable exists alongside a shallower non-executable file, picks the executable one.
  const deeper = path.join(noExecDir, 'build', 'bin');
  fs.mkdirSync(deeper, { recursive: true });
  const goodBin = path.join(deeper, 'whisper-cli');
  fs.writeFileSync(goodBin, '#!/bin/sh\n', { mode: 0o755 });
  const discMixed = await speechWizard.discoverLocalSpeechAsync(noExecDir, 'local', { platform: 'linux' });
  assert.equal(discMixed.ready, true);
  assert.equal(discMixed.executable, goodBin);

  // setupProblem() and verifyLocalSpeechSetup() distinguish non-executable from missing.
  const verifyBad = speechWizard.verifyLocalSpeechSetup({ provider: 'local', executable: badBin, modelPath: okModel }, { platform: 'linux' });
  assert.equal(verifyBad.ok, false);
  assert.match(verifyBad.issues[0], /not executable.*chmod \+x/);

  const setupErr = speech.setupProblem(speech.speechSettings((k, fb) => ({ provider: 'local', whisperPath: badBin, modelPath: okModel })[k] ?? fb));
  assert.match(setupErr, /not executable.*chmod \+x/);

  const missingErr = speech.setupProblem(speech.speechSettings((k, fb) => ({ provider: 'local', whisperPath: path.join(root, 'absent'), modelPath: okModel })[k] ?? fb));
  assert.match(missingErr, /was not found/);
});

// ---- UI-4: speechEnv preserves Linux audio & XDG session variables ------------------------------

test('UI-4: speechEnv preserves Linux audio routing & XDG vars and strips secrets', () => {
  const env = speech.speechEnv('/opt/speech/whisper-cli', {
    PATH: '/usr/bin',
    PULSE_SOURCE: 'alsa_input.usb-mic',
    PIPEWIRE_NODE: '42',
    PIPEWIRE_LATENCY: '128/16000',
    PIPEWIRE_CONFIG_DIR: '/etc/pipewire',
    SPA_PLUGIN_DIR: '/nix/store/spa/lib/spa-0.2',
    XDG_DATA_DIRS: '/usr/local/share:/usr/share',
    XDG_CONFIG_DIRS: '/etc/xdg',
    ANTHROPIC_API_KEY: 'secret-value',
    GITHUB_TOKEN: 'secret-token',
  }, 'linux');
  assert.equal(env.PULSE_SOURCE, 'alsa_input.usb-mic');
  assert.equal(env.PIPEWIRE_NODE, '42');
  assert.equal(env.PIPEWIRE_LATENCY, '128/16000');
  assert.equal(env.PIPEWIRE_CONFIG_DIR, '/etc/pipewire');
  assert.equal(env.SPA_PLUGIN_DIR, '/nix/store/spa/lib/spa-0.2');
  assert.equal(env.XDG_DATA_DIRS, '/usr/local/share:/usr/share');
  assert.equal(env.XDG_CONFIG_DIRS, '/etc/xdg');
  assert.equal(env.LD_LIBRARY_PATH, '/opt/speech');
  assert.equal(env.ANTHROPIC_API_KEY, undefined);
  assert.equal(env.GITHUB_TOKEN, undefined);

  const tarEnv = speech.speechEnv(null, { PATH: '/usr/bin' }, 'linux');
  assert.equal(tarEnv.LD_LIBRARY_PATH, undefined);
});

// ---- UI-6: Linux Parakeet wizard defaults to CPU safely -----------------------------------------

test('UI-6: runLocalSpeechWizard on Linux sets parakeetUseGpu: false and CPU thread count', async () => {
  if (process.platform === 'win32') return;
  const dir = fs.mkdtempSync(path.join(scratch, 'wiz-parakeet-'));
  const exe = path.join(dir, 'parakeet-cli');
  const model = path.join(dir, 'ggml-parakeet-v3.bin');
  fs.writeFileSync(exe, '#!/bin/sh\n', { mode: 0o755 });
  writeParakeetModel(model);

  const saved = {};
  const vscode = {
    ConfigurationTarget: { Global: 1 },
    window: {
      showQuickPick: async (items) => items[0],
      showOpenDialog: async () => [{ fsPath: dir }],
      showInformationMessage: async (_msg, _opts, btn) => btn,
      showWarningMessage: async () => undefined,
    },
  };
  const res = await speechWizard.runLocalSpeechWizard({
    vscode,
    config: { update: async (k, v) => { saved[k] = v; } },
    platform: 'linux',
  });
  assert.equal(res.configured, true);
  assert.equal(saved.provider, 'parakeet');
  assert.equal(saved.parakeetUseGpu, false);
  assert.ok(Number.isInteger(saved.parakeetThreads) && saved.parakeetThreads >= 1 && saved.parakeetThreads <= 8);
});

// ---- UI-7 & PKG-14: recorder/build.js & distro-agnostic hint ------------------------------------

test('UI-7 & PKG-14: recorder/build.js skips cleanly on Linux with updated message and speech.js hint is distro-agnostic', () => {
  if (process.platform === 'win32') return;
  const buildScript = path.join(__dirname, '..', 'recorder', 'build.js');
  const res = cp.spawnSync(process.execPath, [buildScript], { encoding: 'utf8' });
  assert.equal(res.status, 0);
  assert.match(res.stdout, /pw-record, parecord, arecord, or ffmpeg/);

  const speechSrc = fs.readFileSync(path.join(__dirname, '..', 'speech.js'), 'utf8');
  assert.doesNotMatch(speechSrc, /pipewire-bin/);
  const installSrc = fs.readFileSync(path.join(__dirname, '..', 'speech-install.js'), 'utf8');
  assert.doesNotMatch(installSrc, /\bsizeOf\(/);
});

// ---- UI-9 (card.js) & UI-10 (drafts.js): terminal right-click & Linux file manager paste --------

test('UI-10: shouldHandlePasteFiles accepts Linux file manager pastes and still ignores rich text/web pastes', () => {
  const png = { name: 'my shot.png', size: 1024 };
  const pdf = { name: 'notes.pdf', size: 2048 };

  // Empty text/plain -> accepted.
  assert.equal(drafts.shouldHandlePasteFiles({ files: [png], getData: () => '' }).length, 1);
  // Linux Nautilus/Thunar POSIX path in text/plain -> accepted.
  assert.equal(drafts.shouldHandlePasteFiles({
    files: [png],
    getData: (t) => (t === 'text/plain' ? '/home/user/Pictures/my shot.png' : ''),
  }).length, 1);
  // Linux Dolphin/KDE file:/// URI with percent-encoding -> accepted.
  assert.equal(drafts.shouldHandlePasteFiles({
    files: [png],
    getData: (t) => (t === 'text/plain' ? 'file:///home/user/Pictures/my%20shot.png' : ''),
  }).length, 1);
  // Multi-file Linux paste -> accepted.
  assert.equal(drafts.shouldHandlePasteFiles({
    files: [png, pdf],
    getData: (t) => (t === 'text/plain' ? '/tmp/my shot.png\n/tmp/notes.pdf' : ''),
  }).length, 2);
  // GNOME/GTK text/uri-list or x-special/gnome-copied-files -> accepted.
  assert.equal(drafts.shouldHandlePasteFiles({
    files: [png],
    types: ['Files', 'text/uri-list', 'text/plain'],
    getData: (t) => (t === 'text/uri-list' ? 'file:///tmp/my%20shot.png\r\n' : 'my shot.png'),
  }).length, 1);
  assert.equal(drafts.shouldHandlePasteFiles({
    files: [png],
    types: ['Files', 'x-special/gnome-copied-files', 'text/plain'],
    getData: () => '/tmp/my shot.png',
  }).length, 1);

  // Ordinary copied text + preview image -> rejected.
  assert.deepEqual(drafts.shouldHandlePasteFiles({
    files: [png],
    getData: (t) => (t === 'text/plain' ? 'copied spreadsheet cell' : ''),
  }), []);
  // Path whose basename doesn't match the pasted file -> rejected (paste path as text).
  assert.deepEqual(drafts.shouldHandlePasteFiles({
    files: [png],
    getData: (t) => (t === 'text/plain' ? '/etc/hosts' : ''),
  }), []);
  // Non-file URI list (e.g. web link) -> rejected.
  assert.deepEqual(drafts.shouldHandlePasteFiles({
    files: [png],
    types: ['Files', 'text/uri-list', 'text/plain'],
    getData: (t) => (t === 'text/uri-list' ? 'https://example.com/shot.png' : 'https://example.com/shot.png'),
  }), []);
});

// ---- UI-9, UI-11, UI-12: Webview UI Linux parity checks -----------------------------------------

test('UI-9, UI-11, UI-12: terminal right-click exclusion, Shift+drag nudge, Linux fonts, and computer wording', () => {
  const mediaDir = path.join(__dirname, '..', 'media');
  const cardSrc = fs.readFileSync(path.join(mediaDir, 'board', 'card.js'), 'utf8');
  const settingsSrc = fs.readFileSync(path.join(mediaDir, 'board', 'settings.js'), 'utf8');
  const themeSrc = fs.readFileSync(path.join(mediaDir, 'board', 'theme.js'), 'utf8');
  const kitCss = fs.readFileSync(path.join(mediaDir, 'board', 'workspaces', 'kit.css'), 'utf8');
  const editorSrc = fs.readFileSync(path.join(mediaDir, 'theme-editor', 'editor.js'), 'utf8');

  // UI-9: card.js bypasses card context menu unconditionally inside .card-terminal / .xterm.
  assert.match(cardSrc, /node\?\.closest\?\.\("\.card-terminal, \.xterm"\)/);

  // UI-11: editor.js accepts Shift+drag alongside Alt+drag to avoid Linux WM Alt+drag hijack.
  assert.match(editorSrc, /nudge:\s*ev\.altKey \|\| ev\.shiftKey/);
  assert.match(editorSrc, /Hold Shift or Alt and drag/);

  // UI-12: Linux fonts present in FONTS datalist and every font entry validates with BoardDesign.
  const fontsMatch = /FONTS\s*=\s*(\[[\s\S]*?\]);/.exec(editorSrc);
  assert.ok(fontsMatch, 'FONTS array found in editor.js');
  const fonts = JSON.parse(fontsMatch[1].replace(/,\s*\]/, ']'));
  for (const expected of ['Ubuntu', 'Cantarell', 'Noto Sans', 'Liberation Sans', 'DejaVu Sans', 'JetBrains Mono', 'Ubuntu Mono', 'DejaVu Sans Mono', 'Liberation Mono']) {
    assert.ok(fonts.some((f) => f.includes(expected)), `FONTS missing Linux font ${expected}`);
  }
  for (const stack of fonts) {
    assert.equal(BoardDesign.PROPS.font.ok(stack), true, `invalid font stack: ${stack}`);
  }

  // UI-12: Linux serif fallbacks in theme.js and kit.css; no "this PC" in edited UI files.
  assert.match(themeSrc, /Liberation Serif/);
  assert.match(kitCss, /Liberation Serif/);
  for (const [name, src] of [['card.js', cardSrc], ['settings.js', settingsSrc], ['editor.js', editorSrc]]) {
    assert.doesNotMatch(src, /this PC/i, `${name} should use "this computer" instead of "this PC"`);
  }
});
