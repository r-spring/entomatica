'use strict';
// The commands of the Command Palette and the settings behind them, driven through the extension host.
// The editor is a fake one and every call to the entomatica command goes to a stub below, so no real
// board, session, terminal, program or home folder is touched. Each test has its own window.
const test = require('node:test');
const assert = require('node:assert/strict');
const cp = require('child_process');
const fs = require('fs');
const os = require('os');
const path = require('path');
const Module = require('module');
const { EventEmitter } = require('events');
const PACKAGE = require('../package.json');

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
const scratch = fs.mkdtempSync(path.join(execTmpRoot(), 'entomatica-palette-'));
process.env.ENTOMATICA_HOME = path.join(scratch, 'home');
const cliFile = path.join(scratch, 'bin', 'entomatica' + (WINDOWS ? '.exe' : ''));
fs.mkdirSync(path.dirname(cliFile), { recursive: true });
fs.writeFileSync(cliFile, '', { mode: 0o755 }); // empty, and never run

let window_; // the window whose calls reach the stub now
const realExecFile = cp.execFile;
const realSpawn = cp.spawn;
cp.execFile = (file, args, options, done) => {
  const argv = args[0] === '--project' ? args.slice(2) : args;
  window_.calls.push(argv);
  const said = window_.reply(argv) || {};
  setImmediate(() => (said.refused ? done(new Error('exit 1'), '', 'Entomatica: ' + said.refused) : done(null, said.out || '', '')));
};
// Nothing is followed: a feed ends as it starts.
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

// A window of its own. `reply(argv)` answers the command: { out } or { refused }.
function open(t, { folder = true, command = '0.29.1' } = {}) {
  const root = fs.mkdtempSync(path.join(scratch, 'project-'));
  const memory = () => {
    const kept = new Map();
    return { get: (key, fallback) => (kept.has(key) ? kept.get(key) : fallback), update: async (key, value) => void kept.set(key, value) };
  };
  const never = () => ({ dispose() {} });
  const heard = { config: [] };
  const shown = { errors: [], info: [], warnings: [] };
  const w = { root, calls: [], reply: () => ({}), shown, commands: new Map(), executed: [], terminals: [], outputs: [], config: { entomatica: { path: cliFile } } };
  // What the person answers: answers.warning(text, options, buttons), and so on. Nothing: closed.
  w.answers = {};
  const message = (kind, list) => async (text, ...rest) => {
    const options = rest[0] && typeof rest[0] === 'object' ? rest.shift() : {};
    list.push({ text, detail: options.detail || '', modal: !!options.modal, buttons: rest });
    return w.answers[kind] ? w.answers[kind](text, options, rest) : undefined;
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
      terminals: w.terminals,
      createStatusBarItem: () => ({ show() {}, hide() {}, dispose() {} }),
      setStatusBarMessage: never,
      onDidChangeWindowState: never,
      onDidCloseTerminal: never,
      createTerminal: (options) => {
        const terminal = { creationOptions: options, exitStatus: undefined, times: 0, show: () => void (terminal.times += 1) };
        w.terminals.push(terminal);
        return terminal;
      },
      registerWebviewViewProvider: never,
      showErrorMessage: message('error', shown.errors),
      showInformationMessage: message('info', shown.info),
      showWarningMessage: message('warning', shown.warnings),
      showInputBox: async (options) => (w.answers.input ? w.answers.input(options) : undefined),
      showQuickPick: async (items, options) => (w.answers.pick ? w.answers.pick(items, options) : undefined),
      createOutputChannel: (name) => {
        const channel = { name, lines: [], appendLine: (line) => void channel.lines.push(line), clear: () => void (channel.lines.length = 0), show() {}, dispose() {} };
        w.outputs.push(channel);
        return channel;
      },
    },
    workspace: {
      workspaceFolders: folder ? [{ uri: { scheme: 'file', fsPath: root } }] : undefined,
      getConfiguration: (section) => {
        const values = w.config[section] || (w.config[section] = {});
        return { get: (key, fallback) => (values[key] !== undefined ? values[key] : fallback), inspect: (key) => ({ key, globalValue: values[key] }), update: async (key, value) => void (values[key] = value) };
      },
      onDidChangeWorkspaceFolders: never,
      onDidChangeConfiguration: (listener) => {
        heard.config.push(listener);
        return never();
      },
      registerTextDocumentContentProvider: never,
    },
    comments: { createCommentController: () => ({ dispose() {} }) },
    commands: {
      registerCommand: (name, run) => {
        w.commands.set(name, run);
        return never();
      },
      executeCommand: async (name, ...args) => void w.executed.push([name, ...args]),
    },
  };
  const context = {
    subscriptions: [],
    extensionUri: { fsPath: path.join(__dirname, '..') },
    globalStorageUri: { fsPath: fs.mkdtempSync(path.join(scratch, 'storage-')) },
    workspaceState: memory(),
    globalState: memory(),
  };
  const file = require.resolve('../extension.js');
  delete require.cache[file];
  const load = Module._load;
  Module._load = (request, ...rest) => (request === 'vscode' ? vscode : load(request, ...rest));
  let extension;
  try {
    extension = require(file);
  } finally {
    Module._load = load;
  }
  window_ = w;
  const client = extension.activate(context);
  client.command = command;
  t.after(() => context.subscriptions.forEach((item) => item.dispose()));
  // A page of the board, and what it was told.
  const page = (visible = () => false, kind = 'sidebar') => {
    const posted = [];
    const webview = { posted, cspSource: 'test:', asWebviewUri: (uri) => uri.fsPath, postMessage: async (said) => void posted.push(said), onDidReceiveMessage: never };
    client.attach(webview, visible, kind);
    webview.last = (type) => posted.filter((said) => said.type === type).pop();
    return webview;
  };
  return Object.assign(w, {
    vscode, context, client, page, extension,
    run: (name, ...args) => w.commands.get('entomatica.' + name)(...args),
    sent: (...verbs) => w.calls.filter((argv) => verbs.every((verb, i) => argv[i] === verb)),
    // A setting changed, by hand or in Settings.
    changed: (section) => heard.config.forEach((listener) => listener({ affectsConfiguration: (name) => section === name || section.startsWith(name + '.') })),
  });
}

test('Run plan queues only the plan that was previewed: one that changed since is said and not run', async (t) => {
  const w = open(t);
  const page = w.page();
  w.answers.warning = () => 'Run plan';
  let digest = 'aaa111';
  w.reply = (argv) => (argv[0] === 'plans' && argv[1] === 'approve' ? { out: JSON.stringify({ snapshot: 'C:/work/site/.entomatica/plans/runs/1', digest }) } : {});
  // The plan's file was edited, by a session say, between the preview and the click.
  digest = 'bbb222';
  await w.client.handle({ type: 'planRun', file: 'shared/ship.plan.json', values: {}, digest: 'aaa111' }, page);
  assert.deepEqual(w.sent('plans', 'run'), [], 'a plan nobody has seen is not queued');
  assert.match(w.shown.errors.map((said) => said.text).join('\n'), /changed since its preview/);
  // As it was previewed, it runs; so does one run without a preview, whose question names no digest.
  await w.client.handle({ type: 'planRun', file: 'shared/ship.plan.json', values: {}, digest: 'bbb222' }, page);
  await w.client.handle({ type: 'planRun', file: 'shared/ship.plan.json', values: {}, digest: null }, page);
  assert.equal(w.sent('plans', 'run').length, 2);
});

test('Run plan asks again about a plan that was run already, and queues nothing without a yes', async (t) => {
  const w = open(t);
  const page = w.page();
  const asked = [];
  let again;
  w.answers.warning = (text) => { asked.push(text); return /run before/.test(text) ? again : 'Run plan'; };
  w.reply = (argv) => (argv[0] === 'plans' && argv[1] === 'approve' ? { out: JSON.stringify({ snapshot: 'C:/work/site/.entomatica/plans/runs/1', digest: 'aaa111', ran: [4, 5] }) } : {});
  await w.client.handle({ type: 'planRun', file: 'shared/ship.plan.json', values: {}, digest: 'aaa111' }, page);
  assert.equal(asked.length, 2);
  assert.deepEqual(w.sent('plans', 'run'), []);
  again = 'Run again';
  await w.client.handle({ type: 'planRun', file: 'shared/ship.plan.json', values: {}, digest: 'aaa111' }, page);
  assert.ok(w.sent('plans', 'run')[0].includes('--again'));
});

test('Run a plan\u2026 lists the project\u2019s plans, opens the one picked, and runs it as it was set up', async (t) => {
  const w = open(t);
  const page = w.page();
  await w.client.handle({ type: 'ready' }, page);
  const plan = { v: 1, name: 'Ship it', review: 'model', steps: [{ id: 'one', title: 'One', goal: 'Begin' }] };
  const file = path.join(w.root, '.entomatica', 'plans', 'shared', 'ship.plan.json');
  fs.mkdirSync(path.dirname(file), { recursive: true });
  fs.writeFileSync(file, JSON.stringify(plan));
  const hash = require('crypto').createHash('sha256').update(fs.readFileSync(file)).digest('hex');
  let plans = [], offered, setup;
  w.reply = (argv) => {
    if (argv[1] === 'list') return { out: JSON.stringify(plans) };
    if (argv[1] === 'approve') {
      setup = JSON.parse(fs.readFileSync(argv[argv.indexOf('--setup-file') + 1], 'utf8'));
      return { out: JSON.stringify({ snapshot: 'C:/work/site/plans/1', digest: 'd1', plan_hash: hash }) };
    }
    if (argv[1] === 'run') return { out: JSON.stringify({ plan: 'Ship it', created: { one: 7 }, waves: [['one']] }) };
    return {};
  };

  // With none, it says where they go and what one is. Nothing is made.
  await w.run('runPlan');
  assert.match(w.shown.info[0].text, /no plan yet.*\.entomatica\/plans\/shared/);
  assert.deepEqual(w.shown.info[0].buttons, ['Make an example', 'Open the docs']);
  assert.equal(page.last('do'), undefined);

  plans = [{ rel: 'shared/ship.plan.json', name: 'Ship it', about: 'All of it' }, { rel: 'private/bad.json', error: 'not JSON' }];
  w.answers.pick = (items) => { offered = items; return items[0]; };
  await w.run('runPlan');
  assert.deepEqual(offered.map((x) => [x.label, x.description, x.detail]), [['Ship it', 'shared/ship.plan.json', 'All of it'], ['private/bad.json', 'private/bad.json', 'Cannot run: not JSON']]);
  assert.deepEqual(page.last('do'), { type: 'do', what: 'planSetup', value: { file: 'shared/ship.plan.json', plan, hash, presets: [] } });
  // From New task's button, only the page that asked is told.
  await w.client.handle({ type: 'planPick' }, page);
  assert.equal(page.last('planSetupOpen').hash, hash);

  // All that was chosen in the window reaches the command, in the file it takes.
  const chosen = { values: { part: ['a', 'b'] }, defaults: { provider: 'codex', account: 'work', model: 'sol', effort: 'high', permission: 'edits' }, steps: { one: { effort: 'low' } }, order: ['one'], after: { one: [] } };
  const run = { type: 'planRun', file: 'shared/ship.plan.json', digest: 'd1', ...chosen };
  w.answers.warning = () => 'Run plan';
  await w.client.handle({ ...run, hash: 'another' }, page);
  assert.deepEqual(page.last('planRunResult').ok, false, 'its file changed since the window opened');
  assert.deepEqual(w.sent('plans', 'run'), []);
  await w.client.handle({ ...run, hash }, page);
  assert.deepEqual(setup, chosen);
  assert.equal(w.sent('plans', 'run').length, 1);
  assert.match(w.shown.info.at(-1).text, /the task of plan "shared\/ship\.plan\.json" is in Queued/);
  assert.deepEqual(page.last('planRunResult'), { type: 'planRunResult', ok: true, file: 'shared/ship.plan.json' });
  assert.deepEqual(w.sent('start'), []);
});

test('A pull request read once stays on its task\u2019s card, and nothing asks the remote by itself', async (t) => {
  const w = open(t);
  const page = w.page(() => true);
  const pr = (number, branch, more) => ({ number, title: 'PR ' + number, state: 'OPEN', headRefName: branch, host: 'github', url: 'https://github.com/x/y/pull/' + number, ...more });
  const task = (id, more) => ({ id, title: 'Task ' + id, state: 'review', isolated: true, attempt: 1, ...more });
  w.client.state = { mode: 'board' };
  w.client.board = { tasks: [task(3), task(4, { isolated: false }), task(5)] };
  w.client.indexBoard(w.client.board);
  // The list the person opened: the newest from a task's own branch is its own.
  w.reply = (argv) => (argv[1] === 'list'
    ? { out: JSON.stringify({ repo: null, prs: [pr(12, 'entomatica/3'), pr(9, 'entomatica/3', { state: 'CLOSED' }), pr(10, 'entomatica/4'), pr(11, 'entomatica/99'), pr(8, 'fix-nav')] }) } : {});
  await w.client.handle({ type: 'prList' }, page);
  const told = () => page.posted.filter((said) => said.type === 'prStatus').map((said) => [said.taskId, said.pr && said.pr.number, said.error]);
  assert.deepEqual(told(), [[3, 12, '']]);
  // A page opened later is told what is known, from what was kept.
  const calls = w.calls.length, later = w.page();
  w.client.greet(later);
  assert.equal(later.last('prStatus').pr.number, 12);
  assert.equal(w.calls.length, calls);

  // Refresh on the card: a look that failed says why and keeps what was read; none takes it away.
  w.reply = () => ({ refused: 'gh is not signed in' });
  await w.client.handle({ type: 'prStatus', id: 3 }, page);
  assert.match(page.last('prStatus').error, /not signed in/);
  assert.equal(w.client.keptPrs()[3].pr.number, 12);
  w.reply = () => ({ out: '{"pr":null}' });
  await w.client.handle({ type: 'prStatus', id: 3 }, page);
  assert.deepEqual(w.client.keptPrs(), {});
});

test('Start, offered once Review diff with\u2026 added its task, starts it where it can be watched', async (t) => {
  const w = open(t);
  const page = w.page();
  const added = { id: 8, title: 'Review of 3', state: 'queued', ready: true, provider: 'claude', place: 'terminal', attempt: 0 };
  w.client.state = { mode: 'board' };
  w.client.board = { tasks: [added] };
  w.client.models = { claude: { choices: [{ value: 'opus', label: 'Opus' }] } };
  w.reply = (argv) => (argv[0] === 'review' ? { out: '{"id":8}' } : {});
  w.answers.pick = (items) => items[0];
  w.answers.info = (text, options, buttons) => buttons[0];
  // The card's menu asks for it by number and title.
  await w.client.handle({ type: 'reviewDiffWith', id: 3, title: 'Fix the nav' }, page);
  const [name, about] = w.executed.at(-1);
  assert.deepEqual([name, about], ['entomatica.review.diffWith', { id: 3, title: 'Fix the nav' }]);
  await w.commands.get(name)(about);
  assert.match(w.shown.info[0].text, /Fix the nav.*Opus/);
  assert.deepEqual(w.sent('review', 'task')[0].slice(2, 3), ['3']);
  assert.equal(w.terminals.length, 1, 'in a terminal of this window');
  assert.deepEqual(w.sent('start'), [], 'never out of sight');
});

test('Capability profiles: a saved profile comes with everything it holds, and one or a list that cannot be read is said', async (t) => {
  const w = open(t);
  const page = w.page();
  const row = (name, scope) => ({ name, scope, strict: true, description: 'Reviews', digest: 'd-' + name, providers: ['claude'], verified_providers: ['claude'], stale_providers: [] });
  const whole = { schema_version: 1, name: 'reviewer', strict: true, description: 'Reviews', notes: 'Read only', providers: { claude: { mcp_allow: ['github'], mcp_deny: ['*'] } } };
  let list = { out: JSON.stringify([row('reviewer', 'personal'), row('broken', 'board')]) };
  w.reply = (argv) => {
    if (argv[0] !== 'profiles') return {};
    if (argv[1] === 'list') return list;
    if (argv[1] === 'templates') return { out: '[]' };
    if (argv[1] === 'show' && argv[2] === 'reviewer') return { out: JSON.stringify({ scope: 'personal', digest: 'd-reviewer', profile: whole, attestations: { claude: { verified: true } } }) };
    return { refused: 'reading broken.json: not valid JSON' };
  };
  await w.client.handle({ type: 'profileLoad', requestId: 'r1' }, page);
  const { state, requestId } = page.last('profileEditorResult');
  assert.equal(requestId, 'r1');
  // The row of the list names only its providers. Drawn from that alone, Save would empty the profile.
  assert.deepEqual(state.profiles[0], { ...row('reviewer', 'personal'), profile: whole, attestations: { claude: { verified: true } } });
  assert.deepEqual(state.profiles[1], row('broken', 'board'), 'it is listed, with nothing made up for it');
  assert.equal(state.errors.length, 1);
  assert.match(state.errors[0], /broken.*not valid JSON/);

  list = { refused: 'two profiles have one name' };
  await w.client.handle({ type: 'profileLoad', requestId: 'r2' }, page);
  const failed = page.last('profileEditorResult').state;
  assert.deepEqual(failed.profiles, []);
  assert.match(failed.errors.join('\n'), /two profiles have one name/, 'a list that failed is not an empty one');

  // Off, or with a command too old, nothing is run, and the window that waits is told.
  const calls = w.calls.length;
  w.client.command = '0.21.0';
  await w.client.handle({ type: 'profileVerify', requestId: 'r3', name: 'reviewer', provider: 'claude' }, page);
  assert.match(page.last('profileEditorResult').error, /0\.22\.0 or later/);
  await w.context.workspaceState.update('on', false);
  await w.client.handle({ type: 'profileSave', requestId: 'r4', profile: whole }, page);
  assert.deepEqual([page.last('profileEditorResult').requestId, page.last('profileEditorResult').action], ['r4', 'save']);
  assert.match(page.last('profileEditorResult').error, /is off/);
  await w.client.handle({ type: 'planRun', file: 'shared/ship.plan.json' }, page);
  assert.equal(page.last('planRunResult').ok, false);
  assert.equal(w.calls.length, calls);
});
