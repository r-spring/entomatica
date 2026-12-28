'use strict';
// Wave 5 sidebar wiring, end to end through the extension host: the notification bell (F225), the
// draft copied between views (F229), pasted attachments (F127), Pull Requests (F199 / F176), the
// context budget on an open card, Run a plan, Capability profiles and Grok's panel.
// The editor is a fake one and every call to the entomatica command goes to a stub below, so no real
// board, provider session, terminal or home folder is touched. Files are written only in a
// throwaway folder.
const test = require('node:test');
const assert = require('node:assert/strict');
const cp = require('child_process');
const fs = require('fs');
const os = require('os');
const path = require('path');
const vm = require('vm');
const Module = require('module');
const { EventEmitter } = require('events');
const { NotificationRingBuffer } = require('../media/board/notifications.js');
const BoardDrafts = require('../media/board/drafts.js');

const WINDOWS = process.platform === 'win32';
const here = (...p) => path.join(__dirname, '..', ...p);
const source = (rel) => fs.readFileSync(here(rel), 'utf8');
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
const scratch = fs.mkdtempSync(path.join(execTmpRoot(), 'entomatica-wiring-'));
process.env.ENTOMATICA_HOME = path.join(scratch, 'home');
const root = path.join(scratch, 'project');
fs.mkdirSync(path.join(root, '.entomatica'), { recursive: true });
const cliFile = path.join(scratch, 'bin', 'entomatica' + (WINDOWS ? '.exe' : ''));
fs.mkdirSync(path.dirname(cliFile), { recursive: true });
fs.writeFileSync(cliFile, '', { mode: 0o755 });

// The command: everything is refused unless a test answers it. A feed ends at once. Nothing real is
// started.
const calls = [];
let customReply = null;
const realExecFile = cp.execFile;
const realSpawn = cp.spawn;
cp.execFile = (file, args, options, done) => {
  const argv = args[0] === '--project' ? args.slice(2) : args;
  calls.push(argv);
  const reply = (err, out, stderr = '') => setImmediate(() => done(err, out, err ? (stderr || 'Entomatica: refused in this test') : stderr));
  if (customReply) {
    const handled = customReply(argv);
    if (handled) return reply(handled.err || null, handled.out ?? '', handled.stderr || '');
  }
  return reply(new Error('refused'), '');
};
cp.spawn = () => {
  const child = new EventEmitter();
  for (const name of ['stdout', 'stderr']) child[name] = Object.assign(new EventEmitter(), { setEncoding() {} });
  child.stdin = Object.assign(new EventEmitter(), { write: () => true, end() {} });
  child.kill = () => {};
  setImmediate(() => child.emit('close', 1));
  return child;
};

// Any part of the editor a test does not name answers with something harmless.
function deep() {
  const fn = function () { return deep(); };
  return new Proxy(fn, { get: (t, k) => (k === 'then' ? undefined : k === Symbol.toPrimitive ? () => '' : k === 'dispose' ? () => {} : deep()) });
}
const lenient = (obj) => new Proxy(obj, { get: (t, k) => (k in t ? t[k] : typeof k === 'string' ? deep() : undefined) });

function fakeEditor() {
  const memory = () => { const kept = new Map(); return { get: (k, f) => (kept.has(k) ? kept.get(k) : f), update: async (k, v) => void kept.set(k, v) }; };
  const never = () => ({ dispose() {} });
  const shown = { warnings: [], info: [], errors: [], warningOpts: [], outputs: new Map() };
  const commands = new Map();
  const executed = [];
  const config = { entomatica: { path: cliFile } };
  const hooks = { onWarning: null, onInput: null, onQuickPick: null };
  const say = (list) => async (text) => void list.push(text);
  const vscode = {
    StatusBarAlignment: { Left: 1 },
    ViewColumn: { Active: -1 },
    ConfigurationTarget: { Global: 1, Workspace: 2, WorkspaceFolder: 3 },
    ThemeIcon: class {},
    Uri: { joinPath: (base, ...parts) => ({ fsPath: path.join(base.fsPath, ...parts) }), file: (fsPath) => ({ fsPath }), parse: (text) => ({ text }), from: (parts) => ({ ...parts }) },
    env: lenient({ clipboard: { writeText: async () => {} } }),
    window: lenient({
      createStatusBarItem: () => ({ show() {}, hide() {}, dispose() {} }),
      registerWebviewViewProvider: never,
      showErrorMessage: say(shown.errors),
      showInformationMessage: say(shown.info),
      showWarningMessage: async (text, opts, ...buttons) => {
        shown.warnings.push(text);
        shown.warningOpts.push({ text, opts, buttons });
        return hooks.onWarning ? hooks.onWarning(text, opts, buttons) : undefined;
      },
      showInputBox: async (opts) => (hooks.onInput ? hooks.onInput(opts) : undefined),
      showQuickPick: async (items, opts) => (hooks.onQuickPick ? hooks.onQuickPick(items, opts) : undefined),
      createOutputChannel: (name) => {
        const lines = [];
        shown.outputs.set(name, lines);
        return { appendLine: (l) => lines.push(l), clear: () => { lines.length = 0; }, show() {}, dispose() {} };
      },
    }),
    workspace: lenient({
      workspaceFolders: [{ uri: { scheme: 'file', fsPath: root } }],
      getConfiguration: (section) => {
        const values = config[section] || (config[section] = {});
        return { get: (k, f) => (values[k] !== undefined ? values[k] : f), inspect: (k) => ({ key: k, globalValue: values[k] }), update: async (k, v) => void (values[k] = v) };
      },
      onDidChangeWorkspaceFolders: never,
      onDidChangeConfiguration: never,
      registerTextDocumentContentProvider: never,
    }),
    extensions: { getExtension: () => undefined },
    commands: {
      registerCommand: (name, run) => { commands.set(name, run); return never(); },
      executeCommand: async (name, ...args) => void executed.push([name, ...args]),
    },
  };
  const context = {
    subscriptions: [],
    extensionUri: { fsPath: here() },
    globalStorageUri: { fsPath: fs.mkdtempSync(path.join(scratch, 'storage-')) },
    workspaceState: memory(),
    globalState: memory(),
  };
  return { vscode, context, shown, commands, executed, hooks, config };
}

function loadExtension(vscode) {
  const file = require.resolve('../extension.js');
  delete require.cache[file];
  const load = Module._load;
  Module._load = (request, ...rest) => (request === 'vscode' ? vscode : load(request, ...rest));
  try {
    return require(file);
  } finally {
    Module._load = load;
  }
}

function fakeWebview(name) {
  const posted = [];
  return { name, posted, cspSource: 'test:', asWebviewUri: (u) => u.fsPath, postMessage: (m) => { posted.push(m); return Promise.resolve(true); }, onDidReceiveMessage: () => ({ dispose() {} }) };
}
const settle = () => new Promise((resolve) => setTimeout(resolve, 30));
// Waits for what a test expects, for a computer too busy to answer within settle's 30 ms.
const until = async (check) => {
  for (let i = 0; i < 600 && !check(); i += 1) await new Promise((resolve) => setTimeout(resolve, 5));
};
const ofType = (webview, type) => webview.posted.filter((m) => m && m.type === type);

const editor = fakeEditor();
const ext = loadExtension(editor.vscode);
const client = ext.activate(editor.context);
test.after(async () => {
  try { await ext.deactivate(); } catch { /* nothing to end */ }
  client.gone = true;
  // The window closes: its timers and listeners go, so the test process can end.
  for (const s of editor.context.subscriptions) { try { s.dispose(); } catch { /* already gone */ } }
  clearInterval(client.timer);
  cp.execFile = realExecFile;
  cp.spawn = realSpawn;
  fs.rmSync(scratch, { recursive: true, force: true, maxRetries: 5, retryDelay: 200 });
});

// ---- F225 notification bell ---------------------------------------------------------------------

test('NotificationRingBuffer counts unread, marks read and clears', () => {
  let changes = 0;
  const bell = new NotificationRingBuffer({ onChange: () => { changes += 1; } });
  bell.push({ kind: 'needs-you', title: 'A needs you', cardId: '1' });
  bell.push({ kind: 'error', title: 'B failed', cardId: '2' });
  assert.equal(bell.unreadCount(), 2);
  assert.equal(bell.markAllRead(), true);
  assert.equal(bell.unreadCount(), 0);
  assert.equal(bell.markAllRead(), false, 'nothing unread: no change');
  bell.push({ kind: 'finished', title: 'C ready' });
  assert.equal(bell.unreadCount(), 1);
  bell.clear();
  assert.deepEqual(bell.list(), []);
  assert.equal(bell.unreadCount(), 0);
  assert.equal(changes, 5);
});

test('bell: pushes reach every view, a view that connects is told, read and clear are broadcast', async () => {
  const a = fakeWebview('sidebar');
  const b = fakeWebview('editor');
  const detachA = client.attach(a, () => false, 'sidebar');
  const detachB = client.attach(b, () => false, 'editor');
  try {
    client.notify([{ task: 5, kind: 'attention', data: 'asked' }, { task: 6, kind: 'exit', data: 'exit 1' }]);
    for (const w of [a, b]) {
      const last = ofType(w, 'notifications').at(-1);
      assert.ok(last, `${w.name} heard the bell`);
      assert.equal(last.unread, 2);
      assert.deepEqual(last.items.map((n) => [n.kind, n.cardId]), [['error', '6'], ['needs-you', '5']]);
    }
    // A page that connects (ready) is told the bell as it is.
    const c = fakeWebview('late');
    const detachC = client.attach(c, () => false, 'editor');
    await client.handle({ type: 'ready' }, c);
    assert.equal(ofType(c, 'notifications').at(-1).items.length, 2);
    detachC();
    await client.handle({ type: 'markNotificationsRead' }, a);
    assert.equal(ofType(b, 'notifications').at(-1).unread, 0, 'read in one view is read in all');
    await client.handle({ type: 'clearNotifications' }, b);
    assert.deepEqual(ofType(a, 'notifications').at(-1).items, []);
  } finally {
    detachA();
    detachB();
  }
});

// ---- F229 peer draft relay -----------------------------------------------------------------------

test('peerDraft: relayed to the other views only, never echoed, and only form fields cross', async () => {
  const a = fakeWebview('sidebar');
  const b = fakeWebview('editor');
  const c = fakeWebview('editor-2');
  const detach = [client.attach(a, () => false, 'sidebar'), client.attach(b, () => false, 'editor'), client.attach(c, () => false, 'editor')];
  try {
    await client.handle({ type: 'peerDraft', action: 'offer', available: true }, a);
    assert.deepEqual(ofType(b, 'peerDraft'), [{ type: 'peerDraft', available: true, from: 'sidebar' }]);
    assert.deepEqual(ofType(c, 'peerDraft'), [{ type: 'peerDraft', available: true, from: 'sidebar' }]);
    assert.equal(ofType(a, 'peerDraft').length, 0, 'never echoed to the sender');
    await client.handle({ type: 'peerDraft', action: 'request', requestId: 'd1' }, b);
    assert.deepEqual(ofType(a, 'peerDraft').at(-1), { type: 'peerDraft', request: 'd1' });
    assert.equal(ofType(b, 'peerDraft').length, 1, 'the requester does not hear its own request');
    await client.handle({ type: 'peerDraft', action: 'reply', requestId: 'd1', fields: { prompt: 'Fix it', provider: 'claude', worktree: true, secret: 'x', title: 7 } }, a);
    const reply = ofType(b, 'peerDraft').at(-1);
    assert.equal(reply.requestId, 'd1');
    assert.equal(reply.fields.prompt, 'Fix it');
    assert.equal(reply.fields.worktree, true);
    assert.equal(reply.fields.title, '', 'a field of the wrong type is emptied');
    assert.equal('secret' in reply.fields, false, 'unknown keys never cross');
    const before = b.posted.length;
    await client.handle({ type: 'peerDraft', action: 'request', requestId: '../x' }, a);
    await client.handle({ type: 'peerDraft', action: 'nonsense' }, a);
    assert.equal(b.posted.length, before, 'malformed messages are dropped');
    // A view that offered and goes away withdraws its offer.
    detach[0]();
    assert.deepEqual(ofType(b, 'peerDraft').at(-1), { type: 'peerDraft', available: false, from: 'sidebar' });
  } finally {
    for (const d of detach.slice(1)) d();
  }
});

test('peerDraft: Copy sidebar draft works end to end through the host with drafts.js', async () => {
  const a = fakeWebview('sidebar');
  const b = fakeWebview('editor');
  const detach = [client.attach(a, () => false, 'sidebar'), client.attach(b, () => false, 'editor')];
  const orchestrator = { planner: 'gemini-4-carbon', plannerEffort: 'high', executorEffort: 'xhigh' };
  let draftA = { prompt: 'Refactor the parser', provider: 'antigravity', model: 'gemini-pro-orchestrator-neon', place: 'terminal', goalMode: true, swarmMode: true, agyOrchestrator: orchestrator };
  let draftB = {};
  const applied = [];
  const sync = (webview, get, set) => BoardDrafts.createPeerDraftSync({
    send: (type, payload) => void client.handle({ type, ...payload }, webview),
    getDraft: get,
    applyDraft: (d) => { applied.push([webview.name, d]); set(d); },
    timeoutMs: 1000,
  });
  const syncA = sync(a, () => draftA, (d) => { draftA = d; });
  const syncB = sync(b, () => draftB, (d) => { draftB = d; });
  for (const [w, s] of [[a, syncA], [b, syncB]]) {
    const post = w.postMessage;
    w.postMessage = (m) => { if (m.type === 'peerDraft') s.handleMessage(m); return post(m); };
  }
  try {
    syncA.syncOffer();
    assert.equal(syncB.getUiState().peer, 'sidebar');
    assert.equal(syncB.getUiState().buttonLabel, 'Copy sidebar draft');
    assert.equal(syncB.requestCopy(), true);
    await settle();
    assert.equal(applied.length, 1);
    assert.equal(applied[0][0], 'editor');
    assert.equal(draftB.prompt, 'Refactor the parser');
    assert.deepEqual([draftB.goalMode, draftB.swarmMode, draftB.agyOrchestrator], [true, true, orchestrator], 'its modes and the Orchestrator’s settings come along');
    assert.equal(draftA.prompt, 'Refactor the parser', 'the original draft stays in place');
    assert.equal(syncB.getUiState().notice, BoardDrafts.COPY_MESSAGES.copied);
  } finally {
    syncA.dispose(); syncB.dispose();
    for (const d of detach) d();
  }
});

// ---- F127 pasted attachments ---------------------------------------------------------------------

const attachDir = path.join(root, '.entomatica', 'attachments');
test('attachData: a pasted file is written atomically inside .entomatica/attachments and sent back', async () => {
  const prevTrusted = client.trusted;
  client.trusted = true;
  const a = fakeWebview('sidebar');
  const detach = client.attach(a, () => false, 'sidebar');
  try {
    const bytes = Buffer.from('\x89PNG fake image bytes');
    await client.handle({ type: 'attachData', target: 'new', files: [{ name: 'Screenshot 1.png', data: bytes.toString('base64') }] }, a);
    const [msg] = ofType(a, 'attached');
    assert.ok(msg, 'the paths came back');
    assert.equal(msg.target, 'new');
    assert.equal(msg.paths.length, 1);
    const written = msg.paths[0];
    assert.equal(path.dirname(written), attachDir);
    assert.match(path.basename(written), /-Screenshot 1\.png$/);
    assert.deepEqual(fs.readFileSync(written), bytes);
    assert.deepEqual(fs.readdirSync(attachDir).filter((n) => n.includes('.part-')), [], 'no part file left behind');
    // The composer puts it at the caret on its own line.
    const line = BoardDrafts.formatAttachmentLines(msg.paths);
    assert.equal(line, `[attached image: ${written}]`);
  } finally {
    client.trusted = prevTrusted;
    detach();
  }
});

test('attachData: over 20 MB is refused and nothing is written', async () => {
  const { decodeAttachment, ATTACH_MAX_BYTES } = ext;
  assert.equal(ATTACH_MAX_BYTES, 20 * 1024 * 1024);
  assert.deepEqual(decodeAttachment(Buffer.alloc(ATTACH_MAX_BYTES + 1).toString('base64')), { tooLarge: true });
  assert.equal(decodeAttachment('not base64!'), undefined);
  const prevTrusted = client.trusted;
  client.trusted = true;
  const a = fakeWebview('sidebar');
  const detach = client.attach(a, () => false, 'sidebar');
  const had = fs.readdirSync(attachDir).length;
  editor.shown.warnings.length = 0;
  try {
    const huge = 'A'.repeat(Math.ceil(ATTACH_MAX_BYTES / 3) * 4 + 4);
    await client.handle({ type: 'attachData', target: 'new', files: [{ name: 'big.png', data: huge }] }, a);
    assert.equal(ofType(a, 'attached').length, 0);
    assert.equal(fs.readdirSync(attachDir).length, had);
    assert.match(editor.shown.warnings.join('\n'), /Over 20 MB, not attached: big\.png/);
  } finally {
    client.trusted = prevTrusted;
    detach();
  }
});

test('attachData: names that try to be paths are refused, and nothing lands outside the folder', async () => {
  const { safeAttachName } = ext;
  for (const bad of ['../evil.png', '..\\evil.png', 'a/b.png', 'a\\b.png', '/etc/passwd', 'C:\\x.png', 'C:x.png', 'x\u0000.png', 'x\n.png', '..', '.', '.hidden', 'trail.', 'nul.txt', 'CON', 'x:stream', '']) {
    assert.equal(safeAttachName(bad), undefined, JSON.stringify(bad));
  }
  assert.equal(safeAttachName('shot.png'), 'shot.png');
  const prevTrusted = client.trusted;
  client.trusted = true;
  const a = fakeWebview('sidebar');
  const detach = client.attach(a, () => false, 'sidebar');
  const had = fs.readdirSync(attachDir).length;
  editor.shown.warnings.length = 0;
  try {
    const data = Buffer.from('x').toString('base64');
    await client.handle({ type: 'attachData', target: 'new', files: [{ name: '../evil.png', data }, { name: '..\\..\\evil.png', data }] }, a);
    await client.handle({ type: 'attachData', target: '../../x', files: [{ name: 'ok.png', data }] }, a);
    assert.equal(ofType(a, 'attached').length, 0);
    assert.equal(fs.readdirSync(attachDir).length, had);
    for (const p of [path.join(root, 'evil.png'), path.join(root, '.entomatica', 'evil.png'), path.join(scratch, 'evil.png')]) assert.equal(fs.existsSync(p), false, p);
    assert.match(editor.shown.warnings.join('\n'), /not a plain file name/);
  } finally {
    client.trusted = prevTrusted;
    detach();
  }
});

// ---- F199 / F176 Pull Requests -------------------------------------------------------------------

test('entomatica.openPrs is contributed, registered and opens the Pull Requests list', async () => {
  const pkg = JSON.parse(source('package.json'));
  assert.ok(pkg.contributes.commands.some((c) => c.command === 'entomatica.openPrs'));
  assert.ok(pkg.contributes.menus.commandPalette.some((m) => m.command === 'entomatica.openPrs'));
  assert.match(pkg.scripts.test, /test\/wiring-e2e\.test\.js/);
  assert.equal(typeof editor.commands.get('entomatica.openPrs'), 'function');
  const a = fakeWebview('sidebar');
  const detach = client.attach(a, () => false, 'sidebar');
  // What the page is asked waits until it has loaded.
  for (const s of client.sinks) if (s.webview === a) s.ready = true;
  try {
    await editor.commands.get('entomatica.openPrs')();
    assert.deepEqual(ofType(a, 'do').at(-1), { type: 'do', what: 'prs', value: undefined });
  } finally {
    detach();
  }
  // The page: "prs" opens the list (via lazy loader); the bar has the button; a worktree card offers Create.
  assert.match(source('media/board.js'), /what === "prs"[^\n]*ensurePr\(\(pr\) => pr\.openList\(\)\)/);
  assert.match(source('media/board/bar.js'), /iconButton\("Pull requests"[^\n]*ensurePr\(\(pr\) => pr\.openList\(\)\)/);
  const card = source('media/board/card.js');
  assert.match(card, /if \(t\.isolated && [^\n]*(?:BoardPr\.openCreate|ensurePr)/);
  assert.match(card, /button\("Create pull request\\u2026"|button\("Create pull request…"/);
  assert.match(card, /(?:BoardPr|p)\.openCreate\(t\.n\)/);
});

// ---- Open card context budget ---------------------------------------------------------------------

test('card.js passes det.context_budget, and det.context only when it has the budget shape', () => {
  const card = source('media/board/card.js');
  assert.doesNotMatch(card, /renderContextWarmth\(det\.context,/);
  const m = /renderContextWarmth\((det\.context_budget \|\| [^\n]*? \? det\.context : null\)), \{/.exec(card);
  assert.ok(m, 'the guarded argument is there');
  const expr = m[1];
  const pick = (det) => vm.runInNewContext(expr, { det });
  const budget = { percent: 40, tier: 'warm' };
  assert.equal(pick({ context_budget: budget, context: { files: ['a'] } }), budget);
  assert.equal(pick({ context: { files: ['a'] } }), null, 'a context of another shape is not a budget');
  const shaped = { percent: 10 };
  assert.equal(pick({ context: shaped }), shaped);
  assert.equal(pick({}), null);
});

// ---- Plans, profiles, Grok's panel ----------------------------------------------------------------

test('Run a plan, Capability profiles and Grok panel entries are wired', () => {
  const card = source('media/board/card.js');
  assert.match(card, /button\("Run a plan\\u2026"|button\("Run a plan…"/);
  assert.match(card, /(?:BoardPlanSetup\.open|ensurePlanSetup)\(\)/);
  assert.match(card, /const plansShown = \(\) => commandAtLeast\("0\.22\.0"\)/);
  const available = card.match(/function panelAvailable\(provider\) \{[^}]+\}/)[0];
  const places = source('media/board/ui.js').match(/function placeOptions\([^)]*\) \{[^}]+\}/)[0];
  for (const enabled of [true, false]) {
    const options = vm.runInNewContext(`${available}\n${places}\nplaceOptions("grok")`, { grokPanels: () => enabled });
    assert.equal(options.some(([id]) => id === 'panel'), enabled);
  }
  assert.match(card, /send\("grokConnect"\)/);
  assert.match(card, /state\.grokPanel/);
  assert.match(source('media/board/settings.js'), /button\("Capability profiles…", thenClose\(\(\) => .*?(?:openProfileEditor|ensureProfileEditor)\(\)/);
  const pkg = JSON.parse(source('package.json'));
  for (const name of ['entomatica.connectGrokPanel', 'entomatica.disconnectGrokPanel']) {
    assert.ok(pkg.contributes.menus.commandPalette.some((m) => m.command === name), `${name} in the palette`);
  }
  // Keep Open Board on the title bar. The view menu keeps full-text search and alternate ways into Add Task and Settings.
  assert.deepEqual(pkg.contributes.menus['view/title'].map((m) => [m.command, m.group]),
    [['entomatica.addTask', 'board@1'], ['entomatica.openBoard', 'navigation@2'], ['entomatica.search', 'board@3'], ['entomatica.openSettings', 'board@4']]);
  assert.deepEqual(Object.keys(pkg.contributes.configuration.properties).filter((key) => key.startsWith('entomatica.speech.')),
    ['entomatica.speech.provider', 'entomatica.speech.language', 'entomatica.speech.silenceSeconds']);
  const extSrc = source('extension.js');
  for (const type of ['claudeConnect', 'claudeDisconnect', 'codexConnect', 'codexDisconnect', 'grokConnect', 'grokDisconnect']) assert.match(extSrc, new RegExp(`(?:case '${type}':|\\b${type}\\s*[:(])`), type);
  // The page hands the editor's bell and relayed drafts to their modules.
  const board = source('media/board.js');
  assert.match(board, /case "notifications":/);
  assert.match(board, /mountNotifOverlays\(boardRoot\)/);
  assert.match(board, /case "peerDraft":/);
  assert.match(source('media/board/bar.js'), /notifBoardTopControl\(\)/);
  assert.match(card, /BoardDrafts\.wirePasteAttachment\(promptBox/);
  assert.match(card, /BoardDrafts\.createPeerDraftSync\(/);
});

// ---- Wave 4 behavioral tests for host handlers --------------------------------------------------

test('handleProfileMessage validates args, uses --data-file, and replies cancelled on Delete', async () => {
  const w = fakeWebview('sidebar');
  const detach = client.attach(w, () => false, 'sidebar');
  const prevCommand = client.command;
  client.command = '0.24.0';
  let seenSaveBody = '';
  customReply = (argv) => {
    if (argv[0] === 'profiles' && argv[1] === 'save') {
      const idx = argv.indexOf('--data-file');
      assert.ok(idx >= 0, 'profiles save uses --data-file');
      assert.equal(argv.includes('--data'), false, 'profiles save does not pass --data on argv');
      seenSaveBody = fs.readFileSync(argv[idx + 1], 'utf8');
      return { out: 'not-json' };
    }
    if (argv[0] === 'profiles' && (argv[1] === 'list' || argv[1] === 'templates')) return { out: '[]' };
    return null;
  };
  calls.length = 0;
  try {
    // Save with invalid JSON stdout should still succeed without throwing.
    await client.handle({ type: 'profileSave', requestId: 'r1', scope: 'board', profile: { name: 'safe', note: 'x'.repeat(200) } }, w);
    assert.equal(JSON.parse(seenSaveBody).name, 'safe');
    const savedMsg = ofType(w, 'profileEditorResult').at(-1);
    assert.equal(savedMsg.action, 'save');
    assert.equal(savedMsg.error, undefined);

    // Invalid args are rejected before reaching the CLI.
    const beforeCalls = calls.length;
    await client.handle({ type: 'profileDelete', requestId: 'r2', name: '--scope' }, w);
    assert.match(ofType(w, 'profileEditorResult').at(-1).error, /Invalid capability profile name/);
    await client.handle({ type: 'profileVerify', requestId: 'r3', name: 'safe', provider: '--help' }, w);
    assert.match(ofType(w, 'profileEditorResult').at(-1).error, /Invalid provider/);
    await client.handle({ type: 'profileApply', requestId: 'r4', name: 'safe', taskId: 'abc' }, w);
    assert.match(ofType(w, 'profileEditorResult').at(-1).error, /Invalid task ID/);
    assert.equal(calls.length, beforeCalls);

    // Cancelling the Delete modal emits cancelled: true instead of deadlocking.
    editor.hooks.onWarning = () => undefined;
    await client.handle({ type: 'profileDelete', requestId: 'r5', name: 'safe', scope: 'personal' }, w);
    const cancelled = ofType(w, 'profileEditorResult').at(-1);
    assert.deepEqual(cancelled, { type: 'profileEditorResult', action: 'delete', requestId: 'r5', cancelled: true });
    assert.equal(calls.length, beforeCalls);
  } finally {
    customReply = null;
    editor.hooks.onWarning = null;
    client.command = prevCommand;
    detach();
  }
});

test('handlePlanMessage enforces modal confirm, validates vars/JSON, and stores array planPresets in greet()', async () => {
  const w = fakeWebview('sidebar');
  const detach = client.attach(w, () => false, 'sidebar');
  const prevCommand = client.command;
  client.command = '0.24.0';
  editor.shown.errors.length = 0;
  editor.shown.warningOpts.length = 0;
  calls.length = 0;
  customReply = (argv) => {
    if (argv[0] === 'plans' && argv[1] === 'preview') return { out: JSON.stringify({ digest: 'abc123', steps: [] }) };
    if (argv[0] === 'plans' && argv[1] === 'approve') return { out: 'bad-json' };
    return null;
  };
  try {
    // Reject bad file and invalid var key.
    await client.handle({ type: 'planPreview', file: '--bad', values: {} }, w);
    assert.match(ofType(w, 'planPreviewResult').at(-1).error, /Invalid plan file path/);
    await client.handle({ type: 'planPreview', file: 'shared/p.json', values: { 'a=b': '1' } }, w);
    assert.match(ofType(w, 'planPreviewResult').at(-1).error, /Invalid plan variable name/);
    await client.handle({ type: 'planPreview', file: 'shared/p.json', values: { topic: 'ok' } }, w);
    assert.equal(ofType(w, 'planPreviewResult').at(-1).preview.digest, 'abc123');
    assert.equal(ofType(w, 'planPreviewResult').at(-1).error, null);

    // planRun cancelled modal makes no CLI call.
    const beforeRun = calls.length;
    editor.hooks.onWarning = () => undefined;
    await client.handle({ type: 'planRun', file: 'shared/p.json', values: { topic: 'ok' }, digest: 'abc123' }, w);
    assert.equal(editor.shown.warningOpts.at(-1).opts.modal, true);
    assert.equal(calls.length, beforeRun);

    // planRun confirmed modal handles bad JSON from approve cleanly.
    editor.hooks.onWarning = () => 'Run plan';
    await client.handle({ type: 'planRun', file: 'shared/p.json', values: { topic: 'ok' }, digest: 'abc123' }, w);
    assert.match(editor.shown.errors.at(-1), /invalid JSON/i);

    // Legacy object migration + prototype key rejection + array planPresets emitted in greet().
    await editor.context.globalState.update('planPresets', { legacy: { max_running: 2 }, constructor: { bad: 1 } });
    await client.handle({ type: 'planPresetSave', name: '__proto__', settings: { max_running: 9 } }, w);
    await client.handle({ type: 'planPresetSave', name: 'Fast', settings: { max_running: 4 } }, w);
    const saved = ofType(w, 'planPresets').at(-1).presets;
    assert.ok(Array.isArray(saved));
    assert.deepEqual(saved.map((p) => p.name), ['legacy', 'Fast']);

    const w2 = fakeWebview('reopened');
    const detach2 = client.attach(w2, () => false, 'sidebar');
    try {
      await client.handle({ type: 'ready' }, w2);
      const greeted = ofType(w2, 'planPresets').at(-1);
      assert.ok(greeted && Array.isArray(greeted.presets));
      assert.deepEqual(greeted.presets.map((p) => p.name), ['legacy', 'Fast']);
    } finally {
      detach2();
    }
  } finally {
    customReply = null;
    editor.hooks.onWarning = null;
    client.command = prevCommand;
    detach();
  }
});

test('prCreate uses --body-file and refuses invalid non-empty head without fallback', async () => {
  const w = fakeWebview('sidebar');
  const detach = client.attach(w, () => false, 'sidebar');
  const prevCommand = client.command;
  client.command = '0.24.0';
  let seenBody = '';
  customReply = (argv) => {
    if (argv[0] === 'pr' && argv[1] === 'create') {
      const idx = argv.indexOf('--body-file');
      assert.ok(idx >= 0, 'pr create uses --body-file');
      assert.equal(argv.some((a) => a.startsWith('--body=')), false, 'pr create does not pass --body=');
      seenBody = fs.readFileSync(argv[idx + 1], 'utf8');
      return { out: JSON.stringify({ url: 'https://example.test/pr/1' }) };
    }
    return null;
  };
  calls.length = 0;
  try {
    await client.handle({ type: 'prCreate', id: 7, title: 'Fix', head: 'bad\nbranch', body: 'hi' }, w);
    assert.equal(ofType(w, 'prCreateError').at(-1).error, 'Invalid pull request head branch.');
    assert.equal(calls.length, 0);

    const bigBody = 'B'.repeat(40000);
    await client.handle({ type: 'prCreate', id: 7, title: 'Fix', head: 'feat/x', body: bigBody }, w);
    assert.equal(seenBody, bigBody);
    assert.equal(ofType(w, 'prCreated').at(-1).created.url, 'https://example.test/pr/1');
  } finally {
    customReply = null;
    client.command = prevCommand;
    detach();
  }
});

test('chatPost uses --text-file, editFields enforces allowlists, and park validates JSON/token', async () => {
  const w = fakeWebview('sidebar');
  const detach = client.attach(w, () => false, 'sidebar');
  const prevCommand = client.command;
  client.command = '0.24.0';
  let seenChat = '';
  customReply = (argv) => {
    if (argv[0] === 'chat' && argv[1] === 'post') {
      const idx = argv.indexOf('--text-file');
      assert.ok(idx >= 0, 'chat post uses --text-file');
      seenChat = fs.readFileSync(argv[idx + 1], 'utf8');
      return { out: 'posted' };
    }
    if (argv[0] === 'chat' && argv[1] === 'read') return { out: JSON.stringify([{ id: 1, text: seenChat }]) };
    if (argv[0] === 'park' && argv[1] === '--json') return { out: 'not-json' };
    return null;
  };
  editor.shown.errors.length = 0;
  calls.length = 0;
  try {
    await client.handle({ type: 'chatPost', text: 'hello world', targets: [2], priority: true }, w);
    assert.equal(seenChat, 'hello world');
    assert.equal(ofType(w, 'chat').at(-1).messages[0].text, 'hello world');
    // An older command cannot send it: the page gets its text back.
    client.command = '0.10.0';
    await client.handle({ type: 'chatPost', text: 'kept words', targets: [2], priority: false }, w);
    assert.deepEqual([ofType(w, 'chatFailed').at(-1).text, ofType(w, 'chatFailed').at(-1).targets], ['kept words', [2]]);
    client.command = '0.24.0'; editor.shown.errors.length = 0;

    assert.equal(await client.editFields(7, { title: '--delete' }), false);
    assert.equal(await client.editFields(7, { provider: 'bogus' }), false);
    assert.equal(await client.editFields(7, { permission: '--bypass' }), false);
    assert.equal(await client.editFields(7, { place: 'nowhere' }), false);

    await editor.commands.get('entomatica.parkAllAndSweepOrphans')();
    assert.match(editor.shown.errors.at(-1), /Park scan returned invalid JSON/);

    customReply = (argv) => (argv[0] === 'park' && argv[1] === '--json' ? { out: JSON.stringify({ to_park: [], confirmation_token: '--bad' }) } : null);
    await editor.commands.get('entomatica.parkAllAndSweepOrphans')();
    assert.match(editor.shown.errors.at(-1), /invalid confirmation token/);

    // What it says is what was stopped, not what was asked for.
    const confirm = client.confirmModal;
    client.confirmModal = async () => true;
    customReply = (argv) => (argv[0] === 'park' ? { out: JSON.stringify(argv.includes('--confirm') ? { parked_ids: [1], errors: [[2, 'it has no owner']] } : { to_park: [{ id: 1 }, { id: 2 }], confirmation_token: 'abcdef0123456789' }) } : null);
    await editor.commands.get('entomatica.parkAllAndSweepOrphans')();
    client.confirmModal = confirm;
    assert.match(JSON.stringify(client.bell.list()), /1 session parked\. #2 could not be stopped: it has no owner\./);

    // A task the command holds goes on without its tab: closing the tab says nothing of an end.
    const was = client.board;
    client.board = { ...(was || {}), tasks: [{ id: 91, state: 'running', held: true }, { id: 92, state: 'running', held: false }] };
    const stopping = client.stopping, mode = client.state;
    client.stopping = () => true;
    client.state = { ...(mode || {}), mode: 'board' };
    const shown = client.setState;
    client.setState = () => {};
    try {
      client.closedHere(91);
      client.closedHere(92);
      assert.deepEqual([...client.closing.keys()], [92]);
    } finally {
      clearTimeout(client.closing.get(92));
      client.closing.delete(92);
      Object.assign(client, { board: was, state: mode, stopping, setState: shown });
    }

    // Verify all review fallback commands are registered when vscode.comments is absent.
    assert.equal(typeof editor.commands.get('entomatica.review.removeNote'), 'function');
  } finally {
    customReply = null;
    client.command = prevCommand;
    detach();
  }
});

// ---- Grok owner + disconnect & 6 integration commands -------------------------------------------

test('Grok panel owner lifecycle and grokDisconnect modal wiring', async () => {
  const card = source('media/board/card.js');
  assert.match(card, /const grokLive = \(t\) => grokPanelTask\(t\) && isRunning\(t\) && !t\.ticket;/);
  assert.match(card, /send\("grokDisconnect"\)/);
  assert.match(card, /Disconnect\\u2026|Disconnect…/);

  // grokDisconnect invokes modal confirmation and restores/removes grok.cliPath only on confirm.
  const relayBin = path.join(path.dirname(cliFile), 'entomatica-grok' + (WINDOWS ? '.exe' : ''));
  editor.config.grok = { cliPath: relayBin };
  editor.shown.warningOpts.length = 0;
  editor.hooks.onWarning = () => undefined;
  assert.equal(await client.handle({ type: 'grokDisconnect' }), false);
  assert.equal(editor.shown.warningOpts.at(-1).opts.modal, true);
  assert.equal(editor.config.grok.cliPath, relayBin, 'cancel leaves grok.cliPath unchanged');

  editor.hooks.onWarning = () => 'Disconnect';
  assert.equal(await client.handle({ type: 'grokDisconnect' }), true);
  assert.equal(editor.config.grok.cliPath, undefined, 'confirm clears grok.cliPath when no before note existed');
  editor.hooks.onWarning = null;

  // grokSaid handles open, sent, error, ended and sendInGrok sends {"send": text} to owner stdin.
  const prevCommand = client.command;
  client.command = '0.22.0';
  const written = [];
  const fakeOwner = {
    id: 42,
    kind: 'grok',
    child: { stdin: { destroyed: false, write: (line) => { written.push(JSON.parse(line)); return true; } } },
    waiters: [],
    session: '',
    closing: false,
    gone: false,
    quiet: true,
    title: 'Grok task',
  };
  client.owners.set(42, fakeOwner);
  editor.executed.length = 0;
  try {
    client.grokSaid(fakeOwner, { open: { session: 'sess-abc', resume: true } });
    await settle();
    assert.equal(fakeOwner.session, 'sess-abc');
    assert.deepEqual(editor.executed.slice(-2), [['grok.open'], ['grok.newSession']]);

    const sendPromise = client.sendInGrok({ id: 42, title: 'Grok task' }, { text: 'hello grok' });
    assert.deepEqual(written, [{ send: 'hello grok' }]);
    client.grokSaid(fakeOwner, { sent: { session: 'sess-abc', id: 'ento-1' } });
    assert.equal(await sendPromise, true);

    client.grokSaid(fakeOwner, { ended: { state: 'review', how: 'closed', why: 'done' } });
    assert.equal(fakeOwner.closing, true);
    assert.equal(fakeOwner.ended.state, 'review');
  } finally {
    client.owners.delete(42);
    client.command = prevCommand;
  }
});

test('all 6 integration commands are contributed, registered, and wired to integrations.js', async () => {
  const pkg = JSON.parse(source('package.json'));
  const expected = [
    'entomatica.context.obsidian',
    'entomatica.context.obsidianScan',
    'entomatica.context.asana',
    'entomatica.context.asanaRefresh',
    'entomatica.issues.list',
    'entomatica.vault.upload',
  ];
  for (const name of expected) {
    assert.ok(pkg.contributes.commands.some((c) => c.command === name), `${name} in package.json`);
    assert.equal(typeof editor.commands.get(name), 'function', `${name} registered in extension.js`);
  }

  calls.length = 0;
  editor.shown.info.length = 0;
  editor.shown.warningOpts.length = 0;
  let vault = { state: 'uploaded', attempts: 1 };
  customReply = (argv) => {
    if (argv[0] === 'context' && argv[1] === 'obsidian' && argv[2] === 'scan') {
      return { out: JSON.stringify({ notes: ['a.md', 'b.md'] }) };
    }
    if (argv[0] === 'issues' && argv[1] === 'list') {
      return { out: JSON.stringify({ issues: [{ number: 1, title: 'Bug' }] }) };
    }
    if (argv[0] === 'context' && argv[1] === 'asana' && argv[2] === 'workspaces') {
      return { out: JSON.stringify({ items: [{ gid: 'ws1', name: 'Main' }] }) };
    }
    if (argv[0] === 'vault' && argv[1] === 'upload') {
      return { out: JSON.stringify(vault) };
    }
    return null;
  };
  try {
    // obsidianScan
    editor.hooks.onInput = () => root;
    const scanRes = await editor.commands.get('entomatica.context.obsidianScan')();
    assert.equal(scanRes.notes.length, 2);
    assert.deepEqual(calls.at(-1), ['context', 'obsidian', 'scan', '--folder', root, '--json']);

    // issuesList
    editor.hooks.onQuickPick = () => 'open';
    editor.hooks.onInput = () => 'bug';
    const issuesRes = await editor.commands.get('entomatica.issues.list')();
    assert.equal(issuesRes.issues.length, 1);
    assert.deepEqual(calls.at(-1), ['issues', 'list', '--state', 'open', '--search', 'bug', '--json']);

    // asanaRefresh
    editor.hooks.onQuickPick = () => ({ label: 'workspaces' });
    const asanaRes = await editor.commands.get('entomatica.context.asanaRefresh')();
    assert.equal(asanaRes.items.length, 1);
    assert.deepEqual(calls.at(-1), ['context', 'asana', 'workspaces']);

    // vaultUpload: cancel makes no CLI call; confirm invokes vault upload 7 --json.
    const beforeVault = calls.length;
    editor.hooks.onInput = () => '7';
    editor.hooks.onWarning = () => undefined;
    const cancelled = await editor.commands.get('entomatica.vault.upload')();
    assert.deepEqual(cancelled, { cancelled: true });
    assert.equal(editor.shown.warningOpts.at(-1).opts.modal, true);
    assert.equal(calls.length, beforeVault);

    editor.hooks.onWarning = () => 'Upload';
    const uploaded = await editor.commands.get('entomatica.vault.upload')();
    assert.deepEqual(uploaded, vault);
    assert.deepEqual(calls.at(-1), ['vault', 'upload', '7', '--json']);
    assert.match(editor.shown.info.at(-1), /^Uploaded task #7/);
    // The command ends well for an upload its helper refused, and says so in the record.
    vault = { state: 'pending', why: 'its helper refused it (exit 1)' };
    const told = editor.shown.info.length;
    await editor.commands.get('entomatica.vault.upload')();
    assert.equal(editor.shown.info.length, told);
    assert.match(String(editor.shown.warnings.at(-1)), /was not uploaded.*its helper refused it/);
  } finally {
    customReply = null;
    editor.hooks.onInput = null;
    editor.hooks.onQuickPick = null;
    editor.hooks.onWarning = null;
  }
});

test('Wave 8A settings exist in package.json and syncPolicyPrefs sends only changed prefs on 0.24.0+', async () => {
  const pkg = JSON.parse(source('package.json'));
  const props = pkg.contributes.configuration.properties;
  assert.equal(props['entomatica.models.strict'].type, 'boolean');
  assert.equal(props['entomatica.models.strict'].default, false);
  assert.equal(props['entomatica.delegation.autoOnSubcard'].type, 'boolean');
  assert.equal(props['entomatica.delegation.autoOnSubcard'].default, true);
  assert.equal(props['entomatica.checks.timeoutSeconds'].type, 'integer');
  assert.equal(props['entomatica.checks.timeoutSeconds'].default, 0);
  assert.equal(props['entomatica.checks.timeoutSeconds'].minimum, 0);
  assert.equal(props['entomatica.checks.timeoutSeconds'].maximum, 86400);

  const prevCommand = client.command;
  const prevPrefs = client.prefs;
  const prevSynced = client.policySynced;
  const prevConfig = { ...editor.config.entomatica };
  calls.length = 0;
  customReply = (argv) => (argv[0] === 'pref' ? { out: '' } : null);
  try {
    client.prefs = {};
    client.policySynced = new Map();
    editor.config.entomatica['models.strict'] = true;
    editor.config.entomatica['delegation.autoOnSubcard'] = false;
    editor.config.entomatica['checks.timeoutSeconds'] = 120;

    // Older CLI: no-op.
    client.command = '0.23.0';
    await client.syncPolicyPrefs();
    assert.equal(calls.length, 0);

    // 0.24.0+: sends only changed prefs.
    client.command = '0.24.0';
    await client.syncPolicyPrefs();
    assert.deepEqual(calls, [
      ['pref', 'ui.strict_models', '--value', '1'],
      ['pref', 'ui.auto_delegate', '--value', '0'],
      ['pref', 'ui.check_timeout_secs', '--value', '120'],
    ]);

    // Unchanged: skips completely.
    calls.length = 0;
    await client.syncPolicyPrefs();
    assert.equal(calls.length, 0);

    // Clearing a previously set setting sends --clear.
    editor.config.entomatica['checks.timeoutSeconds'] = 0;
    await client.syncPolicyPrefs();
    assert.deepEqual(calls, [
      ['pref', 'ui.check_timeout_secs', '--clear'],
    ]);
  } finally {
    customReply = null;
    client.command = prevCommand;
    client.prefs = prevPrefs;
    client.policySynced = prevSynced;
    editor.config.entomatica = prevConfig;
  }
});
