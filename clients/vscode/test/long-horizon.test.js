'use strict';
// Verifies the VS Code extension routes Long Horizon directly to native `entomatica horizon ...`
// and `finish`/`discard` `--pass`/`--miss` CLI commands without `long-horizon.js`.
const { test } = require('node:test');
const assert = require('node:assert/strict');
const cp = require('node:child_process');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const Module = require('node:module');
const { EventEmitter } = require('node:events');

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
const scratch = fs.mkdtempSync(path.join(execTmpRoot(), 'lh-cli-test-'));
test.after(() => fs.rmSync(scratch, { recursive: true, force: true }));

const binDir = path.join(scratch, 'bin');
fs.mkdirSync(binDir);
const cliFile = path.join(binDir, process.platform === 'win32' ? 'entomatica.exe' : 'entomatica');
fs.writeFileSync(cliFile, '', { mode: 0o755 });

const realExecFile = cp.execFile;
const realSpawn = cp.spawn;
let activeHandler;
let lastFeed;

function makeFeed() {
  const child = new EventEmitter();
  child.say = (line) => child.stdout.emit('data', JSON.stringify(line) + '\n');
  child.stdout = Object.assign(new EventEmitter(), { setEncoding() {} });
  child.stderr = Object.assign(new EventEmitter(), { setEncoding() {} });
  child.stdin = Object.assign(new EventEmitter(), { write: () => true, end: () => setImmediate(() => child.emit('close', 0)) });
  child.kill = () => {};
  return child;
}

cp.execFile = (file, args, options, done) => {
  if (typeof options === 'function') {
    done = options;
    options = {};
  }
  if (!activeHandler) return realExecFile(file, args, options, done);
  return activeHandler(args, done);
};
cp.spawn = (file, args, options) => {
  if (!activeHandler) return realSpawn(file, args, options);
  const child = makeFeed();
  lastFeed = child;
  return child;
};

function setup(t, { longHorizon = true, command = '0.26.0', tasks = [], onCli } = {}) {
  const root = fs.mkdtempSync(path.join(scratch, 'repo-'));
  fs.mkdirSync(path.join(root, '.entomatica'));
  const calls = [];
  const copied = [];
  const answers = [];
  const told = [];
  const asked = [];
  const errors = [];
  const posted = [];
  const config = {
    entomatica: {
      path: cliFile,
      'experimental.longHorizon': longHorizon,
    },
  };
  activeHandler = (argv, done) => {
    const args = argv[0] === '--project' ? argv.slice(2) : argv;
    calls.push(args);
    if (onCli) return onCli(args, done);
    setImmediate(() => done(null, '{}', ''));
  };
  t.after(() => {
    activeHandler = undefined;
    lastFeed = undefined;
  });

  const memory = () => {
    const m = new Map();
    return { get: (k, d) => (m.has(k) ? m.get(k) : d), update: async (k, v) => void m.set(k, v) };
  };
  const never = () => ({ dispose() {} });
  const vscode = {
    StatusBarAlignment: { Left: 1 },
    ViewColumn: { Active: -1 },
    ConfigurationTarget: { Global: 1, Workspace: 2, WorkspaceFolder: 3 },
    ThemeIcon: class {},
    Uri: { joinPath: (base, ...parts) => ({ fsPath: path.join(base.fsPath, ...parts) }), file: (fsPath) => ({ fsPath }), parse: (text) => ({ text }) },
    env: { clipboard: { writeText: async (text) => void copied.push(text) }, openExternal: async () => {} },
    window: {
      createStatusBarItem: () => ({ show() {}, hide() {}, dispose() {} }),
      setStatusBarMessage: () => never(),
      onDidChangeWindowState: () => never(),
      onDidCloseTerminal: () => never(),
      createTerminal: () => ({ show() {}, sendText() {}, dispose() {} }),
      createOutputChannel: () => ({ appendLine() {}, show() {}, dispose() {} }),
      showInformationMessage: async (text, ...buttons) => { told.push({ text, buttons }); return answers.shift(); },
      showWarningMessage: async (text, opts, ...buttons) => {
        asked.push({ text, modal: !!(opts && opts.modal), buttons });
        return answers.shift();
      },
      showErrorMessage: async (text) => { errors.push(text); },
      registerWebviewViewProvider: () => never(),
      registerCustomEditorProvider: () => never(),
    },
    workspace: {
      workspaceFolders: [{ uri: { scheme: 'file', fsPath: root }, name: path.basename(root) }],
      getConfiguration: (section) => ({
        get: (key, fallback) => (config[section] && Object.prototype.hasOwnProperty.call(config[section], key) ? config[section][key] : fallback),
        update: async () => {},
      }),
      onDidChangeWorkspaceFolders: () => never(),
      onDidChangeConfiguration: () => never(),
      registerTextDocumentContentProvider: () => never(),
    },
    extensions: { getExtension: () => undefined },
    commands: { registerCommand: () => never(), executeCommand: async () => {} },
  };
  const file = require.resolve('../extension.js');
  delete require.cache[file];
  const load = Module._load;
  Module._load = (request, ...rest) => (request === 'vscode' ? vscode : load(request, ...rest));
  let ext;
  try {
    ext = require(file);
  } finally {
    Module._load = load;
  }
  const context = {
    subscriptions: [],
    extensionUri: { fsPath: path.join(__dirname, '..') },
    globalStorageUri: { fsPath: fs.mkdtempSync(path.join(scratch, 'storage-')) },
    workspaceState: memory(),
    globalState: memory(),
  };
  const client = ext.activate(context);
  const feed = makeFeed();
  client.feed = feed;
  client.command = command;
  client.board = { version: 1, limit: 4, occupied: 0, tasks };
  client.trusted = true;
  client.state = { mode: 'board', longHorizon };
  const webview = { postMessage: async (msg) => void posted.push(msg) };
  client.post = (msg) => void posted.push(msg);
  t.after(() => {
    client.feed = undefined;
    ext.deactivate();
    for (const sub of context.subscriptions) {
      if (sub && typeof sub.dispose === 'function') sub.dispose();
    }
  });
  return { client, feed, webview, calls, copied, answers, asked, told, errors, posted };
}

const SELECTION = { family: 'validation', operation: 'validate', complexity: 2, difficulty: 2, role: 'standalone', sources: 'single' };

test('long-horizon.js is deleted', () => {
  assert.equal(fs.existsSync(path.join(__dirname, '..', 'long-horizon.js')), false);
});

test('horizonPreview, horizonQueue, horizonLocal, horizonToggle and horizonResume route to CLI', async (t) => {
  const seenPromptFiles = [];
  const s = setup(t, {
    onCli(args, done) {
      const pf = args.indexOf('--prompt-file');
      if (pf >= 0) seenPromptFiles.push(fs.readFileSync(args[pf + 1], 'utf8'));
      if (args[0] === 'horizon' && args[1] === 'preview') {
        return setImmediate(() => done(null, JSON.stringify({
          plan: 'Provisional class · validation.',
          question: 'Design one controlled test.',
          advisory: 'Matched estimate.',
          advisory_snapshot: { policy: 'shadow-3', through: 9 },
          pending: 1,
          live_pending: 3,
          bucket: SELECTION,
          inferred: { ...SELECTION, role: 'unknown' },
        }), ''));
      }
      if (args[0] === 'horizon' && args[1] === 'toggle') {
        return setImmediate(() => done(null, JSON.stringify({ enabled: true, auto: true, through: 9, buckets_with_advice: 1, pending_live: 3, pending_live_metered: 2 }), ''));
      }
      return setImmediate(() => done(null, JSON.stringify({ ok: true }), ''));
    },
  });

  await s.client.handle({ type: 'longHorizon', requestId: 'req-1', prompt: 'Validate a single schema', selection: SELECTION }, s.webview);
  const preview = s.posted.find((m) => m.type === 'longHorizonPreview');
  assert.ok(preview);
  assert.equal(preview.requestId, 'req-1');
  assert.equal(preview.livePending, 3);
  assert.deepEqual(preview.advisorySnapshot, { policy: 'shadow-3', through: 9 });
  assert.ok(Array.isArray(preview.choices.family));
  assert.deepEqual(s.calls[0].slice(0, 3), ['horizon', 'preview', '--prompt-file']);
  assert.equal(s.calls[0].includes('--selection-json'), true);
  assert.equal(s.calls[0].includes('--json'), true);
  assert.equal(seenPromptFiles[0], 'Validate a single schema');

  await s.client.handle({ type: 'longHorizonQueue', requestId: 'req-2', prompt: 'Validate a single schema', question: 'Does it pass?', selection: SELECTION }, s.webview);
  assert.deepEqual(s.posted.find((m) => m.type === 'longHorizonSaved' && m.requestId === 'req-2'), { type: 'longHorizonSaved', requestId: 'req-2', kind: 'queue', ok: true });
  assert.deepEqual(s.calls[1].slice(0, 3), ['horizon', 'queue', '--prompt-file']);
  assert.equal(s.calls[1].includes('--question'), true);
  assert.equal(s.calls[1].includes('--request-id'), true);

  await s.client.handle({ type: 'longHorizonLocal', requestId: 'req-3', kind: 'remaining', values: [10, 3], preview: [7] }, s.webview);
  assert.deepEqual(s.posted.find((m) => m.type === 'longHorizonSaved' && m.requestId === 'req-3'), { type: 'longHorizonSaved', requestId: 'req-3', kind: 'local', ok: true });
  assert.deepEqual(s.calls[2], ['horizon', 'local', '--kind', 'remaining', '--values', '10,3', '--preview', '7', '--request-id', 'req-3', '--json']);

  await s.client.handle({ type: 'longHorizonLocal', requestId: 'req-bad', kind: 'bogus', values: [1], preview: [1] }, s.webview);
  assert.deepEqual(s.posted.find((m) => m.type === 'longHorizonSaved' && m.requestId === 'req-bad'), { type: 'longHorizonSaved', requestId: 'req-bad', kind: 'local', ok: false });
  assert.equal(s.calls.length, 3);

  await s.client.handle({ type: 'longHorizonToggle', on: true }, s.webview);
  assert.deepEqual(s.calls[3], ['horizon', 'toggle', '--on', '--json']);
  assert.equal(s.client.horizonStatus.auto, true);
  assert.ok(s.posted.some((m) => m.type === 'horizon' && m.horizon && m.horizon.auto === true));

  await s.client.handle({ type: 'longHorizonResume', live: true }, s.webview);
  await s.client.handle({ type: 'longHorizonResume' }, s.webview);
  assert.deepEqual(s.copied, ['longhorizen --project longhorizen pending --live --all-projects', 'longhorizen --project longhorizen pending']);
  assert.deepEqual(s.errors, []);
});

test('follow feed forwards horizon frames', (t) => {
  const s = setup(t);
  s.client.line(s.feed, { type: 'horizon', horizon: { enabled: true, auto: false, through: 12 } });
  assert.deepEqual(s.client.horizonStatus, { enabled: true, auto: false, through: 12 });
  assert.deepEqual(s.posted[0], { type: 'horizon', horizon: { enabled: true, auto: false, through: 12 } });
});

test('Finish offers Pass and Miss, and Delete a Miss, only when Long Horizon is on', async (t) => {
  // Finish asks only outside Review and Needs you, so the task waits in Queued.
  const task = { id: 7, title: 'Sample task', state: 'queued', isolated: true, place: 'terminal', provider: 'claude' };
  const onCli = (args, done) => setImmediate(() => done(null, args[0] === 'changes' ? JSON.stringify({ has_folder: true, has_branch: true, onto: 'main', ahead: 0, loose: [] }) : '{}', ''));
  const sOn = setup(t, { longHorizon: true, command: '0.20.0', tasks: [task], onCli });
  const openedJobs = [];
  sOn.client.openJob = (_t, _what, args) => void openedJobs.push(args);

  sOn.answers.push('Finish \u00b7 Pass');
  await sOn.client.finishTask(7);
  assert.deepEqual(sOn.asked[0].buttons, ['Finish \u00b7 Pass', 'Finish \u00b7 Miss', 'Finish, no push', 'Finish and push']);
  assert.deepEqual(openedJobs[0], ['finish', '7', '--pass']);

  sOn.answers.push('Finish \u00b7 Miss');
  await sOn.client.finishTask(7);
  assert.deepEqual(openedJobs[1], ['finish', '7', '--miss']);

  sOn.answers.push('Delete with its folder and branch \u00b7 Miss');
  await sOn.client.deleteTask(7);
  assert.deepEqual(sOn.asked[2].buttons, ['Delete the task only', 'Delete with its folder and branch', 'Delete with its folder and branch \u00b7 Miss']);
  assert.deepEqual(sOn.calls.filter(([verb]) => verb !== 'changes'), [['discard', '7', '--miss'], ['delete', '7']]);

  const sOff = setup(t, { longHorizon: false, command: '0.20.0', tasks: [task], onCli });
  sOff.client.openJob = () => {};
  await sOff.client.finishTask(7);
  assert.deepEqual(sOff.asked[0].buttons, ['Finish, no push', 'Finish and push']);
  sOff.answers.push('Delete with its folder and branch');
  await sOff.client.deleteTask(7);
  assert.deepEqual(sOff.asked[1].buttons, ['Delete the task only', 'Delete with its folder and branch']);
  assert.deepEqual(sOff.calls.filter(([verb]) => verb !== 'changes'), [['discard', '7'], ['delete', '7']]);
});

test('a finished task offers Pass and Miss without waiting for an answer, and a done card grades with one command', async (t) => {
  const task = { id: 8, title: 'Sample task', state: 'review', isolated: false, place: 'terminal', provider: 'claude' };
  const s = setup(t, { tasks: [task] });
  s.client.horizonStatus = { auto: true, grading: true };
  const grades = () => s.calls.filter(([verb]) => verb === 'horizon');

  await s.client.finishReview(8);
  assert.deepEqual(s.told.at(-1).buttons, ['Pass', 'Miss']);
  assert.deepEqual(s.calls.find(([verb]) => verb === 'done'), ['done', '8']);
  assert.deepEqual(grades(), [], 'closing the notice grades nothing');

  s.answers.push('Miss');
  await s.client.finishReview(8);
  await new Promise((r) => setTimeout(r, 20));
  assert.deepEqual(grades(), [['horizon', 'grade', '8', 'miss']]);

  await s.client.handle({ type: 'grade', id: 8, verdict: 'pass' }, s.webview);
  await s.client.handle({ type: 'grade', id: 8, verdict: 'maybe' }, s.webview);
  assert.deepEqual(grades().slice(1), [['horizon', 'grade', '8', 'pass']]);

  // A verdict given with the Finish is not asked for again, nor is one Long Horizon would not keep.
  await s.client.finishReview(8, { verdict: 'pass' });
  assert.deepEqual(s.told.at(-1).buttons, []);
  s.client.horizonStatus = { auto: false };
  await s.client.finishReview(8);
  assert.deepEqual(s.told.at(-1).buttons, []);
});

test('Finish asks Pass or Miss first, and closing the question finishes nothing', async (t) => {
  const task = { id: 9, title: 'Sample task', state: 'review', isolated: false, place: 'terminal', provider: 'claude' };
  const s = setup(t, { tasks: [task] });
  s.client.horizonStatus = { auto: true, grading: true };
  const done = () => s.calls.filter(([verb]) => verb === 'done');

  await s.client.handle({ type: 'finish', id: 9 }, s.webview);
  assert.deepEqual(s.told.at(-1).buttons.slice(-3), ['Pass', 'Miss', 'Skip']);
  assert.deepEqual(done(), []);

  s.answers.push('Miss');
  await s.client.handle({ type: 'finish', id: 9 }, s.webview);
  assert.deepEqual(done(), [['done', '9', '--miss']]);

  // Skip finishes without a grade, and the notice does not ask again.
  s.answers.push('Skip');
  await s.client.handle({ type: 'finishLocal', id: 9 }, s.webview);
  assert.deepEqual(done().at(-1), ['done', '9']);
  assert.deepEqual(s.told.at(-1).buttons, []);

  // Turned off in Settings, Finish goes straight on.
  s.client.look = { parts: { 'msg.grade': false } };
  const before = s.told.length;
  await s.client.handle({ type: 'finish', id: 9 }, s.webview);
  assert.equal(s.told.length, before + 1);
  assert.deepEqual(s.told.at(-1).buttons, ['Pass', 'Miss']);
});

test('auto-enable on opt-in, insights, backfill, and greet horizon status', async (t) => {
  const task = { id: 9, title: 'Horizon task', state: 'review', isolated: true, place: 'panel', provider: 'antigravity' };
  const s = setup(t, {
    longHorizon: true,
    tasks: [task],
    onCli(args, done) {
      if (args[0] === 'horizon' && args[1] === 'toggle') {
        return setImmediate(() => done(null, JSON.stringify({ enabled: true, auto: true, auto_explicit: true, telemetry_this_board: 2 }), ''));
      }
      if (args[0] === 'horizon' && args[1] === 'insights') {
        return setImmediate(() => done(null, JSON.stringify({ status: { auto: true, through: 15 }, insights: { settled_episodes: 2 }, controls: [] }), ''));
      }
      if (args[0] === 'horizon' && args[1] === 'backfill') {
        return setImmediate(() => done(null, JSON.stringify({ captured: 2, skipped: 0, errors: 0 }), ''));
      }
      return setImmediate(() => done(null, '{}', ''));
    },
  });

  // Unset horizon.auto automatically enables once when experimental.longHorizon is on.
  s.client.line(s.feed, { type: 'horizon', horizon: { enabled: false, auto: false, auto_explicit: false } });
  await new Promise((r) => setTimeout(r, 25));
  assert.ok(s.calls.some((c) => c[0] === 'horizon' && c[1] === 'toggle' && c.includes('--on')));
  assert.equal(s.client.horizonStatus.auto, true);

  // Greet forwards horizonStatus to newly opened webviews.
  const greeted = [];
  s.client.greet({ postMessage: (m) => greeted.push(m) });
  assert.ok(greeted.some((m) => m.type === 'horizon' && m.horizon && m.horizon.auto === true));

  // Insights and backfill route cleanly to CLI, and what is read after a backfill covers what the page shows.
  await s.client.handle({ type: 'longHorizonInsights', allProjects: true }, s.webview);
  assert.ok(s.calls.some((c) => c[0] === 'horizon' && c[1] === 'insights' && c.includes('--all-projects')));
  assert.ok(s.posted.some((m) => m.type === 'longHorizonInsights' && m.ok === true));

  await s.client.handle({ type: 'longHorizonBackfill', allProjects: true }, s.webview);
  assert.ok(s.calls.some((c) => c[0] === 'horizon' && c[1] === 'backfill'));
  assert.ok(s.posted.some((m) => m.type === 'longHorizonBackfilled' && m.ok === true));
  assert.deepEqual(s.calls.at(-1), ['horizon', 'insights', '--all-projects', '--json']);
});
