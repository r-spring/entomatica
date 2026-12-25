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
const scratch = fs.mkdtempSync(path.join(os.tmpdir(), 'entomatica-palette-'));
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
  await w.client.handle({ type: 'planRun', file: 'ship.md', values: {}, digest: 'aaa111' }, page);
  assert.deepEqual(w.sent('plans', 'run'), [], 'a plan nobody has seen is not queued');
  assert.match(w.shown.errors.map((said) => said.text).join('\n'), /changed since its preview/);
  // As it was previewed, it runs; so does one run without a preview, whose question names no digest.
  await w.client.handle({ type: 'planRun', file: 'ship.md', values: {}, digest: 'bbb222' }, page);
  await w.client.handle({ type: 'planRun', file: 'ship.md', values: {}, digest: null }, page);
  assert.equal(w.sent('plans', 'run').length, 2);
});

test('Run a plan\u2026 lists the project\u2019s plans, opens the one picked, and runs it as it was set up', async (t) => {
  const w = open(t);
  const page = w.page();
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
  assert.deepEqual(state.profiles[0], { ...row('reviewer', 'personal'), profile: whole });
  assert.deepEqual(state.profiles[1], row('broken', 'board'), 'it is listed, with nothing made up for it');
  assert.equal(state.errors.length, 1);
  assert.match(state.errors[0], /broken.*not valid JSON/);

  list = { refused: 'two profiles have one name' };
  await w.client.handle({ type: 'profileLoad', requestId: 'r2' }, page);
  const failed = page.last('profileEditorResult').state;
  assert.deepEqual(failed.profiles, []);
  assert.match(failed.errors.join('\n'), /two profiles have one name/, 'a list that failed is not an empty one');
});
