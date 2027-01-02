'use strict';
// Focused tests for automatic discovery/adoption of active workspace tabs (and subtask nesting)
// plus graceful window reload detach, tab preservation, and automatic re-attach/resume.
const test = require('node:test');
const assert = require('node:assert/strict');
const cp = require('child_process');
const fs = require('fs');
const os = require('os');
const path = require('path');
const Module = require('module');
const { EventEmitter } = require('events');
const helpers = require('../host/helpers.js');

const WINDOWS = process.platform === 'win32';
function execTmpRoot() {
  if (WINDOWS) return os.tmpdir();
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
const scratch = fs.mkdtempSync(path.join(execTmpRoot(), 'entomatica-reload-adopt-'));
process.env.ENTOMATICA_HOME = path.join(scratch, 'home');
process.env.ENTOMATICA_AGY_HOME = path.join(scratch, 'agy-empty');
test.after(() => fs.rmSync(scratch, { recursive: true, force: true, maxRetries: 5, retryDelay: 200 }));

const binDir = path.join(scratch, 'bin');
fs.mkdirSync(binDir, { recursive: true });
const cliFile = path.join(binDir, WINDOWS ? 'entomatica.exe' : 'entomatica');
fs.writeFileSync(cliFile, '', { mode: 0o755 });

function fakeChild(onWrite = () => {}) {
  const child = new EventEmitter();
  child.asked = [];
  child.killed = false;
  child.exitCode = null;
  child.say = (msg) => child.stdout.emit('data', JSON.stringify(msg) + '\n');
  child.stdout = Object.assign(new EventEmitter(), { setEncoding() {} });
  child.stderr = Object.assign(new EventEmitter(), { setEncoding() {} });
  child.stdin = Object.assign(new EventEmitter(), {
    write(chunk) {
      for (const line of String(chunk).split('\n').filter(Boolean)) {
        const parsed = JSON.parse(line);
        child.asked.push(parsed);
        onWrite(parsed, child);
      }
      return true;
    },
    end() {
      if (child.exitCode === null) {
        child.exitCode = 0;
        setImmediate(() => child.emit('close', 0));
      }
    },
  });
  child.kill = () => {
    child.killed = true;
    if (child.exitCode === null) {
      child.exitCode = 0;
      setImmediate(() => child.emit('close', 0));
    }
  };
  return child;
}

function makeHarness(t, { root, wsData = new Map(), gsData = new Map(), tasks = [], agyConversations = new Map(), discoverSessions = [] } = {}) {
  const proj = root || fs.mkdtempSync(path.join(scratch, 'repo-'));
  fs.mkdirSync(path.join(proj, '.entomatica'), { recursive: true });
  fs.writeFileSync(path.join(proj, '.entomatica', 'board.sqlite3'), '');
  const board = { version: 1, limit: 4, occupied: 0, tasks: tasks.map((x) => ({ ...x })) };
  const calls = { adopted: [], attached: [], spawned: [], executed: [], terminals: [], archived: [], disposedTabs: [], info: [], cli: [] };
  let feed;

  const execStub = (file, args, opts, cb) => {
    const done = typeof opts === 'function' ? opts : cb;
    const rest = args.slice(args[0] === '--project' ? 2 : 0);
    const verb = rest[0];
    calls.cli.push(rest);
    if (verb === 'adopt') {
      calls.adopted.push(rest);
      const get = (k) => { const i = rest.indexOf(k); return i >= 0 ? rest[i + 1] : ''; };
      const sid = get('--session'), prov = get('--provider'), place = get('--place') || 'panel', title = get('--title') || 'Adopted';
      const existing = board.tasks.find((x) => x.session === sid);
      let res;
      if (existing) {
        res = { action: 'needs_attach', id: existing.id, created: false };
      } else {
        const id = board.tasks.reduce((m, x) => Math.max(m, x.id), 0) + 1;
        board.tasks.push({ id, title, provider: prov, place, session: sid, state: 'running', group: 'running', attempt: 1, reattaching: true });
        res = place === 'panel' && ['antigravity', 'codex', 'grok'].includes(prov)
          ? { action: 'needs_attach', id, created: true }
          : { action: 'adopted', id };
      }
      return setImmediate(() => done(null, JSON.stringify(res), ''));
    }
    if (verb === 'discover') {
      return setImmediate(() => done(null, JSON.stringify({ sessions: discoverSessions }), ''));
    }
    if (verb === 'requeue') {
      const id = Number(rest[1]), task = board.tasks.find((x) => x.id === id);
      if (task) { task.state = 'queued'; task.group = 'queued'; }
      return setImmediate(() => done(null, '', ''));
    }
    if (verb === 'resolve') {
      const id = Number(rest[1]), task = board.tasks.find((x) => x.id === id);
      if (task) { task.state = 'review'; task.group = 'review'; }
      return setImmediate(() => done(null, '', ''));
    }
    if (verb === 'list') return setImmediate(() => done(null, JSON.stringify({ ...board, trusted: true }), ''));
    if (verb === 'prompts') return setImmediate(() => done(null, '[]', ''));
    if (verb === 'models') return setImmediate(() => done(null, JSON.stringify({ providers: [] }), ''));
    if (verb === 'chat') return setImmediate(() => done(null, '[]', ''));
    if (verb === 'conflicts') return setImmediate(() => done(null, JSON.stringify({ onto: 'main', tasks: [], clean_review: [] }), ''));
    return setImmediate(() => done(null, '', ''));
  };

  const spawnStub = (file, args) => {
    const rest = args.slice(args[0] === '--project' ? 2 : 0);
    calls.spawned.push(rest);
    if (rest[0] === 'follow') {
      feed = fakeChild((req, ch) => {
        if (req.type === 'refresh' || req.type === 'wake') {
          setImmediate(() => ch.say({ type: 'board', trusted: true, board }));
        }
      });
      setImmediate(() => {
        feed.say({ type: 'hello', protocol: 1, command: '0.34.3' });
        feed.say({ type: 'board', trusted: true, board });
      });
      return feed;
    }
    if (rest[0] === 'panel') {
      const id = Number(rest[1]), isAttach = rest.includes('--attach');
      const task = board.tasks.find((x) => x.id === id) || { id, title: `Task ${id}`, provider: 'antigravity', place: 'panel', session: '' };
      const ownerChild = fakeChild((msg, ch) => {
        if (msg.conversation) {
          task.session = msg.conversation;
          task.state = 'running';
          task.reattaching = false;
          setImmediate(() => ch.say({ recorded: msg.conversation }));
        } else if (msg.state) {
          task.attention = msg.state === 'waiting' ? 'asked' : msg.state === 'idle' ? 'idle' : 'working';
          task.group = msg.state === 'waiting' ? 'needs-input' : msg.state === 'idle' ? 'review' : 'running';
        } else if (msg.detach === true) {
          task.reattaching = true;
          setImmediate(() => {
            ch.say({ ended: { state: 'detached', how: 'detached', why: msg.why || '' } });
            ch.stdin.end();
          });
        }
      });
      calls.attached.push({ id, isAttach, args: rest, child: ownerChild });
      setImmediate(() => ownerChild.say({
        ready: { task: id, attempt: task.attempt || 1, title: task.title, folder: proj, project: proj, prompt: '', conversation: task.session || null },
      }));
      return ownerChild;
    }
    return fakeChild();
  };

  const origExecFile = cp.execFile;
  const origSpawn = cp.spawn;
  cp.execFile = execStub;
  cp.spawn = spawnStub;

  const store = (map) => ({
    get: (k, fb) => (map.has(k) ? map.get(k) : fb),
    update: async (k, v) => { if (v === undefined) map.delete(k); else map.set(k, v); },
  });
  const installed = new Set(['google.google-antigravity', 'openai.chatgpt', 'anthropic.claude-code']);
  const terminals = [];
  const tabListeners = [];
  const vscode = {
    ViewColumn: { Active: 1, Beside: -2 },
    StatusBarAlignment: { Left: 1 },
    ConfigurationTarget: { Global: 1 },
    TerminalLocation: { Editor: 2 },
    ColorThemeKind: { Dark: 2 },
    ThemeIcon: class ThemeIcon { constructor(id) { this.id = id; } },
    Uri: { file: (p) => ({ scheme: 'file', fsPath: p, toString: () => 'file:///' + p.replace(/\\/g, '/') }), joinPath: (a, ...b) => ({ fsPath: path.join(a.fsPath || '', ...b) }) },
    env: { remoteName: undefined },
    extensions: { getExtension: (id) => (installed.has(id) ? { id, isActive: true, extensionUri: { fsPath: proj } } : undefined) },
    workspace: {
      name: path.basename(proj),
      workspaceFolders: [{ uri: { scheme: 'file', fsPath: proj } }],
      getConfiguration: (sec) => ({
        get: (k, fb) => (sec === 'entomatica' && k === 'path' ? cliFile : fb),
        inspect: (k) => (sec === 'entomatica' && k === 'path' ? { globalValue: cliFile } : {}),
        update: async () => {},
      }),
      onDidChangeWorkspaceFolders: () => ({ dispose() {} }),
      onDidChangeConfiguration: () => ({ dispose() {} }),
      registerTextDocumentContentProvider: () => ({ dispose() {} }),
    },
    window: {
      terminals,
      activeColorTheme: { kind: 2 },
      tabGroups: { all: [], onDidChangeTabs: (fn) => { tabListeners.push(fn); return { dispose() {} }; } },
      createStatusBarItem: () => ({ show() {}, hide() {}, dispose() {} }),
      createOutputChannel: () => ({ appendLine() {}, show() {}, dispose() {} }),
      registerWebviewViewProvider: () => ({ dispose() {} }),
      registerWebviewPanelSerializer: (_vt, ser) => { vscode._serializer = ser; return { dispose() {} }; },
      createWebviewPanel: (_vt, title) => {
        const panel = {
          title, active: true, webview: { html: '', onDidReceiveMessage: () => ({ dispose() {} }), postMessage: async () => true },
          reveal() {}, onDidDispose: (fn) => { panel._onDispose = fn; return { dispose() {} }; },
          dispose() { calls.disposedTabs.push(title); panel._onDispose?.(); },
        };
        return panel;
      },
      createTerminal: (opts) => {
        const term = { name: opts.name, creationOptions: opts, show() {}, dispose() {} };
        terminals.push(term);
        calls.terminals.push(opts);
        return term;
      },
      onDidCloseTerminal: () => ({ dispose() {} }),
      onDidChangeWindowState: () => ({ dispose() {} }),
      showInformationMessage: async (...args) => { calls.info.push(args); },
      showWarningMessage: async () => undefined,
      showErrorMessage: async () => undefined,
    },
    commands: {
      registerCommand: () => ({ dispose() {} }),
      executeCommand: async (name, ...a) => { calls.executed.push([name, ...a]); },
    },
  };

  const extPath = path.resolve(__dirname, '..');
  const origLoad = Module._load;
  Module._load = function (req, parent, isMain) {
    if (req === 'vscode') return vscode;
    return origLoad.call(this, req, parent, isMain);
  };
  for (const k of Object.keys(require.cache)) if (k.startsWith(extPath) && !k.includes('node_modules')) delete require.cache[k];
  const ext = require(path.join(extPath, 'extension.js'));
  Module._load = origLoad;

  const context = {
    extensionPath: extPath,
    extensionUri: { fsPath: extPath },
    globalStorageUri: { fsPath: path.join(scratch, 'storage') },
    extension: { id: 'r-spring.entomatica', packageJSON: { version: '0.34.3' } },
    workspaceState: store(wsData),
    globalState: store(gsData),
    subscriptions: [],
  };

  const client = ext.activate(context);
  client.agyPanel = {
    conversations: async () => agyConversations,
    archive: async (cid) => { calls.archived.push(cid); },
    tab: async (cid) => ({ viewType: 'entomatica.antigravityTab', title: cid, options: {}, html: '<html></html>', state: { conversation: cid } }),
  };

  t.after(() => {
    cp.execFile = origExecFile;
    cp.spawn = origSpawn;
    if (client && !client.gone) client.dispose();
  });

  const wait = (ms) => new Promise((r) => setTimeout(r, ms));
  const ready = async () => {
    const deadline = Date.now() + 5000;
    while (!client.reloadResumeChecked || client.syncingTabs || client.reconcilingPanels) {
      assert.ok(Date.now() < deadline, 'the initial board and panel reconciliation should settle');
      await wait(5);
    }
  };
  return { proj, board, calls, ext, client, context, vscode, wsData, gsData, wait, ready, feed: () => feed };
}

test('matchesWorkspaceFolder and selectActiveAgyConversations filter workspace and nest children under parent', () => {
  const root = 'C:/Users/dev/Repo';
  assert.equal(helpers.matchesWorkspaceFolder('C:/Users/dev/Repo', root, 'win32'), true);
  assert.equal(helpers.matchesWorkspaceFolder('file:///c:/Users/dev/Repo/.entomatica/worktrees/112', root, 'win32'), true);
  assert.equal(helpers.matchesWorkspaceFolder('C:/Users/dev/Repo/.entomatica/backup', root, 'win32'), false);
  assert.equal(helpers.matchesWorkspaceFolder('C:/Users/dev/OtherRepo', root, 'win32'), false);

  const all = new Map([
    ['parent-1', { running: true, waiting: false, killed: false, folders: ['c:/users/dev/repo/.entomatica/worktrees/112'], title: 'Parent' }],
    ['child-1', { running: true, waiting: false, killed: false, folders: ['c:/users/dev/repo/.entomatica/worktrees/112'], parent: 'parent-1', root: 'parent-1', title: 'Subtask' }],
    ['idle-old', { running: false, waiting: false, killed: false, folders: ['c:/users/dev/repo'], title: 'Old idle' }],
    ['other-repo', { running: true, waiting: false, killed: false, folders: ['c:/users/dev/other'], title: 'Other' }],
    ['orphan-child', { running: true, waiting: false, killed: false, folders: ['c:/users/dev/repo'], parent: 'missing-outside', title: 'Orphan active' }],
  ]);
  const picked = helpers.selectActiveAgyConversations(all, root, 'win32', new Set());
  assert.deepEqual(picked.map((x) => x.id).sort(), ['orphan-child', 'parent-1']);

  // Known swarm workers and workspace children are suppressed even when open in an editor tab and even without parent metadata.
  const withOpenWorker = new Map([
    ...all,
    ['swarm-worker-open', { running: true, waiting: false, killed: false, folders: ['c:/users/dev/repo'], title: 'Worker without DB parent' }],
  ]);
  const knownWorkers = helpers.collectSwarmWorkerIds(
    new Map([[112, { members: [{ role: 'coordinator', conversation_id: 'parent-1' }, { role: 'worker', conversation_id: 'swarm-worker-open' }] }]]),
    new Map([[112, new Map([['agent-w', { id: 'agent-w', swarm_role: 'worker', swarm_phase: 'working' }]])]]),
    [{ id: 112, session: 'parent-1' }],
  );
  assert.equal(knownWorkers.has('parent-1'), false, 'coordinator must never be suppressed');
  assert.equal(knownWorkers.has('swarm-worker-open'), true);
  assert.equal(knownWorkers.has('agent-w'), true);
  const pickedWithOpen = helpers.selectActiveAgyConversations(withOpenWorker, root, 'win32', new Set(['child-1', 'swarm-worker-open']), knownWorkers);
  assert.deepEqual(pickedWithOpen.map((x) => x.id).sort(), ['orphan-child', 'parent-1']);
});

test('swarm frames cache/replay to sinks and folded_worker adopt responses are ignored cleanly', async (t) => {
  assert.ok(helpers.ALL_SINK_TYPES.has('swarm'), 'ALL_SINK_TYPES must include swarm for replay');
  const proj = fs.mkdtempSync(path.join(scratch, 'swarm-'));
  const normProj = WINDOWS ? proj.replace(/\\/g, '/').toLowerCase() : proj.replace(/\\/g, '/');
  const agyMap = new Map([
    ['coord-1', { running: true, waiting: false, killed: false, folders: [normProj], title: 'Coordinator' }],
    ['worker-folded', { running: true, waiting: false, killed: false, folders: [normProj], title: 'Worker reported folded' }],
    ['worker-listed', { running: true, waiting: false, killed: false, folders: [normProj], title: 'Worker from swarm frame' }],
  ]);
  const h = makeHarness(t, {
    root: proj,
    gsData: new Map([['antigravityPanelAgreed', true]]),
    tasks: [{ id: 10, title: 'Coordinator', provider: 'antigravity', place: 'panel', session: 'coord-1', state: 'running', group: 'running', attempt: 1 }],
    agyConversations: agyMap,
  });
  const origExecFile = cp.execFile;
  const adoptedIds = [];
  cp.execFile = (bin, args, opts, cb) => {
    const fn = typeof opts === 'function' ? opts : cb;
    if (args.includes('adopt')) {
      const sid = args[args.indexOf('--session') + 1];
      adoptedIds.push(sid);
      if (sid === 'worker-folded') {
        process.nextTick(() => fn(null, JSON.stringify({ action: 'folded_worker', coordinator_session: 'coord-1', coordinator_task: 10 }), ''));
        return;
      }
    }
    return origExecFile(bin, args, opts, cb);
  };
  // Wait for startup feed and initial syncActiveTabs to settle before resetting state.
  await h.ready();
  const posted = [];
  h.client.sinks.add({ webview: { postMessage: (m) => posted.push(m) }, visible: () => true, watch: [], detail: [], procs: [], ready: true, held: [] });
  const swarmDetail = {
    title: 'Swarm alpha', state: 'active',
    counts: { workers: 1, working: 1, waiting: 0, done: 0, killed: 0, attention: 0, total_members: 2 },
    threads: [], members: [{ name: 'coordinator', conversation_id: 'coord-1', role: 'coordinator', phase: 'waiting' }, { name: 'w1', conversation_id: 'worker-listed', role: 'worker', phase: 'working' }],
    posts: [], head_seq: 0, posts_total: 0,
  };
  // Reset to just the coordinator task after initial harness startup, then send swarm frame and verify guards.
  h.board.tasks = h.board.tasks.filter((x) => x.id === 10);
  h.client.board = h.board;
  for (const [oid, o] of [...h.client.owners.entries()]) {
    if (oid !== 10) { h.client.closeOwner?.(o); h.client.owners.delete(oid); }
  }
  h.client.indexBoard(h.board);
  h.client.foldedWorkers.clear();
  h.client.line(h.client.feed, { type: 'swarm', id: 10, swarm: swarmDetail });
  assert.ok(posted.some((m) => m.type === 'swarm' && m.id === 10 && m.swarm.title === 'Swarm alpha'));
  const replayed = [];
  h.client.greet({ postMessage: (m) => replayed.push(m) });
  assert.ok(replayed.some((m) => m.type === 'swarm' && m.id === 10 && m.swarm.title === 'Swarm alpha'), 'greet must replay cached swarm frames');

  // Re-run syncActiveTabs: worker-listed is skipped before adopt; worker-folded returns folded_worker cleanly and is remembered.
  adoptedIds.length = 0;
  await h.client.syncActiveTabs(true);
  assert.equal(adoptedIds.includes('worker-listed'), false, 'worker from cached swarm frame must not call adopt');
  assert.equal(adoptedIds.includes('worker-folded'), true, 'unlisted worker calls adopt once and receives folded_worker');
  assert.equal(h.client.foldedWorkers.has('worker-folded'), true, 'folded_worker response must be recorded');
  assert.equal(h.board.tasks.some((x) => x.session === 'worker-folded' || x.session === 'worker-listed'), false);
  const beforeSecond = adoptedIds.length;
  await h.client.syncActiveTabs(true);
  assert.equal(adoptedIds.length, beforeSecond, 'folded worker must not be re-adopted on next poll');

  // detail.swarm also updates the host cache; null clears it.
  h.client.detailing = '10';
  h.client.line(h.client.feed, { type: 'detail', id: 10, swarm: { ...swarmDetail, title: 'Swarm beta' } });
  assert.equal(h.client.swarms.get(10).title, 'Swarm beta');
  h.client.line(h.client.feed, { type: 'swarm', id: 10, swarm: null });
  assert.equal(h.client.swarms.has(10), false);
});

test('syncActiveTabs adopts untracked running Antigravity tabs and reactivates done tasks without archiving running tabs', async (t) => {
  const proj = fs.mkdtempSync(path.join(scratch, 'sync-'));
  const normProj = WINDOWS ? proj.replace(/\\/g, '/').toLowerCase() : proj.replace(/\\/g, '/');
  const normWt112 = `${normProj}/.entomatica/worktrees/112`;
  const agyMap = new Map([
    ['conv-112', { running: true, waiting: false, killed: false, folders: [normWt112], title: 'Fix sub agent cards' }],
    ['conv-child', { running: true, waiting: false, killed: false, folders: [normWt112], parent: 'conv-112', root: 'conv-112', title: 'Workflow child' }],
    ['conv-brand-new', { running: true, waiting: false, killed: false, folders: [normProj], title: 'Native Antigravity tab' }],
  ]);
  const h = makeHarness(t, {
    root: proj,
    gsData: new Map([['antigravityPanelAgreed', true]]),
    tasks: [{ id: 112, title: 'Fix sub agent cards', provider: 'antigravity', place: 'panel', session: 'conv-112', state: 'done', group: 'done', attempt: 1 }],
    agyConversations: agyMap,
  });

  await h.ready();

  // 1. Existing done task #112 was automatically re-attached (not duplicated).
  assert.ok(h.calls.attached.some((a) => a.id === 112 && a.isAttach), 'done task #112 should auto-attach when its tab runs again');
  // 2. Brand-new untracked tab was adopted + attached; child conversation was NOT adopted as a top-level task.
  assert.equal(h.calls.adopted.length, 1, 'only the untracked root tab should be adopted');
  assert.ok(h.calls.adopted[0].includes('conv-brand-new'));
  assert.ok(h.calls.attached.some((a) => a.id === 113 && a.isAttach), 'adopted tab #113 should auto-attach');
  assert.equal(h.board.tasks.some((x) => x.session === 'conv-child'), false, 'child conversation stays as subtask, not duplicate root card');

  // 3. doneInPanel refuses to archive a conversation that is still running.
  h.client.doneInPanel(
    { tasks: [{ id: 112, state: 'review', provider: 'antigravity', place: 'panel', session: 'conv-112' }] },
    { tasks: [{ id: 112, state: 'done', provider: 'antigravity', place: 'panel', session: 'conv-112' }] },
  );
  await h.wait(40);
  assert.deepEqual(h.calls.archived, [], 'must never archive a still-running conversation');
});

test('reload preserves Antigravity tabs and live terminals but only offers to resume an ended terminal', async (t) => {
  const proj = fs.mkdtempSync(path.join(scratch, 'reload-'));
  const normProj = WINDOWS ? proj.replace(/\\/g, '/').toLowerCase() : proj.replace(/\\/g, '/');
  const wsData = new Map();
  const gsData = new Map([['antigravityPanelAgreed', true]]);
  const agyMap = new Map([
    ['conv-live', { running: true, waiting: false, killed: false, folders: [normProj], title: 'Live Agy' }],
  ]);

  // First window: has a live Antigravity owner + open tab, plus a held terminal and a non-held terminal with a session.
  const h1 = makeHarness(t, {
    root: proj, wsData, gsData, agyConversations: agyMap,
    tasks: [
      { id: 1, title: 'Live Agy', provider: 'antigravity', place: 'panel', session: 'conv-live', state: 'running', group: 'running', attempt: 1 },
      { id: 2, title: 'Held task', provider: 'claude', place: 'held', held: true, session: 'sess-held', state: 'running', group: 'running', attempt: 1 },
      { id: 3, title: 'Term task', provider: 'claude', place: 'terminal', held: false, session: 'sess-term', state: 'running', group: 'running', attempt: 1 },
    ],
  });
  await h1.ready();

  // Attach an open Antigravity tab and open terminal records in window 1.
  const openTab = {
    title: 'Live Agy', active: true, webview: { html: '', onDidReceiveMessage: () => ({ dispose() {} }) },
    onDidDispose: () => ({ dispose() {} }),
    dispose() { h1.calls.disposedTabs.push('conv-live'); },
  };
  h1.client.attachAgyTab('conv-live', openTab);
  h1.client.terminals.set(2, { name: '#2 Held task', show() {}, dispose() {} });
  h1.client.terminals.set(3, { name: '#3 Term task', show() {}, dispose() {} });

  const owner1 = h1.client.owners.get(1);
  assert.ok(owner1, 'window 1 should own Antigravity task #1');

  // Simulate clicking Reload Window (`deactivate()`).
  await h1.ext.deactivate();

  assert.ok(owner1.child.asked.some((m) => m.detach === true), 'deactivate must send {detach: true} instead of abruptly dropping owner');
  assert.deepEqual(h1.calls.disposedTabs, [], 'deactivate must NOT dispose open Antigravity tabs so VS Code preserves them across reload');
  const saved = wsData.get(helpers.RELOAD_STATE_KEY);
  assert.ok(saved && Array.isArray(saved.tasks), 'reload manifest must be persisted in workspaceState');
  assert.deepEqual(saved.tasks.map((x) => x.id).sort((a, b) => a - b), [1, 2, 3]);
  assert.deepEqual(saved.tasks.find((x) => x.id === 3), { id: 3, provider: 'claude', place: 'terminal', account: '', session: 'sess-term', attempt: 1 });

  // Second (reloaded) window: task #1 has reattaching=true, task #2 is still held running, task #3 was killed by reload -> review.
  const h2 = makeHarness(t, {
    root: proj, wsData, gsData, agyConversations: agyMap,
    tasks: [
      { id: 1, title: 'Live Agy', provider: 'antigravity', place: 'panel', session: 'conv-live', state: 'running', group: 'running', attempt: 1, reattaching: true },
      { id: 2, title: 'Held task', provider: 'claude', place: 'held', held: true, session: 'sess-held', state: 'running', group: 'running', attempt: 1 },
      { id: 3, title: 'Term task', provider: 'claude', place: 'terminal', held: false, session: 'sess-term', state: 'review', group: 'review', attempt: 1 },
    ],
  });
  await h2.ready();

  assert.ok(h2.calls.attached.some((a) => a.id === 1 && a.isAttach), 'reloaded window must automatically re-attach Antigravity panel task #1');
  assert.ok(h2.calls.terminals.some((term) => Array.isArray(term.shellArgs) && term.shellArgs.includes('attach') && term.shellArgs.includes('2')), 'reloaded window must re-open held terminal #2');
  assert.ok(h2.calls.info.some(([text, button]) => /terminal for #3.*sends “Resume.”/.test(text) && button === 'Resume'));
  assert.equal(h2.calls.terminals.length, 1);
  assert.equal(h2.calls.cli.some(([verb]) => ['requeue', 'resolve', 'start'].includes(verb)), false);
  assert.equal(h2.board.tasks[2].state, 'review');
});

function reloadHarness(t, saved, tasks) {
  const root = fs.mkdtempSync(path.join(scratch, 'identity-'));
  const wsData = new Map([[helpers.RELOAD_STATE_KEY, { root, at: Date.now(), tasks: saved }]]);
  return makeHarness(t, { root, wsData, tasks });
}

test('reload ignores changed identities and old manifests without an attempt', async (t) => {
  const edits = [{ provider: 'codex' }, { place: 'terminal' }, { attempt: 2 }, { session: 'other' }, { account: 'other' }, {}];
  const saved = edits.map((_, i) => ({ id: i + 1, provider: 'claude', place: 'held', session: 'session-' + i, account: 'work', attempt: 1 }));
  const tasks = saved.map((s, i) => ({ ...s, ...edits[i], title: 'Held', state: 'running', group: 'running', held: true }));
  delete saved.at(-1).attempt;
  const h = reloadHarness(t, saved, tasks);
  await h.ready();
  assert.equal(h.client.reloadResumeChecked, true);
  assert.equal(h.client.reloadResumeQueue, null);
  assert.deepEqual(h.calls.terminals, []);
});

test('a delayed Resume choice cannot start a changed task and applies once to a matching one', async (t) => {
  const saved = [1, 2].map((id) => ({ id, provider: 'claude', place: 'terminal', session: 'session-' + id, account: 'work', attempt: 1 }));
  const h = reloadHarness(t, saved, saved.map((s) => ({ ...s, title: 'Terminal', state: 'failed', group: 'needs-input' })));
  const resumed = [], choices = [];
  h.client.info = (text, action) => new Promise((resolve) => choices.push(() => resolve(action)));
  h.client.resumeTask = async (id) => resumed.push(id);
  await h.ready();
  assert.equal(choices.length, 2);
  assert.deepEqual(resumed, []);
  h.client.task(1).account = 'changed';
  choices.forEach((choose) => choose());
  await h.client.reconcileInterruptedPanels();
  assert.deepEqual(resumed, [2]);
  assert.equal(choices.length, 2);
});

test('a retry after the relay becomes available checks the attempt again', async (t) => {
  const saved = [1, 2].map((id) => ({ id, provider: 'codex', place: 'panel', session: 'thread-' + id, account: 'work', attempt: 1 }));
  const h = reloadHarness(t, saved, saved.map((s) => ({ ...s, title: 'Panel', state: 'running', group: 'running' })));
  h.client.codexAnnounced = () => false;
  await h.ready();
  assert.equal(h.client.reloadResumeQueue.size, 2);
  h.client.task(1).attempt++;
  h.client.codexAnnounced = () => true;
  await h.client.reconcileInterruptedPanels();
  assert.deepEqual(h.calls.attached.map((a) => a.id), [2]);
  assert.equal(h.client.reloadResumeQueue, null);
});

test('a changed Antigravity conversation during an asynchronous lookup cannot be attached', async (t) => {
  const saved = { id: 1, provider: 'antigravity', place: 'panel', session: 'old-conv', account: '', attempt: 1 };
  const h = reloadHarness(t, [saved], [{ ...saved, title: 'Panel', state: 'running', group: 'running' }]);
  h.client.syncActiveTabs = async () => {};
  h.client.agyPanel.conversations = async () => {
    h.client.task(1).session = 'other-conv';
    return new Map([[saved.session, { running: true }]]);
  };
  await h.ready();
  assert.equal(h.client.task(1).session, 'other-conv');
  assert.deepEqual(h.calls.attached, []);
});

test('reload detaches a stale owner before sending any conversation to it', async (t) => {
  const saved = { id: 1, provider: 'antigravity', place: 'panel', session: 'old-conv', account: '', attempt: 1 };
  const h = reloadHarness(t, [saved], [{ ...saved, title: 'Panel', state: 'running', group: 'running' }]);
  h.client.syncActiveTabs = async () => {};
  h.client.agyPanel.conversations = async () => new Map([[saved.session, { running: true }]]);
  const spawn = h.client.spawnOwner.bind(h.client);
  h.client.spawnOwner = (...args) => {
    const owner = spawn(...args);
    h.board.tasks[0].session = 'other-conv';
    return owner;
  };
  await h.ready();
  const messages = h.calls.attached[0].child.asked;
  assert.equal(messages.some((m) => m.conversation || m.state), false);
  assert.equal(messages.some((m) => m.detach), true);
});

test('selectActiveAgyConversations, syncActiveTabs, and doneInPanel respect disk-only swarm links and active workers', async (t) => {
  const root = 'C:/Users/dev/Repo';
  const all = new Map([
    ['coord-idle', { running: false, waiting: false, killed: false, folders: ['c:/users/dev/repo'], title: 'Coordinator' }],
    ['sw-unlinked', { running: true, waiting: false, killed: false, folders: ['c:/users/dev/repo'], title: 'Swarm worker' }],
  ]);
  const disk = { extraLinks: new Map([['sw-unlinked', 'coord-idle']]), diskActive: new Set(['sw-unlinked']) };
  const picked = helpers.selectActiveAgyConversations(all, root, 'win32', new Set(), disk);
  assert.deepEqual(picked.map((x) => x.id), ['coord-idle'], 'disk-linked swarm worker stays nested under idle coordinator');

  const agyStore = fs.mkdtempSync(path.join(scratch, 'agy-home-'));
  const prevAgyHome = process.env.ENTOMATICA_AGY_HOME;
  process.env.ENTOMATICA_AGY_HOME = agyStore;
  t.after(() => {
    if (prevAgyHome === undefined) delete process.env.ENTOMATICA_AGY_HOME;
    else process.env.ENTOMATICA_AGY_HOME = prevAgyHome;
  });

  const membersDir = path.join(agyStore, 'brain', 'conv-coord', '.system_generated', 'swarm');
  fs.mkdirSync(membersDir, { recursive: true });
  fs.writeFileSync(path.join(membersDir, 'members.json'), JSON.stringify({
    members: {
      coordinator: { conversation_id: 'conv-coord', role: 'coordinator', phase: 'RUNNING', wake_mode: 'mentions', killed: false },
      worker: { conversation_id: 'conv-worker', role: 'worker', phase: 'RUNNING', wake_mode: 'working', killed: false },
    },
  }));

  const proj = fs.mkdtempSync(path.join(scratch, 'sync-swarm-'));
  const normProj = WINDOWS ? proj.replace(/\\/g, '/').toLowerCase() : proj.replace(/\\/g, '/');
  const agyMap = new Map([
    ['conv-coord', { running: false, waiting: false, killed: false, folders: [normProj], title: 'Swarm coordinator' }],
    ['conv-worker', { running: true, waiting: false, killed: false, folders: [normProj], title: 'Swarm worker' }],
  ]);
  const h = makeHarness(t, {
    root: proj,
    gsData: new Map([['antigravityPanelAgreed', true]]),
    tasks: [{ id: 50, title: 'Swarm coordinator', provider: 'antigravity', place: 'panel', session: 'conv-coord', state: 'review', group: 'review', attempt: 1 }],
    agyConversations: agyMap,
  });
  await h.ready();

  assert.equal(h.calls.adopted.length, 0, 'disk-linked swarm worker must not be adopted as a duplicate top-level task');
  const attached = h.calls.attached.find((a) => a.id === 50 && a.isAttach);
  assert.ok(attached, 'idle coordinator with active disk swarm worker must re-attach');
  assert.ok(attached.child.asked.some((m) => m.state === 'running'), 're-attached coordinator starts running, not idle');

  h.client.doneInPanel(
    { tasks: [{ id: 50, state: 'review', provider: 'antigravity', place: 'panel', session: 'conv-coord' }] },
    { tasks: [{ id: 50, state: 'done', provider: 'antigravity', place: 'panel', session: 'conv-coord' }] },
  );
  await h.wait(40);
  assert.deepEqual(h.calls.archived, [], 'must not archive coordinator while disk swarm worker is active');
});

test('syncActiveTabs suppresses disk-killed workers from top-level adopt and scans parents when agyMap is unavailable', async (t) => {
  const agyStore = fs.mkdtempSync(path.join(scratch, 'agy-killed-'));
  const prevAgyHome = process.env.ENTOMATICA_AGY_HOME;
  process.env.ENTOMATICA_AGY_HOME = agyStore;
  t.after(() => {
    if (prevAgyHome === undefined) delete process.env.ENTOMATICA_AGY_HOME;
    else process.env.ENTOMATICA_AGY_HOME = prevAgyHome;
  });

  const membersDir = path.join(agyStore, 'brain', 'conv-parent-x', '.system_generated', 'swarm');
  fs.mkdirSync(membersDir, { recursive: true });
  fs.writeFileSync(path.join(membersDir, 'members.json'), JSON.stringify({
    members: {
      coordinator: { conversation_id: 'conv-parent-x', role: 'coordinator', phase: 'RUNNING', wake_mode: 'mentions', killed: false },
      dead: { conversation_id: 'conv-dead-worker', role: 'worker', phase: 'KILLED', killed: true },
      live: { conversation_id: 'conv-disc-worker', role: 'worker', phase: 'RUNNING', wake_mode: 'working', killed: false },
    },
  }));

  const proj = fs.mkdtempSync(path.join(scratch, 'sync-killed-'));
  const normProj = WINDOWS ? proj.replace(/\\/g, '/').toLowerCase() : proj.replace(/\\/g, '/');
  const h = makeHarness(t, {
    root: proj,
    gsData: new Map([['antigravityPanelAgreed', true]]),
    tasks: [{ id: 60, title: 'Coord', provider: 'antigravity', place: 'panel', session: 'conv-parent-x', state: 'review', group: 'review', attempt: 1 }],
    discoverSessions: [
      { provider: 'antigravity', session_id: 'conv-dead-worker', status: 'running', title: 'Dead worker' },
      { provider: 'antigravity', session_id: 'conv-disc-worker', status: 'running', title: 'Disk worker' },
    ],
  });
  h.client.agyPanel.conversations = async () => { throw new Error('server unavailable'); };
  await h.ready();
  assert.equal(h.calls.adopted.length, 0, 'full brain scan when agyMap is unavailable must find parent members.json and skip adopting both dead and live workers');

  const deadOnlyDir = path.join(agyStore, 'brain', 'conv-parent-deadonly', '.system_generated', 'swarm');
  fs.mkdirSync(deadOnlyDir, { recursive: true });
  fs.writeFileSync(path.join(deadOnlyDir, 'members.json'), JSON.stringify({
    members: {
      coordinator: { conversation_id: 'conv-parent-deadonly', role: 'coordinator', phase: 'RUNNING', wake_mode: 'mentions', killed: false },
      dead: { conversation_id: 'conv-dead-only', role: 'worker', phase: 'KILLED', killed: true },
    },
  }));
  const h2 = makeHarness(t, {
    root: proj,
    gsData: new Map([['antigravityPanelAgreed', true]]),
    tasks: [{ id: 61, title: 'Coord 2', provider: 'antigravity', place: 'panel', session: 'conv-parent-deadonly', state: 'review', group: 'review', attempt: 1 }],
    agyConversations: new Map([
      ['conv-parent-deadonly', { running: false, waiting: false, killed: false, folders: [normProj], title: 'Coord 2' }],
      ['conv-dead-only', { running: true, waiting: false, killed: false, folders: [normProj], title: 'Dead only' }],
    ]),
  });
  await h2.ready();
  assert.equal(h2.calls.adopted.length, 0, 'disk-killed worker with transient RPC running=true must not adopt top-level');
  assert.equal(h2.calls.attached.filter((a) => a.id === 61).length, 0, 'disk-killed worker with transient RPC running=true must not wake/attach coordinator');
});

test('syncActiveTabs respects Antigravity session kind for terminal vs panel adoption', async (t) => {
  const proj = fs.mkdtempSync(path.join(scratch, 'sync-agy-kind-'));
  const h = makeHarness(t, {
    root: proj,
    gsData: new Map([['antigravityPanelAgreed', true]]),
    discoverSessions: [
      { provider: 'antigravity', session_id: 'conv-cli-1', kind: 'cli', pid: 4242, status: 'running', title: 'CLI session' },
      { provider: 'antigravity', session_id: 'conv-panel-1', kind: 'panel', status: 'running', title: 'Panel session' },
    ],
  });
  h.client.agyPanel.conversations = async () => { throw new Error('server unavailable'); };
  await h.ready();

  const cliAdopt = h.calls.adopted.find((a) => a.includes('conv-cli-1'));
  const panelAdopt = h.calls.adopted.find((a) => a.includes('conv-panel-1'));
  assert.ok(cliAdopt, 'CLI session must be adopted');
  assert.equal(cliAdopt[cliAdopt.indexOf('--place') + 1], 'terminal');
  assert.equal(cliAdopt[cliAdopt.indexOf('--pid') + 1], '4242');
  assert.ok(panelAdopt, 'panel session must be adopted');
  assert.equal(panelAdopt[panelAdopt.indexOf('--place') + 1], 'panel');
  assert.equal(h.calls.attached.length, 1, 'only the panel session should attach a panel owner');
  assert.ok(h.calls.attached[0].child.asked.some((m) => m.conversation === 'conv-panel-1'), 'attached owner should receive conv-panel-1');
});

test('syncActiveTabs excludes CLI-sourced and nonTopLevel trajectories from IDE hub RPC', async (t) => {
  const agy = require('../antigravity.js');
  const proj = fs.mkdtempSync(path.join(scratch, 'sync-agy-filter-'));
  const normProj = agy.normalFolder(proj, process.platform);
  const h = makeHarness(t, {
    root: proj,
    gsData: new Map([['antigravityPanelAgreed', true]]),
    agyConversations: new Map([
      ['conv-cli-rpc', { running: true, waiting: false, killed: false, isCli: true, folders: [normProj], title: 'CLI RPC' }],
      ['conv-nontop-rpc', { running: true, waiting: false, killed: false, nonTopLevel: true, folders: [normProj], title: 'Subagent RPC' }],
      ['conv-panel-rpc', { running: true, waiting: false, killed: false, folders: [normProj], title: 'Panel RPC' }],
    ]),
  });
  await h.ready();
  const adoptedIds = h.calls.adopted.map((a) => a[a.indexOf('--session') + 1]);
  assert.deepEqual(adoptedIds, ['conv-panel-rpc']);
});
