'use strict';
// Live Pull Requests polling, new-PR alerts, remote selection, and Tackle PR task creation.
// Uses stubbed VS Code and CLI execution (no real network, git, or AI provider calls).
const test = require('node:test');
const assert = require('node:assert/strict');
const cp = require('child_process');
const fs = require('fs');
const os = require('os');
const path = require('path');
const vm = require('vm');
const Module = require('module');
const { EventEmitter } = require('events');

const WINDOWS = process.platform === 'win32';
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
const scratch = fs.mkdtempSync(path.join(execTmpRoot(), 'entomatica-pr-live-'));
process.env.ENTOMATICA_HOME = path.join(scratch, 'home');
const cliFile = path.join(scratch, 'bin', 'entomatica' + (WINDOWS ? '.exe' : ''));
fs.mkdirSync(path.dirname(cliFile), { recursive: true });
fs.writeFileSync(cliFile, '', { mode: 0o755 });

let activeWin;
const realExecFile = cp.execFile;
const realSpawn = cp.spawn;
cp.execFile = (file, args, options, done) => {
  const isGit = file === 'git';
  const argv = !isGit && args[0] === '--project' ? args.slice(2) : args;
  activeWin.calls.push({ file, argv });
  const said = activeWin.reply(argv, file) || {};
  setImmediate(() => (said.refused ? done(new Error('exit 1'), '', 'Entomatica: ' + said.refused) : done(null, said.out || '', '')));
};
cp.spawn = () => {
  const child = new EventEmitter();
  for (const name of ['stdout', 'stderr']) child[name] = Object.assign(new EventEmitter(), { setEncoding() {} });
  child.stdin = Object.assign(new EventEmitter(), { write: () => true, end() {} });
  child.kill = () => {};
  setImmediate(() => child.emit('close', 1));
  return child;
};
test.after(() => {
  cp.execFile = realExecFile;
  cp.spawn = realSpawn;
  fs.rmSync(scratch, { recursive: true, force: true, maxRetries: 5, retryDelay: 200 });
});

function openWindow(t, { command = '0.30.1', refreshSeconds = 60 } = {}) {
  const root = fs.mkdtempSync(path.join(scratch, 'project-'));
  const memory = () => {
    const kept = new Map();
    return { get: (key, fallback) => (kept.has(key) ? kept.get(key) : fallback), update: async (key, value) => void kept.set(key, value) };
  };
  const never = () => ({ dispose() {} });
  const shown = { errors: [], info: [], warnings: [] };
  const w = {
    root,
    calls: [],
    reply: () => ({}),
    shown,
    config: { entomatica: { path: cliFile, 'prs.refreshSeconds': refreshSeconds } },
  };
  const message = (list) => async (text, ...rest) => {
    const options = rest[0] && typeof rest[0] === 'object' ? rest.shift() : {};
    list.push({ text, detail: options.detail || '', buttons: rest });
    return undefined;
  };
  const vscode = {
    StatusBarAlignment: { Left: 1 },
    ViewColumn: { Active: -1 },
    TerminalLocation: { Panel: 1, Editor: 2 },
    ConfigurationTarget: { Global: 1, Workspace: 2, WorkspaceFolder: 3 },
    ThemeIcon: class {},
    EventEmitter: class { event = never; fire() {} dispose() {} },
    Uri: { joinPath: (base, ...parts) => ({ fsPath: path.join(base.fsPath, ...parts) }), file: (fsPath) => ({ fsPath }), parse: (text) => ({ text }), from: (parts) => ({ ...parts }) },
    env: { clipboard: { writeText: async () => {} }, openExternal: async () => {} },
    extensions: { getExtension: () => undefined },
    window: {
      terminals: [],
      createStatusBarItem: () => ({ show() {}, hide() {}, dispose() {} }),
      setStatusBarMessage: never,
      onDidChangeWindowState: never,
      onDidCloseTerminal: never,
      createTerminal: () => ({ show() {}, dispose() {} }),
      registerWebviewViewProvider: never,
      showErrorMessage: message(shown.errors),
      showInformationMessage: message(shown.info),
      showWarningMessage: message(shown.warnings),
      showInputBox: async () => undefined,
      showQuickPick: async () => undefined,
      showOpenDialog: async () => undefined,
      createOutputChannel: () => ({ appendLine() {}, clear() {}, show() {}, dispose() {} }),
      createWebviewPanel: () => ({ webview: { postMessage() {}, onDidReceiveMessage: never, asWebviewUri: (u) => u, cspSource: '' }, onDidDispose: never, onDidChangeViewState: never, reveal() {}, dispose() {} }),
    },
    workspace: {
      workspaceFolders: [{ name: 'project', uri: { scheme: 'file', fsPath: root } }],
      onDidChangeWorkspaceFolders: never,
      onDidChangeConfiguration: never,
      registerTextDocumentContentProvider: never,
      getConfiguration: (section) => ({
        get: (key, fallback) => {
          const bag = w.config[section];
          return bag && Object.hasOwn(bag, key) ? bag[key] : fallback;
        },
        inspect: () => undefined,
        update: async (key, value) => { (w.config[section] ||= {})[key] = value; },
      }),
    },
    commands: {
      registerCommand: () => ({ dispose() {} }),
      executeCommand: async () => undefined,
    },
    comments: { createCommentController: () => ({ dispose() {} }) },
  };
  const realLoad = Module._load;
  Module._load = (name, parent, main) => (name === 'vscode' ? vscode : realLoad(name, parent, main));
  const extPath = require.resolve('../extension');
  delete require.cache[extPath];
  activeWin = w;
  let ext;
  try {
    ext = require('../extension');
  } finally {
    Module._load = realLoad;
  }
  const context = {
    subscriptions: [],
    workspaceState: memory(),
    globalState: memory(),
    globalStorageUri: { fsPath: fs.mkdtempSync(path.join(scratch, 'storage-')) },
    extensionUri: vscode.Uri.file(path.resolve(__dirname, '..')),
  };
  w.client = ext.activate(context);
  w.client.command = command;
  w.client.state = { mode: 'board', folder: 'project' };
  w.client.board = { tasks: [], limit: 4, occupied: 0 };
  w.client.changed = async () => {};
  t.after(() => {
    for (const sub of context.subscriptions) if (sub && typeof sub.dispose === 'function') sub.dispose();
  });
  w.page = (visible = true) => {
    const posted = [];
    const webview = { postMessage: (msg) => void posted.push(msg) };
    w.client.sinks.add({ webview, visible: () => visible, watch: [], detail: [], procs: [], kind: 'sidebar' });
    return {
      posted,
      webview,
      last: (type) => posted.findLast((m) => m.type === type),
    };
  };
  return w;
}

const makePr = (number, more = {}) => ({
  host: 'github',
  number,
  title: `PR ${number}`,
  url: `https://github.com/org/repo/pull/${number}`,
  state: 'OPEN',
  isDraft: false,
  author: 'alice',
  headRefName: `feat/pr-${number}`,
  baseRefName: 'main',
  reviewDecision: '',
  checksState: 'SUCCESS',
  mergeable: 'MERGEABLE',
  ...more,
});

test('an open pull request dialog in a hidden board does not keep polling', (t) => {
  const w = openWindow(t, { refreshSeconds: 30 });
  w.page(false);
  w.client.prWatch({ open: true });
  w.client.prNextPollAt = Date.now() - 1;
  const list = t.mock.method(w.client, 'prList', async () => {});
  w.client.maybePollPrs();
  assert.equal(list.mock.callCount(), 0);
  w.page(true);
  w.client.maybePollPrs();
  assert.equal(list.mock.callCount(), 1);
});

test('live PR polling detects new PRs after baseline, notifies bell, clears seen on prWatch, and lists remotes', async (t) => {
  const w = openWindow(t, { refreshSeconds: 30 });
  const page = w.page(true);
  const repo = { host: 'github', hostname: 'github.com', nameWithOwner: 'org/repo', url: 'https://github.com/org/repo', defaultBranch: 'main', remote: 'origin', org: 'org', repoName: 'repo' };
  let remotePrs = [makePr(10)];
  w.reply = (argv, file) => {
    if (file === 'git') return { out: 'upstream\norigin\n' };
    if (argv[0] === 'pr' && argv[1] === 'list') return { out: JSON.stringify({ repo, prs: remotePrs }) };
    return {};
  };

  // First background poll establishes baseline (no new-PR notification spam for already open PR #10).
  await w.client.prList(null, { state: 'open' }, { background: true });
  let msg = page.last('prList');
  assert.equal(msg.openCount, 1);
  assert.deepEqual(msg.newNumbers, []);
  assert.deepEqual(msg.remotes, ['origin', 'upstream']);
  assert.equal(w.shown.info.length, 0);
  assert.equal(w.client.bell.list().length, 0);

  // Second background poll sees PR #11 arrive live -> marks new, notifies bell & VS Code info.
  remotePrs = [makePr(11, { title: 'Fix crash on Windows' }), makePr(10)];
  await w.client.prList(null, { state: 'open' }, { background: true });
  msg = page.last('prList');
  assert.equal(msg.openCount, 2);
  assert.deepEqual(msg.newNumbers, [11]);
  assert.equal(w.shown.info.length, 1);
  assert.match(w.shown.info[0].text, /New PR #11: Fix crash on Windows/);
  assert.equal(w.client.bell.list().length, 1);
  assert.match(w.client.bell.list()[0].title, /PR #11 opened/);

  // Opening the PR dialog marks new PRs as seen.
  await w.client.handle({ type: 'prWatch', open: true, markSeen: true }, page.webview);
  assert.equal(page.last('prSeen').remote, 'origin');
  assert.deepEqual(w.client.prListMessage().newNumbers, []);

  // Newly opened view receives cached live PR list immediately on greet without extra CLI calls.
  const callsBefore = w.calls.length;
  const second = w.page(true);
  w.client.greet(second.webview);
  assert.equal(second.last('prList').openCount, 2);
  assert.equal(w.calls.length, callsBefore);
});

test('prTackle fetches PR context, creates/starts or queues a task with chosen provider/model/permissions, and links the PR', async (t) => {
  const w = openWindow(t);
  const page = w.page(true);
  const pr = makePr(42, { title: 'Refactor scheduler', headRefName: 'feat/sched', baseRefName: 'main' });
  let capturedPrompt = '';
  let capturedAddArgs = null;
  let startedId = null;
  w.client.start = async (id) => { startedId = id; };

  w.reply = (argv, file) => {
    if (file === 'git') return { out: 'origin\n' };
    if (argv[0] === 'pr' && argv[1] === 'show' && argv.includes('--context')) {
      assert.ok(argv.includes('42'));
      assert.ok(argv.includes('--remote'));
      assert.ok(argv.includes('upstream'));
      return { out: JSON.stringify({ repo: { host: 'github', remote: 'upstream', url: 'https://github.com/org/repo' }, number: 42, context: 'Work on this Pull Request: fix failing CI.' }) };
    }
    if (argv[0] === 'add') {
      capturedAddArgs = argv.slice();
      const pf = argv.indexOf('--prompt-file');
      if (pf >= 0) capturedPrompt = fs.readFileSync(argv[pf + 1], 'utf8');
      w.client.board.tasks.push({ id: 77, title: 'Tackle PR #42: Refactor scheduler', state: 'queued', ready: true, isolated: true, provider: 'codex', place: 'panel' });
      return { out: 'Queued #77\n' };
    }
    if (argv[0] === 'pr' && argv[1] === 'show' && !argv.includes('--context')) {
      return { out: JSON.stringify({ repo: { host: 'github', remote: 'upstream' }, pr: { ...pr, checksState: 'FAILURE', body: 'long body', comments: [], reviews: [], checks: [], files: [] } }) };
    }
    return {};
  };

  await w.client.handle({
    type: 'prTackle',
    number: 42,
    pr,
    remote: 'upstream',
    mode: 'work',
    provider: 'codex',
    model: 'gpt-5',
    effort: 'high',
    permission: 'bypass',
    place: 'panel',
    worktree: true,
    instructions: 'Prioritize the Windows unit tests.',
    start: true,
  }, page.webview);

  assert.ok(capturedAddArgs, 'entomatica add ran');
  assert.ok(capturedAddArgs.includes('--worktree'));
  assert.ok(capturedAddArgs.includes('--provider') && capturedAddArgs.includes('codex'));
  assert.ok(capturedAddArgs.includes('--model') && capturedAddArgs.includes('gpt-5'));
  assert.ok(capturedAddArgs.includes('--effort') && capturedAddArgs.includes('high'));
  assert.ok(capturedAddArgs.includes('--permission') && capturedAddArgs.includes('bypass'));
  assert.ok(capturedAddArgs.includes('--place') && capturedAddArgs.includes('panel'));
  assert.match(capturedPrompt, /Prioritize the Windows unit tests\./);
  assert.match(capturedPrompt, /Target branch: feat\/sched/);
  assert.match(capturedPrompt, /git switch -c pr-42 FETCH_HEAD/);
  assert.match(capturedPrompt, /never on this task\u2019s own entomatica\/ branch/);
  assert.match(capturedPrompt, /Work on this Pull Request: fix failing CI\./);
  assert.equal(startedId, 77);
  assert.equal(page.last('prTackled').taskId, 77);
  assert.equal(w.client.keptPrs()[77].pr.number, 42);
  assert.equal(w.client.keptPrs()[77].remote, 'upstream');

  // Refresh PR on the tackled card uses `pr show 42 --remote upstream --json` (not `--task 77`).
  await w.client.handle({ type: 'prStatus', id: 77 }, page.webview);
  assert.equal(w.client.keptPrs()[77].pr.checksState, 'FAILURE');
});

test('prTackle in review mode passes --review and respects start: false (Queue)', async (t) => {
  const w = openWindow(t);
  const page = w.page(true);
  let sawReviewFlag = false;
  let started = false;
  w.client.start = async () => { started = true; };

  w.reply = (argv) => {
    if (argv[0] === 'pr' && argv[1] === 'show') {
      if (argv.includes('--context')) sawReviewFlag = argv.includes('--review');
      return { out: JSON.stringify({ repo: { host: 'github', remote: 'origin' }, number: 5, context: 'Review this Pull Request read-only.' }) };
    }
    if (argv[0] === 'add') {
      w.client.board.tasks.push({ id: 88, title: 'Review PR #5: PR 5', state: 'queued', ready: true, isolated: false });
      return { out: 'Queued #88\n' };
    }
    return {};
  };

  await w.client.handle({
    type: 'prTackle',
    number: 5,
    pr: makePr(5),
    mode: 'review',
    provider: 'claude',
    permission: 'plan',
    place: 'panel',
    worktree: false,
    start: false,
  }, page.webview);

  assert.equal(sawReviewFlag, true);
  assert.equal(started, false);
  assert.equal(page.last('prTackled').started, false);
  assert.equal(page.last('prTackled').mode, 'review');
});

test('pr.js syntax is valid and handles live badge, repo default config, and prTackled messages', () => {
  const prSrc = fs.readFileSync(path.join(__dirname, '..', 'media', 'board', 'pr.js'), 'utf8');
  assert.doesNotThrow(() => new vm.Script(prSrc, { filename: 'pr.js' }));
  assert.match(prSrc, /saveBoardPref\("pr-tackle"/);
  assert.match(prSrc, /send\("prTackle"/);
  assert.match(prSrc, /send\("prWatch"/);
  assert.match(prSrc, /attachTopButton:\s*attachPrTopButton/);
});
