'use strict';
// Focused unit tests for Wave 2 UI & speech modules:
//   - clients/vscode/media/board/notifications.js (F225 Notification Bell + ring buffer)
//   - clients/vscode/media/board/drafts.js        (F229 sidebar<->tab draft sync + F127 paste image)
//   - clients/vscode/media/board/card-parts.js    (F192/F198 part visibility + F225 cache warmth cue)
//   - clients/vscode/speech-wizard.js             (F221 local Whisper/Parakeet verification & file wrapper)
// Zero real VS Code windows, zero downloads, zero network calls, temp dirs only.

const { test } = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');

const notifications = require('../media/board/notifications.js');
const drafts = require('../media/board/drafts.js');
const cardParts = require('../media/board/card-parts.js');
const speechWizard = require('../speech-wizard.js');

function withTempDir(fn) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'entomatica-ui-test-'));
  return Promise.resolve().then(() => fn(dir)).finally(() => fs.rmSync(dir, { recursive: true, force: true }));
}

function writeWhisperModel(filePath) {
  const buf = Buffer.alloc(64);
  buf.writeUInt32LE(speechWizard.GGML_MAGIC, 0);
  buf.writeInt32LE(51865, 4); // vocab
  buf.writeInt32LE(1500, 8);  // audio ctx
  buf.writeInt32LE(512, 12);  // audio state
  buf.writeInt32LE(448, 24);  // text ctx
  buf.writeInt32LE(512, 28);  // text state
  buf.writeInt32LE(80, 40);   // mels
  fs.writeFileSync(filePath, buf);
}

function writeParakeetModel(filePath) {
  const buf = Buffer.alloc(64);
  buf.writeUInt32LE(speechWizard.GGML_MAGIC, 0);
  buf.writeInt32LE(8192, 4);
  buf.writeInt32LE(1024, 12);
  buf.writeInt32LE(8, 16);
  buf.writeInt32LE(24, 20);
  buf.writeInt32LE(128, 24);
  buf.writeInt32LE(512, 32);
  buf.writeInt32LE(8, 36);
  fs.writeFileSync(filePath, buf);
}

// ---- F225: Notification ring buffer & badge severity --------------------------------------------

test('notifications: ring buffer caps at 20, deduplicates consecutive items, and ranks badge severity', () => {
  const persisted = new Map();
  let changes = 0;
  const store = {
    get: (k) => persisted.get(k),
    update: (k, v) => persisted.set(k, v),
  };
  let tick = 1_766_000_000_000;
  const buf = new notifications.NotificationRingBuffer({
    capacity: 20,
    store,
    now: () => new Date((tick += 1000)),
    onChange: () => { changes += 1; },
  });

  // Push 25 distinct notifications -> newest 20 kept.
  for (let i = 1; i <= 25; i += 1) {
    buf.push({ kind: 'finished', title: `Task #${i} finished`, cardId: String(i) });
  }
  assert.equal(buf.list().length, 20);
  assert.equal(buf.list()[0].title, 'Task #25 finished');
  assert.equal(buf.list()[19].title, 'Task #6 finished');

  // Consecutive duplicate updates timestamp instead of adding another row.
  const beforeLen = buf.list().length;
  buf.push({ kind: 'finished', title: 'Task #25 finished', cardId: '25' });
  assert.equal(buf.list().length, beforeLen);

  // Badge severity: info/finished -> plain; needs-you -> needs; error -> err.
  assert.equal(notifications.badgeState(buf.list()).tone, '');
  buf.push({ kind: 'needs-you', title: 'Task #9 asked a question', cardId: '9' });
  assert.equal(notifications.badgeState(buf.list()).tone, 'needs');
  buf.push({ kind: 'error', title: 'Finish failed on #9', cardId: '9' });
  const errBadge = notifications.badgeState(buf.list());
  assert.equal(errBadge.tone, 'err');
  assert.equal(errBadge.label, '20');
  assert.equal(errBadge.hidden, false);

  // Persistence survives reload into a fresh buffer instance (including lastReadId).
  const reloaded = new notifications.NotificationRingBuffer({ store });
  assert.equal(reloaded.list().length, 20);
  assert.equal(reloaded.list()[0].kind, 'error');
  assert.equal(reloaded.unreadCount(), 20);

  assert.equal(reloaded.markAllRead(), true);
  assert.equal(reloaded.unreadCount(), 0);
  const afterRead = new notifications.NotificationRingBuffer({ store });
  assert.equal(afterRead.unreadCount(), 0);

  afterRead.push({ kind: 'info', title: 'One more notification', cardId: '42' });
  assert.equal(afterRead.unreadCount(), 1);

  // Clear empties list, resets persisted lastReadId, and hides badge.
  afterRead.clear();
  assert.equal(afterRead.list().length, 0);
  assert.equal(afterRead.lastReadId, '');
  assert.equal(new notifications.NotificationRingBuffer({ store }).lastReadId, '');
  assert.equal(notifications.badgeState(afterRead.list()).hidden, true);
  assert.ok(changes > 0);

  const notifSrc = fs.readFileSync(path.join(__dirname, '..', 'media', 'board', 'notifications.js'), 'utf8');
  assert.doesNotMatch(notifSrc, /root\.nf(Open|Close|Toggle)Popover/);
});

// ---- F229 & F127: Draft sync (sidebar <-> editor tab) and paste image ---------------------------

test('drafts: explicit sidebar<->tab copy sync transfers only on request and cancels on local edits', () => {
  const sentA = [];
  const sentB = [];
  let draftA = drafts.normalizeDraft({ prompt: 'Build ranked search index', provider: 'claude', model: 'opus', worktree: true });
  let draftB = drafts.normalizeDraft({ prompt: '' });

  const sidebar = drafts.createPeerDraftSync({
    send: (type, payload) => sentA.push({ type, payload }),
    getDraft: () => draftA,
    applyDraft: (next) => { draftA = next; },
  });
  const editor = drafts.createPeerDraftSync({
    send: (type, payload) => sentB.push({ type, payload }),
    getDraft: () => draftB,
    applyDraft: (next) => { draftB = next; },
    makeRequestId: () => 'req-1',
  });

  // Sidebar announces availability; no prompt text crosses views yet.
  sidebar.syncOffer();
  assert.equal(sentA.length, 1);
  assert.deepEqual(sentA[0], { type: 'peerDraft', payload: { action: 'offer', available: true } });

  // Editor receives offer while empty -> button shows "Copy sidebar draft".
  editor.handleMessage({ available: true, from: 'sidebar' });
  assert.equal(editor.getUiState().buttonHidden, false);
  assert.equal(editor.getUiState().buttonLabel, 'Copy sidebar draft');

  // Editor explicitly requests copy -> sidebar replies -> editor receives copy while sidebar keeps original!
  assert.equal(editor.requestCopy(), true);
  assert.deepEqual(sentB[0], { type: 'peerDraft', payload: { action: 'request', requestId: 'req-1' } });
  sidebar.handleMessage({ request: 'req-1' });
  const reply = sentA[1].payload;
  assert.equal(reply.action, 'reply');
  assert.equal(reply.fields.prompt, 'Build ranked search index');

  editor.handleMessage({ requestId: 'req-1', fields: reply.fields });
  assert.equal(draftB.prompt, 'Build ranked search index');
  assert.equal(draftB.worktree, true);
  assert.equal(draftA.prompt, 'Build ranked search index'); // original stays in place
  assert.equal(editor.getUiState().notice, drafts.COPY_MESSAGES.copied);

  // Typing in editor while a copy is pending cancels it without overwriting user input.
  draftB = drafts.normalizeDraft({ prompt: '' });
  editor.handleMessage({ available: true, from: 'sidebar' });
  assert.equal(editor.requestCopy(), true);
  draftB = drafts.normalizeDraft({ prompt: 'User started typing' });
  editor.syncOffer();
  assert.equal(editor.getUiState().notice, drafts.COPY_MESSAGES.changed);
  editor.handleMessage({ requestId: 'req-1', fields: reply.fields });
  assert.equal(draftB.prompt, 'User started typing');

  sidebar.dispose();
  editor.dispose();
});

test('drafts: paste-image filter ignores text pastes, enforces 20 MB cap, and inserts lines at caret', async () => {
  const png = { name: 'screenshot.png', size: 1024 };
  const huge = { name: 'huge.bin', size: drafts.ATTACH_MAX_BYTES + 1 };

  // Clipboard with plain text must NOT hijack native text paste.
  assert.deepEqual(drafts.shouldHandlePasteFiles({ files: [png], getData: () => 'copied text' }), []);
  // Clipboard with image file and no plain text IS handled.
  assert.equal(drafts.shouldHandlePasteFiles({ files: [png], getData: () => '' }).length, 1);

  const prepared = await drafts.preparePastedFiles([png, huge], async (f) => `b64:${f.name}`);
  assert.deepEqual(prepared.files, [{ name: 'screenshot.png', data: 'b64:screenshot.png' }]);
  assert.deepEqual(prepared.tooLarge, ['huge.bin']);

  const lines = drafts.formatAttachmentLines(['C:/repo/.entomatica/attachments/shot.png', 'C:/repo/notes.pdf']);
  assert.equal(lines, '[attached image: C:/repo/.entomatica/attachments/shot.png]\n[attached file: C:/repo/notes.pdf]');

  const inserted = drafts.insertAttachedAtCaret('Inspect this screenshot:\nThen fix it.', 24, lines);
  assert.equal(
    inserted.value,
    'Inspect this screenshot:\n[attached image: C:/repo/.entomatica/attachments/shot.png]\n[attached file: C:/repo/notes.pdf]\nThen fix it.',
  );
});

// ---- F192 / F198 / F225: Card parts visibility & prompt-cache warmth cue ------------------------

test('card-parts: resolves visibility across prefs/presets/F198 context and computes 5-minute cache warmth cue', () => {
  assert.equal(cardParts.resolvePartVisibility('timeline', {}, {}, 'everyday').visible, false);
  assert.equal(cardParts.resolvePartVisibility('timeline', {}, {}, 'full').visible, true);
  assert.equal(cardParts.resolvePartVisibility('checks', { checks: 'collapsed' }, {}, 'full').collapsed, true);
  assert.equal(cardParts.resolvePartVisibility('checks', {}, { checks: false }, 'full').visible, false);

  assert.equal(cardParts.featureSettingsTopic('dictate'), 'speech');
  assert.equal(cardParts.featureSettingsTopic('cacheWarmth'), 'card.cacheWarmthCue');
  const ctx = JSON.parse(cardParts.featureContextAttr('dictate'));
  assert.equal(ctx.entomaticaFeatureSettings, 'dictate');
  assert.equal(ctx.preventDefaultContextMenuItems, false);

  const nowMs = 1_766_000_300_000;
  // 2 minutes ago in Unix seconds -> ~3m left.
  const reviewTask = {
    id: 7,
    state: 'review',
    group: 'review',
    session: 'sess-123',
    updated: Math.floor((nowMs - 120_000) / 1000),
  };
  const warm = cardParts.cardCacheWarmth(reviewTask, { nowMs, enabled: true });
  assert.ok(warm);
  assert.equal(warm.label, 'Cache warm \u00b7 ~3m left');
  assert.equal(warm.tooltip, cardParts.CACHE_WARMTH_TOOLTIP);

  // Under 1 minute left -> <1m left.
  const almostCold = { ...reviewTask, updated: Math.floor((nowMs - 260_000) / 1000) };
  assert.equal(cardParts.cardCacheWarmth(almostCold, { nowMs, enabled: true }).label, 'Cache warm \u00b7 <1m left');

  // Expired (>5 min), disabled, queued, or no session -> null.
  assert.equal(cardParts.cardCacheWarmth({ ...reviewTask, updated: Math.floor((nowMs - 301_000) / 1000) }, { nowMs, enabled: true }), null);
  assert.equal(cardParts.cardCacheWarmth(reviewTask, { nowMs, enabled: false }), null);
  assert.equal(cardParts.cardCacheWarmth({ ...reviewTask, state: 'queued', group: 'queued' }, { nowMs, enabled: true }), null);
  assert.equal(cardParts.cardCacheWarmth({ ...reviewTask, session: '' }, { nowMs, enabled: true }), null);
});

// ---- F221: Guided local speech setup wizard & Parakeet file wrapper (zero downloads/cloud) ------

test('speech-wizard: validates local Whisper/Parakeet folders, rejects bad headers & cloud providers, and builds safe Parakeet args', async () => {
  await withTempDir(async (dir) => {
    const winPlatform = 'win32';
    const whisperDir = path.join(dir, 'whisper');
    const parakeetDir = path.join(dir, 'parakeet');
    fs.mkdirSync(whisperDir, { recursive: true });
    fs.mkdirSync(parakeetDir, { recursive: true });

    const whisperExe = path.join(whisperDir, 'whisper-cli.exe');
    const whisperModel = path.join(whisperDir, 'ggml-base.en.bin');
    const badModel = path.join(whisperDir, 'ggml-corrupt.bin');
    fs.writeFileSync(whisperExe, 'stub');
    writeWhisperModel(whisperModel);
    fs.writeFileSync(badModel, 'not a ggml model');

    const parakeetExe = path.join(parakeetDir, 'parakeet-cli.exe');
    const parakeetModel = path.join(parakeetDir, 'ggml-parakeet-tdt.bin');
    const audioFile = path.join(dir, 'sample.wav');
    fs.writeFileSync(parakeetExe, 'stub');
    writeParakeetModel(parakeetModel);
    fs.writeFileSync(audioFile, 'RIFFstub');

    // Discovery finds valid executables & GGML models, ignoring corrupt headers.
    const foundW = speechWizard.discoverLocalSpeech(whisperDir, 'local', { platform: winPlatform });
    assert.equal(foundW.ready, true);
    assert.equal(foundW.executable, whisperExe);
    assert.deepEqual(foundW.models, [{ label: 'base.en', path: whisperModel }]);

    const foundP = speechWizard.discoverLocalSpeech(parakeetDir, 'parakeet', { platform: winPlatform });
    assert.equal(foundP.ready, true);
    assert.equal(foundP.executable, parakeetExe);
    assert.deepEqual(foundP.models, [{ label: 'parakeet-tdt', path: parakeetModel }]);

    // Cloud providers are strictly rejected.
    const cloudCheck = speechWizard.verifyLocalSpeechSetup({ provider: 'openai', executable: whisperExe, modelPath: whisperModel }, { platform: winPlatform });
    assert.equal(cloudCheck.ok, false);
    assert.match(cloudCheck.issues[0], /zero cloud/i);

    // Mismatched model header (Whisper model given to Parakeet) is rejected.
    const mismatch = speechWizard.verifyLocalSpeechSetup({ provider: 'parakeet', executable: parakeetExe, modelPath: whisperModel }, { platform: winPlatform });
    assert.equal(mismatch.ok, false);

    // Wizard saves settings ONLY after explicit modal confirmation; cancelling saves nothing.
    const saved = {};
    const config = { update: async (k, v) => { saved[k] = v; } };
    const cancelVscode = {
      ConfigurationTarget: { Global: 1 },
      window: {
        showQuickPick: async (items) => items[0],
        showOpenDialog: async () => [{ fsPath: parakeetDir }],
        showInformationMessage: async () => undefined, // user cancels confirmation
        showWarningMessage: async () => undefined,
      },
    };
    const cancelled = await speechWizard.runLocalSpeechWizard({ vscode: cancelVscode, config, platform: winPlatform });
    assert.equal(cancelled.configured, false);
    assert.equal(cancelled.cancelled, true);
    assert.deepEqual(saved, {});

    const confirmVscode = {
      ...cancelVscode,
      window: {
        ...cancelVscode.window,
        showInformationMessage: async (_msg, _opts, btn) => btn,
      },
    };
    const confirmed = await speechWizard.runLocalSpeechWizard({ vscode: confirmVscode, config, platform: winPlatform });
    assert.equal(confirmed.configured, true);
    assert.equal(saved.provider, 'parakeet');
    assert.equal(saved.parakeetPath, parakeetExe);
    assert.equal(saved.parakeetModelPath, parakeetModel);

    // Parakeet file transcription wrapper builds exact safe args and strips secret env vars.
    const parakeetOpts = {
      provider: 'parakeet',
      executable: parakeetExe,
      modelPath: parakeetModel,
      parakeet: { threads: 6, useGpu: false, gpuDevice: 1, printSegments: true, quiet: true },
    };
    const args = speechWizard.buildParakeetFileArgs(parakeetOpts, [audioFile]);
    assert.deepEqual(args, ['-m', parakeetModel, '-t', '6', '-dev', '1', '-ng', '-ps', '-np', '-f', audioFile]);

    let capturedEnv;
    const res = await speechWizard.transcribeParakeetFiles(parakeetOpts, [audioFile], {
      platform: winPlatform,
      sourceEnv: { PATH: 'C:\\Windows', OPENAI_API_KEY: 'super-secret', PARAKEET_FOO: '1' },
      execFile: (_file, _args, execOpts, cb) => {
        capturedEnv = execOpts.env;
        assert.equal(execOpts.windowsHide, true);
        cb(null, 'Hello from local parakeet', '');
      },
    });
    assert.equal(res.stdout, 'Hello from local parakeet');
    assert.equal(capturedEnv.OPENAI_API_KEY, undefined);
    assert.equal(capturedEnv.PARAKEET_FOO, '1');
  });
});
