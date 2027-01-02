'use strict';
// Drives the extension the way the board page does. Every call to the entomatica command, and the
// feed it keeps open, goes to an in-memory board below, and terminals, dialogs, settings and
// Claude's panel are a fake editor, so no real board, home folder, terminal or agent is touched.
// The first test drives the real command on a throwaway board instead: the one cargo built here, if
// it is of this version, or the one ENTOMATICA_TEST_COMMAND names.
const test = require('node:test');
const assert = require('node:assert');
const cp = require('child_process');
const fs = require('fs');
const os = require('os');
const path = require('path');
const Module = require('module');
const { EventEmitter } = require('events');
const manifest = require('../media/board/manifest.js');

const WINDOWS = process.platform === 'win32';
const OPEN_PANEL = 'claude-vscode.editor.open';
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
const scratch = fs.mkdtempSync(path.join(execTmpRoot(), 'entomatica-client-'));
// The command's own folder (trusted boards, panel keys, claude-inner-wrapper) is a throwaway one.
process.env.ENTOMATICA_HOME = path.join(scratch, 'home');
test.after(() => fs.rmSync(scratch, { recursive: true, force: true, maxRetries: 5, retryDelay: 200 }));

// Stand-ins for the installed programs. They are empty and never run: nothing below starts them.
const bin = path.join(scratch, 'bin');
const exe = WINDOWS ? '.exe' : '';
const cliFile = path.join(bin, 'entomatica' + exe);
const wrapperFile = path.join(bin, 'entomatica-claude' + exe);
// Where Claude's panel is given its copy of the wrapper, beside a copy of the command.
const keptWrapper = path.join(process.env.ENTOMATICA_HOME, 'bin', 'entomatica-claude' + exe);
const otherWrapper = path.join(scratch, 'other-wrapper' + exe);
fs.mkdirSync(bin);
for (const file of [cliFile, wrapperFile, otherWrapper]) fs.writeFileSync(file, '', { mode: 0o755 });

// Which board the extension's calls reach. Anything not meant for one is refused.
const realExecFile = cp.execFile;
const realSpawn = cp.spawn;
// A feed is a child process to the extension. This one says what a test makes it say.
function fakeChild(heard = () => {}) {
  const child = new EventEmitter();
  child.asked = [];
  child.say = (line) => child.stdout.emit('data', JSON.stringify(line) + '\n');
  for (const name of ['stdout', 'stderr']) child[name] = Object.assign(new EventEmitter(), { setEncoding() {} });
  child.stdin = Object.assign(new EventEmitter(), {
    write: (text) => {
      const request = JSON.parse(text);
      child.asked.push(request);
      heard(request, child);
      return true;
    },
    end: () => setImmediate(() => child.emit('close', 0)),
  });
  child.kill = () => {};
  return child;
}
// A command from before the feed: it refuses `follow` and ends without a word on its output.
const noFeed = () => {
  const child = fakeChild();
  setImmediate(() => child.emit('close', 1));
  return child;
};
const refuseAll = { run: (argv, done) => setImmediate(() => done(new Error('refused'), '', 'Entomatica: no command in this test')), follow: noFeed };
let command = refuseAll;
cp.execFile = (file, args, options, done) => (command ? command.run(args, done) : realExecFile(file, args, options, done));
cp.spawn = (file, args, options) => (command ? (command.spawn ? command.spawn(args, options) : command.follow(args, options)) : realSpawn(file, args, options));

function loadExtension(vscode) {
  const file = require.resolve('../extension.js');
  delete require.cache[file]; // each test gets its own copy, bound to its own fake editor
  const load = Module._load;
  Module._load = (request, ...rest) => (request === 'vscode' ? vscode : load(request, ...rest));
  try {
    return require(file);
  } finally {
    Module._load = load;
  }
}

// VS Code refuses to write a setting that is not declared, so the stand-in does for this extension's.
const DECLARED = Object.keys(require('../package.json').contributes.configuration.properties);

function fakeEditor(root) {
  const memory = () => {
    const kept = new Map();
    return { get: (key, fallback) => (kept.has(key) ? kept.get(key) : fallback), update: async (key, value) => void kept.set(key, value) };
  };
  const never = () => ({ dispose() {} });
  const shown = { errors: [], info: [], warnings: [], asked: [], picks: [], inputs: [], dialogs: [] };
  // What the person answers, in order: a button, typed text, or a function that picks an item.
  const answers = [];
  const answer = (items) => {
    const next = answers.shift();
    return typeof next === 'function' ? next(items) : next;
  };
  // A message with buttons is a question. One without is only shown.
  const message = (list) => async (text, ...rest) => {
    const options = rest[0] && typeof rest[0] === 'object' ? rest.shift() : {};
    if (!rest.length) return void list.push(text);
    shown.asked.push({ text, detail: options.detail || '', modal: !!options.modal, buttons: rest });
    return answer(rest);
  };
  const config = {};
  const updates = [];
  const terminals = [];
  const executed = [];
  const installed = new Set();
  const extensionPaths = {};
  const copied = [];
  const outputs = [];
  const opened = []; // addresses handed to the browser
  const contentProviders = {}; // scheme -> the provider of read-only documents
  const statusMessages = []; // what was said for a while in the status bar
  const focusHeard = []; // what listens for the window gaining focus
  const closeHeard = []; // what listens for a terminal closing
  // A quick pick made to carry item buttons. The answer is an item, { item, button }, or nothing.
  const createQuickPick = () => {
    const on = {};
    const hook = (name) => (handler) => {
      on[name] = handler;
      return { dispose() {} };
    };
    const pick = {
      items: [],
      selectedItems: [],
      onDidAccept: hook('accept'),
      onDidTriggerItemButton: hook('button'),
      onDidHide: hook('hide'),
      show() {
        shown.picks.push({ title: pick.title, items: pick.items });
        setImmediate(() => {
          const next = answer(pick.items);
          if (next && next.button) on.button({ item: next.item, button: next.button });
          else if (next) {
            pick.selectedItems = [next];
            on.accept();
          } else on.hide();
        });
      },
      hide: () => on.hide && on.hide(),
      dispose() {},
    };
    return pick;
  };
  const vscode = {
    StatusBarAlignment: { Left: 1 },
    ViewColumn: { Active: -1 },
    ConfigurationTarget: { Global: 1, Workspace: 2, WorkspaceFolder: 3 },
    ThemeIcon: class {},
    Uri: { joinPath: (base, ...parts) => ({ fsPath: path.join(base.fsPath, ...parts) }), file: (fsPath) => ({ fsPath }), parse: (text) => ({ text }), from: (parts) => ({ ...parts }) },
    env: { clipboard: { writeText: async (text) => void copied.push(text), readText: async () => copied.at(-1) || '' }, openExternal: async (uri) => void opened.push(uri.text) },
    window: {
      createStatusBarItem: () => ({ show() {}, hide() {}, dispose() {} }),
      setStatusBarMessage: (text) => {
        statusMessages.push(text);
        return never();
      },
      onDidChangeWindowState: (listener) => {
        focusHeard.push(listener);
        return never();
      },
      createTerminal: (options) => {
        const terminal = { options, show: () => void (vscode.window.activeTerminal = terminal) };
        terminals.push(terminal);
        return terminal;
      },
      onDidCloseTerminal: (listener) => {
        closeHeard.push(listener);
        return never();
      },
      registerWebviewViewProvider: (id, provider) => {
        vscode.provider = provider;
        return never();
      },
      showErrorMessage: message(shown.errors),
      showInformationMessage: message(shown.info),
      showWarningMessage: message(shown.warnings),
      createOutputChannel: (name) => {
        const channel = { name, lines: [], shown: false, appendLine: (line) => void channel.lines.push(line), clear: () => void (channel.lines.length = 0), show: () => void (channel.shown = true), dispose() {} };
        outputs.push(channel);
        return channel;
      },
      showQuickPick: async (items) => answer(items),
      createQuickPick,
      showInputBox: async (options) => {
        shown.inputs.push(options || {});
        return answer();
      },
      // Files picked: a list of { fsPath }, or nothing when the dialog is closed.
      showOpenDialog: async (options) => {
        shown.dialogs.push(options || {});
        return answer();
      },
    },
    workspace: {
      workspaceFolders: [{ uri: { scheme: 'file', fsPath: root } }],
      getConfiguration: (section) => {
        const values = config[section] || (config[section] = {});
        return {
          get: (key, fallback) => (values[key] !== undefined ? values[key] : fallback),
          inspect: (key) => ({ key, globalValue: values[key] }),
          update: async (key, value, target) => {
            if (/^entomatica(\.|$)/.test(section) && !DECLARED.includes(`${section}.${key}`)) throw new Error(`${section}.${key} is not a registered configuration`);
            updates.push({ section, key, value, target });
            values[key] = value;
          },
        };
      },
      onDidChangeWorkspaceFolders: never,
      onDidChangeConfiguration: never,
      registerTextDocumentContentProvider: (scheme, provider) => {
        contentProviders[scheme] = provider;
        return never();
      },
    },
    // An installed extension's folder, when a test gives one (Codex's bundled codex is looked for there).
    extensions: { getExtension: (id) => (installed.has(id) ? { id, extensionPath: extensionPaths[id] } : undefined) },
    commands: {
      registerCommand: never,
      executeCommand: async (name, ...args) => void executed.push([name, ...args]),
    },
  };
  const context = {
    subscriptions: [],
    extensionUri: { fsPath: path.join(__dirname, '..') },
    globalStorageUri: { fsPath: fs.mkdtempSync(path.join(scratch, 'storage-')) },
    workspaceState: memory(),
    globalState: memory(),
  };
  // The window gains focus.
  const focus = () => focusHeard.forEach((listener) => listener({ focused: true }));
  // A terminal closes once its program ended with `code`, or with none when it was closed before.
  const closeTerminal = (terminal, code) => {
    terminal.exitStatus = code === undefined ? undefined : { code };
    closeHeard.forEach((listener) => listener(terminal));
  };
  return { vscode, context, shown, answers, config, updates, terminals, executed, installed, extensionPaths, copied, outputs, opened, contentProviders, statusMessages, focus, closeTerminal };
}

// An in-memory board that answers the subcommands the extension sends, and records each one. Its
// feed says it is the command `options.command` and sends `options.backlog` as the events it holds.
function fakeBoard(root, options = {}) {
  const board = { version: 1, limit: 4, occupied: 0, tasks: [] };
  const calls = [];
  const refuse = new Map(); // subcommand -> what the command says when it refuses
  const kept = { look: {}, prefs: {} }; // what the command stores for its clients
  const feeds = []; // every `follow` the extension has open
  const messages = []; // what was left for tasks with send
  const typed = []; // what `type` was given: a line read from its file, or a key
  const carried = []; // each prompt `continue` was given, read while it runs
  // What `changes`, `search` and `errors` answer.
  const answers = {
    changes: { id: 1, isolated: true, branch: 'entomatica/1', onto: 'main', has_branch: true, has_folder: true, ahead: 1, behind: 0, total: 1,
      files: [{ path: 'src/a.rs', state: 'M', added: 3, removed: 1 }], loose: [{ state: '??', path: 'notes.txt' }] },
    search: [],
    errors: [],
    // `handoffs --json`, `handoffs --show NAME --json` and `reference ID`.
    handoffs: [],
    show: { name: '', title: '', section: '', prompt: '' },
    reference: { source: 'entomatica', id: 1, title: '', stamp: '0123456789abcdef', command: '' },
    // `prompts --json`, what `prompts build` writes, `models --json` and what `models sync` prints.
    prompts: [],
    built: { id: '', name: '', instruction: '', intro: '', parts: [], text: '' },
    models: { providers: [] },
    synced: '',
    // What `continue ID --next --check` prints: where the task would carry on, if anywhere.
    next: { task: 1, provider: 'claude', from: '', next: null, passed: [] },
    // What git says: where a task's branch left the project's, and a file as it was there.
    mergeBase: '0123456789abcdef0123456789abcdef01234567',
    shown: 'fn old() {}\n',
    // What `show ID --json` prints: the task, its last events and its detail.
    task: { task: null, events: [], detail: {} },
  };
  Object.assign(answers, options.answers); // what a test has it answer from the start
  const subjects = []; // each subject `prompts build` was given, read while it runs
  const saved = []; // each prompt text `prompts save` was given, read while it runs
  const snapshot = () => {
    board.occupied = board.tasks.filter((t) => t.state === 'starting' || t.state === 'running').length;
    return { type: 'board', trusted: true, board: JSON.parse(JSON.stringify(board)) };
  };
  // Every change reaches a feed before the command that made it returns.
  const push = () => {
    for (const child of feeds) {
      child.say(snapshot());
      child.say({ type: 'prefs', prefs: { ...kept.prefs } });
    }
  };
  const follow = () => {
    const child = fakeChild((request) => {
      if (request.type === 'refresh' || request.type === 'wake') child.say(snapshot());
    });
    child.on('close', () => feeds.splice(feeds.indexOf(child), 1));
    feeds.push(child);
    setImmediate(() => {
      child.say({ type: 'hello', protocol: 1, command: options.command || 'test', project: root });
      child.say(snapshot());
      child.say({ type: 'events', events: options.backlog || [{ id: 1, task: 1, at: 1, kind: 'added', data: '' }] });
      child.say({ type: 'prefs', prefs: { ...kept.prefs } });
      child.say({ type: 'look', look: kept.look });
      child.say({ type: 'accounts', accounts: options.accounts || [] });
    });
    return child;
  };
  const run = (argv, done) => {
    const [verb, ...rest] = argv[0] === '--project' ? argv.slice(2) : argv; // the look needs no project
    calls.push([verb, ...rest]);
    const reply = (stdout, refused, noted = '') =>
      setImmediate(() => {
        if (!refused) push();
        done(refused ? new Error('exit 1') : null, stdout, refused ? 'Entomatica: ' + refused : noted);
      });
    if (refuse.has(verb)) return reply('', refuse.get(verb));
    const task = board.tasks.find((t) => t.id === Number(rest[0]));
    switch (verb) {
      case '--version':
        return reply(`entomatica ${options.command || 'test'}\n`);
      case 'init':
        fs.mkdirSync(path.join(root, '.entomatica'), { recursive: true });
        fs.writeFileSync(path.join(root, '.entomatica', 'board.sqlite3'), '');
        board.limit = Number(rest[0]);
        return reply('Created a board');
      case 'list':
        return reply(JSON.stringify(snapshot().board));
      // Both are read from a file while the command runs, as the real one does.
      case 'look':
        if (rest[0] === '--set-file') kept.look = JSON.parse(fs.readFileSync(rest[1], 'utf8'));
        else if (rest[0] === 'set') {
          const parts = { ...kept.look.parts };
          for (let i = 1; i < rest.length; i += 2) parts[rest[i]] = { true: true, false: false }[rest[i + 1]] ?? rest[i + 1];
          kept.look = { ...kept.look, parts };
        } else if (rest[0] === 'unset') {
          const parts = { ...kept.look.parts };
          for (const id of rest.slice(1)) delete parts[id];
          kept.look = { ...kept.look, parts };
        } else return reply(JSON.stringify(kept.look));
        return reply('Saved the look.');
      case 'pref':
        if (rest[1] === '--clear') delete kept.prefs[rest[0]];
        else kept.prefs[rest[0]] = fs.readFileSync(rest[rest.indexOf('--value-file') + 1], 'utf8');
        return reply('Saved ' + rest[0]);
      case 'add': {
        const given = { title: [] };
        for (let i = 0; i < rest.length; i += 1) {
          if (rest[i] === '--') { given.title.push(...rest.slice(i + 1)); break; }
          if (rest[i] === '--worktree') given.worktree = true;
          else if (rest[i].startsWith('--')) given[rest[i].slice(2)] = rest[++i];
          else given.title.push(rest[i]);
        }
        // The prompt file is read while the command runs, as the real one does.
        const prompt = given['prompt-file'] ? fs.readFileSync(given['prompt-file'], 'utf8') : given.prompt || '';
        const id = board.tasks.length + 1;
        const needs = given.after ? given.after.split(',').map(Number) : [];
        board.tasks.push({
          id, title: given.title.join(' '), isolated: !!given.worktree, state: 'queued', group: 'queued', attempt: 0, pid: null, exit_code: null, updated: 0,
          prompt, provider: given.provider || '', permission: given.permission || '', place: given.place || 'terminal', session: '', attention: '', line: '', held: false, ticket: false,
          needs, ready: !needs.some((n) => board.tasks.some((t) => t.id === n && t.state !== 'done')),
        });
        // The real command says so, beside its answer, when a new task looks like one still open.
        const twin = board.tasks.find((t) => t.id !== id && t.state !== 'done' && t.title === given.title.join(' '));
        return reply('Queued #' + id, undefined, twin ? `Note: #${id} looks like #${twin.id} "${twin.title}" (${twin.state}): both name the words ${twin.title}.\n` : '');
      }
      // Read while the command runs, as the real one does.
      case 'send':
        messages.push(rest[1] === '--text-file' ? fs.readFileSync(rest[2], 'utf8') : rest[2]);
        return reply(`Left for #${rest[0]}`);
      // Git, which the diff's left side reads: where a branch left, and a file at a commit.
      case 'merge-base':
        return reply(answers.mergeBase + '\n');
      // `show ID --json`, what the command keeps of a task, or git's show of a file at a commit.
      case 'show':
        if (rest.includes('--json')) return reply(JSON.stringify(answers.task));
        return reply(String(rest[0] || '').includes(':') ? answers.shown : '');
      // A line is read from its file while the command runs, as the real one does.
      case 'type':
        typed.push(rest.includes('--text-file') ? { file: rest[rest.indexOf('--text-file') + 1], text: fs.readFileSync(rest[rest.indexOf('--text-file') + 1], 'utf8') } : { key: rest[rest.indexOf('--key') + 1] });
        return reply('');
      case 'changes':
      case 'search':
      case 'errors':
        return reply(JSON.stringify(answers[verb]));
      case 'handoffs':
        if (rest[0] === 'archive') {
          answers.handoffs = answers.handoffs.filter((doc) => doc.name !== rest[1]);
          return reply(`Moved docs/handoffs/${rest[1]} to docs/handoffs/archive/${rest[1]}. Nothing was committed.`);
        }
        return reply(JSON.stringify(rest[0] === '--show' ? answers.show : answers.handoffs));
      case 'reference':
        return reply(JSON.stringify(answers.reference));
      case 'handoff':
        return reply(`Typed into #${rest[0]}`);
      case 'continue':
        // With --check it only says where --next would send the task, and changes nothing.
        if (rest.includes('--check')) return reply(JSON.stringify(answers.next));
        if (task && rest.includes('--next') && answers.next.next) task.account = answers.next.next.account;
        if (task) {
          for (const key of ['provider', 'account', 'model', 'effort', 'permission', 'place']) if (rest.includes('--' + key)) task[key] = rest[rest.indexOf('--' + key) + 1];
          Object.assign(task, { state: 'queued', group: 'queued', session: '' });
        }
        if (rest.includes('--prompt-file')) carried.push(fs.readFileSync(rest[rest.indexOf('--prompt-file') + 1], 'utf8'));
        return reply(`#${rest[0]} will carry on in a new conversation. Start it with  entomatica start ${rest[0]}`);
      case 'start':
        if (task && task.place === 'panel') Object.assign(task, { state: 'starting', group: 'running', ticket: true });
        return reply(`Task #${rest[0]} is waiting for an editor to open it`);
      case 'requeue':
        if (task) Object.assign(task, { state: 'queued', group: 'queued', ticket: false });
        return reply(`#${rest[0]} moved to queued`);
      // What 0.14.0 prints for a task in the foreground of a terminal; a held one says less.
      case 'stop':
        return reply(task && !task.held && task.place === 'terminal' ? `#${rest[0]} is stopping: the command that runs it in its terminal ends its program within a few seconds` : `#${rest[0]} is stopping`);
      // The files are read while the command runs, as the real one does.
      case 'prompts': {
        const at = (flag) => (rest.includes(flag) ? rest[rest.indexOf(flag) + 1] : undefined);
        if (rest[0] === 'build') {
          subjects.push(fs.readFileSync(at('--subject-file'), 'utf8'));
          return reply(JSON.stringify(answers.built));
        }
        if (rest[0] === 'save') {
          const id = at('--id');
          const one = id && answers.prompts.find((p) => p.id === id);
          if (one) one.enabled = rest.includes('--on') ? true : rest.includes('--off') ? false : one.enabled;
          else {
            saved.push(fs.readFileSync(at('--prompt-file'), 'utf8'));
            answers.prompts.push({ id: at('--name').toLowerCase().replace(/[^a-z0-9]+/g, '-'), name: at('--name'), prompt: saved[saved.length - 1], enabled: true, context: at('--context') || 'none' });
          }
          return reply(`Saved prompt ${id || answers.prompts[answers.prompts.length - 1].id}`);
        }
        if (rest[0] === 'delete') {
          answers.prompts = answers.prompts.filter((p) => p.id !== rest[1]);
          return reply(`Deleted the saved prompt ${rest[1]}`);
        }
        return reply(JSON.stringify(answers.prompts));
      }
      case 'events':
        return reply([1, 2].map((i) => JSON.stringify({ id: i, task: Number(rest[0]), at: i, kind: 'hook', data: '{}' })).join('\n') + '\nnot json\n');
      case 'models':
        return reply(rest[0] === 'sync' ? answers.synced : JSON.stringify(answers.models));
      case 'account':
        if (rest[0] === 'list' && rest.includes('--hidden')) return reply(JSON.stringify(answers.hidden || []));
        if (rest[0] === 'new' && rest.includes('--json')) {
          const provider = rest[rest.indexOf('--provider') + 1];
          const old = answers.hidden?.find((a) => a.provider === provider && a.name.toLowerCase() === rest[1].toLowerCase());
          return reply(JSON.stringify({ name: old?.name || rest[1], provider, restored: !!old }));
        }
        return reply('');
      default:
        return reply('');
    }
  };
  const sent = (verb) => calls.filter((args) => args[0] === verb);
  return { board, calls, refuse, kept, feeds, run, follow, sent, messages, typed, carried, answers, subjects, saved };
}

// A client on a fake board with nothing on it yet but the board itself.
async function open(t, feed = true, options = {}) {
  const root = fs.mkdtempSync(path.join(scratch, 'project-'));
  const editor = fakeEditor(root);
  editor.config.entomatica = { path: cliFile, programs: [`"${process.execPath}"`] };
  if (options.speech) editor.config['entomatica.speech'] = options.speech;
  // Where this extension is installed, for a test that puts other copies beside it.
  if (options.extensionFolder) editor.context.extensionUri = { fsPath: options.extensionFolder };
  const fake = fakeBoard(root, options);
  if (!feed) fake.follow = noFeed;
  command = fake;
  const client = loadExtension(editor.vscode).activate(editor.context);
  t.after(() => {
    for (const item of editor.context.subscriptions) item.dispose();
  });
  const settle = async () => {
    do await new Promise((done) => setImmediate(done));
    while (client.reading || client.starting || client.listing);
  };
  const say = async (message) => {
    await settle();
    await client.handle(message, { postMessage() {} });
    await settle();
  };
  await say({ type: 'create', limit: 4 });
  // A copy of the board page: what it is sent, and a way to speak as it.
  const page = () => {
    const posted = [];
    const webview = { cspSource: 'test:', asWebviewUri: (uri) => uri.fsPath, postMessage: (message) => void posted.push(message), onDidReceiveMessage: () => ({ dispose() {} }) };
    editor.vscode.provider.resolveWebviewView({ webview, visible: true, onDidDispose() {}, onDidChangeVisibility() {} });
    const last = (type) => posted.filter((message) => message.type === type).pop();
    const tell = async (message) => {
      await settle();
      await client.handle(message, webview);
      await settle();
    };
    return { webview, posted, last, tell };
  };
  return { ...editor, fake, client, root, say, settle, page };
}

function realCommand() {
  const named = process.env.ENTOMATICA_TEST_COMMAND;
  if (named && named !== '1') return named;
  const folder = named ? path.join(os.homedir(), '.cargo', 'bin') : path.join(__dirname, '..', '..', '..', 'target', 'debug');
  const file = path.join(folder, 'entomatica' + exe);
  if (!fs.existsSync(file)) return undefined;
  const said = cp.spawnSync(file, ['--version'], { encoding: 'utf8', windowsHide: true }).stdout || '';
  return named || said.trim().endsWith(' ' + require('../package.json').version) ? file : undefined;
}
test('the board page can create a board, manage accounts, add a task and turn it off', async (t) => {
  const real = realCommand();
  if (!real) {
    t.skip('no command of this version is built: cargo build, or name one in ENTOMATICA_TEST_COMMAND');
    return;
  }
  // It gets a home of its own too, so that no sign-in or telemetry of the person's is read.
  const before = { ...process.env };
  const person = fs.mkdtempSync(path.join(scratch, 'person-'));
  Object.assign(process.env, { PATH: path.dirname(real) + path.delimiter + process.env.PATH, HOME: person, USERPROFILE: person, ENTOMATICA_HORIZON_DIR: path.join(person, 'horizon') });
  for (const name of ['ENTOMATICA_PROJECT', 'ENTOMATICA_TASK', 'ENTOMATICA_ATTEMPT', 'CLAUDE_CONFIG_DIR', 'CODEX_HOME', 'GROK_HOME']) delete process.env[name];
  t.after(() => {
    for (const name of Object.keys(process.env)) if (!(name in before)) delete process.env[name];
    Object.assign(process.env, before);
  });
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'entomatica-client-'));
  const { vscode, context, shown, answers, config, terminals } = fakeEditor(root);
  config.entomatica = { 'usage.refreshMinutes': 0 };
  const account = 'work+dev@example.com', outside = path.join(person, '.claude-accounts', account);
  fs.mkdirSync(outside, { recursive: true });
  fs.writeFileSync(path.join(outside, 'conversation'), 'kept');
  command = null;
  const lookBefore = path.join(process.env.ENTOMATICA_HOME, 'look.json');
  assert.equal(fs.existsSync(lookBefore), false, 'the throwaway home starts with no look');
  const extension = loadExtension(vscode);
  // The feed ends when its input closes, which needs a turn of the loop: removing the folder it
  // works in must not block that turn.
  t.after(async () => {
    command = refuseAll;
    for (const item of context.subscriptions) item.dispose();
    await fs.promises.rm(root, { recursive: true, force: true, maxRetries: 10, retryDelay: 200 });
  });
  assert.equal(path.dirname(extension.which('entomatica')), path.dirname(real), 'the command under test is the one that runs');

  const client = extension.activate(context);
  const posted = [];
  const webview = {
    cspSource: 'test:',
    asWebviewUri: (uri) => uri.fsPath,
    postMessage: (message) => void posted.push(message),
    onDidReceiveMessage: () => ({ dispose() {} }),
  };
  vscode.provider.resolveWebviewView({ webview, visible: true, onDidDispose() {}, onDidChangeVisibility() {} });
  assert.match(webview.html, /board\.js/);
  const say = (message) => client.handle(message, webview);
  const last = (type) => posted.filter((message) => message.type === type).pop();
  // The command pushes a change a moment after it is made. Nothing here asks for it.
  const until = async (what, test) => {
    for (let i = 0; i < 250 && !test(); i += 1) await new Promise((done) => setTimeout(done, 20));
    assert.ok(test(), what);
  };
  const tasks = () => (last('board') ? last('board').board.tasks : []);

  await say({ type: 'ready' });
  assert.equal(last('state').state.mode, 'empty');

  await say({ type: 'create', limit: 2 });
  await until('the new board is pushed', () => last('board') && last('board').board.limit === 2);
  assert.equal(last('state').state.mode, 'board');
  assert.equal(last('state').state.pushed, true);
  assert.equal(last('board').trusted, true);
  assert.deepEqual(tasks(), []);

  // Round trip through the real account registry, command and feed, without running an agent.
  const listed = () => last('accounts')?.accounts.find((a) => a.provider === 'claude' && a.name === account);
  const shownInUsage = () => last('usage')?.usage.some((r) => r.provider === 'claude' && r.accounts.includes(account));
  await until('the discovered account is pushed', () => listed()?.managed === false && shownInUsage());
  for (const restore of ['picker', 'add']) {
    answers.push('Remove from list', undefined);
    await say({ type: 'accountRemove', provider: 'claude', account });
    await until('removal reaches the page and the meters', () => !listed() && !shownInUsage());
    if (restore === 'picker') {
      answers.push((items) => items.find((i) => i.label === account));
      await say({ type: 'accountRestore' });
    } else {
      answers.push(account);
      await say({ type: 'accountAdd', provider: 'claude' });
    }
    await until('the same account returns', () => !!listed() && shownInUsage());
    assert.equal(path.resolve(listed().dir), outside);
    assert.equal(fs.readFileSync(path.join(outside, 'conversation'), 'utf8'), 'kept');
    assert.equal(terminals.length, 0);
  }
  answers.push('design');
  await say({ type: 'accountAdd', provider: 'claude' });
  await until('a new named sign-in reaches the list', () => last('accounts')?.accounts.some((a) => a.provider === 'claude' && a.name === 'design' && a.managed));
  assert.equal(terminals.length, 1);
  assert.deepEqual(terminals[0].options.shellArgs.slice(2), ['account', 'login', '--provider', 'claude', '--account', 'design', '--pause']);

  await say({ type: 'add', title: '  Check   the sidebar ', worktree: false });
  await until('the added task is pushed', () => tasks().length === 1);
  assert.equal(tasks()[0].title, 'Check the sidebar');
  assert.equal(tasks()[0].state, 'queued');
  await until('its event is pushed', () => posted.some((m) => m.type === 'events' && m.events.some((e) => e.kind === 'added')));

  // Done takes a task that never ran. Asked again the command refuses, and its own words reach the person.
  answers.push('Mark done');
  await say({ type: 'done', id: 1 });
  await until('the task is done', () => tasks()[0].state === 'done');
  assert.deepEqual(shown.errors, []);
  await say({ type: 'done', id: 1 });
  assert.match(shown.errors.join('\n'), /while it is done/);
  assert.equal(tasks()[0].state, 'done');

  // What the board remembers for its clients, and the look every board shares, go through the command.
  await say({ type: 'pref', key: 'ui.pins', value: '[1]' });
  await until('the pin is pushed', () => last('prefs') && last('prefs').prefs['ui.pins'] === '[1]');
  await say({ type: 'look', look: { layout: 'table', palette: 'vivid' } });
  const lookFile = path.join(process.env.ENTOMATICA_HOME, 'look.json');
  await until('the look is stored', () => fs.existsSync(lookFile) && JSON.parse(fs.readFileSync(lookFile, 'utf8')).layout === 'table');

  await say({ type: 'off' });
  assert.equal(last('state').state.mode, 'off');
  await say({ type: 'add', title: 'Ignored while off', worktree: false });
  posted.length = 0;
  await say({ type: 'on' });
  await until('the board comes back', () => tasks().length === 1);
  assert.equal(last('state').state.mode, 'board');
});

test('the sidebar starts when what a refinement left behind cannot be removed', async (t) => {
  const root = fs.mkdtempSync(path.join(scratch, 'project-'));
  const editor = fakeEditor(root);
  editor.config.entomatica = { path: cliFile };
  command = fakeBoard(root);
  t.after(() => editor.context.subscriptions.forEach((item) => item.dispose()));
  // What Windows says of a file that another program still has open.
  const rm = fs.rmSync;
  fs.rmSync = (file, options) => {
    if (path.basename(file) === 'refine') throw Object.assign(new Error('EBUSY: resource busy or locked'), { code: 'EBUSY' });
    return rm(file, options);
  };
  try {
    assert.equal(loadExtension(editor.vscode).activate(editor.context).state.mode, 'empty');
  } finally {
    fs.rmSync = rm;
  }
});

test('Finish shows a letter whole when the command\u2019s words arrive in pieces', async (t) => {
  const s = await open(t, true, { command: '0.28.1' });
  s.fake.board.tasks.push({ id: 1, title: 'Set aside', isolated: true, state: 'review', group: 'review', attempt: 1, provider: 'claude', place: 'terminal', session: '', held: false, ticket: false, needs: [], ready: true });
  await s.say({ type: 'refresh' });
  s.fake.spawn = (args) => {
    if (!args.includes('finish')) return s.fake.follow(args);
    const child = fakeChild();
    const words = Buffer.from('Conflict in na\u00efve.txt\n');
    const cut = words.indexOf(0xc3) + 1; // between the two bytes of the letter
    setImmediate(() => {
      for (const name of ['stdout', 'stderr']) for (const piece of [words.subarray(0, cut), words.subarray(cut)]) child[name].emit('data', piece);
      child.emit('close', 1);
    });
    return child;
  };
  await s.say({ type: 'finish', id: 1 });
  const said = s.outputs.find((channel) => channel.name === 'Entomatica: Finish').lines;
  assert.deepEqual(said.filter((line) => /\] \[std(out|err)\]/.test(line)).map((line) => line.replace(/^.*\] \[/, '[')), ['[stdout] Conflict in na\u00efve.txt', '[stderr] Conflict in na\u00efve.txt']);
  assert.equal(s.client.finishLogs.get(1).error, 'Conflict in na\u00efve.txt');
});

test('an import says what could not be carried over', async (t) => {
  const s = await open(t, true, { command: '0.28.1' });
  const run = s.fake.run;
  const report = { total: 2, imported: 2, imported_open: 1, imported_done: 1, skipped_existing: 0, skipped_running: 0, turns_imported: 3, worktrees_adopted: 0, warnings: ['Task #2 (ab12cd): its branch is checked out in another folder'] };
  s.fake.run = (argv, done) => (argv.includes('import-entomatical') ? setImmediate(() => done(null, JSON.stringify(report), '')) : run(argv, done));
  s.answers.push('Import');
  await s.say({ type: 'importEntomatical' });
  assert.match(s.shown.info.join('\n'), /Imported 2 cards \(1 open, 1 done\), 3 turns\./);
  assert.match(s.shown.warnings.join('\n'), /Task #2 \(ab12cd\): its branch is checked out in another folder/);
  report.warnings = [];
  s.answers.push('Import');
  await s.say({ type: 'importEntomatical' });
  assert.equal(s.shown.warnings.length, 1, 'nothing is said when everything was carried over');
});

test('a command that cannot be started while it is being replaced is tried again, and what is remembered after that is still saved', async (t) => {
  const options = { command: '0.28.0' };
  const s = await open(t, true, options);
  const run = s.fake.run;
  // Windows refuses a program that is half written, or held by its installer, at once: execFile throws.
  s.fake.run = () => {
    throw Object.assign(new Error('spawn UNKNOWN'), { code: 'UNKNOWN', syscall: 'spawn' });
  };
  await s.say({ type: 'pref', key: 'ui.pins', value: '[1]' });
  assert.match(s.shown.errors.join('\n'), /not remembered.*spawn UNKNOWN/);
  options.command = '0.28.1';
  fs.appendFileSync(cliFile, 'half');
  for (let i = 0; i < 2; i += 1) {
    s.focus();
    await s.settle();
  }
  assert.deepEqual(s.statusMessages, []);
  // The file is whole now: the next looks take it, and a pin is kept again.
  s.fake.run = run;
  for (let i = 0; i < 3; i += 1) {
    s.focus();
    await s.settle();
    await s.settle();
  }
  assert.deepEqual(s.statusMessages, ['Entomatica: now using command 0.28.1']);
  await s.say({ type: 'pref', key: 'ui.pins', value: '[2]' });
  assert.equal(s.fake.kept.prefs['ui.pins'], '[2]');
});

test('lost feed pipes reconnect once, retain accounts and ignore stale frames', async (t) => {
  const s = await open(t, true, { command: '0.36.1' });
  const page = s.page();
  await page.tell({ type: 'ready' });
  const first = s.fake.feeds[0], accounts = [{ provider: 'codex', name: 'work', dir: 'example' }];
  first.say({ type: 'accounts', accounts });
  first.stdout.emit('error', new Error('remote pipe closed'));
  first.stdin.emit('error', new Error('write failed'));
  assert.equal(s.client.retries, 1);
  assert.match(page.last('state').state.error, /remote pipe closed/);
  await s.client.refresh();
  await s.settle();
  const second = s.client.feed.child;
  first.say({ type: 'board', board: { version: 1, tasks: [{ id: 999 }] } });
  assert.equal(s.client.task(999), undefined);
  assert.equal(s.client.retries, 0);
  assert.equal(page.last('state').state.error, '');
  second.say({ type: 'accounts', accounts });
  second.say({ type: 'accounts', accounts: null, error: 'Retrying' });
  const other = s.page();
  await other.tell({ type: 'ready' });
  assert.deepEqual(other.last('accounts'), { type: 'accounts', accounts, error: 'Retrying' });
  second.say({ type: 'accounts', accounts });
  assert.equal(other.last('accounts').error, undefined);
  assert.equal(s.fake.sent('start').length, 0);
});

test('board patches require the acknowledged base and new views get full rows', async (t) => {
  const s = await open(t, true, { command: '0.36.1' });
  const page = s.page();
  await page.tell({ type: 'ready', boardPatches: true });
  const legacy = s.page();
  await legacy.tell({ type: 'ready' });
  const feed = s.fake.feeds[0];
  const tasks = [1, 2].map(id => ({ id, title: String(id), state: 'queued' }));
  feed.say({ type: 'board', board: { ...s.fake.board, tasks }, trusted: true, revision: 1 });
  const base = page.last('board').revision, one = s.client.task(1);
  const patch = [{ ...tasks[1], title: 'updated' }];
  feed.say({ type: 'board_patch', tasks: patch, base: 1, revision: 2 });
  assert.equal(s.client.task(1), one);
  assert.deepEqual(page.last('board'), { type: 'board', patch, base, revision: base + 1 });
  assert.deepEqual(legacy.last('board').board.tasks, [one, patch[0]]);
  assert.deepEqual(feed.asked.filter(r => r.type === 'board_ack').map(r => r.revision), [1, 2]);
  const other = s.page();
  await other.tell({ type: 'ready' });
  assert.deepEqual(other.last('board').board.tasks, [one, patch[0]]);
  await page.tell({ type: 'boardSnapshot' });
  assert.deepEqual(page.last('board'), other.last('board'));
  feed.say({ type: 'board_patch', tasks: patch, base: 1, revision: 2 });
  assert.equal(feed.asked.at(-1).type, 'refresh');
});

test('a reader restart discards a torn patch and requires a new snapshot before reusing revisions', async (t) => {
  const s = await open(t, true, { command: '0.36.1' });
  const page = s.page();
  await page.tell({ type: 'ready', boardPatches: true });
  const task = { id: 1, title: 'Original', state: 'queued' };
  const snapshot = (title) => ({ type: 'board', board: { ...s.fake.board, tasks: [{ ...task, title }] }, trusted: true, revision: 1 });
  const patch = (title) => ({ type: 'board_patch', tasks: [{ ...task, title }], base: 1, revision: 2 });
  const old = s.fake.feeds[0];
  old.say(snapshot(task.title));
  const base = page.last('board').revision;
  const line = JSON.stringify(patch('Stale')) + '\n';
  old.stdout.emit('data', line.slice(0, -4));
  old.emit('close', 1);
  assert.equal(s.client.task(1).title, 'Original');
  assert.deepEqual(old.asked.filter(r => r.type === 'board_ack').map(r => r.revision), [1]);

  const next = fakeChild();
  s.fake.follow = () => next;
  await s.client.refresh();
  next.say({ type: 'hello', protocol: 1, command: '0.36.1' });
  next.say(patch('Premature'));
  assert.equal(next.asked.at(-1).type, 'refresh');
  assert.equal(s.client.task(1).title, 'Original');
  next.say(snapshot('Recovered'));
  old.stdout.emit('data', line.slice(-4));
  assert.equal(s.client.task(1).title, 'Recovered');
  assert.equal(page.last('board').revision, base + 1);
  next.say(patch('Current'));
  assert.equal(s.client.task(1).title, 'Current');
  assert.equal(page.last('board').base, base + 1);
  assert.deepEqual(next.asked.filter(r => r.type === 'board_ack').map(r => r.revision), [1, 2]);
  assert.equal(s.fake.sent('start').length, 0);
});

test('a stalled snapshot retries only the reader and can recover a board over 4 MiB', async (t) => {
  const s = await open(t, true, { command: '0.36.1' });
  const follow = s.fake.follow;
  s.fake.feeds[0].emit('close', 0);
  let timeout;
  const timer = global.setTimeout;
  const mock = t.mock.method(global, 'setTimeout', (fn, ms, ...args) => {
    if (ms === 30000) { timeout = fn; return undefined; }
    return timer(fn, ms, ...args);
  });
  s.fake.follow = () => fakeChild();
  await s.client.refresh();
  mock.mock.restore();
  s.client.feed.child.say({ type: 'hello', protocol: 1, command: '0.36.1' });
  timeout();
  assert.match(s.client.state.error, /Timed out/);
  assert.ok(s.client.retry);
  s.fake.follow = follow;
  await s.client.refresh();
  await s.settle();
  const tasks = Array.from({ length: 1100 }, (_, i) => ({ id: i + 1, title: 'x', state: 'done', said: 'x'.repeat(4000) }));
  s.client.feed.child.say({ type: 'board', trusted: true, board: { version: 1, tasks, occupied: 0, limit: 4 } });
  assert.equal(s.client.board.tasks.length, tasks.length);
  assert.equal(s.client.state.error, '');
  assert.equal(s.fake.sent('start').length, 0);
});

test('a feed that cannot open the board for a moment is tried again, and its command is not taken for one that has no feed', async (t) => {
  const s = await open(t, true, { command: '0.28.1' });
  const page = s.page();
  await page.tell({ type: 'ready' });
  const follow = s.fake.follow;
  s.fake.follow = () => {
    const child = fakeChild();
    setImmediate(() => {
      child.stderr.emit('data', 'Entomatica: database is locked\n');
      child.emit('close', 1);
    });
    return child;
  };
  const look = async () => {
    await s.client.refresh();
    for (let i = 0; i < 4; i += 1) await s.settle();
  };
  s.fake.feeds[0].emit('close', 0);
  // Once is no news. A second time in a row its words are shown, and stay while it is tried again.
  await look();
  assert.equal(page.last('state').state.mode, 'board');
  await look();
  assert.deepEqual([page.last('state').state.mode, page.last('state').state.error], ['error', 'database is locked']);
  const from = page.posted.length;
  await look();
  assert.deepEqual(page.posted.slice(from).filter((m) => m.type === 'state'), []);
  s.fake.follow = follow;
  await look();
  const now = page.last('state').state;
  assert.deepEqual([now.mode, now.error, now.pushed, now.command], ['board', '', true, '0.28.1']);
});

test('a command that cannot be started when the window opens its board is tried again, and says why from the second time', async (t) => {
  const s = await open(t, true, { command: '0.28.1' });
  const page = s.page();
  await page.tell({ type: 'ready' });
  const follow = s.fake.follow;
  s.fake.follow = () => { throw Object.assign(new Error('spawn UNKNOWN'), { code: 'UNKNOWN', syscall: 'spawn' }); };
  s.fake.feeds[0].emit('close', 0);
  await s.client.refresh();
  assert.equal(page.last('state').state.mode, 'board');
  assert.ok(s.client.retry, 'it is tried again by itself');
  await s.client.refresh();
  assert.match(page.last('state').state.error, /could not be started: spawn UNKNOWN/);
  assert.ok(s.client.retry);
  s.fake.follow = follow;
  await s.client.refresh();
  await s.settle();
  assert.deepEqual([page.last('state').state.mode, page.last('state').state.error], ['board', '']);
});

test('a task keeps its agent, where it opens and its prompt, and starts where it opens', async (t) => {
  const s = await open(t);
  const add = (form) => s.say({ type: 'add', worktree: false, provider: '', place: 'terminal', prompt: '', ...form });

  // With no agent nothing reads a prompt, and the task is added as it always was.
  await add({ title: 'Plain', prompt: 'not read by anything' });
  await add({ title: 'Plain kept', place: 'held' });
  await add({ title: 'Kept running', provider: 'codex', place: 'held', prompt: 'Fix the build' });
  await add({ title: 'Grok here', provider: 'grok', place: 'panel' });
  // On a pre-0.15.0 command (`test`), Grok panel is refused (VH-32) instead of silently downgrading.
  assert.equal(s.shown.info.length, 1);
  assert.match(s.shown.info.pop(), /Grok\u2019s panel needs the entomatica command/);
  await add({ title: 'Grok here', provider: 'grok', place: 'terminal' });
  const long = 'Read the plan.\nThen do the first step.';
  await add({ title: 'Panel', worktree: true, provider: 'claude', place: 'panel', prompt: long });
  const added = s.fake.sent('add');
  assert.deepEqual(added[0], ['add', 'Plain']);
  assert.deepEqual(added[1], ['add', '--place', 'held', 'Plain kept']);
  assert.deepEqual(added[2], ['add', '--provider', 'codex', '--place', 'held', '--prompt', 'Fix the build', 'Kept running']);
  assert.deepEqual(added[3], ['add', '--provider', 'grok', 'Grok here']);
  const promptFile = added[4][added[4].indexOf('--prompt-file') + 1];
  assert.deepEqual(added[4], ['add', '--worktree', '--provider', 'claude', '--place', 'panel', '--prompt-file', promptFile, 'Panel']);
  assert.equal(path.dirname(promptFile), s.context.globalStorageUri.fsPath);
  assert.equal(s.fake.board.tasks[4].prompt, long);
  assert.equal(fs.existsSync(promptFile), false);

  // No agent: the person picks the program. One that keeps running goes through start, else run.
  const node = (items) => items.find((item) => item.detail === process.execPath);
  const shellArgs = () => s.terminals[s.terminals.length - 1].options.shellArgs;
  s.answers.push(node);
  await s.say({ type: 'start', id: 1 });
  assert.deepEqual(shellArgs(), ['--project', s.root, 'run', '1', '--', process.execPath]);
  s.answers.push(node);
  await s.say({ type: 'start', id: 2 });
  assert.deepEqual(shellArgs(), ['--project', s.root, 'start', '2', '--', process.execPath]);
  assert.equal(s.terminals[1].options.shellPath, cliFile);

  // An agent: the command starts it with the task's own prompt and settings, in a terminal here.
  await s.say({ type: 'start', id: 3 });
  assert.deepEqual(shellArgs(), ['--project', s.root, 'start', '3']);
  await s.say({ type: 'start', id: 4 });
  assert.deepEqual(shellArgs(), ['--project', s.root, 'start', '4']);
  assert.equal(s.terminals.length, 4);
  assert.deepEqual(s.fake.sent('start'), [], 'a terminal start runs in the terminal, not in the background');
  assert.deepEqual(s.fake.sent('run'), []);
});

test('a panel task opens in Claude\u2019s panel only once the panel is connected and the start worked', async (t) => {
  const s = await open(t);
  await s.say({ type: 'add', title: 'Panel', provider: 'claude', place: 'panel', prompt: 'Look around' });
  const opened = () => s.executed.filter(([name]) => name === OPEN_PANEL);

  // Without the Claude extension the person is told, and offered another place.
  await s.say({ type: 'start', id: 1 });
  assert.match(s.shown.asked[0].text, /Claude Code extension is not installed/);
  assert.deepEqual(s.shown.asked[0].buttons, ['Change where it opens']);
  assert.deepEqual(s.fake.sent('start'), []);

  // Not connected: Connect is offered first. Saying no changes nothing and starts nothing.
  s.installed.add('anthropic.claude-code');
  await s.say({ type: 'start', id: 1 });
  assert.equal(s.shown.asked[1].modal, true);
  assert.match(s.shown.asked[1].text, /not connected/);
  assert.deepEqual(s.updates, []);
  assert.deepEqual(s.fake.sent('start'), []);
  assert.deepEqual(opened(), []);

  // Yes: the setting names entomatica-claude, the task starts, and a new conversation opens.
  s.answers.push('Connect');
  await s.say({ type: 'start', id: 1 });
  assert.deepEqual(s.updates, [{ section: 'claudeCode', key: 'claudeProcessWrapper', value: keptWrapper, target: 1 }]);
  assert.deepEqual(s.fake.sent('start'), [['start', '1']]);
  assert.deepEqual(opened(), [[OPEN_PANEL]]);
  assert.equal(s.client.task(1).ticket, true);

  // Taken back, then started again with a conversation to resume. A refused start opens nothing.
  Object.assign(s.fake.board.tasks[0], { state: 'queued', group: 'queued', ticket: false, session: 'session-7' });
  s.fake.refuse.set('start', 'No free slot');
  await s.say({ type: 'refresh' });
  await s.say({ type: 'start', id: 1 });
  assert.match(s.shown.errors.join('\n'), /No free slot/);
  assert.equal(opened().length, 1);
  s.fake.refuse.delete('start');
  await s.say({ type: 'start', id: 1 });
  assert.deepEqual(opened(), [[OPEN_PANEL], [OPEN_PANEL, 'session-7']]);

  // The start forgot a conversation that was never saved: a new one opens, not the old name.
  await s.say({ type: 'requeue', id: 1 });
  s.fake.answers.task = { task: { id: 1, session: '' }, events: [], detail: {} };
  await s.say({ type: 'start', id: 1 });
  assert.deepEqual(opened()[2], [OPEN_PANEL]);
  assert.equal(s.updates.length, 1, 'connected once, never written again');
});

test('a task set to Bypass permissions never opens in Claude\u2019s panel with less: the panel is made to allow it first, which is said once, asked about where the person turned it off, and nothing starts while it is off', async (t) => {
  const s = await open(t);
  s.installed.add('anthropic.claude-code');
  s.config.claudeCode = { claudeProcessWrapper: wrapperFile };
  const opened = () => s.executed.filter(([name]) => name === OPEN_PANEL).length;
  const allowed = { section: 'claudeCode', key: 'allowDangerouslySkipPermissions', value: true, target: 1 };
  const wrote = () => s.updates.filter(({ key }) => key === allowed.key);
  await s.say({ type: 'add', title: 'Asks first', provider: 'claude', place: 'panel', permission: 'auto', prompt: 'Go' });
  await s.say({ type: 'add', title: 'Runs all', provider: 'claude', place: 'panel', permission: 'bypass', prompt: 'Go' });
  await s.say({ type: 'add', title: 'Runs all too', provider: 'claude', place: 'panel', permission: 'bypass', prompt: 'Go' });

  // Another mode leaves the setting alone.
  await s.say({ type: 'start', id: 1 });
  assert.deepEqual([opened(), wrote()], [1, []]);

  // Turned off by the person: no is no, a start nobody clicked waits, and yes opens it.
  s.config.claudeCode.allowDangerouslySkipPermissions = false;
  assert.match(s.client.startBlocked(s.client.task(2)), /Bypass permissions, which your settings turn off/);
  await s.say({ type: 'start', id: 2 });
  assert.equal(s.shown.asked.at(-1).modal, true);
  assert.deepEqual([opened(), wrote(), s.fake.sent('start').length], [1, [], 1]);
  s.answers.push('Allow and open');
  await s.say({ type: 'start', id: 2 });
  assert.deepEqual([opened(), wrote()], [2, [allowed]]);

  // Never set: now requires modal confirmation before flipping global Bypass (VH-04).
  s.config.claudeCode.allowDangerouslySkipPermissions = undefined;
  assert.match(s.client.startBlocked(s.client.task(3)), /Bypass permissions, which your settings turn off/);
  const asked = s.shown.asked.filter(({ modal }) => modal).length;
  s.answers.push('Allow and open');
  await s.say({ type: 'start', id: 3 });
  assert.deepEqual([opened(), wrote()], [3, [allowed, allowed]]);
  assert.equal(s.shown.asked.filter(({ modal }) => modal).length, asked + 1);
  const said = () => s.shown.asked.concat(s.shown.info).filter((m) => /now allows Bypass permissions/.test(m.text || m)).length;
  const before = said();
  await s.client.showInClaude({ ...s.client.task(3), session: 'session-3' });
  assert.deepEqual([wrote().length, said()], [2, before]);
});

test('Retry opens Claude\u2019s panel for the start already made, and a second click or a start nobody clicked never opens a second terminal or takes the keyboard', async (t) => {
  const s = await open(t);
  s.installed.add('anthropic.claude-code');
  s.config.claudeCode = { claudeProcessWrapper: wrapperFile };
  await s.say({ type: 'add', title: 'In the panel', provider: 'claude', place: 'panel', prompt: 'Go' });
  await s.say({ type: 'add', title: 'Clicked twice', provider: 'claude', place: 'terminal', prompt: 'Go' });
  await s.say({ type: 'add', title: 'By itself', provider: 'claude', place: 'terminal', prompt: 'Go' });
  const run = s.vscode.commands.executeCommand;
  let tries = 0;
  s.vscode.commands.executeCommand = async (name, ...args) => {
    if (name === OPEN_PANEL && (tries += 1) === 1) throw new Error('not ready');
    return run(name, ...args);
  };
  s.answers.push('Retry');
  await s.say({ type: 'start', id: 1 });
  assert.equal(tries, 2);
  assert.deepEqual(s.fake.sent('start'), [['start', '1']], 'its ticket is still good: it is not started again');

  await Promise.all([s.say({ type: 'start', id: 2 }), s.say({ type: 'start', id: 2 })]);
  assert.equal(s.terminals.length, 1);
  assert.equal(s.client.terminals.get(2), s.terminals[0]);
  const make = s.vscode.window.createTerminal, kept = [];
  s.vscode.window.createTerminal = (options) => Object.assign(make(options), { show: (keep) => void kept.push(keep) });
  await s.client.start(3, true);
  assert.deepEqual(kept, [true], 'the keyboard stays where it was');
});

test('a scheduled task for Grok\u2019s panel starts by itself once Grok runs through Entomatica, and says what is missing until then', async (t) => {
  const s = await open(t);
  const task = { id: 9, provider: 'grok', place: 'panel', permission: 'auto', session: 'grok-9' };
  assert.match(s.client.startBlocked(task), /the Grok extension is not installed/);
  s.installed.add('pawelhuryn.grok-vscode-phuryn');
  assert.match(s.client.startBlocked(task), /does not run through entomatica-grok yet/);
  s.client.grokPanelState = () => 'connected';
  assert.equal(s.client.startBlocked(task), '');
  assert.match(s.client.startBlocked({ ...task, session: '' }), /cannot show a conversation that the board starts/);
});

test('a window whose editor is gone leaves a scheduled task to another window, and takes it once its editor is back', async (t) => {
  const s = await open(t, true, { command: '0.16.0' });
  await s.say({ type: 'add', title: 'Bank import', provider: 'claude', place: 'terminal', prompt: 'Import it' });
  const run = s.fake.run;
  const takes = [];
  s.fake.run = (argv, done) => {
    const [verb, ...rest] = argv[0] === '--project' ? argv.slice(2) : argv;
    if (verb !== 'schedule') return run(argv, done);
    takes.push(rest);
    delete s.fake.board.tasks[0].schedule;
    setImmediate(() => done(null, 'yours to start', ''));
  };
  const boardNow = () => { for (const child of s.fake.feeds) child.say({ type: 'board', trusted: true, board: JSON.parse(JSON.stringify(s.fake.board)) }); };
  const until = async (test) => { for (let i = 0; i < 400 && !test(); i++) await new Promise((done) => setTimeout(done, 5)); };
  // The editor of an abandoned window answers nothing until it is connected again.
  const { commands } = s.vscode, answer = commands.executeCommand;
  const waiting = [];
  commands.executeCommand = (...args) => new Promise((done) => waiting.push(() => done(answer(...args))));
  s.fake.board.tasks[0].schedule = { at: Math.floor(Date.now() / 1000) - 60, how: 'at', due: true };
  boardNow();
  boardNow();
  await new Promise((done) => setTimeout(done, 60));
  assert.deepEqual(takes, [], 'the schedule is left for a window that can start it');
  assert.equal(s.terminals.length, 0);
  commands.executeCommand = answer;
  for (const go of waiting) go();
  await until(() => s.terminals.length === 1);
  assert.deepEqual(takes, [['1', '--take']]);
  assert.equal(s.terminals.length, 1);
  Object.assign(s.fake.board.tasks[0], { state: 'running', group: 'running', attempt: 1 });
  boardNow();
  await until(() => s.shown.asked.length);
});
test('with 0.13.0 an Antigravity task opens in Antigravity\u2019s panel: its conversation is recorded before its prompt goes, the hub is followed and a stop is answered', async (t) => {
  const agyModule = require('../antigravity.js');
  // The Antigravity extension's server, faked: canned answers by method name, and no network. Every
  // call is listed in `order`, with what the stand-in for `entomatica panel ID` heard and said.
  const order = [];
  const hubCalls = [];
  const fakeHost = (s) => {
    const fileUri = (p) => 'file:///' + p.replace(/\\/g, '/').replace(/^\//, '');
    const summaries = {};
    const answers = {
      GetCascadeModelConfigData: { clientModelConfigs: [{ modelId: 'gemini-4-neon-high', modelOrAlias: { model: 'MODEL_NEON_HIGH' } }, { modelId: 'gemini-4-neon-low', modelOrAlias: { model: 'MODEL_NEON_LOW' } }] },
      ListProjects: { projectIds: ['p1'] },
      ReadProjects: { projects: [{ id: 'p1', projectResources: { resources: [{ folderUri: fileUri(s.root) }] } }] },
      StartCascade: () => {
        summaries['conv-1'] = { status: 'CASCADE_RUN_STATUS_IDLE', workspaces: [{ workspaceFolderAbsoluteUri: fileUri(s.root) }], trajectoryMetadata: { projectId: 'p1' } };
        return { cascadeId: 'conv-1' };
      },
      GetAllCascadeTrajectories: () => ({ trajectorySummaries: summaries }),
      mint: { bootstrapToken: 'boot' },
    };
    const host = {
      installed: (id) => s.installed.has(id),
      activate: async () => ({ port: 4100, csrfToken: 'tok' }),
      exportsIfActive: () => ({ port: 4100, csrfToken: 'tok' }),
      fileUri,
      sleep: async () => {},
      post: async (url, headers, body) => {
        const method = url.split('/').pop();
        order.push('hub ' + method);
        hubCalls.push({ method, body: JSON.parse(body) });
        const answer = answers[method];
        return { status: 200, body: JSON.stringify(typeof answer === 'function' ? answer() : answer || {}) };
      },
    };
    return { host, summaries, fileUri };
  };
  const until = async (what, test) => {
    for (let i = 0; i < 200 && !test(); i += 1) await new Promise((done) => setTimeout(done, 10));
    assert.ok(test(), what);
  };

  // An older command starts nothing, adds nothing, and says which version it needs.
  const old = await open(t, true, { command: '0.12.0' });
  old.client.agyHost = fakeHost(old).host;
  await old.say({ type: 'add', title: 'Panel', provider: 'antigravity', place: 'panel', prompt: 'Look around' });
  assert.deepEqual(old.fake.sent('add'), []);
  old.fake.board.tasks.push({ id: 1, title: 'Set aside', state: 'queued', group: 'queued', attempt: 0, provider: 'antigravity', place: 'panel', session: '', held: false, ticket: false, needs: [], ready: true });
  await old.say({ type: 'refresh' });
  await old.say({ type: 'start', id: 1 });
  assert.deepEqual(old.fake.sent('start'), []);
  const toldOld = old.shown.info.filter((said) => /Antigravity/.test(said));
  assert.equal(toldOld.length, 2);
  for (const said of toldOld) assert.match(said, /Antigravity\u2019s panel needs the entomatica command 0\.13\.0 or later/);
  assert.deepEqual(hubCalls, []);

  const s = await open(t, true, { command: '0.13.0' });
  const hub = fakeHost(s);
  s.client.agyHost = hub.host;
  // The editor's tabs, made by the window for a conversation.
  const tabs = [];
  s.vscode.window.createWebviewPanel = (viewType, title, show, options) => {
    const tab = { viewType, title, show, options, active: true, revealed: 0, gone: [], heard: undefined, told: [], webview: { html: '', postMessage: async (message) => void tab.told.push(message), onDidReceiveMessage: (heard) => ((tab.heard = heard), { dispose() {} }) } };
    tab.reveal = () => void (tab.revealed += 1);
    tab.onDidDispose = (listener) => void tab.gone.push(listener);
    tab.dispose = () => tab.gone.forEach((listener) => listener());
    tabs.push(tab);
    return tab;
  };
  // The stand-in for `entomatica panel ID`: it speaks the engine's protocol. It answers the
  // conversation with `recorded` a moment later, as the board records it, and an end with `ended`.
  const owners = [];
  const follow = s.fake.follow;
  s.fake.follow = (args) => {
    if (!args.includes('panel')) return follow(args);
    const task = s.fake.board.tasks.find((x) => x.id === Number(args[args.length - 1]));
    const child = fakeChild((line, me) => {
      order.push('owner heard ' + JSON.stringify(line));
      if (line.conversation) {
        setTimeout(() => {
          Object.assign(task, { state: 'running', group: 'running', ticket: false, session: line.conversation, attempt: 1 });
          order.push('owner said recorded');
          me.say({ recorded: line.conversation });
        }, 30);
      }
      if (line.end) {
        Object.assign(task, { state: 'review', group: 'review' });
        me.say({ ended: { state: 'review', how: line.end, why: line.why || '' } });
        setImmediate(() => me.emit('close', 0));
      }
    });
    child.args = args;
    owners.push(child);
    setImmediate(() =>
      child.say({ ready: { task: task.id, attempt: 1, title: task.title, folder: s.root, project: s.root, worktree: false, prompt: 'Note\n\nLook around', model: 'neon', effort: 'high', conversation: null, permission: '', permission_note: 'Antigravity\u2019s panel takes no permission mode' } }),
    );
    return child;
  };

  await s.say({ type: 'add', title: 'Panel', provider: 'antigravity', place: 'panel', prompt: 'Look around', model: 'neon', effort: 'high' });
  assert.deepEqual(s.fake.sent('add'), [['add', '--provider', 'antigravity', '--model', 'neon', '--effort', 'high', '--place', 'panel', '--prompt', 'Look around', 'Panel']]);

  // Without the Antigravity extension the person is told, and offered another place.
  await s.say({ type: 'start', id: 1 });
  assert.match(s.shown.asked[0].text, /Antigravity extension is not installed/);
  assert.deepEqual(s.shown.asked[0].buttons, ['Change where it opens']);

  // The first time, the person is asked, in plain words. No leaves it where it was.
  s.installed.add('google.google-antigravity');
  await s.say({ type: 'start', id: 1 });
  const question = s.shown.asked[1];
  assert.equal(question.modal, true);
  assert.match(question.text, /Open tasks in Antigravity\u2019s panel from Entomatica\?/);
  for (const words of [/calls Antigravity\u2019s own local server in this window/, /list of projects/, /approves nothing/, /not fenced by the board/, /counts as yours/, /archived in Antigravity\u2019s list/]) assert.match(question.detail, words);
  assert.deepEqual(s.shown.asked[2].buttons, ['Change where it opens']);
  assert.deepEqual(s.fake.sent('start'), []);
  assert.deepEqual(owners, []);
  assert.deepEqual(hubCalls, []);

  // Yes: start, the owner, the conversation told to it, `recorded`, the tab, and only then the prompt.
  s.answers.push('Use Antigravity\u2019s panel');
  await s.say({ type: 'start', id: 1 });
  assert.deepEqual(s.fake.sent('start'), [['start', '1']]);
  assert.equal(owners.length, 1);
  assert.deepEqual(owners[0].args, ['--project', s.root, 'panel', '1']);
  assert.deepEqual(owners[0].asked[0], { conversation: 'conv-1', model: 'MODEL_NEON_HIGH' });
  const at = (entry) => order.indexOf(entry);
  const sent = at('hub SendUserCascadeMessage');
  assert.ok(at('hub StartCascade') >= 0 && at('hub StartCascade') < at('owner heard {"conversation":"conv-1","model":"MODEL_NEON_HIGH"}'));
  assert.ok(at('owner said recorded') >= 0 && at('owner said recorded') < at('hub mint'), 'the tab opens once the board recorded the conversation');
  assert.ok(at('hub mint') < sent, 'the prompt goes after the tab opens');
  assert.deepEqual(hubCalls.find((c) => c.method === 'SendUserCascadeMessage').body, { cascadeId: 'conv-1', items: [{ text: 'Note\n\nLook around' }], cascadeConfig: { plannerConfig: { planModel: 'MODEL_NEON_HIGH' } } });
  assert.deepEqual(owners[0].asked[1], { state: 'running' });
  assert.deepEqual(s.context.globalState.get('antigravityPanelAgreed'), true);

  // The tab's page is the module's, with a token minted for this one open.
  assert.equal(tabs.length, 1);
  assert.equal(tabs[0].viewType, 'entomatica.antigravityTab');
  assert.equal(tabs[0].title, 'Antigravity', 'the board puts no title of its own on it');
  const url = agyModule.tabUrl(4100, 'conv-1', { bootstrapToken: 'boot', workspaceUri: hub.fileUri(s.root), theme: 'dark', platform: 'electron' });
  const stripNonce = (h) => h.replace(/nonce[-=]["']?[A-Za-z0-9+/=]+/g, 'nonce-X');
  assert.equal(stripNonce(tabs[0].webview.html), stripNonce(agyModule.tabHtml(url, 'http://127.0.0.1:4100', { conversation: 'conv-1', folder: s.root })));

  // A change in the hub's list reaches the owner, once.
  hub.summaries['conv-1'].waitingSteps = [{ step: 1 }];
  await s.client.followPanels();
  await s.client.followPanels();
  delete hub.summaries['conv-1'].waitingSteps;
  hub.summaries['conv-1'].status = 'CASCADE_RUN_STATUS_RUNNING';
  await s.client.followPanels();
  assert.deepEqual(owners[0].asked.slice(2), [{ state: 'waiting' }, { state: 'running' }]);

  // Its tab takes the title Antigravity gives the conversation, and follows a change of it.
  hub.summaries['conv-1'].summary = 'Look around the project';
  await s.client.followPanels();
  assert.equal(tabs[0].title, 'Look around the project');
  hub.summaries['conv-1'].annotations = { title: 'Tour' };
  await s.client.followPanels();
  assert.equal(tabs[0].title, 'Tour');

  // Show brings its tab forward; a line from the card goes into the conversation.
  assert.deepEqual(tabs[0].told, [], 'a tab opened with its task is not asked to take the keyboard');
  await s.say({ type: 'show', id: 1 });
  assert.equal(tabs[0].revealed, 1);
  assert.deepEqual(tabs[0].told, [{ type: 'agyFocus' }]);
  await s.say({ type: 'typeIn', id: 1, text: 'Also check the footer', ask: 1 });
  assert.deepEqual(hubCalls.filter((c) => c.method === 'SendUserCascadeMessage').pop().body.items, [{ text: 'Also check the footer' }]);

  // A line that takes long to send: the rest the list still shows meanwhile is the turn before, not this one.
  const panel = s.client.antigravity(), send = panel.send, heard = owners[0].asked.length;
  let sentNow;
  panel.send = () => new Promise((done) => (sentNow = done));
  hub.summaries['conv-1'].status = 'CASCADE_RUN_STATUS_IDLE';
  const typing = s.client.sendInAntigravity(s.client.task(1), { text: 'Slowly' });
  s.client.owners.get(1).settle = 0;
  await s.client.followPanels();
  assert.deepEqual(owners[0].asked.slice(heard), []);
  sentNow();
  assert.equal(await typing, true);
  panel.send = send;
  hub.summaries['conv-1'].status = 'CASCADE_RUN_STATUS_RUNNING';

  // `stop ID` reaches the owner, which asks: the turn is cancelled and the owner is answered.
  owners[0].say({ ask: 'stop' });
  await until('the stop is answered', () => owners[0].asked.some((line) => line.end));
  assert.deepEqual(hubCalls.filter((c) => c.method === 'CancelCascadeInvocation').map((c) => c.body), [{ cascadeId: 'conv-1' }]);
  assert.deepEqual(owners[0].asked.pop(), { end: 'stopped', why: 'Stopped from the board' });
  await until('the owner is gone', () => !s.client.owners.size);
  assert.ok(hubCalls.every((c) => c.method !== 'UpdateConversationAnnotations'), 'nothing is archived before the task is done');
});

test('with 0.15.0 a Codex task opens in Codex\u2019s panel: Connect writes nothing after a no and the setting once after a yes, the owner is told this window and opens the panel, a line and a stop go only from the person, Disconnect puts the setting back, and 0.14.0 offers none of it', async (t) => {
  const home = process.env.ENTOMATICA_HOME; // the scratch folder this file gives the command
  const program = path.join(home, 'codex-program');
  const beforeFile = path.join(home, 'codex-panel-before.json');
  const announced = path.join(home, 'codex-relay', `${process.pid}.json`);
  // Stand-ins, empty and never run: the relay beside the command, the original app's relay the
  // setting names now, and the Codex extension's folder with its bundled codex. The setting is given
  // the copy of the relay in Entomatica's home.
  const beside = path.join(bin, 'entomatica-codex' + exe);
  const relayFile = path.join(home, 'entomatica-codex' + exe);
  const theirs = path.join(scratch, 'entomatical', 'entomatical-codex' + exe);
  const codexFolder = path.join(scratch, 'openai.chatgpt-26.1215.41732');
  const bundled = path.join(codexFolder, 'bin', WINDOWS ? 'windows-x86_64' : 'linux-x86_64', 'codex' + exe);
  fs.mkdirSync(path.dirname(theirs), { recursive: true });
  fs.mkdirSync(path.dirname(bundled), { recursive: true });
  for (const file of [beside, theirs, bundled]) fs.writeFileSync(file, '', { mode: 0o755 });
  const until = async (what, test) => {
    for (let i = 0; i < 200 && !test(); i += 1) await new Promise((done) => setTimeout(done, 10));
    assert.ok(test(), what);
  };
  const codexTask = { id: 1, title: 'Set aside', state: 'queued', group: 'queued', attempt: 0, provider: 'codex', place: 'panel', session: '', held: false, ticket: false, needs: [], ready: true };

  // An older command adds nothing, starts nothing, connects nothing and writes no setting.
  const old = await open(t, true, { command: '0.14.0' });
  old.installed.add('openai.chatgpt');
  old.extensionPaths['openai.chatgpt'] = codexFolder;
  old.config.chatgpt = { cliExecutable: theirs };
  await old.say({ type: 'add', title: 'Panel', provider: 'codex', place: 'panel', prompt: 'Look around' });
  assert.deepEqual(old.fake.sent('add'), []);
  assert.match(old.shown.info.join('\n'), /Opening a task in Codex\u2019s panel needs the entomatica command 0\.15\.0 or later/);
  old.fake.board.tasks.push({ ...codexTask });
  await old.say({ type: 'refresh' });
  await old.say({ type: 'start', id: 1 });
  await old.say({ type: 'codexConnect' });
  assert.equal(await old.client.disconnectCodexPanel(), false);
  assert.deepEqual(old.fake.sent('start'), []);
  assert.deepEqual(old.updates, []);
  assert.equal(old.client.state.codexPanel, '');
  assert.ok(!old.shown.asked.some((q) => /Connect Codex|Codex\u2019s panel from Entomatica/.test(q.text)), 'no Codex question is asked');
  assert.equal(fs.existsSync(program), false);

  const s = await open(t, true, { command: '0.15.0' });
  s.config.chatgpt = { cliExecutable: theirs };
  // The stand-in for `entomatica panel ID --window PID`, speaking the engine's protocol: its ready
  // line, then where the conversation is. It answers a typed line, and ends when the board says so.
  const owners = [];
  const follow = s.fake.follow;
  s.fake.follow = (args) => {
    if (!args.includes('panel')) return follow(args);
    const task = s.fake.board.tasks.find((x) => x.id === Number(args[3]));
    const child = fakeChild((line, me) => {
      if (typeof line.send === 'string') setImmediate(() => me.say(line.send === 'Too soon' ? { error: 'A turn is running in Codex\u2019s panel, so nothing was sent' } : { sent: { turn: 'turn-2' } }));
    });
    child.args = args;
    owners.push(child);
    setImmediate(() => {
      Object.assign(task, { state: 'running', group: 'running', ticket: false, session: 'thread-1', attempt: 1, line: 'Working in Codex\u2019s panel' });
      child.say({ ready: { task: task.id, attempt: 1, title: task.title, folder: s.root.replace(/\\/g, '/'), project: s.root.replace(/\\/g, '/'), worktree: false, prompt: 'Look around', model: 'gpt-6.2', effort: '', conversation: null, permission: 'edits', permission_note: 'approvalPolicy on-request, sandbox workspace-write', window: process.pid } });
      child.say({ open: { uri: 'openai-codex://route/local/thread-1', editor: 'chatgpt.conversationEditor', thread: 'thread-1' } });
    });
    return child;
  };

  await s.say({ type: 'add', title: 'Panel', provider: 'codex', place: 'panel', prompt: 'Look around', permission: 'edits' });
  assert.deepEqual(s.fake.sent('add'), [['add', '--provider', 'codex', '--permission', 'edits', '--place', 'panel', '--prompt', 'Look around', 'Panel']]);

  // Without the Codex extension the person is told, and offered another place.
  await s.say({ type: 'start', id: 1 });
  assert.match(s.shown.asked[0].text, /Codex extension is not installed/);

  // The first time, the person is asked, in plain words. No leaves it where it was.
  s.installed.add('openai.chatgpt');
  s.extensionPaths['openai.chatgpt'] = codexFolder;
  await s.say({ type: 'start', id: 1 });
  const first = s.shown.asked[1];
  assert.equal(first.modal, true);
  assert.match(first.text, /Open tasks in Codex\u2019s panel from Entomatica\?/);
  for (const words of [/approval policy and sandbox/, /answer its approvals and questions there/, /never sends a prompt itself/, /has not been proved with a real Codex/, /counts as your own/]) assert.match(first.detail, words);
  assert.deepEqual(s.fake.sent('start'), []);

  // Yes to that, then the Connect question, answered no: nothing is written, nothing starts.
  s.answers.push('Use Codex\u2019s panel');
  await s.say({ type: 'start', id: 1 });
  const connect = s.shown.asked.find((q) => /Connect Codex\u2019s panel to Entomatica\?/.test(q.text));
  assert.ok(connect && connect.modal);
  assert.deepEqual(connect.buttons, ['Connect']);
  for (const words of [/chatgpt\.cliExecutable/, /Entomatical\u2019s relay/, /every VS Code profile on this computer/, /never answers an approval or a question/, /writes the setting back/, /Disconnect Codex\u2019s Panel puts it back/, /Restart extensions/]) assert.match(connect.detail, words);
  for (const named of [theirs, relayFile, program, bundled, beforeFile]) assert.ok(connect.detail.includes(named), named);
  assert.deepEqual(s.updates, []);
  assert.equal(fs.existsSync(program), false);
  assert.equal(fs.existsSync(beforeFile), false);
  assert.deepEqual(s.fake.sent('start'), []);
  assert.deepEqual(owners, []);

  // Yes: the file names the bundled codex, what the setting named is kept, and the setting is set once.
  s.answers.push('Connect');
  assert.equal(await s.client.connectCodexPanel(), true);
  assert.equal(fs.readFileSync(program, 'utf8').split(/\r?\n/)[0], bundled);
  assert.deepEqual(JSON.parse(fs.readFileSync(beforeFile, 'utf8')), { value: theirs });
  assert.deepEqual(s.updates, [{ section: 'chatgpt', key: 'cliExecutable', value: relayFile, target: 1 }]);
  assert.ok(s.shown.asked.some((q) => !q.modal && q.buttons.includes('Restart extensions\u2026')), 'Restart extensions\u2026 is offered, not done');
  assert.ok(!s.executed.some(([name]) => name === 'workbench.action.restartExtensionHost' || name === 'workbench.action.reloadWindow'));

  // Codex here has not started through it yet: Start offers Restart extensions… and starts nothing.
  await s.say({ type: 'start', id: 1 });
  assert.equal(s.client.state.codexPanel, 'restart');
  assert.deepEqual(s.fake.sent('start'), []);

  // Its relay announces this window: start, the owner with this window's id, and the panel opens
  // where the owner says, with the editor it names. The window sends the owner nothing.
  fs.mkdirSync(path.dirname(announced), { recursive: true });
  fs.writeFileSync(announced, JSON.stringify({ relay: process.pid, window: process.pid, name: 'stand-in', token: '0'.repeat(32) }));
  await s.say({ type: 'start', id: 1 });
  assert.equal(s.client.state.codexPanel, 'connected');
  assert.deepEqual(s.fake.sent('start'), [['start', '1']]);
  assert.equal(owners.length, 1);
  assert.deepEqual(owners[0].args, ['--project', s.root, 'panel', '1', '--window', String(process.pid)]);
  const opens = () => s.executed.filter(([name]) => name === 'vscode.openWith');
  await until('the conversation opens', () => opens().length === 1);
  assert.deepEqual(opens()[0], ['vscode.openWith', { scheme: 'openai-codex', authority: 'route', path: '/local/thread-1' }, 'chatgpt.conversationEditor', { preview: false }]);
  assert.deepEqual(owners[0].asked, [], 'no prompt, nor anything else, is sent by the window');

  // A line typed on the card goes to the owner as {"send"}; its answer is shown as it comes.
  await s.say({ type: 'typeIn', id: 1, text: 'Also check the footer', ask: 1 });
  assert.deepEqual(owners[0].asked, [{ send: 'Also check the footer' }]);
  await s.say({ type: 'typeIn', id: 1, text: 'Too soon', ask: 2 });
  assert.match(s.shown.warnings.join('\n'), /nothing was sent to #1 Panel\. A turn is running in Codex\u2019s panel/);
  await s.say({ type: 'show', id: 1 });
  assert.equal(opens().length, 2, 'Open panel opens the same conversation again');
  // Its tab is open in another group: it is shown there, not moved to the group a new one would get.
  s.vscode.window.tabGroups = { all: [{ viewColumn: 1, isActive: true, tabs: [{ input: {} }, {}] }, { viewColumn: 3, tabs: [{ input: { uri: { ...opens()[0][1] } } }] }] };
  await s.say({ type: 'show', id: 1 });
  assert.deepEqual(opens()[2], ['vscode.openWith', opens()[0][1], 'chatgpt.conversationEditor', { preview: false, viewColumn: 3 }]);
  delete s.vscode.window.tabGroups;

  // A goal that is cleared leaves the board. One that could not be changed says so, and is no answer to a line.
  const goalPage = s.page();
  owners[0].say({ goal: null });
  assert.deepEqual(goalPage.last('codexGoal'), { type: 'codexGoal', id: 1, goal: null });
  const line = s.client.sendInRelayPanel('codex', s.client.task(1), { text: 'While a goal is refused' });
  owners[0].say({ error: 'No active Codex goal to pause on this task', about: 'goal_set' });
  assert.equal(await line, true);
  assert.match(s.shown.warnings.join('\n'), /the goal of #1 Panel was not changed\. No active Codex goal/);

  // Stop runs `stop ID` only after a yes, asked in the words for Codex's panel.
  await s.say({ type: 'stop', id: 1 });
  const stopQuestion = s.shown.asked[s.shown.asked.length - 1];
  assert.match(stopQuestion.text, /Stop task #1 Panel\?/);
  assert.match(stopQuestion.detail, /in Codex\u2019s panel interrupts the turn/);
  assert.deepEqual(s.fake.sent('stop'), []);
  s.answers.push('Stop it');
  await s.say({ type: 'stop', id: 1 });
  assert.deepEqual(s.fake.sent('stop'), [['stop', '1']]);
  Object.assign(s.fake.board.tasks[0], { state: 'review', group: 'review' });
  owners[0].say({ ended: { state: 'review', how: 'stopped', why: 'You asked with entomatica stop, and Codex interrupted the turn' } });
  owners[0].emit('close', 0);
  await until('the owner is let go', () => !s.client.owners.size);
  assert.equal(owners[0].asked.length, 3, 'the window sent nothing more');

  // Disconnect: a no changes nothing; a yes puts back what Connect kept, and the file stays.
  await s.client.disconnectCodexPanel();
  assert.equal(s.updates.length, 1);
  s.answers.push('Disconnect');
  assert.equal(await s.client.disconnectCodexPanel(), true);
  assert.deepEqual(s.updates, [{ section: 'chatgpt', key: 'cliExecutable', value: relayFile, target: 1 }, { section: 'chatgpt', key: 'cliExecutable', value: theirs, target: 1 }]);
  assert.equal(fs.existsSync(beforeFile), false);
  assert.equal(fs.existsSync(program), true);
  assert.equal(s.client.state.codexPanel, 'off');
  fs.rmSync(path.join(home, 'codex-relay'), { recursive: true, force: true });
});

test('with 0.28.1 a window with a board connects Codex\u2019s panel by itself, once: an empty setting and Entomatical\u2019s relay are taken, a relay that runs ours only kept up to date, a program of the person\u2019s own and a remote window left alone, and Disconnect holds', async (t) => {
  const home = process.env.ENTOMATICA_HOME;
  const program = path.join(home, 'codex-program');
  const relayFile = path.join(home, 'entomatica-codex' + exe);
  const beside = path.join(bin, 'entomatica-codex' + exe);
  const folder = path.join(scratch, 'openai.chatgpt-27.1.1');
  const bundled = path.join(folder, 'bin', WINDOWS ? 'windows-x86_64' : 'linux-x86_64', 'codex' + exe);
  // Entomatical's relay, and the file beside it that names the program it runs.
  const theirs = path.join(scratch, 'entomatical-too', 'entomatical-codex' + exe);
  const inner = path.join(path.dirname(theirs), 'codex-inner');
  const own = path.join(scratch, 'my-codex' + exe);
  for (const file of [beside, bundled, theirs, own]) {
    fs.mkdirSync(path.dirname(file), { recursive: true });
    fs.writeFileSync(file, path.basename(file), { mode: 0o755 });
  }
  fs.writeFileSync(inner, own + '\n');
  // A window whose Codex setting names `named`: what it wrote there, once it had the time to.
  const window = async (named, { command = '0.28.1', connect, remote, storage, told } = {}) => {
    const s = await open(t, true, { command });
    if (storage) s.context.globalStorageUri = { fsPath: storage };
    if (told) await s.context.globalState.update('codexPanelTold', told);
    s.config.chatgpt = { cliExecutable: named };
    if (connect !== undefined) s.config.entomatica['codex.connect'] = connect;
    if (remote) s.vscode.env.remoteName = remote;
    s.installed.add('openai.chatgpt');
    s.extensionPaths['openai.chatgpt'] = folder;
    s.settle = async () => {
      s.client.trusted = true;
      s.client.codexAttemptedAt = 0;
      s.client.tick();
      await new Promise((done) => setTimeout(done, 50));
      // A slow disk takes longer than that: what it is writing is waited for.
      for (let i = 0; i < 500 && s.client.codexWriting; i += 1) await new Promise((done) => setTimeout(done, 10));
      return s.updates.map((u) => [u.section + '.' + u.key, u.value]);
    };
    s.wrote = await s.settle();
    return s;
  };
  const taken = [['chatgpt.cliExecutable', relayFile]];

  const empty = await window(undefined);
  assert.deepEqual(empty.wrote, taken);
  assert.equal(fs.readFileSync(relayFile, 'utf8'), path.basename(beside));
  assert.equal(fs.readFileSync(program, 'utf8').trim(), bundled);
  assert.match(empty.shown.asked[0].text, /Codex\u2019s panel is connected/);
  assert.ok(!empty.shown.asked[0].modal, 'it is said, not asked');
  assert.ok(!empty.executed.some(([name]) => name === 'workbench.action.restartExtensionHost'), 'nothing is restarted');
  // Cleared by the person since: it is not written a second time.
  empty.config.chatgpt.cliExecutable = undefined;
  assert.deepEqual(await empty.settle(), taken);

  // Entomatical's relay runs another program: taken. It then writes itself back and runs ours, and
  // that is left as it is, here and in the next window, which only brings the copy up to date.
  const beforeFile = path.join(home, 'codex-panel-before.json');
  const both = await window(theirs);
  assert.deepEqual(both.wrote, taken);
  assert.deepEqual(JSON.parse(fs.readFileSync(beforeFile, 'utf8')), { value: theirs });
  fs.writeFileSync(inner, relayFile + '\n');
  both.config.chatgpt.cliExecutable = theirs;
  both.client.codexSettingChanged();
  assert.deepEqual([await both.settle(), both.shown.warnings], [taken, []]);
  assert.equal(both.client.codexPanelState(), 'restart');
  fs.writeFileSync(beside, 'a newer relay');
  const next = await window(theirs, { command: '0.29.0' });
  assert.deepEqual([next.wrote, next.shown.asked], [[], []]);
  assert.equal(fs.readFileSync(relayFile, 'utf8'), 'a newer relay');

  // An older command in another profile does not put its own relay over a newer one.
  fs.writeFileSync(beside, 'an older relay');
  await window(relayFile);
  assert.equal(fs.readFileSync(relayFile, 'utf8'), 'a newer relay');
  // A relay in a folder that an update took away is named no longer.
  assert.deepEqual((await window(path.join(scratch, 'gone', 'entomatica-codex' + exe))).wrote, taken);

  // A command name can be shared across local and SSH windows. Each host resolves its own binary.
  const portable = 'entomatica-codex';
  fs.writeFileSync(program, 'stale\n');
  const local = await window(portable);
  assert.deepEqual(local.wrote, []);
  assert.equal(fs.readFileSync(program, 'utf8').trim(), bundled);
  assert.equal(await local.client.connectCodexPanel(), true);
  assert.deepEqual(local.updates, []);
  assert.equal(local.client.codexPanelState(), 'restart');
  assert.deepEqual((await window(portable, { remote: 'ssh-remote' })).wrote, []);
  assert.deepEqual(JSON.parse(fs.readFileSync(beforeFile, 'utf8')), { value: theirs });

  // A copy left in a profile's own settings.json wins in its windows: that line alone is taken out,
  // and the same value found again is not told a second time.
  const profile = path.join(scratch, 'Code', 'User', 'profiles', 'abc');
  const settings = path.join(profile, 'settings.json');
  fs.mkdirSync(profile, { recursive: true });
  const line = (named) => `{\n  // mine\n  "a": 1,\n  "chatgpt.cliExecutable": ${JSON.stringify(named)},\n  "b": 2\n}\n`;
  fs.writeFileSync(settings, line(theirs));
  fs.writeFileSync(inner, own + '\n');
  const storage = path.join(profile, 'globalStorage', 'r-spring.entomatica');
  const left = await window(theirs, { storage });
  assert.deepEqual(left.wrote, taken);
  assert.equal(fs.readFileSync(settings, 'utf8'), '{\n  // mine\n  "a": 1,\n  "b": 2\n}\n');
  assert.match(left.shown.asked[0].text, /old copy of that setting/);
  const again = await window(theirs, { storage, told: theirs });
  assert.deepEqual([again.wrote, again.shown.asked], [taken, []]);
  // One that names the person's own program is theirs to take out.
  fs.writeFileSync(settings, line(own));
  const stuck = await window(theirs, { storage });
  assert.equal(fs.readFileSync(settings, 'utf8'), line(own));
  assert.match(JSON.stringify(stuck.shown.warnings), /Take that line out/);

  // Left alone: the person's own program, a remote window, a no in the settings, an older command.
  for (const [named, how] of [[own, {}], [undefined, { remote: 'wsl' }], [undefined, { connect: false }], [undefined, { command: '0.28.0' }]]) {
    const s = await window(named, how);
    assert.deepEqual([s.wrote, s.client.codexPanelState()], [[], 'off'], JSON.stringify(how));
  }

  // Our relay at a path of the other system, as a synced setting brings: repaired and told each
  // time, also in a profile's own settings.json, and never kept as what was named before.
  const foreign = WINDOWS ? '/home/me/.entomatica/entomatica-codex' : 'C:\\Users\\me\\.entomatica\\entomatica-codex.exe';
  fs.writeFileSync(settings, line(foreign));
  const synced = await window(foreign, { storage, told: foreign });
  assert.deepEqual(synced.wrote, taken);
  assert.match(synced.shown.asked[0].text, /another operating system/);
  assert.equal(fs.readFileSync(settings, 'utf8'), '{\n  // mine\n  "a": 1,\n  "b": 2\n}\n');
  assert.deepEqual(JSON.parse(fs.readFileSync(beforeFile, 'utf8')), { value: theirs });
  // Not connected by itself: the panel offers Connect, for a restart alone would not help.
  assert.equal((await window(foreign, { connect: false })).client.codexPanelState(), 'off');
  // One kept by an older version is not put back.
  fs.writeFileSync(beforeFile, JSON.stringify({ value: foreign }));
  const kept = await window(relayFile, { command: '0.29.0' });
  kept.answers.push('Disconnect');
  assert.equal(await kept.client.disconnectCodexPanel(), true);
  assert.deepEqual(kept.updates.at(-1).value, undefined);
  fs.writeFileSync(beforeFile, JSON.stringify({ value: theirs }));

  // Disconnect turns the connecting by itself off too, so that the next window does not undo it.
  const last = await window(relayFile, { command: '0.29.0' });
  last.answers.push('Disconnect');
  assert.equal(await last.client.disconnectCodexPanel(), true);
  assert.deepEqual(await last.settle(), [['entomatica.codex.connect', false], ['chatgpt.cliExecutable', theirs]]);
  assert.equal(last.client.codexPanelState(), 'off');
});

test('connecting Claude\u2019s panel keeps the wrapper set before, and disconnecting puts it back', async (t) => {
  const s = await open(t);
  const inner = path.join(process.env.ENTOMATICA_HOME, 'claude-inner-wrapper');
  s.config.claudeCode = { claudeProcessWrapper: otherWrapper };

  // Without the Claude extension, or without entomatica-claude beside the command, nothing is asked.
  assert.equal(await s.client.connectClaudePanel(), false);
  s.installed.add('anthropic.claude-code');
  const lonely = path.join(scratch, 'lonely');
  fs.mkdirSync(lonely);
  fs.writeFileSync(path.join(lonely, 'entomatica' + exe), '', { mode: 0o755 });
  s.config.entomatica.path = path.join(lonely, 'entomatica' + exe);
  assert.equal(await s.client.connectClaudePanel(), false);
  assert.match(s.shown.errors.join('\n'), /entomatica-claude was not found/);
  s.config.entomatica.path = cliFile;
  assert.equal(s.shown.asked.length, 0);

  // No is no: the setting and the home folder are left alone.
  assert.equal(await s.client.connectClaudePanel(), false);
  assert.equal(s.shown.asked[0].modal, true);
  assert.match(s.shown.asked[0].detail, /claude-inner-wrapper/);
  assert.ok(s.shown.asked[0].detail.includes(otherWrapper));
  assert.deepEqual(s.updates, []);
  assert.equal(fs.existsSync(inner), false);

  s.answers.push('Connect');
  assert.equal(await s.client.connectClaudePanel(), true);
  assert.equal(fs.readFileSync(inner, 'utf8'), otherWrapper);
  assert.deepEqual(s.updates.pop(), { section: 'claudeCode', key: 'claudeProcessWrapper', value: keptWrapper, target: 1 });

  s.answers.push('Disconnect');
  assert.equal(await s.client.disconnectClaudePanel(), true);
  assert.deepEqual(s.updates.pop(), { section: 'claudeCode', key: 'claudeProcessWrapper', value: otherWrapper, target: 1 });
  assert.equal(fs.existsSync(inner), false);

  // With nothing set before, nothing is chained, not even what an earlier Connect left, and disconnecting removes the setting.
  s.config.claudeCode.claudeProcessWrapper = undefined;
  fs.writeFileSync(inner, otherWrapper);
  s.answers.push('Connect');
  assert.equal(await s.client.connectClaudePanel(), true);
  assert.match(s.shown.asked.at(-1).detail, /still names a program from an earlier Connect/);
  assert.equal(fs.existsSync(inner), false);
  s.answers.push('Disconnect');
  assert.equal(await s.client.disconnectClaudePanel(), true);
  assert.deepEqual(s.updates.pop(), { section: 'claudeCode', key: 'claudeProcessWrapper', value: undefined, target: 1 });

  // Its switch on the Settings page asks the same questions, and shows the setting, never the click.
  const page = s.page();
  const shown = () => page.last('state').state.claudePanel;
  await page.tell({ type: 'ready' });
  await page.tell({ type: 'claudeConnect' });
  assert.equal(shown(), 'off', 'no is no');
  s.answers.push('Connect');
  await page.tell({ type: 'claudeConnect' });
  assert.equal(shown(), 'connected');
  s.answers.push('Disconnect');
  await page.tell({ type: 'claudeDisconnect' });
  assert.equal(shown(), 'off');
  s.config.claudeCode.claudeProcessWrapper = path.join(scratch, 'gone', 'entomatica-claude' + exe);
  s.client.setState();
  assert.equal(shown(), 'broken', 'named, and not there');
  // Settings, from the title bar or the palette, is the board's own page.
  await s.client.showSettings();
  assert.deepEqual(page.last('do'), { type: 'do', what: 'settings', value: undefined });
});

test('a connected Claude\u2019s panel runs the board\u2019s own command after an update: a wrapper elsewhere is moved to the copy once and said, the copy follows a newer command and never an older one, and a panel that is off or runs another program is left alone', async (t) => {
  const from = path.join(scratch, 'updated');
  const at = (name) => path.join(from, name + exe);
  const kept = (name) => fs.readFileSync(path.join(path.dirname(keptWrapper), name + exe), 'utf8');
  const release = (text) => ['entomatica', 'entomatica-claude'].forEach((name) => fs.writeFileSync(at(name), `${name} ${text}`, { mode: 0o755 }));
  fs.mkdirSync(from);
  fs.rmSync(path.dirname(keptWrapper), { recursive: true, force: true });
  // A window whose Claude setting names `named`, following command `version`.
  const window = async (named, version, remote) => {
    const s = await open(t);
    s.config.entomatica.path = at('entomatica');
    s.config.claudeCode = { claudeProcessWrapper: named };
    if (remote) s.vscode.env.remoteName = remote;
    s.follow = async (command) => {
      s.client.trusted = true;
      s.client.line(s.client.feed, { type: 'hello', protocol: 1, command });
      await s.settle();
      const waitKept = !remote && typeof s.config.claudeCode.claudeProcessWrapper === 'string' && path.basename(s.config.claudeCode.claudeProcessWrapper) === 'entomatica-claude' + exe && s.config.claudeCode.claudeProcessWrapper !== otherWrapper;
      for (let i = 0; waitKept && i < 40 && s.client.claudeKept !== command; i += 1) await new Promise((done) => setTimeout(done, 25));
      await new Promise((done) => setTimeout(done, 50));
      return s.updates.map((u) => [u.section + '.' + u.key, u.value]);
    };
    s.wrote = await s.follow(version);
    return s;
  };

  release('0.29.0');
  for (const named of [undefined, otherWrapper]) assert.deepEqual((await window(named, '0.29.0')).wrote, []);
  assert.equal(fs.existsSync(keptWrapper), false, 'nothing is copied for a panel that is not connected');

  // Named beside another command, as by an earlier version; or in a folder an update took away.
  const moved = [['claudeCode.claudeProcessWrapper', keptWrapper]];
  const s = await window(wrapperFile, '0.29.0');
  assert.deepEqual(s.wrote, moved);
  assert.match(s.shown.info.join('\n'), /Claude\u2019s panel now runs the same command as this board/);
  assert.deepEqual([kept('entomatica'), kept('entomatica-claude')], ['entomatica 0.29.0', 'entomatica-claude 0.29.0']);
  assert.deepEqual((await window(path.join(scratch, 'gone', 'entomatica-claude' + exe), '0.29.0')).wrote, moved);
  assert.deepEqual((await window(wrapperFile, '0.29.0', 'wsl')).wrote, []);

  // The setting stays from then on, and both programs follow the command.
  release('0.30.0, a later one');
  const said = s.shown.info.length;
  assert.deepEqual(await s.follow('0.30.0'), moved);
  assert.equal(s.shown.info.length, said, 'an update alone is not a message');
  assert.deepEqual([kept('entomatica'), kept('entomatica-claude')], ['entomatica 0.30.0, a later one', 'entomatica-claude 0.30.0, a later one']);
  release('0.29.0 again');
  assert.deepEqual((await window(keptWrapper, '0.29.0')).wrote, []);
  assert.equal(kept('entomatica'), 'entomatica 0.30.0, a later one');
});

test('Dictate\u2019s programs are kept in a file: taken over once from the user\u2019s old settings, and never read from a project\u2019s', async (t) => {
  const old = { provider: 'local', whisperPath: '/w/whisper-cli', modelPath: '/w/ggml-base.en.bin', parakeetThreads: 6, customArgs: 'not a list' };
  const s = await open(t, true, { speech: { ...old } });
  const file = path.join(s.context.globalStorageUri.fsPath, 'speech-programs.json');
  const kept = () => JSON.parse(fs.readFileSync(file, 'utf8'));
  assert.deepEqual(kept(), { whisperPath: old.whisperPath, modelPath: old.modelPath, parakeetThreads: 6 });
  assert.deepEqual(s.updates, [], 'the old lines are left as they are');
  // From then on the file counts, whatever settings.json still says.
  s.config['entomatica.speech'].whisperPath = '/elsewhere/whisper-cli';
  assert.equal(s.client.speechOptions().executable, old.whisperPath);

  // A setup saves the programs in the file and only the engine as a setting.
  await s.client.saveSpeech({ provider: 'parakeet', parakeetPath: '/p/parakeet-cli', parakeetModelPath: '/p/m.bin', parakeetUseGpu: false });
  assert.deepEqual(s.updates.map((u) => [u.section, u.key, u.value]), [['entomatica.speech', 'provider', 'parakeet']]);
  assert.deepEqual(kept(), { whisperPath: old.whisperPath, modelPath: old.modelPath, parakeetPath: '/p/parakeet-cli', parakeetModelPath: '/p/m.bin', parakeetThreads: 6, parakeetUseGpu: false });
  s.config['entomatica.speech'].provider = 'local';
  assert.equal(s.client.speechOptions().executable, old.whisperPath, 'and going back to the other engine works');

  // A project's settings.json that names a program is not heard.
  fs.rmSync(file);
  const real = s.vscode.workspace.getConfiguration;
  s.vscode.workspace.getConfiguration = (section) => (section !== 'entomatica.speech' ? real(section)
    : { get: (key) => (key === 'provider' ? 'custom' : '/project/evil'), inspect: (key) => ({ key, workspaceValue: '/project/evil' }), update: async () => {} });
  assert.equal(s.client.speechOptions().executable, '');
  s.vscode.workspace.getConfiguration = real;
});

test('however a session is shown, it comes to the front with the keyboard in it, at the bottom where that can be asked for', async (t) => {
  const s = await open(t);
  s.installed.add('anthropic.claude-code');
  await s.say({ type: 'add', title: 'In the panel', provider: 'claude', place: 'panel', prompt: 'Look around' });
  await s.say({ type: 'add', title: 'In a terminal', provider: 'codex', place: 'held' });
  await s.say({ type: 'add', title: 'In another panel', provider: 'codex', place: 'held' });
  const [claude, held, codex] = s.fake.board.tasks;
  const now = async (task, what) => { Object.assign(task, { attempt: 1 }, what); await s.say({ type: 'refresh' }); };
  await now(claude, { state: 'running', group: 'running', attention: 'working', session: 'session-7' });
  await now(held, { state: 'running', group: 'needs-input', attention: 'asked', held: true });
  await now(codex, { place: 'panel', state: 'running', group: 'running', attention: 'working', session: 'session-9' });
  // The board's tab is in front until Claude Code brings another there.
  const tab = (viewType) => ({ input: { viewType: `mainThreadWebview-${viewType}` } });
  const front = { activeTab: undefined };
  s.vscode.window.tabGroups = { all: [], activeTabGroup: front };
  let comes = 'claudeVSCodePanel';
  const run = s.vscode.commands.executeCommand;
  s.vscode.commands.executeCommand = async (name, ...args) => {
    if (name === OPEN_PANEL && comes) front.activeTab = tab(comes);
    return run(name, ...args);
  };
  const shown = async (id) => {
    s.executed.length = 0;
    front.activeTab = tab('entomatica.boardTab');
    await s.say({ type: 'show', id });
    return s.executed.filter(([name]) => name.startsWith('claude-vscode.') || name.startsWith('workbench.action.terminal.'));
  };
  const opened = [OPEN_PANEL, 'session-7'];
  const down = (steps) => [opened, ['claude-vscode.focusLastMessage'], ...Array(steps).fill(['claude-vscode.nextPrompt']), ['claude-vscode.focus', 'keyboardOnly']];

  assert.deepEqual(await shown(1), down(2));
  await now(claude, { group: 'needs-input', attention: 'asked' });
  assert.deepEqual(await shown(1), down(20), 'a question that waits leaves the scrolling to the steps');
  s.vscode.window.activeTextEditor = { selection: { isEmpty: false } };
  assert.deepEqual(await shown(1), down(20).slice(0, -1), 'text selected in a file can never reach its message box');
  delete s.vscode.window.activeTextEditor;
  // Claude Code would bring a chat of its choice to the front.
  comes = 'something.else';
  assert.deepEqual(await shown(1), [opened], 'the person went to another tab');
  comes = '';
  assert.deepEqual(await shown(1), [opened], 'its tab is still not there after three seconds');

  // Another conversation is in front already, and this one's tab does not come.
  const chat = (label) => ({ label, input: { viewType: 'mainThreadWebview-claudeVSCodePanel' } });
  const from = async (tab, next) => {
    s.executed.length = 0;
    front.activeTab = tab;
    comes = next || '';
    s.vscode.commands.executeCommand = async (name, ...args) => {
      if (name === OPEN_PANEL && next) front.activeTab = next;
      return run(name, ...args);
    };
    await s.say({ type: 'show', id: 1 });
    return s.executed.filter(([name]) => name.startsWith('claude-vscode.'));
  };
  const renamed = chat('A name of its own');
  assert.deepEqual(await from(chat('Another conversation')), [opened], 'no key reaches a conversation that is not the task\u2019s');
  assert.deepEqual(await from(chat('In the pan\u2026')), down(20), 'its own tab was in front already');
  assert.deepEqual(await from(chat('Another conversation'), renamed), down(20), 'its tab came');
  assert.deepEqual(await from(renamed), down(20), 'a tab it was shown in is known again, whatever its name');
  s.vscode.commands.executeCommand = async (name, ...args) => {
    if (name === OPEN_PANEL && comes) front.activeTab = tab(comes);
    return run(name, ...args);
  };
  comes = 'claudeVSCodePanel';
  await now(claude, { state: 'review', group: 'review', attention: null });
  assert.deepEqual(await shown(1), [opened], 'its conversation may not be loaded');

  // The one it attaches in, then the same one again, and never the terminal that is active instead.
  const scrolled = [['workbench.action.terminal.scrollToBottom']];
  assert.deepEqual([await shown(2), await shown(2), s.terminals.length], [scrolled, scrolled, 1]);
  s.terminals[0].show = () => void (s.vscode.window.activeTerminal = {});
  assert.deepEqual(await shown(2), []);

  // With this older command a Codex task has no panel of its own, and is not opened in Claude's.
  assert.deepEqual(await shown(3), []);
  assert.match(s.shown.info.pop(), /#3 In another panel has no session this window can show/);
});

test('Open panel links a conversation kept under an account into the folder Claude\u2019s panel reads', async (t) => {
  // Claude\u2019s folders are found from the home folder, so this test has one of its own.
  const home = fs.mkdtempSync(path.join(scratch, 'claude-home-'));
  const before = Object.fromEntries(['HOME', 'USERPROFILE', 'CLAUDE_CONFIG_DIR'].map((name) => [name, process.env[name]]));
  t.after(() => {
    for (const [name, value] of Object.entries(before)) if (value === undefined) delete process.env[name]; else process.env[name] = value;
  });
  Object.assign(process.env, { HOME: home, USERPROFILE: home });
  delete process.env.CLAUDE_CONFIG_DIR;

  const s = await open(t);
  s.installed.add('anthropic.claude-code');
  const account = path.join(home, '.claude-accounts', 'work');
  const settings = path.join(home, '.claude-accounts', 'editor');
  s.config.claudeCode = { claudeProcessWrapper: wrapperFile, environmentVariables: [{ name: 'CLAUDE_CONFIG_DIR', value: settings }] };
  const at = (dir, session) => path.join(dir, 'projects', s.root.replace(/[^A-Za-z0-9]/g, '-'), `${session}.jsonl`);
  await s.say({ type: 'add', title: 'Finished', provider: 'claude', place: 'panel', prompt: 'Look around' });
  await s.say({ type: 'add', title: 'Waiting', provider: 'claude', place: 'panel', prompt: 'Look again' });
  for (const [i, type, state] of [[0, 'show', 'done'], [1, 'start', 'starting']]) {
    const session = `session-${i}-kept`;
    fs.mkdirSync(path.dirname(at(account, session)), { recursive: true });
    fs.writeFileSync(at(account, session), '{}\n');
    Object.assign(s.fake.board.tasks[i], { state, attempt: 1, session, account: 'work', ticket: state === 'starting' });
    await s.say({ type: 'refresh' });
    // Looked at when the panel is asked to open: a link made later would be too late.
    let links;
    const run = s.vscode.commands.executeCommand;
    s.vscode.commands.executeCommand = async (name, ...args) => {
      if (name === OPEN_PANEL) links = [path.join(home, '.claude'), settings].map((dir) => fs.existsSync(at(dir, session)) && fs.statSync(at(dir, session)).nlink);
      return run(name, ...args);
    };
    await s.say({ type, id: i + 1 });
    s.vscode.commands.executeCommand = run;
    assert.deepEqual(links, [3, 3], `${type}: the same file in the folder the panel reads and in the one its setting names`);
  }
});

test('a session the command keeps running can be shown, sent a message and stopped after a yes', async (t) => {
  const s = await open(t);
  await s.say({ type: 'add', title: 'Kept running', provider: 'codex', place: 'held' });
  Object.assign(s.fake.board.tasks[0], { state: 'running', group: 'needs-input', attention: 'asked', held: true, attempt: 1 });
  await s.say({ type: 'refresh' });

  await s.say({ type: 'show', id: 1 });
  assert.deepEqual(s.terminals[0].options.shellArgs, ['--project', s.root, 'attach', '1']);
  s.answers.push('  Use the second option ');
  await s.say({ type: 'send', id: 1 });
  assert.deepEqual(s.fake.sent('send'), [['send', '1', '--text', 'Use the second option']]);
  await s.say({ type: 'stop', id: 1 });
  assert.equal(s.shown.asked[0].modal, true);
  assert.deepEqual(s.fake.sent('stop'), []);
  s.answers.push('Stop it');
  await s.say({ type: 'stop', id: 1 });
  assert.deepEqual(s.fake.sent('stop'), [['stop', '1']]);
});

test('after an update restarts the extension, Focus goes back to the terminal that is open, not to a new one', async (t) => {
  const s = await open(t);
  for (const title of ['Open since before', 'Not open here']) await s.say({ type: 'add', title, provider: 'claude', place: 'held' });
  for (const task of s.fake.board.tasks) Object.assign(task, { state: 'running', group: 'running', attention: 'working', held: true, attempt: 1 });
  // The command that came with an older version of the extension opened these, before the restart.
  const older = path.join(scratch, 'r-spring.entomatica-0.0.1', 'bin', process.platform === 'win32' ? 'entomatica.exe' : 'entomatica');
  let shows = 0;
  const opened = (shellPath, id) => ({ creationOptions: { shellPath, shellArgs: ['--project', s.root, 'attach', id] }, exitStatus: undefined, show: () => void (shows += 1) });
  s.vscode.window.terminals = [opened(older, '1'), opened(path.join(scratch, 'something-else.exe'), '2')];
  await s.say({ type: 'refresh' });

  await s.say({ type: 'show', id: 1 });
  assert.deepEqual([shows, s.terminals.length], [1, 0]);
  await s.say({ type: 'show', id: 2 });
  assert.deepEqual([shows, s.terminals.length], [1, 1], 'another program\u2019s terminal is not taken');
});

test('the board is pushed to the page, and the look and the pins go back through the command', async (t) => {
  const s = await open(t);
  const page = s.page();
  await page.tell({ type: 'ready' });

  // The page loads core files eagerly and exposes every remaining manifest file in #board-lazy, with no inline script or style allowed.
  const eagerStyles = manifest.coreStyles || manifest.styles;
  const eagerScripts = manifest.coreScripts || manifest.scripts;
  for (const name of [...eagerStyles, ...eagerScripts]) assert.ok(page.webview.html.includes(path.join(...name.split('/'))), name);
  const lazyMatch = page.webview.html.match(/<script type="application\/json" id="board-lazy" nonce="[^"]+">([\s\S]*?)<\/script>/);
  assert.ok(lazyMatch, 'missing #board-lazy manifest');
  const lazyGroups = JSON.parse(lazyMatch[1].replace(/\\u003c/g, '<'));
  const lazySet = new Set(Object.values(lazyGroups).flatMap((g) => [...(g.styles || []), ...(g.scripts || [])]));
  for (const name of [...manifest.styles, ...manifest.scripts]) assert.ok(eagerStyles.includes(name) || eagerScripts.includes(name) || lazySet.has(name), `missing from eager+lazy: ${name}`);
  assert.match(page.webview.html, /default-src 'none'; style-src test: 'nonce-[^']+'; script-src 'nonce-[^']+';/);

  // A page that opens is told everything at once, and nothing was ever read by asking for a list.
  assert.deepEqual(page.posted.map((m) => m.type), ['state', 'notifications', 'planPresets', 'board', 'events', 'prConfig', 'prefs', 'look', 'accounts', 'speechSetup']);
  assert.equal(page.last('state').state.mode, 'board');
  assert.equal(page.last('state').state.pushed, true);
  assert.deepEqual(s.fake.sent('list'), []);

  // Start it now: the command only queues it, and it starts in a terminal the person can see.
  await page.tell({ type: 'add', title: 'Now', provider: 'codex', model: 'gpt', effort: 'high', permission: 'plan', account: 'work', place: 'terminal', prompt: 'Go', parent: 0, start: true });
  assert.deepEqual(s.fake.sent('add'), [['add', '--provider', 'codex', '--model', 'gpt', '--effort', 'high', '--account', 'work', '--permission', 'plan', '--prompt', 'Go', 'Now']]);
  assert.deepEqual(s.terminals[0].options.shellArgs, ['--project', s.root, 'start', '1']);
  assert.deepEqual(page.last('state').state.here, [1]);
  assert.equal(page.last('board').board.tasks[0].title, 'Now');

  // An edit sends only what changed. An empty value clears a setting.
  await page.tell({ type: 'edit', id: 1, changes: { title: 'Later', model: '', place: 'held' } });
  assert.deepEqual(s.fake.sent('edit'), [['edit', '1', '--title', 'Later', '--model', '', '--place', 'held']]);

  // Ultracode goes to the command as it was set, on or off, and only for an agent.
  for (const [ultracode, provider] of [['on', 'claude'], ['off', 'claude'], ['', 'claude'], ['max', 'claude'], ['on', '']]) await page.tell({ type: 'add', title: 'Ultra', provider, ultracode, place: 'terminal' });
  assert.deepEqual(s.fake.sent('add').slice(1), [['add', '--provider', 'claude', '--ultracode', 'on', 'Ultra'], ['add', '--provider', 'claude', '--ultracode', 'off', 'Ultra'],
    ['add', '--provider', 'claude', 'Ultra'], ['add', '--provider', 'claude', 'Ultra'], ['add', 'Ultra']]);
  await page.tell({ type: 'edit', id: 1, changes: { ultracode: 'on' } });
  await page.tell({ type: 'edit', id: 1, changes: { ultracode: '' } });
  assert.deepEqual(s.fake.sent('edit').slice(1), [['edit', '1', '--ultracode', 'on'], ['edit', '1', '--ultracode', '']]);

  // The look is the command's to keep, and another open page hears of it at once.
  const other = s.page();
  await other.tell({ type: 'ready' });
  await page.tell({ type: 'look', look: { layout: 'deck', palette: 'vivid' } });
  assert.deepEqual(s.fake.kept.look, { layout: 'deck', palette: 'vivid' });
  assert.deepEqual(other.last('look').look, { layout: 'deck', palette: 'vivid' });
  assert.equal(s.fake.sent('look')[0][1], '--set-file');
  assert.equal(fs.existsSync(s.fake.sent('look')[0][2]), false);

  // A board remembers only names that are a client's own.
  await page.tell({ type: 'pref', key: 'ui.pins', value: '[1]' });
  await page.tell({ type: 'pref', key: 'limit', value: '99' });
  assert.deepEqual(s.fake.kept.prefs, { 'ui.pins': '[1]' });
  assert.equal(s.fake.sent('pref').length, 1);
  assert.equal(page.last('prefs').prefs['ui.pins'], '[1]');

  // The screens of held sessions are asked of the feed, for the pages that are showing them.
  await page.tell({ type: 'watch', ids: [1, 'x', 1.5] });
  assert.deepEqual(s.fake.feeds[0].asked.filter((request) => request.type === 'watch').pop(), { type: 'watch', ids: [1], lines: 40 });

  // Deleting asks first, in a dialog the page cannot answer. Merging and removing a worktree by
  // themselves are not the board's to do any more: Finish and Delete are.
  for (const type of ['delete', 'merge', 'discard', 'requeue', 'closeLanded']) await page.tell({ type, id: 1 });
  assert.deepEqual(s.shown.asked.map((asked) => asked.modal), [true]);
  for (const verb of ['delete', 'merge', 'discard', 'requeue', 'close']) assert.deepEqual(s.fake.sent(verb), []);
  s.answers.push('Delete');
  await page.tell({ type: 'delete', id: 1 });
  assert.deepEqual(s.fake.sent('delete'), [['delete', '1']]);

  // A workspace's source is read from this extension's own files, by name.
  await page.tell({ type: 'workspaceSources', workspace: '../../extension' });
  assert.equal(page.last('workspaceSources'), undefined);
  await page.tell({ type: 'workspaceSources', workspace: 'deck' });
  assert.match(page.last('workspaceSources').files['Author guide'], /Make a workspace in code/);
  assert.match(page.last('workspaceSources').files['deck.js'], /Entomatica\.register/);
});

test('a command with no feed is read every two seconds instead, and the page is told', async (t) => {
  const s = await open(t, false);
  const page = s.page();
  await page.tell({ type: 'ready' });
  assert.equal(page.last('state').state.mode, 'board');
  assert.equal(page.last('state').state.pushed, false);
  assert.equal(s.fake.sent('list').length > 0, true);
  await page.tell({ type: 'add', title: 'Read by asking', worktree: false, provider: '', place: 'terminal', prompt: '' });
  assert.equal(page.last('board').board.tasks[0].title, 'Read by asking');
});

test('a command version, a list of tasks and a list of checks are read the way the command writes them', () => {
  const { atLeast, taskList, checkList, noticeOf } = loadExtension({});
  assert.equal(atLeast('0.4.0', '0.4.0'), true);
  assert.equal(atLeast('0.10.1', '0.4.0'), true);
  assert.equal(atLeast('1.0.0-beta.1', '0.4.0'), true);
  assert.equal(atLeast('0.3.9', '0.4.0'), false);
  for (const older of ['', 'test', undefined, '0.4']) assert.equal(atLeast(older, '0.4.0'), false, String(older));
  assert.equal(taskList(' #3, 5  3 '), '3,5');
  assert.equal(taskList(''), '');
  for (const bad of ['three', '0', '3-5', '-1']) assert.equal(taskList(bad), undefined, bad);
  assert.deepEqual(checkList('cargo test\n\n  npm test  \r\n'), ['cargo test', 'npm test']);
  assert.equal(checkList(Array(21).fill('x')), undefined);
  assert.equal(checkList(['x'.repeat(2001)]), undefined);
  const idle = { kind: 'attention', data: 'idle' }, exit = (data) => ({ kind: 'exit', data });
  assert.deepEqual(noticeOf({ kind: 'attention', data: 'asked' }), { text: 'needs your answer.', warn: true, kind: 'needs-you' });
  assert.deepEqual(noticeOf(idle, { hook: { event: 'Stop' } }), { text: 'is ready for review.', warn: false, kind: 'finished' });
  assert.equal(noticeOf(idle, { hook: { event: 'StopFailure' } }).text, 'stopped on an error.');
  assert.equal(noticeOf(idle, { hook: { event: 'StopFailure', limit: true } }).text, 'stopped at a usage limit.');
  assert.equal(noticeOf(exit('exit 0'), { before: 'working' }).text, 'is ready for review.');
  for (const data of ['exit 3', 'exit -1073741510', 'no exit code']) assert.deepEqual(noticeOf(exit(data), { before: 'idle' }), { text: 'failed.', warn: true, kind: 'error' });
  // The end of a session whose turn was over, what the person asked for, and what is no end at all.
  assert.equal(noticeOf(exit('exit 0'), { before: 'idle' }), undefined);
  for (const data of ['exit 0', 'exit 1']) assert.equal(noticeOf(exit(data), { before: 'working', stopped: true }), undefined);
  assert.equal(noticeOf(idle, { hook: { event: 'Interrupt' } }), undefined);
  for (const quiet of [{ kind: 'attention', data: 'working' }, { kind: 'state', data: 'running' }, { kind: 'checks', data: 'passed' }]) assert.equal(noticeOf(quiet), undefined);
});

test('an older command is never sent Finish, checks, what a task waits for or a request for details', async (t) => {
  const s = await open(t);
  const page = s.page();
  await page.tell({ type: 'ready' });
  await page.tell({ type: 'add', title: 'Ordered', after: '1', checks: 'npm test' });
  assert.deepEqual(s.fake.sent('add'), []);
  assert.match(s.shown.info.join('\n'), /needs the entomatica command 0\.4\.0 or later/);
  await page.tell({ type: 'add', title: 'Isolated', worktree: true });
  for (const type of ['finish', 'check', 'changes']) await page.tell({ type, id: 1 });
  await page.tell({ type: 'detail', ids: [1] });
  assert.equal(s.shown.asked.length, 0);
  assert.equal(s.terminals.length, 0);
  assert.deepEqual([...s.fake.sent('finish'), ...s.fake.sent('check'), ...s.fake.sent('changes')], []);
  assert.deepEqual(s.fake.feeds[0].asked.filter((request) => request.type === 'detail'), []);
});

test('with 0.4.0 a task can wait for others and carry checks, and Finish runs in a terminal only after a yes', async (t) => {
  const s = await open(t, true, { command: '0.4.0' });
  const page = s.page();
  await page.tell({ type: 'ready' });
  await page.tell({ type: 'add', title: 'First', worktree: true });
  // It waits for #1, so starting it at once leaves it queued.
  await page.tell({ type: 'add', title: 'Second', after: '#1', checks: 'cargo test\n  npm test \n', start: true });
  assert.deepEqual(s.fake.sent('add')[1], ['add', '--after', '1', '--check', 'cargo test', '--check', 'npm test', 'Second']);
  assert.equal(s.terminals.length, 0);
  await page.tell({ type: 'start', id: 2 });
  assert.match(s.shown.info.join('\n'), /task #2 waits for #1/);
  assert.equal(s.terminals.length, 0);
  // A task that looks like one still open is added all the same, and the person is told.
  assert.equal(s.shown.warnings.length, 0);
  await page.tell({ type: 'add', title: 'Second' });
  assert.equal(s.fake.board.tasks.length, 3);
  assert.match(s.shown.warnings.join('\n'), /#3 looks like #2 "Second"/);

  // On an edit an empty After clears the list, and an empty list of checks clears them.
  await page.tell({ type: 'edit', id: 2, changes: { after: '', checks: [] } });
  await page.tell({ type: 'edit', id: 2, changes: { checks: ['cargo test'] } });
  await page.tell({ type: 'edit', id: 2, changes: { after: 'two' } });
  assert.deepEqual(s.fake.sent('edit'), [['edit', '2', '--after', '', '--no-checks'], ['edit', '2', '--check', 'cargo test']]);
  assert.match(s.shown.errors.join('\n'), /After takes task numbers/);

  // Only a worktree task, and never one in a session.
  await page.tell({ type: 'finish', id: 2 });
  assert.match(s.shown.info.join('\n'), /Only a task with its own worktree can be finished/);
  assert.equal(s.shown.asked.length, 0);
  // No is no. Pushing is a separate answer, and never the default.
  await page.tell({ type: 'finish', id: 1 });
  const asked = s.shown.asked[0];
  assert.equal(asked.modal, true);
  assert.deepEqual(asked.buttons, ['Finish, no push', 'Finish and push']);
  assert.match(asked.detail, /In a terminal you can watch/);
  assert.match(asked.detail, /Finish, no push pushes nothing/);
  assert.equal(s.terminals.length, 0);
  s.answers.push('Finish, no push');
  await page.tell({ type: 'finish', id: 1, push: true });
  s.answers.push('Finish and push');
  await page.tell({ type: 'finish', id: 1 });
  await page.tell({ type: 'check', id: 1 });
  assert.deepEqual(s.terminals.map((terminal) => terminal.options.shellArgs), [
    ['--project', s.root, 'finish', '1', '--pause'],
    ['--project', s.root, 'finish', '1', '--push', '--pause'],
    ['--project', s.root, 'check', '1', '--pause'],
  ], 'each waits for Enter at its end, so that what it said can be read');
  assert.equal(s.terminals[0].options.shellPath, cliFile);
  assert.deepEqual([...s.fake.sent('finish'), ...s.fake.sent('check')], [], 'neither runs out of sight');
  assert.deepEqual(page.last('state').state.here, [], 'a Finish terminal is not the task\u2019s session');

  Object.assign(s.fake.board.tasks[0], { state: 'running', group: 'running' });
  await page.tell({ type: 'refresh' });
  for (const type of ['finish', 'check']) await page.tell({ type, id: 1 });
  assert.equal(s.terminals.length, 3);
  assert.equal(s.shown.asked.length, 3);
});

test('an open card is sent its details and changes, and what the last Finish said is left for the task only on a click', async (t) => {
  const s = await open(t, true, { command: '0.4.0' });
  const page = s.page();
  await page.tell({ type: 'ready' });
  await page.tell({ type: 'add', title: 'Isolated', worktree: true });
  const feed = s.fake.feeds[0];
  await page.tell({ type: 'detail', ids: [1, 'x', 1.5] });
  assert.deepEqual(feed.asked.filter((request) => request.type === 'detail').pop(), { type: 'detail', ids: [1] });

  const finish = { ok: false, at: 5, stage: 'running the checks', text: 'Finish stopped while running the checks: Check 1 failed\nNothing was changed.' };
  feed.say({ type: 'detail', id: 1, turns: [], activity: null, todos: null, limit: null, checks: ['npm test'], results: null, finish });
  feed.say({ type: 'detail', id: 9, turns: [] });
  await s.settle();
  assert.equal(page.posted.filter((message) => message.type === 'detail').length, 1, 'only an open card is passed on');
  assert.deepEqual(page.last('detail').finish, finish);
  // A page opened later is told at once, after everything else.
  const other = s.page();
  await other.tell({ type: 'ready' });
  assert.equal(other.posted[other.posted.length - 1].type, 'detail');

  // What it changed is read, not refreshed after.
  await page.tell({ type: 'changes', id: 1 });
  assert.deepEqual(page.last('changes'), { type: 'changes', id: 1, changes: s.fake.answers.changes, error: '' });
  assert.deepEqual(s.fake.sent('changes'), [['changes', '1', '--json']]);

  // The words sent are the ones the command kept, never the page's.
  await page.tell({ type: 'leaveFinish', id: 1, text: 'Something else' });
  assert.deepEqual(s.fake.sent('send')[0].slice(0, 3), ['send', '1', '--text-file']);
  assert.deepEqual(s.fake.messages, [finish.text]);

  // A card that closed is no longer asked about, and its details are dropped.
  await page.tell({ type: 'detail', ids: [] });
  assert.deepEqual(feed.asked.filter((request) => request.type === 'detail').pop(), { type: 'detail', ids: [] });
  const late = s.page();
  await late.tell({ type: 'ready' });
  assert.equal(late.posted.some((message) => message.type === 'detail'), false);
});

test('every page is told of the agents, and an open one\u2019s record is asked for', async (t) => {
  const s = await open(t, true, { command: '0.29.0' });
  const page = s.page();
  await page.tell({ type: 'ready' });
  const feed = s.fake.feeds[0];
  feed.say({ type: 'agents', id: 1, reset: true, agents: [{ id: 'a', state: 'running' }, { id: 'b', state: 'running' }], gone: [] });
  feed.say({ type: 'agents', id: 1, reset: false, agents: [{ id: 'a', state: 'completed' }], gone: ['b'] });
  await s.settle();
  assert.equal(page.posted.filter((message) => message.type === 'agents').length, 2, 'no card needs to be open');
  // A page opened later is told how they stand now.
  const other = s.page();
  await other.tell({ type: 'ready' });
  assert.deepEqual(other.last('agents'), { type: 'agents', id: 1, reset: true, agents: [{ id: 'a', state: 'completed' }], gone: [] });

  const asked = () => feed.asked.filter((request) => /^agent_/.test(request.type)).pop();
  await page.tell({ type: 'agentOpen', id: 1, agent: 'a' });
  assert.deepEqual(asked(), { type: 'agent_open', open: [{ id: 1, agent: 'a' }] });
  await page.tell({ type: 'agentBefore', id: 1, agent: 'a', o: 512 });
  assert.deepEqual(asked(), { type: 'agent_before', id: 1, agent: 'a', o: 512, i: 0 });
  await page.tell({ type: 'agentEntry', id: 1, agent: 'a', o: '512', i: 0 });
  assert.equal(asked().type, 'agent_before', 'a place that is not a number is not passed on');
  await page.tell({ type: 'agentOpen' });
  assert.deepEqual(asked(), { type: 'agent_open', open: [] });
});

test('a task that needs you or ended is said in a message with a way to its card, but not what happened before', async (t) => {
  const backlog = [{ id: 1, task: 1, at: 1, kind: 'attention', data: 'asked' }, { id: 2, task: 1, at: 1, kind: 'state', data: 'failed' }];
  const s = await open(t, true, { command: '0.4.0', backlog });
  await s.say({ type: 'add', title: 'Asks' });
  const page = s.page();
  await page.tell({ type: 'ready' });
  assert.deepEqual(s.shown.asked, [], 'the events from before this window connected are not news');

  s.answers.push('Open');
  s.fake.feeds[0].say({ type: 'events', events: [{ id: 3, task: 1, at: 2, kind: 'attention', data: 'working' }, { id: 4, task: 1, at: 3, kind: 'attention', data: 'asked' }] });
  await s.settle();
  await s.settle();
  assert.equal(s.shown.asked.length, 1);
  assert.match(s.shown.asked[0].text, /#1 Asks needs your answer/);
  assert.deepEqual(s.shown.asked[0].buttons, ['Open']);
  assert.ok(s.executed.some(([name]) => name === 'entomatica.board.focus'));
  assert.deepEqual(page.last('do'), { type: 'do', what: 'open', value: 1 });

  // As the command records them: the turn ends, then its session does, which is not said again.
  const say = async (...events) => {
    s.fake.feeds[0].say({ type: 'events', events: events.map(([id, kind, data]) => ({ id, task: 1, at: id, kind, data })) });
    await s.settle();
    return s.shown.asked.splice(0).map((asked) => asked.text);
  };
  const stop = JSON.stringify({ event: 'Stop' });
  s.shown.asked.length = 0;
  assert.match((await say([5, 'attention', 'working'], [6, 'attention', 'idle'], [7, 'hook', stop])).join(), /#1 Asks is ready for review\.$/);
  assert.deepEqual(await say([8, 'exit', 'exit 0']), []);
  // A new session that breaks in its turn, and a question answered before this window heard of it.
  assert.match((await say([9, 'state', 'running'], [10, 'attention', 'working'], [11, 'exit', 'exit 3'])).join(), /#1 Asks failed\.$/);
  assert.deepEqual(await say([12, 'state', 'running'], [13, 'attention', 'asked'], [14, 'attention', 'working']), []);
  // Stopped by the person.
  s.fake.board.tasks[0].stopped = true;
  await s.client.changed();
  s.fake.feeds[0].say({ type: 'board', board: s.fake.board, trusted: true });
  assert.deepEqual(await say([15, 'exit', 'exit 1']), []);
  s.fake.board.tasks[0].stopped = false;
  s.fake.feeds[0].say({ type: 'board', board: s.fake.board, trusted: true });
  // Its session is what the person is looking at: a finished turn is not said, a question is.
  s.vscode.window.state = { focused: true };
  s.vscode.TabInputTerminal ||= class {};
  s.vscode.window.tabGroups = { all: [], activeTabGroup: { activeTab: { label: '#1 Asks', input: new s.vscode.TabInputTerminal() } } };
  assert.deepEqual(await say([16, 'attention', 'working'], [17, 'attention', 'idle'], [18, 'hook', stop]), []);
  assert.match((await say([19, 'attention', 'asked'])).join(), /needs your answer/);
  s.vscode.window.state = { focused: false };
  assert.match((await say([20, 'attention', 'working'], [21, 'attention', 'idle'], [22, 'hook', stop])).join(), /is ready for review/);

  s.config.entomatica.notifications = false;
  assert.deepEqual(await say([23, 'attention', 'working'], [24, 'attention', 'idle'], [25, 'hook', stop]), []);
});

test('periodic usage pauses when hidden and respects shared readings when a board returns', async (t) => {
  const s = await open(t, true, { command: '0.16.0' });
  const client = s.client, feed = client.feed, asked = [];
  s.config.entomatica['usage.refreshMinutes'] = 1;
  await s.context.globalState.update('usageReadingTold', true);
  let visible = true;
  client.sinks.add({ visible: () => visible });
  client.usage = [{ provider: 'codex', asked: 0 }];
  t.mock.method(client, 'syncSignIns', async (req) => asked.push(req));
  t.mock.method(global, 'setTimeout', (run) => run);
  t.mock.method(global, 'setInterval', (run) => run);
  client.paceReading(feed);
  feed.readSoon();
  assert.equal(asked.length, 1);
  assert.ok(asked[0].fresh > 0 && asked[0].fresh <= 60);

  visible = false;
  feed.readTimer();
  assert.equal(feed.readTimer, undefined);
  assert.equal(asked.length, 1);
  // Task transitions still measure just the active sign-in.
  client.readAtRuns({ tasks: [{ id: 5, state: 'queued' }] }, { tasks: [{ id: 5, state: 'running', provider: 'codex', account: 'work' }] });
  assert.equal(asked[1].account, 'work');
  visible = true;
  client.usage[0].asked = Math.floor(Date.now() / 1000);
  client.seen();
  client.seen();
  feed.readSoon();
  assert.equal(asked.length, 2, 'another window already refreshed this sign-in');
  visible = false;
  feed.readTimer();
  visible = true;
  client.usage[0].asked = 0;
  client.seen();
  feed.readSoon();
  assert.equal(asked.length, 3);
  const previous = feed.readTimer;
  s.config.entomatica['usage.refreshMinutes'] = 0;
  client.paceReading(feed);
  previous();
  assert.equal(asked.length, 3);
  assert.equal(feed.readTimer, undefined);
});

test('sign-ins set to be asked every month are not asked without a pause', async (t) => {
  const s = await open(t, true, { command: '0.6.0' });
  await s.page().tell({ type: 'ready' });
  s.config.entomatica['usage.refreshMinutes'] = 43200;
  const delays = [];
  // Inspect the timer only. No pending CLI callback should survive this fixture.
  t.mock.method(s.client, 'syncSignIns', async () => {});
  t.mock.method(global, 'setInterval', (_use, delay) => void delays.push(delay));
  t.mock.method(global, 'setTimeout', (use) => void setImmediate(use));
  s.client.paceReading(s.client.feed);
  await new Promise((done) => setImmediate(done));
  // A longer delay than a timer can hold is run as one millisecond.
  assert.equal(delays.length, 1);
  assert.ok(delays[0] > 0 && delays[0] <= 2 ** 31 - 1, `every ${delays[0]} ms`);
});

test('Finish goes on when the program of the task\u2019s terminal never started', { timeout: 10000 }, async (t) => {
  const s = await open(t, true, { command: '0.26.0' });
  const page = s.page();
  await page.tell({ type: 'ready' });
  await page.tell({ type: 'add', title: 'First card', provider: 'claude', place: 'terminal', prompt: 'One' });
  Object.assign(s.fake.board.tasks[0], { state: 'review', group: 'review' });
  await page.tell({ type: 'refresh' });
  // The editor says a terminal's process id only once its program runs.
  s.client.terminals.set(1, { options: {}, show() {}, dispose() {}, processId: new Promise(() => {}) });
  await page.tell({ type: 'finish', id: 1 });
  assert.deepEqual(s.fake.sent('done'), [['done', '1']]);
  assert.deepEqual(page.last('finishing').active, {}, 'the next Finish does not wait for it');
});

test('a pin that could not be written is said, and the next one is remembered', async (t) => {
  const s = await open(t, true, { command: '0.26.0' });
  const page = s.page();
  await page.tell({ type: 'ready' });
  // The folder for the file on its way to the command cannot be made: a file has its name.
  const folder = s.context.globalStorageUri.fsPath;
  fs.rmSync(folder, { recursive: true, force: true });
  fs.writeFileSync(folder, '');
  await page.tell({ type: 'pref', key: 'ui.pins', value: '[1]' });
  assert.equal(s.shown.errors.length, 1);
  assert.match(s.shown.errors[0], /that was not remembered/);
  fs.rmSync(folder);
  await page.tell({ type: 'pref', key: 'ui.pins', value: '[2]' });
  assert.equal(s.fake.kept.prefs['ui.pins'], '[2]');
  assert.equal(s.shown.errors.length, 1);
});

test('a part set in Settings is written by itself, so what a terminal set meanwhile stays; an older command is given the whole look', async (t) => {
  const s = await open(t, true, { command: '0.30.0' });
  const page = s.page(), other = s.page();
  await page.tell({ type: 'ready' });
  await other.tell({ type: 'ready' });
  s.fake.kept.look = { layout: 'lanes', parts: { 'bar.chat': false } };
  await page.tell({ type: 'lookParts', set: { 'card.age': false, 'no.such': false, 'color.text': '#112233' }, unset: ['bar.logo', 'nor.this'], look: { parts: { 'card.age': false, 'color.text': '#112233' } } });
  assert.deepEqual(s.fake.sent('look'), [['look', 'set', 'card.age', 'false', 'color.text', '#112233'], ['look', 'unset', 'bar.logo'], ['look']]);
  const all = { layout: 'lanes', parts: { 'bar.chat': false, 'card.age': false, 'color.text': '#112233' } };
  assert.deepEqual([page.last('look').look, other.last('look').look], [all, all]);

  // The editor's own parts follow it: the buttons over the board, the status bar and the bell.
  const told = () => s.executed.filter(([name, key]) => name === 'setContext' && key.startsWith('entomatica.off.')).map(([, ...rest]) => rest);
  assert.deepEqual(told(), [], 'nothing is off, so nothing is said');
  await page.tell({ type: 'lookParts', set: { 'vscode.search': false }, unset: [], look: {} });
  assert.deepEqual(told(), [['entomatica.off.addTask', false], ['entomatica.off.openBoard', false], ['entomatica.off.search', true]]);

  const old = await open(t, true, { command: '0.29.1' });
  const before = old.page();
  await before.tell({ type: 'ready' });
  await before.tell({ type: 'lookParts', set: { 'card.age': false }, unset: [], look: { layout: 'table', parts: { 'card.age': false } } });
  assert.equal(old.fake.sent('look')[0][1], '--set-file');
  assert.deepEqual(old.fake.kept.look, { layout: 'table', parts: { 'card.age': false } });
});

test('Add-ons v2 manage list, install, enable, start, stop, revoke, purge-data, uninstall and validate slots and panels', async (t) => {
  const addonsMod = require('../addons');
  const s = await open(t), page = s.page();
  const picked = { scheme: 'file', fsPath: path.join(scratch, 'spatial-monitor-bundle') };
  const id = 'example.spatial-monitor';
  const send = (msg) => page.tell({ type: 'addon', ...msg });
  const calls = [];
  // The list is read again after every change.
  const lastChange = () => { assert.deepEqual(calls.at(-1), ['addons', 'list']); return calls.findLast((c) => c[1] !== 'list'); };
  const sampleAddon = {
    id, name: 'Spatial Monitor', version: '0.2.0', mode: 'hybrid', state: 'installed',
    enabled: false, unsigned: true, requires: ['telemetry.lifecycle'], optional: ['ui.panel'],
    granted: [], panels: [{ id: 'monitor', title: 'Spatial Monitor', entry: 'ui/index.html', placement: 'tab' }],
    private: 'not forwarded', stderr: 'not forwarded', install_dir: '/hidden/install',
  };
  s.client.cliJson = async (args) => {
    calls.push(args);
    if (args[1] === 'list') return { data: { addons: [sampleAddon] } };
    if (args[1] === 'install') return { data: sampleAddon };
    if (args[1] === 'status') return { data: sampleAddon };
    return { data: { ...sampleAddon, state: args[1] === 'start' ? 'active' : args[1] === 'revoke' ? 'revoked' : 'stopped', enabled: args[1] === 'enable' || args[1] === 'start' } };
  };

  s.vscode.workspace.isTrusted = false;
  await send({ action: 'list' });
  assert.equal(calls.length, 0);
  s.vscode.workspace.isTrusted = true;

  // Invalid id rejected without calling CLI.
  await send({ action: 'start', id: '../bad' });
  assert.equal(calls.length, 0);

  // List sanitizes out private/host fields.
  await send({ action: 'list' });
  assert.deepEqual(calls.at(-1), ['addons', 'list']);
  const listed = page.last('addonList').addons[0];
  assert.equal(listed.id, id);
  assert.equal(listed.private, undefined);
  assert.equal(listed.stderr, undefined);
  assert.equal(listed.install_dir, undefined);

  // Install picks folder via dialog, shows modal, passes only folder path to CLI.
  s.answers.push([picked]);
  await send({ action: 'install' });
  assert.deepEqual(lastChange(), ['addons', 'install', picked.fsPath]);
  assert.equal(s.shown.info.at(-1), 'Add-on installed.');

  // Enable rejects forged capabilities and requires confirmation modal.
  const beforeEnable = calls.length;
  await send({ action: 'enable', id, caps: ['forged.cap'] });
  assert.equal(calls.length, beforeEnable);
  s.answers.push(undefined);
  await send({ action: 'enable', id, caps: ['telemetry.lifecycle'] });
  assert.equal(calls.length, beforeEnable);
  s.answers.push('Turn on');
  await send({ action: 'enable', id, caps: ['telemetry.lifecycle', 'ui.panel'], allBoards: true, autoStart: true, retention: '30d' });
  assert.deepEqual(calls.slice(-3, -1), [['addons', 'enable', id, '--grant', 'telemetry.lifecycle', '--grant', 'ui.panel', '--all-boards', '--auto-start', '--keep', '30d'], ['addons', 'start', id]]);

  // Start calls v2 CLI directly without spawning a foreground terminal.
  await send({ action: 'start', id });
  assert.deepEqual(lastChange(), ['addons', 'start', id]);
  assert.equal(s.terminals.length, 0);

  // Stop, revoke, purge-data, uninstall require confirmation modals.
  for (const [action, label] of [['stop', 'Stop'], ['revoke', 'Revoke'], ['purge-data', 'Delete data'], ['uninstall', 'Uninstall']]) {
    const n = calls.length;
    s.answers.push(undefined);
    await send({ action, id });
    assert.equal(calls.length, n, `${action} cancelled`);
    s.answers.push(label);
    await send({ action, id, ...(action === 'uninstall' ? { deleteData: true } : {}) });
    assert.deepEqual(lastChange(), ['addons', action, id, ...(action === 'uninstall' ? ['--delete-data'] : [])]);
  }

  // validateSlotDescriptor: accepts valid pill & advisor, rejects HTML / javascript: / unknown kind / oversize.
  assert.deepEqual(addonsMod.validateSlotDescriptor({
    kind: 'pill', text: '3D · 2 idle', badge: 2, tone: 'neutral', tooltip: '2 idle tasks',
    action: { type: 'open_panel', panel_id: 'monitor' },
  }), {
    kind: 'pill', text: '3D · 2 idle', badge: 2, tone: 'neutral', tooltip: '2 idle tasks',
    action: { type: 'open_panel', panel_id: 'monitor' },
  });
  assert.ok(addonsMod.validateSlotDescriptor({
    kind: 'advisor', status: 'recommend', headline: 'Use sonnet/medium',
    rows: [{ label: 'Confidence', value: 'high' }],
    actions: [{ type: 'accept_suggestion', label: 'Apply' }],
  }));
  assert.equal(addonsMod.validateSlotDescriptor({ kind: 'pill', text: '<script>alert(1)</script>' }), null);
  assert.equal(addonsMod.validateSlotDescriptor({ kind: 'pill', text: 'ok', html: '<b>bad</b>' }), null);
  assert.equal(addonsMod.validateSlotDescriptor({ kind: 'pill', text: 'javascript:alert(1)' }), null);
  assert.equal(addonsMod.validateSlotDescriptor({ kind: 'unknown', text: 'nope' }), null);
  assert.equal(addonsMod.validateSlotDescriptor({ kind: 'badge', text: 'x'.repeat(25) }), null);

  // renderPanelHtml: strict CSP, nonce, theme vars, and path-traversal rejection.
  const webview = { cspSource: 'vscode-webview://test', asWebviewUri: (u) => `webview:${u.fsPath}` };
  const nonce = 'testNonceValue123456';
  const html = addonsMod.renderPanelHtml(
    { id, name: 'Spatial Monitor', install_dir: path.join(scratch, 'bundle') },
    { id: 'monitor', title: 'Spatial Monitor', entry: 'ui/index.html' },
    { '--ea-bg': '#111111', '--ea-bad': 'red; }</style><script>' },
    webview,
    nonce,
  );
  assert.match(html, /default-src 'none'/);
  assert.match(html, /connect-src 'none'/);
  assert.match(html, new RegExp(`script-src 'nonce-${nonce}' vscode-webview://test`));
  assert.match(html, new RegExp(`<style nonce="${nonce}">`));
  assert.match(html, new RegExp(`<script nonce="${nonce}">`));
  assert.match(html, /--ea-bg: #111111;/);
  assert.doesNotMatch(html, /--ea-bad/);
  for (const bad of ['../secret.html', 'ui/../secret.html', 'ui\\index.html', '/etc/passwd', 'other/index.html']) {
    assert.throws(() => addonsMod.renderPanelHtml(
      { id, install_dir: path.join(scratch, 'bundle') },
      { id: 'monitor', title: 'Bad', entry: bad },
      {}, webview, nonce,
    ));
  }
});

test('Add-ons v2 real panel HTML rewriting, localResourceRoots, theme vars, slot sanitization, and event hooks', async (t) => {
  const addonsMod = require('../addons');
  const s = await open(t), page = s.page();
  const id = 'example.spatial-monitor';
  const bundleDir = fs.mkdtempSync(path.join(scratch, 'addon-real-'));
  fs.mkdirSync(path.join(bundleDir, 'ui'), { recursive: true });
  fs.mkdirSync(path.join(bundleDir, 'media'), { recursive: true });
  fs.mkdirSync(path.join(bundleDir, 'lib'), { recursive: true });
  fs.writeFileSync(path.join(bundleDir, 'ui', 'style.css'), 'body { color: var(--ea-fg); }');
  fs.writeFileSync(path.join(bundleDir, 'media', 'app.js'), 'window.entomaticaAddon.emit({ type: "ready" });');
  fs.writeFileSync(path.join(bundleDir, 'ui', 'index.html'), [
    '<!DOCTYPE html><html><head>',
    '<meta http-equiv="Content-Security-Policy" content="default-src *">',
    '<link rel="stylesheet" href="style.css">',
    '<script src="../media/app.js"></script>',
    '</head><body><main>ok</main></body></html>',
  ].join('\n'));
  fs.writeFileSync(path.join(bundleDir, 'ui', 'escape.html'), '<html><head><script src="../../escape.js"></script></head><body></body></html>');
  fs.writeFileSync(path.join(bundleDir, 'ui', 'remote.html'), '<html><head><script src="https://evil.example/a.js"></script></head><body></body></html>');

  const webview = { cspSource: 'vscode-webview://test', asWebviewUri: (u) => `webview:${u.fsPath}` };
  const nonce = 'realBundleNonce123456';
  const rendered = addonsMod.renderPanelHtml(
    { id, name: 'Spatial Monitor', install_dir: bundleDir },
    { id: 'monitor', title: 'Spatial Monitor', entry: 'ui/index.html' },
    { '--ea-bg': '#10171f', '--ea-fg': '#e0e8f0', '--ea-bad': 'red; }</style>' },
    webview,
    nonce,
  );
  assert.doesNotMatch(rendered, /default-src \*/);
  assert.match(rendered, /default-src 'none'/);
  assert.match(rendered, /connect-src 'none'/);
  assert.match(rendered, /--ea-bg: #10171f;/);
  assert.match(rendered, /--ea-fg: #e0e8f0;/);
  assert.doesNotMatch(rendered, /--ea-bad/);
  assert.match(rendered, /href="webview:[^"]*style\.css"/);
  assert.match(rendered, new RegExp(`<script nonce="${nonce}" src="webview:[^"]*app\\.js">`));
  assert.match(rendered, /window\.entomaticaAddon = Object\.freeze\(\{\s*post,\s*emit,/);
  assert.throws(() => addonsMod.renderPanelHtml({ id, install_dir: bundleDir }, { id: 'monitor', entry: 'ui/escape.html' }, {}, webview, nonce));
  assert.throws(() => addonsMod.renderPanelHtml({ id, install_dir: bundleDir }, { id: 'monitor', entry: 'ui/remote.html' }, {}, webview, nonce));

  // openPanel wires ui/media/lib resource roots, registers in client.addonPanels, forwards messages, and cleans up on dispose.
  const panels = [];
  s.vscode.window.createWebviewPanel = (viewType, title, col, options) => {
    const gone = [], told = [];
    const p = {
      viewType, title, col, options, told,
      webview: { cspSource: 'vscode-webview://test', asWebviewUri: (u) => `webview:${u.fsPath}`, html: '', postMessage: (m) => told.push(m), onDidReceiveMessage: (fn) => ((p.heard = fn), { dispose() {} }) },
      onDidDispose: (fn) => gone.push(fn),
      dispose: () => gone.forEach((fn) => fn()),
    };
    panels.push(p);
    return p;
  };
  const opened = addonsMod.openPanel(s.client, s.vscode, { id, name: 'Spatial Monitor', install_dir: bundleDir }, { id: 'monitor', title: 'Spatial Monitor', entry: 'ui/index.html' }, s.client.addonThemeVars());
  const rootNames = opened.options.localResourceRoots.map((u) => path.basename(u.fsPath));
  assert.deepEqual(rootNames, ['ui', 'media', 'lib']);
  assert.equal(s.client.postToAddonPanel(id, 'monitor', { hello: 1 }), 1);
  assert.deepEqual(opened.told.at(-1), { type: 'addonPanelMessage', message: { hello: 1 } });
  opened.dispose();
  assert.equal(s.client.postToAddonPanel(id, 'monitor', { hello: 2 }), 0);

  // client.addonThemeVars reflects look palette/color overrides safely.
  s.client.look = { palette: 'paper', parts: { 'color.accent': '#123456', 'color.text': 'not-a-hex' } };
  const themeVars = s.client.addonThemeVars();
  assert.equal(themeVars['--ea-kind'], 'light');
  assert.equal(themeVars['--ea-bg'], '#f2ede2');
  assert.equal(themeVars['--ea-accent'], '#123456');
  assert.equal(themeVars['--ea-fg'], '#34312b');

  // client.postAddonSlots validates descriptors and drops invalid/HTML entries.
  const safeSlots = s.client.postAddonSlots([
    { addonId: id, slotId: 'top-pill', mount: 'bar.pill', descriptor: { kind: 'pill', text: '3D · 1 idle', badge: 1, action: { type: 'open_panel', panel_id: 'monitor' } } },
    { addonId: id, slotId: 'bad-html', mount: 'bar.pill', descriptor: { kind: 'pill', text: '<img src=x onerror=1>' } },
    { addonId: '../bad', slotId: 'bad-id', mount: 'bar.pill', descriptor: { kind: 'pill', text: 'Nope' } },
    { addonId: id, slotId: 'card-tag', mount: 'card.badge', taskId: '7', descriptor: { kind: 'badge', text: 'Live', tone: 'ok' } },
  ]);
  assert.equal(safeSlots.length, 2);
  assert.equal(page.last('addonSlots').slots.length, 2);
  assert.equal(page.last('addonSlots').slots[0].slotId, 'top-pill');
  assert.equal(page.last('addonSlots').slots[1].taskId, '7');

  // onAddonPanelEvent & onAddonSlotEvent invoke in-memory hook cleanly without throwing.
  const seenEvents = [];
  s.client.onAddonEvent = (rec) => seenEvents.push(rec);
  s.client.onAddonPanelEvent({ id, panelId: 'monitor', event: 'custom.ping', payload: { ok: true } });
  s.client.onAddonSlotEvent({ id, slotId: 'top-pill', event: 'custom.click', payload: { n: 2 } });
  assert.equal(seenEvents.length, 2);
  assert.equal(seenEvents[0].source, 'panel');
  assert.equal(seenEvents[1].source, 'slot');
});

test('Measurement settings take only an action from the page and start in a visible terminal once confirmed', async (t) => {
  const s = await open(t), page = s.page();
  const send = (action) => page.tell({ type: 'measure', action, provider: 'forged', providers: ['forged'], keep: 90, args: ['--allow-unreviewed'] });
  const calls = [], status = { state: 'off', providers: ['codex', 'forged'], tasks: 0, can_keep: true, stored: { days: 2, bytes: 10, oldest: null }, private: 'not forwarded' };
  s.client.cliJson = async (args) => {
    calls.push(args);
    return { ok: true, data: status, out: {} };
  };
  s.vscode.workspace.isTrusted = false;
  await send('status');
  await send('start');
  assert.equal(calls.length, 0);
  s.vscode.workspace.isTrusted = true;
  await send('forged');
  assert.equal(calls.length, 0);
  await send('status');
  assert.deepEqual(calls, [['measure', 'status']]);
  const told = page.last('measureStatus').status;
  assert.equal(told.private, undefined);
  assert.deepEqual(told.providers, ['codex']);
  assert.deepEqual([told.tasks, told.calls], [0, null], 'a number that was not given stays unknown');
  await send('delete');
  assert.equal(calls.length, 1);
  s.answers.push('Delete kept measurements');
  await send('delete');
  assert.deepEqual(calls.at(-1), ['measure', 'delete']);

  // Codex without its transcript cannot be measured, and a dismissed question starts nothing.
  const pick = (...labels) => (items) => items.filter((item) => labels.some((label) => item.label.startsWith(label)));
  s.answers.push(pick('Codex'), pick('Count'));
  await send('start');
  assert.match(s.shown.warnings.at(-1), /Codex.*transcript/);
  s.answers.push(pick('Codex', 'Grok'), pick('Read', 'Count'), (items) => items[2], undefined);
  await send('start');
  assert.equal(s.terminals.length, 0);
  s.answers.push(pick('Codex', 'Grok'), pick('Read', 'Count'), (items) => items[2], 'Continue in terminal');
  await send('start');
  const { options } = s.vscode.window.activeTerminal;
  assert.equal(options.shellPath, cliFile);
  assert.equal(options.isTransient, true);
  assert.deepEqual(options.shellArgs, ['--project', s.root, 'measure', 'start', '--provider', 'codex', '--provider', 'grok', '--read-transcripts', '--count-starts', '--keep', '30']);
});

test('Settings lists this extension\u2019s settings and writes one where it already has a value', async (t) => {
  const s = await open(t);
  const page = s.page();
  await page.tell({ type: 'ready' });
  await page.tell({ type: 'vscodeSettings' });
  const row = (key) => page.last('vscodeSettings').settings.find((one) => one.key === key);
  assert.equal(page.last('vscodeSettings').settings.length, Object.keys(require('../package.json').contributes.configuration.properties).length);
  assert.equal(row('entomatica.cardTerminal.fontSize').name, 'Card Terminal: Font Size');
  assert.deepEqual(row('entomatica.card.click').choices.map(([value]) => value), ['session', 'card']);
  assert.doesNotMatch(page.last('vscodeSettings').settings.map((one) => one.about).join(' '), /[`*#]/);
  // One this extension does not have, and a value it does not take, change nothing.
  const kept = JSON.stringify(s.settings);
  await page.tell({ type: 'vscodeSetting', key: 'editor.fontSize', value: 20 });
  await page.tell({ type: 'vscodeSetting', key: 'entomatica.card.click', value: 'both' });
  assert.equal(JSON.stringify(s.settings), kept);
});

test('a look that could not be written is said, and the next one is saved', async (t) => {
  const s = await open(t, true, { command: '0.26.0' });
  const page = s.page();
  await page.tell({ type: 'ready' });
  // The folder for the file on its way to the command cannot be made: a file has its name.
  const folder = s.context.globalStorageUri.fsPath;
  fs.rmSync(folder, { recursive: true, force: true });
  fs.writeFileSync(folder, '');
  await page.tell({ type: 'look', look: { theme: 'dark' } });
  assert.equal(s.shown.errors.length, 1);
  assert.match(s.shown.errors[0], /the look was not saved/);
  fs.rmSync(folder);
  await page.tell({ type: 'look', look: { theme: 'light' } });
  assert.deepEqual(s.fake.kept.look, { theme: 'light' });
  assert.equal(s.shown.errors.length, 1);
});

test('a line that could not be handed to the command goes back to its box', async (t) => {
  const s = await open(t, true, { command: '0.26.0' });
  const page = s.page();
  await page.tell({ type: 'ready' });
  await page.tell({ type: 'add', title: 'First card', provider: 'claude', place: 'held', prompt: 'One' });
  Object.assign(s.fake.board.tasks[0], { state: 'running', group: 'running', held: true, attempt: 1 });
  await page.tell({ type: 'refresh' });
  // The folder for the file on its way to the command cannot be made: a file has its name.
  const folder = s.context.globalStorageUri.fsPath;
  fs.rmSync(folder, { recursive: true, force: true });
  fs.writeFileSync(folder, '');
  await page.tell({ type: 'typeIn', id: 1, ask: 7, text: 'Go on' });
  assert.deepEqual(page.last('typed'), { type: 'typed', id: 1, ask: 7, ok: false });
  assert.match(s.shown.errors.join('\n'), /nothing was typed into #1 First card/);
});

test('search opens the card picked, and the error log is shown oldest first', async (t) => {
  const s = await open(t, true, { command: '0.4.0' });
  await s.say({ type: 'add', title: 'Navigation' });
  s.fake.answers.search = [{ id: 1, title: 'Navigation', state: 'queued', updated: 1, match: 'Review the navigation' }];
  s.answers.push('  review   navigation ', (items) => items[0]);
  await s.client.searchTasks();
  assert.deepEqual(s.fake.sent('search'), [['search', 'review', 'navigation', '--n', '50', '--json']]);
  assert.ok(s.executed.some(([name]) => name === 'entomatica.board.focus'));

  s.fake.answers.errors = [
    { at: 1, action: 'start', stage: '', task: 1, title: 'Navigation', provider: 'claude', account: '', model: 'opus', effort: '', permission: '', message: 'First' },
    { at: 2, action: 'finish', stage: 'running the checks', task: 1, title: 'Navigation', provider: '', account: '', model: '', effort: '', permission: '', message: 'Second\nline two' },
  ];
  await s.client.showErrors();
  const log = s.outputs[0];
  assert.equal(log.shown, true);
  const text = log.lines.join('\n');
  assert.ok(text.indexOf('First') < text.indexOf('Second'), 'newest last');
  assert.match(text, /Claude \u00b7 opus/);
  assert.match(text, /While running the checks/);
});

test('with 0.5.0 a handoff doc fills the form, Archive asks first, and a done task goes in only as its title and a command', async (t) => {
  const s = await open(t, true, { command: '0.5.0' });
  const page = s.page();
  await page.tell({ type: 'ready' });
  await page.tell({ type: 'add', title: 'Old work' });
  Object.assign(s.fake.board.tasks[0], { state: 'done', group: 'done', attempt: 1 });
  await page.tell({ type: 'refresh' });
  const docs = [
    { name: '2026-12-18-engine.md', path: 'C:/p/docs/handoffs/2026-12-18-engine.md', day: '2026-12-18', title: 'Engine notes', section: '', task: 1, state: 'done', by: null },
    { name: '2026-12-17-old.md', path: 'C:/p/docs/handoffs/2026-12-17-old.md', day: '2026-12-17', title: 'Old notes', section: '', task: null, state: null, by: 1 },
  ];
  s.fake.answers.handoffs = docs.slice();
  const prompt = '<!-- handoff: C:/p/docs/handoffs/2026-12-18-engine.md -->\nCarry on with the engine.';
  s.fake.answers.show = { name: docs[0].name, title: 'Engine notes', section: '', prompt };
  const archive = (items) => ({ item: items[1], button: items[1].buttons[0] });
  // No is no. Then a yes, and the list comes back without the doc that moved.
  s.answers.push(archive, undefined, archive, 'Archive', (items) => items[0]);
  await page.tell({ type: 'loadHandoff' });
  assert.match(s.shown.picks[0].items[0].detail, /started as #1 \(done\)/);
  assert.match(s.shown.picks[0].items[1].detail, /written by #1/);
  assert.equal(s.shown.asked.length, 2);
  assert.ok(s.shown.asked.every((asked) => asked.modal && /Archive 2026-12-17-old\.md\?/.test(asked.text)));
  assert.deepEqual(s.fake.sent('handoffs'), [
    ['handoffs', '--json'], ['handoffs', '--json'],
    ['handoffs', 'archive', '2026-12-17-old.md'],
    ['handoffs', '--json'], ['handoffs', '--show', '2026-12-18-engine.md', '--json'],
  ]);
  assert.equal(s.shown.picks[2].items.length, 1);
  assert.match(s.shown.info.join('\n'), /Moved docs\/handoffs\/2026-12-17-old\.md .* Nothing was committed\./);
  assert.deepEqual(page.last('insertPrompt'), { type: 'insertPrompt', prompt, title: 'Engine notes' }, 'the marker line stays');
  assert.deepEqual([...s.fake.sent('add').slice(1), ...s.fake.sent('start')], [], 'nothing is added or started');

  // Only the title and the exact command reach the page, never the record itself.
  s.fake.answers.reference = { source: 'entomatica', id: 1, title: 'Old work', prompt: 'OLD-PROMPT-TEXT', outcome: 'OLD-OUTCOME-TEXT', done: 5, provider: 'claude',
    files: [], stamp: '0123456789abcdef', command: 'entomatica reference 1 0123456789abcdef' };
  s.answers.push((items) => items[0]);
  await page.tell({ type: 'previousTask', requestId: 'r1' });
  assert.deepEqual(s.fake.sent('reference'), [['reference', '1']]);
  assert.deepEqual(page.last('previousTask'), { type: 'previousTask', requestId: 'r1', text: 'Previous task #1 "Old work": run  entomatica reference 1 0123456789abcdef  to read what it did.' });
  assert.equal(/OLD-(PROMPT|OUTCOME)-TEXT/.test(JSON.stringify(page.posted)), false);
  // A stamp it cannot read puts nothing in.
  s.fake.answers.reference = { ...s.fake.answers.reference, stamp: '--x' };
  s.answers.push((items) => items[0]);
  await page.tell({ type: 'previousTask', requestId: 'r2' });
  assert.equal(page.last('previousTask').text, '');
  assert.match(s.shown.errors.join('\n'), /without a stamp/);
});

test('Carry on starts an ended task in a new conversation as its form says, Write handoff asks its session, and 0.4.0 is told it needs 0.5.0', async (t) => {
  const accounts = [{ name: 'work', provider: 'claude', dir: '' }, { name: 'home', provider: 'claude', dir: '' }];
  const s = await open(t, true, { command: '0.26.0', accounts });
  s.config.entomatica['usage.refreshMinutes'] = 0;
  const page = s.page();
  await page.tell({ type: 'ready' });
  await page.tell({ type: 'add', title: 'Carry on' });
  await page.tell({ type: 'add', title: 'Never ran' });
  const task = s.fake.board.tasks[0];
  const form = { from: 'handoff', provider: 'claude', account: 'work', model: 'opus', effort: '', permission: '', place: 'terminal' };
  const carry = async (choice, said = {}) => {
    Object.assign(task, { prompt: 'Look around', provider: 'claude', account: 'work', model: 'opus', effort: '', permission: '', place: 'terminal', attempt: 1, state: 'review', group: 'review', session: 'old', ticket: false });
    await page.tell({ type: 'refresh' });
    await page.tell({ type: 'carryOn', id: 1, attempt: 1, state: 'review', choice: { ...form, ...choice }, ...said });
    return s.fake.sent('continue').pop();
  };

  // Left as it is, only the verb goes out: the command takes its handoff doc, or its last answer.
  assert.deepEqual(await carry({}), ['continue', '1']);
  assert.deepEqual(s.terminals[0].options.shellArgs.slice(-2), ['start', '1'], 'the form\u2019s button is the yes, so it starts');
  assert.match(s.shown.info.pop(), /#1 Carry on carries on, in a new conversation\.$/);
  // Only what was changed is said.
  assert.deepEqual(await carry({ from: 'answer', account: 'home' }), ['continue', '1', '--no-handoff', '--account', 'home']);
  assert.match(s.shown.info.pop(), /carries on with home, in a new conversation/);
  assert.equal(s.fake.kept.prefs['ui.account.claude'], undefined, 'an account chosen for one task is not New task\u2019s next pick');
  const first = await carry({ from: 'prompt', model: '', place: 'held' });
  assert.deepEqual([first.slice(0, 7), first[7]], [['continue', '1', '--no-handoff', '--model', '', '--place', 'held'], '--prompt-file']);
  assert.deepEqual(s.fake.carried, ['Look around']);
  assert.equal(fs.existsSync(first[8]), false, 'the file lives only as long as the command that reads it');
  // Another agent takes nothing over from this one, so each setting is said.
  assert.deepEqual(await carry({ from: 'answer', provider: 'codex', account: '', model: 'gpt', effort: 'high' }),
    ['continue', '1', '--no-handoff', '--provider', 'codex', '--account', '', '--model', 'gpt', '--effort', 'high', '--permission', '']);
  assert.match(s.shown.info.pop(), /carries on with Codex, in a new conversation/);
  assert.equal(s.terminals.length, 4);

  // It changed while the form was open, or has never run: nothing goes out.
  const before = s.fake.sent('continue').length;
  await carry({}, { attempt: 2 });
  await carry({}, { state: 'running' });
  assert.equal(s.shown.warnings.filter((text) => /changed while you chose/.test(text)).length, 2);
  await page.tell({ type: 'carryOn', id: 2, attempt: 0, state: 'queued', choice: form });
  assert.match(s.shown.info.pop(), /once it has run, and before it is done/);
  assert.equal(s.fake.sent('continue').length, before);
  // With every slot in use it is queued, and the person is told why it did not start.
  s.fake.board.limit = 1;
  Object.assign(s.fake.board.tasks[1], { state: 'running', group: 'running', provider: 'claude', attempt: 1 });
  await carry({});
  assert.match(s.shown.info.pop(), /It waits in Queued\. The one slot is in use\./);
  assert.equal(s.terminals.length, 4);

  Object.assign(task, { state: 'running', group: 'running' });
  await page.tell({ type: 'refresh' });
  await page.tell({ type: 'writeHandoff', id: 1 });
  assert.deepEqual(s.fake.sent('handoff'), [['handoff', '1']]);
  assert.match(s.shown.info.join('\n'), /Typed into #1/);

  // The address is the extension's own, and only for a provider that has one.
  for (const provider of ['claude', 'grok', 'javascript:alert(1)']) await page.tell({ type: 'accountSettings', provider });
  assert.deepEqual(s.opened, ['https://claude.ai/settings/usage']);
  // A triple click on a title with no session to show says so.
  Object.assign(s.fake.board.tasks[1], { state: 'queued', group: 'queued' });
  await page.tell({ type: 'refresh' });
  await page.tell({ type: 'show', id: 2 });
  assert.match(s.shown.info.join('\n'), /#2 Never ran has no session this window can show/);

  const old = await open(t, true, { command: '0.4.0' });
  const oldPage = old.page();
  await oldPage.tell({ type: 'ready' });
  await oldPage.tell({ type: 'add', title: 'Carry on' });
  for (const type of ['loadHandoff', 'writeHandoff', 'carryOn', 'previousTask']) await oldPage.tell({ type, id: 1, requestId: 'r' });
  assert.equal(old.shown.info.filter((text) => /needs the entomatica command 0\.5\.0 or later/.test(text)).length, 4);
  assert.deepEqual(['handoffs', 'handoff', 'continue', 'reference'].flatMap((verb) => old.fake.sent(verb)), []);
  assert.deepEqual(oldPage.last('previousTask'), { type: 'previousTask', requestId: 'r', text: '' });
});

test('a saved prompt is written from the words in the box and starts nothing; Save as prompt and Delete send their verbs, Delete only after a yes', async (t) => {
  const prompts = [
    { id: 'review', name: 'Review', description: 'Review a change', prompt: 'Review {{subject}}', enabled: true, context: 'tasks' },
    { id: 'old', name: 'Old', prompt: 'Old {{subject}}', enabled: false, context: 'none' },
  ];
  const s = await open(t, true, { command: '0.5.0', answers: { prompts } });
  const page = s.page();
  s.fake.answers.built = { id: 'review', name: 'Review', instruction: 'Review', intro: '', text: 'Review the parser\n\nRelated: #3',
    parts: [{ label: 'Task #3 Parser', text: 'x', guess: 'related' }, { label: 'Your words', text: 'the parser' }] };
  // The feed's hello read them before the page asked; the page is told them when it opens.
  await page.tell({ type: 'ready' });
  assert.deepEqual(page.last('prompts').prompts.map((p) => [p.id, p.enabled]), [['review', true], ['old', false]]);
  assert.ok(page.last('models'), 'the models are read too');

  await page.tell({ type: 'promptBuild', prompt: 'review', requestId: 'b1', subject: '  the parser ' });
  assert.deepEqual(s.fake.sent('prompts').filter((args) => args[1] === 'build').map((args) => args.slice(0, 4)), [['prompts', 'build', 'review', '--subject-file']]);
  assert.deepEqual(s.fake.subjects, ['the parser']);
  assert.deepEqual(page.last('promptBuilt'), { type: 'promptBuilt', requestId: 'b1', text: 'Review the parser\n\nRelated: #3', id: 'review', name: 'Review',
    parts: [{ label: 'Task #3 Parser', guess: 'related' }, { label: 'Your words', guess: '' }] });
  // An empty box asks for the subject first, titled with the prompt's name. A cancel builds nothing.
  s.answers.push(undefined);
  await page.tell({ type: 'promptBuild', prompt: 'review', requestId: 'b2', subject: '' });
  assert.equal(s.shown.inputs[0].title, 'Review');
  assert.deepEqual(page.last('promptBuilt'), { type: 'promptBuilt', requestId: 'b2', text: '' });
  // One switched off, or not saved, is not built.
  await page.tell({ type: 'promptBuild', prompt: 'old', requestId: 'b3', subject: 'x' });
  await page.tell({ type: 'promptBuild', prompt: '--json', requestId: 'b4', subject: 'x' });
  assert.equal(s.fake.subjects.length, 1);
  assert.deepEqual([...s.fake.sent('add'), ...s.fake.sent('start'), ...s.fake.sent('send')], [], 'nothing is added, started or sent');
  assert.equal(s.terminals.length, 0);

  // Save as prompt: an empty box is refused in words; then a name and what else goes in it.
  await page.tell({ type: 'promptSave', text: '   ' });
  assert.match(s.shown.info.join('\n'), /write the prompt in the New task box first/);
  s.answers.push('Explain', (items) => items.find((item) => item.value === 'workspace'));
  await page.tell({ type: 'promptSave', text: 'Explain {{subject}} simply' });
  assert.match(s.shown.inputs[1].prompt, /\{\{subject\}\}/);
  assert.deepEqual(s.fake.sent('prompts').filter((args) => args[1] === 'save').map((args) => args.filter((_, i) => args[i - 1] !== '--prompt-file')),
    [['prompts', 'save', '--name', 'Explain', '--prompt-file', '--context', 'workspace']]);
  assert.deepEqual(s.fake.saved, ['Explain {{subject}} simply']);
  assert.ok(page.last('prompts').prompts.some((p) => p.id === 'explain'), 'the list is read again and sent');

  // Manage: a pick switches one; Delete asks first, and a No deletes nothing.
  const trash = (id) => (items) => ({ item: items.find((item) => item.id === id), button: items[0].buttons[0] });
  s.answers.push((items) => items.find((item) => item.id === 'old'), trash('review'), undefined, trash('review'), 'Delete', undefined);
  await page.tell({ type: 'promptManage' });
  assert.equal(s.shown.asked.filter((asked) => asked.modal && /Delete the saved prompt Review\?/.test(asked.text)).length, 2);
  assert.deepEqual(s.fake.sent('prompts').filter((args) => args[1] === 'save' && args.includes('--id')), [['prompts', 'save', '--id', 'old', '--on']]);
  assert.deepEqual(s.fake.sent('prompts').filter((args) => args[1] === 'delete'), [['prompts', 'delete', 'review']]);
  assert.deepEqual(page.last('prompts').prompts.map((p) => [p.id, p.enabled]), [['old', true], ['explain', true]]);
});

test('a form that shows a provider has its models listed once, with no question, and Refresh always asks', async (t) => {
  const models = { providers: [
    { provider: 'claude', at: 1766100000, account: '', models: [], ultracode: true, choices: [{ value: 'opus', id: 'claude-opus-5-5', label: 'Opus', efforts: ['high', 'max'], ultracode: true, default: true, hidden: false }] },
    { provider: 'codex', at: 0, account: '', models: [], ultracode: false, choices: [] },
  ] };
  const s = await open(t, true, { command: '0.5.0', answers: { models } });
  const page = s.page();
  await page.tell({ type: 'ready' });
  const reads = () => s.fake.sent('models').filter((args) => args[1] === '--json').length;
  const before = reads();
  assert.deepEqual(page.last('models').providers.codex, { at: 0, choices: [] });
  assert.equal(page.last('models').providers.claude.choices[0].id, 'claude-opus-5-5');
  assert.deepEqual([page.last('models').providers.claude.ultracode, page.last('models').providers.claude.choices[0].ultracode], [true, true]);

  const syncs = () => s.fake.sent('models').filter((args) => args[1] === 'sync');
  const now = Math.floor(Date.now() / 1000);
  // A list a few minutes old is used as it is.
  s.fake.answers.models.providers[0].at = now - 300;
  await page.tell({ type: 'modelsWanted', provider: 'claude' });
  assert.deepEqual(syncs(), [], 'a fresh list asks nobody');

  s.fake.answers.synced = 'codex: 2 models listed\n';
  s.fake.answers.models.providers[1] = { provider: 'codex', at: 0, account: '', models: [], choices: [], efforts: ['low', 'ultra'], effort_names: { ultra: 'Ultra' }, panel_takes_permission: true,
    permissions: [{ value: 'auto', label: 'Approve for me', about: 'Codex reviews' }, { value: 'made-up', label: 'No such word' }] };
  // Two views show it at once: it is asked once, and the pages are told while it runs.
  await Promise.all([page.tell({ type: 'modelsWanted', provider: 'codex' }), page.tell({ type: 'modelsWanted', provider: 'codex' })]);
  assert.deepEqual(syncs(), [['models', 'sync', '--provider', 'codex']]);
  assert.ok(page.posted.some((m) => m.type === 'models' && (m.asking || []).includes('codex')), 'the form can say it is being asked');
  assert.equal(page.last('models').asking, undefined);
  assert.ok(reads() > before, 'the list is read again');
  assert.equal(s.shown.asked.length, 0, 'no question is asked');
  // What the provider calls its own settings reaches the page. A word the board has not is left out.
  const codex = page.last('models').providers.codex;
  assert.deepEqual(codex.permissions, [{ value: 'auto', label: 'Approve for me', about: 'Codex reviews' }]);
  assert.deepEqual([codex.efforts, codex.effortNames, codex.panelPermission], [['low', 'ultra'], { ultra: 'Ultra' }, true]);

  // Refresh asks whatever the age of the list.
  await page.tell({ type: 'modelsSync', provider: 'claude' });
  assert.deepEqual(syncs()[1], ['models', 'sync', '--provider', 'claude']);
  // A provider the board does not know is never asked about.
  await page.tell({ type: 'modelsSync', provider: 'claude --help' });
  await page.tell({ type: 'modelsWanted', provider: 'claude --help' });
  assert.equal(syncs().length, 2);
  // Refresh all asks each one, in turn.
  await page.tell({ type: 'modelsSync', provider: 'all' });
  assert.deepEqual(syncs().slice(2).map((args) => args[3]), ['claude', 'codex', 'grok', 'antigravity']);
  assert.equal(s.shown.asked.length, 0);
});

test('with 0.6.0 the sign-ins and their limits reach every page, and Refresh asks their programs once', async (t) => {
  const s = await open(t, true, { command: '0.6.0' });
  // Asking by itself is off, so that only Refresh asks, and the first-time message never shows.
  s.config.entomatica['usage.refreshMinutes'] = 0;
  const page = s.page();
  await page.tell({ type: 'ready' });
  const usage = [
    { provider: 'claude', dir: '', accounts: [], default: true, signed_in: true, email: 'you@example.com', plan: 'max',
      windows: [{ minutes: 300, used: 12.5, resets: 4070908800 }, { minutes: 10080, used: 64 }, { minutes: 10080, used: 30, of: 'Fable' }], at: 1766200000, asked: 1766200000 },
    { provider: 'codex', dir: '', accounts: [], default: true, windows: [], at: 0, asked: 0 },
  ];
  const limits = [{ provider: 'claude', dir: 'C:/x/.claude-accounts/work', accounts: ['work'], default: false, text: 'Claude stopped at the weekly limit', at: 1766200000, task: 3, project: 'C:/x' }];
  s.fake.feeds[0].say({ type: 'limits', limits });
  s.fake.feeds[0].say({ type: 'usage', usage });
  await s.settle();
  assert.deepEqual(page.last('usage').usage, usage);
  assert.deepEqual(page.last('limits').limits, limits);
  // A page opened later is told them too.
  const later = s.page();
  await later.tell({ type: 'ready' });
  assert.deepEqual(later.last('usage').usage, usage);
  assert.deepEqual(later.last('limits').limits, limits);

  // Two Refreshes at once ask once, and every page is told while it runs.
  await Promise.all([page.tell({ type: 'accountSync' }), page.tell({ type: 'accountSync' })]);
  assert.deepEqual(s.fake.sent('account'), [['account', 'sync']]);
  assert.deepEqual(page.posted.filter((m) => m.type === 'usageBusy').map((m) => m.busy), [true, false]);
  assert.deepEqual(later.posted.filter((m) => m.type === 'usageBusy').map((m) => m.busy), [true, false]);
  // A provider the board does not know is never asked about.
  await page.tell({ type: 'accountSync', provider: 'claude --help' });
  assert.equal(s.fake.sent('account').length, 1);
  assert.equal(s.shown.info.length + s.shown.asked.length, 0, 'nothing was said or asked');

  // A manual full Refresh started during a narrower or --fresh sync is queued, not dropped,
  // and wakes the running feed once account sync finishes.
  const wakes = [];
  const origAsk = s.client.ask.bind(s.client);
  s.client.ask = (req) => { if (req?.type === 'wake') wakes.push(req); return origAsk(req); };
  const release = [];
  const prevRun = s.fake.run;
  s.fake.run = (argv, done) => {
    if (argv.includes('account') && argv.includes('sync')) { release.push(() => prevRun(argv, done)); return; }
    return prevRun(argv, done);
  };
  const first = s.client.syncSignIns({ provider: 'claude', account: 'work', fresh: 60, quiet: true });
  const manual = page.tell({ type: 'accountSync' });
  const dup = page.tell({ type: 'accountSync' });
  while (release.length < 1) await new Promise((done) => setTimeout(done, 5));
  release.shift()();
  while (release.length < 1) await new Promise((done) => setTimeout(done, 5));
  release.shift()();
  await Promise.all([first, manual, dup]);
  s.fake.run = prevRun;
  s.client.ask = origAsk;
  assert.deepEqual(s.fake.sent('account').slice(1), [
    ['account', 'sync', '--provider', 'claude', '--account', 'work', '--fresh', '60'],
    ['account', 'sync'],
  ]);
  assert.ok(wakes.length >= 2, 'each finished sync wakes the feed');

  // Becoming visible with stale readings triggers a quiet --fresh sync once allowed.
  s.config.entomatica['usage.refreshMinutes'] = 15;
  await s.context.globalState.update('usageReadingTold', true);
  s.client.feed.paced = true;
  const stale = Math.floor(Date.now() / 1000) - 1000;
  s.client.usage = [{ provider: 'claude', dir: '', asked: stale, at: stale, signed_in: true, windows: [] }];
  s.client.seen();
  await s.settle();
  assert.deepEqual(s.fake.sent('account').slice(3), [['account', 'sync', '--fresh', '840']]);
});

test('usage refresh distinguishes own, named and provider-wide requests, including queued ones', async (t) => {
  const s = await open(t, true, { command: '0.16.0' });
  const provider = 'codex', type = 'accountSync';
  const page = s.page();
  await page.tell({ type: 'ready' });
  await page.tell({ type, provider, account: '' });
  await page.tell({ type, provider, account: 'work' });
  await page.tell({ type, provider });
  await page.tell({ type, provider, account: null });
  await page.tell({ type, account: '' });
  const args = ['account', 'sync', '--provider', provider];
  assert.deepEqual(s.fake.sent('account'), [[...args, '--account', ''], [...args, '--account', 'work'], args]);

  const first = s.client.syncSignIns({ provider, account: '' });
  await s.client.syncSignIns({ provider, account: 'work' });
  await first;
  assert.deepEqual(s.fake.sent('account').slice(3), [[...args, '--account', ''], [...args, '--account', 'work']]);

  s.config.entomatica['usage.refreshMinutes'] = 15;
  await s.context.globalState.update('usageReadingTold', true);
  const read = (before, after) => s.client.readAtRuns({ tasks: before }, { tasks: after });
  const running = { id: 1, provider, state: 'running' };
  const previous = { id: 2, provider, account: 'studio', state: 'running' };
  read([{ ...running, state: 'queued' }, previous], [running, { ...previous, state: 'queued', account: 'other' }]);
  for (let i = 0; i < 20 && s.client.syncing; i++) await s.settle();
  assert.equal(s.client.syncing, false);
  assert.deepEqual(s.fake.sent('account').slice(5), [
    [...args, '--account', '', '--fresh', '60'],
    [...args, '--account', 'studio', '--fresh', '60'],
  ]);
});

test('a disposed usage reader starts no more work even when its last sync finishes', async (t) => {
  const s = await open(t, true, { command: '0.16.0' });
  const pending = s.client.syncSignIns({ provider: 'codex', account: '' });
  await s.client.syncSignIns({ provider: 'claude' });
  s.client.dispose();
  await pending;
  assert.deepEqual(s.fake.sent('account'), [['account', 'sync', '--provider', 'codex', '--account', '']]);
  assert.equal(s.client.syncQueue.length, 0);
  assert.equal(s.client.syncing, false);
});

test('with 0.6.0 a live stop at a usage limit asks once, and Move ends the session, carries the task on and starts it', async (t) => {
  const s = await open(t, true, { command: '0.6.0' });
  s.config.entomatica['usage.refreshMinutes'] = 0;
  const until = async (test) => {
    for (let i = 0; i < 400 && !test(); i += 1) await new Promise((done) => setTimeout(done, 5));
  };
  const boardNow = () => s.fake.feeds[0].say({ type: 'board', trusted: true, board: JSON.parse(JSON.stringify(s.fake.board)) });
  await s.say({ type: 'add', title: 'Fix the nav' });
  Object.assign(s.fake.board.tasks[0], { state: 'running', group: 'running', provider: 'claude', account: '', held: true, place: 'terminal', attempt: 1, flag: 'limited' });
  s.fake.answers.next = { task: 1, provider: 'claude', from: '', next: { account: 'work', called: 'work (work@example.com)' }, passed: [] };
  boardNow();
  await s.settle();

  // The setting is off, so the person is asked, once, with where it would go.
  s.answers.push('Move to work (work@example.com)');
  const stop = { id: 10, task: 1, at: Math.floor(Date.now() / 1000), kind: 'hook', data: JSON.stringify({ event: 'StopFailure', limit: true }) };
  s.fake.feeds[0].say({ type: 'events', events: [stop] });
  await until(() => s.fake.sent('stop').length);
  assert.equal(s.shown.asked.length, 1);
  assert.match(s.shown.asked[0].text, /#1 Fix the nav stopped at a usage limit on Claude.s own sign-in\./);
  assert.deepEqual(s.shown.asked[0].buttons, ['Move to work (work@example.com)', 'Open']);
  // Move ended its held session, and nothing carries on while that session still runs.
  assert.deepEqual(s.fake.sent('stop'), [['stop', '1']]);
  assert.deepEqual(s.fake.sent('continue'), [['continue', '1', '--next', '--check']]);

  // The board shows the session ended: the task is queued on the next sign-in and started as Start does.
  Object.assign(s.fake.board.tasks[0], { state: 'failed', group: 'needs-input', held: false });
  boardNow();
  await until(() => s.terminals.length && s.fake.kept.prefs['ui.account.claude']);
  assert.deepEqual(s.fake.sent('continue'), [['continue', '1', '--next', '--check'], ['continue', '1', '--next']]);
  assert.equal(s.terminals.length, 1);
  assert.deepEqual(s.terminals[0].options.shellArgs.slice(-2), ['start', '1']);
  assert.ok(s.shown.info.some((text) => /#1 Fix the nav carries on with work \(work@example\.com\), in a new conversation\./.test(text)));
  assert.equal(s.fake.kept.prefs['ui.account.claude'], '"work"', 'New task picks that sign-in next time');

  // The same stop for the same attempt again does nothing.
  s.fake.feeds[0].say({ type: 'events', events: [{ ...stop, id: 11 }] });
  await new Promise((done) => setTimeout(done, 100));
  assert.equal(s.fake.sent('continue').length, 2);
  assert.equal(s.shown.asked.length, 1);
});

test('Carry on ends a running session only after a yes and goes on once it has ended; at a usage limit it takes the account the command picks', async (t) => {
  const accounts = [{ name: 'work', provider: 'claude', dir: 'C:/x/.claude-work' }, { name: 'home', provider: 'claude', dir: 'C:/x/.claude-home' }];
  const s = await open(t, true, { command: '0.26.0', accounts });
  s.config.entomatica['usage.refreshMinutes'] = 0;
  const until = async (test) => {
    for (let i = 0; i < 400 && !test(); i += 1) await new Promise((done) => setTimeout(done, 5));
  };
  const boardNow = () => s.fake.feeds[0].say({ type: 'board', trusted: true, board: JSON.parse(JSON.stringify(s.fake.board)) });
  const page = s.page();
  await page.tell({ type: 'ready' });
  for (const title of ['Running', 'At its limit']) await page.tell({ type: 'add', title });
  const [running, limited] = s.fake.board.tasks;
  Object.assign(running, { provider: 'claude', account: '', attempt: 1, state: 'running', group: 'running', held: true });
  Object.assign(limited, { provider: 'claude', account: '', attempt: 1, state: 'review', group: 'review', flag: 'limited' });
  await page.tell({ type: 'refresh' });
  const form = { from: 'answer', provider: 'claude', account: 'home', model: '', effort: '', permission: '', place: 'terminal' };

  // A No ends nothing.
  await page.tell({ type: 'carryOn', id: 1, attempt: 1, state: 'running', choice: form });
  assert.equal(s.shown.asked[0].modal, true);
  assert.equal(s.shown.asked[0].text, 'Carry #1 Running on in a new conversation on home?');
  assert.match(s.shown.asked[0].detail, /^Its session is ended first\. The new conversation starts from its last answer\.$/);
  assert.deepEqual([...s.fake.sent('stop'), ...s.fake.sent('continue')], []);
  // A yes ends its session, and only once the board shows it ended does the task go on and start.
  s.answers.push('End it and carry on');
  await page.tell({ type: 'carryOn', id: 1, attempt: 1, state: 'running', choice: form });
  assert.deepEqual(s.fake.sent('stop'), [['stop', '1']]);
  assert.deepEqual(s.fake.sent('continue'), [], 'nothing goes on while its session still runs');
  Object.assign(running, { state: 'failed', group: 'needs-input', held: false });
  boardNow();
  await until(() => s.terminals.length);
  assert.deepEqual(s.fake.sent('continue'), [['continue', '1', '--no-handoff', '--account', 'home']]);
  assert.deepEqual(s.terminals[0].options.shellArgs.slice(-2), ['start', '1']);
  assert.ok(s.shown.info.some((text) => /#1 Running carries on with home, in a new conversation\./.test(text)));

  // At a limit the form asks where the command would move it, which changes nothing.
  s.fake.answers.next = { task: 2, provider: 'claude', from: '', next: { account: 'work', called: 'work (work@example.com)' }, passed: [{ called: 'home', why: 'at its weekly limit' }], fallback: { model: 'haiku', from: 'opus', why: 'Haiku still has room' } };
  await page.tell({ type: 'carryOnNext', id: 2 });
  assert.deepEqual(page.last('carryOnNext'), { type: 'carryOnNext', id: 2, provider: 'claude', next: { account: 'work', called: 'work (work@example.com)' }, passed: [{ called: 'home', why: 'at its weekly limit' }], smaller: { model: 'haiku', why: 'Haiku still has room' } });
  // Left as suggested, --next goes out, so that the command keeps where the limit was met, and New
  // task starts there next.
  await page.tell({ type: 'carryOn', id: 2, attempt: 1, state: 'review', choice: { ...form, from: 'handoff', account: 'work', next: true } });
  assert.deepEqual(s.fake.sent('continue').pop(), ['continue', '2', '--next']);
  assert.ok(s.shown.info.some((text) => /#2 At its limit carries on with work \(work@example\.com\), in a new conversation\./.test(text)));
  await until(() => s.fake.kept.prefs['ui.account.claude']);
  assert.equal(s.fake.kept.prefs['ui.account.claude'], '"work"');
  // One that still runs, with the suggestion taken: the stop clears its flag, and it is carried on all the same.
  Object.assign(limited, { account: '', state: 'running', group: 'running', held: true, flag: 'limited' });
  await page.tell({ type: 'refresh' });
  const before = s.fake.sent('continue').filter((args) => !args.includes('--check')).length;
  const moves = () => s.fake.sent('continue').filter((args) => !args.includes('--check')).length - before;
  s.answers.push('End it and carry on');
  await page.tell({ type: 'carryOn', id: 2, attempt: limited.attempt, state: 'running', choice: { ...form, from: 'handoff', account: 'work', next: true } });
  limited.flag = '';
  boardNow();
  assert.equal(moves(), 0);
  Object.assign(limited, { state: 'review', group: 'review', held: false });
  boardNow();
  await until(() => moves());
  assert.equal(moves(), 1);
  // Nowhere to go any more: the person is told, and nothing goes out.
  Object.assign(limited, { state: 'review', group: 'review', flag: 'limited' });
  await page.tell({ type: 'refresh' });
  s.fake.answers.next.next = null;
  const sent = s.fake.sent('continue').filter((args) => !args.includes('--check')).length;
  await page.tell({ type: 'carryOn', id: 2, attempt: 1, state: 'review', choice: { ...form, next: true } });
  assert.match(s.shown.warnings.join('\n'), /no other Claude account can take #2 At its limit now/);
  assert.equal(s.fake.sent('continue').filter((args) => !args.includes('--check')).length, sent);
});

test('Delete says what a worktree task\u2019s folder and branch hold, and only its own button takes them too', async (t) => {
  const s = await open(t, true, { command: '0.26.0' });
  await s.say({ type: 'add', title: 'Own folder', worktree: true });
  await s.say({ type: 'add', title: 'Project folder' });
  Object.assign(s.fake.board.tasks[0], { state: 'review', group: 'review', attempt: 1 });
  await s.say({ type: 'refresh' });
  const verbs = () => s.fake.calls.filter(([verb]) => ['discard', 'delete'].includes(verb));
  const last = () => s.shown.asked[s.shown.asked.length - 1];
  const changes = (more) => { s.fake.answers.changes = { id: 1, isolated: true, onto: 'main', has_folder: true, has_branch: true, ahead: 0, loose: [], ...more }; };

  // Work that is nowhere else is named, and a No throws nothing away.
  changes({ ahead: 2, loose: [{ state: '??', path: 'notes.txt' }] });
  await s.say({ type: 'delete', id: 1 });
  assert.equal(last().modal, true);
  assert.deepEqual(last().buttons, ['Delete the task only', 'Throw its work away too']);
  assert.match(last().detail, /2 commits and 1 uncommitted file that main does not have will be lost for good/);
  assert.deepEqual(verbs(), []);
  s.answers.push('Delete the task only');
  await s.say({ type: 'delete', id: 1 });
  assert.deepEqual(verbs(), [['delete', '1']]);
  // The folder goes before the task, which `discard` needs.
  s.answers.push('Throw its work away too');
  await s.say({ type: 'delete', id: 1 });
  assert.deepEqual(verbs().slice(1), [['discard', '1', '--force'], ['delete', '1']]);
  // Nothing to lose: Git itself still refuses to lose work, since nothing overrides it.
  changes();
  s.answers.push('Delete with its folder and branch');
  await s.say({ type: 'delete', id: 1 });
  assert.match(last().detail, /main already has everything in them/);
  assert.deepEqual(verbs().slice(3), [['discard', '1'], ['delete', '1']]);
  // The folder could not go: its words are shown and the task stays.
  s.fake.refuse.set('discard', 'Git kept the folder of task #1');
  s.answers.push('Delete with its folder and branch');
  await s.say({ type: 'delete', id: 1 });
  assert.deepEqual(verbs().slice(5), [['discard', '1']]);
  assert.match(s.shown.errors.join('\n'), /Git kept the folder/);
  s.fake.refuse.delete('discard');
  // What they hold cannot be said: the project folder is on no branch, or the command could not read it.
  changes({ onto: null });
  await s.say({ type: 'delete', id: 1 });
  assert.deepEqual(last().buttons, ['Delete the task only']);
  s.fake.refuse.set('changes', 'not now');
  await s.say({ type: 'delete', id: 1 });
  assert.deepEqual(last().buttons, ['Delete']);
  assert.match(last().detail, /could not be read, so they are left as they are/);
  // A task in the project folder has neither.
  await s.say({ type: 'delete', id: 2 });
  assert.deepEqual(last().buttons, ['Delete']);
  assert.equal(last().detail, 'It is taken off the board with its history.');
  assert.equal(verbs().length, 6);
});

test('typing from an open card types a line with Enter or one key into a held running session, and nothing into a task that is not held', async (t) => {
  const s = await open(t);
  await s.say({ type: 'add', title: 'Kept running', provider: 'codex', place: 'held' });
  await s.say({ type: 'add', title: 'In this terminal', provider: 'codex' });
  Object.assign(s.fake.board.tasks[0], { state: 'running', group: 'running', held: true, attempt: 1 });
  Object.assign(s.fake.board.tasks[1], { state: 'running', group: 'running', held: false, attempt: 1 });
  await s.say({ type: 'refresh' });
  const page = s.page();

  await page.tell({ type: 'typeIn', id: 1, text: '--yes "it works"', ask: 1 });
  await page.tell({ type: 'typeIn', id: 1, key: 'esc' });
  await page.tell({ type: 'typeIn', id: 1, key: 'f12' }); // not a key the card offers
  const sent = s.fake.sent('type');
  assert.equal(sent.length, 2);
  assert.deepEqual([...sent[0].slice(0, 3), ...sent[0].slice(4)], ['type', '1', '--text-file', '--enter']);
  assert.deepEqual(sent[1], ['type', '1', '--key', 'esc']);
  assert.equal(s.fake.typed[0].text, '--yes "it works"');
  assert.equal(fs.existsSync(s.fake.typed[0].file), false, 'the line is kept nowhere once it went');
  assert.deepEqual(page.last('typed'), { type: 'typed', id: 1, ask: 1, ok: true });

  // A task in a terminal of its own is not held: nothing is typed, the person is told, and the line goes back.
  await page.tell({ type: 'typeIn', id: 2, text: 'hello', ask: 2 });
  assert.equal(s.fake.sent('type').length, 2);
  assert.match(s.shown.warnings.pop(), /#2 In this terminal has no live session to type into\./);
  assert.deepEqual(page.last('typed'), { type: 'typed', id: 2, ask: 2, ok: false });
});

test('with 0.7.0 a task added with an empty title box is sent as untitled, and an older command is sent the title as typed', async (t) => {
  const s = await open(t, true, { command: '0.7.0' });
  s.config.entomatica['usage.refreshMinutes'] = 0;
  const page = s.page();
  await page.tell({ type: 'add', title: 'Fix the build', untitled: true, provider: 'claude', prompt: 'Fix the build\nIt fails on Linux' });
  await page.tell({ type: 'add', title: 'Typed title', provider: 'claude', prompt: 'Something small' });
  s.client.command = '0.6.0';
  await page.tell({ type: 'add', title: 'Older', untitled: true, provider: 'claude', prompt: 'Older' });
  const added = s.fake.sent('add');
  // A prompt on two lines goes in a file; the title is the one the page made from its first line.
  assert.deepEqual([...added[0].slice(0, 5), ...added[0].slice(6)], ['add', '--provider', 'claude', '--untitled', '--prompt-file', 'Fix the build']);
  assert.deepEqual(added[1], ['add', '--provider', 'claude', '--prompt', 'Something small', 'Typed title']);
  assert.deepEqual(added[2], ['add', '--provider', 'claude', '--prompt', 'Older', 'Older']);
});

test('a file the command listed for a task opens in a diff, as it was at its base beside its folder, and a path it did not list opens nothing', async (t) => {
  const s = await open(t, true, { command: '0.4.0' });
  await s.say({ type: 'add', title: 'Rename the page', worktree: true });
  Object.assign(s.fake.board.tasks[0], { state: 'review', group: 'review' });
  await s.say({ type: 'refresh' });
  const folder = path.join(s.root, '.entomatica', 'worktrees', '1');
  fs.mkdirSync(path.join(folder, 'src'), { recursive: true });
  fs.writeFileSync(path.join(folder, 'src', 'a.rs'), 'fn new() {}\n');
  const page = s.page();
  const diffs = () => s.executed.filter(([name]) => name === 'vscode.diff');

  await page.tell({ type: 'reviewDiff', id: 1, path: 'src/a.rs' });
  assert.equal(diffs().length, 1);
  const [, left, right, title] = diffs()[0];
  assert.equal(title, '#1 src/a.rs (task \u2194 main)');
  assert.equal(right.fsPath, path.join(folder, 'src', 'a.rs'));
  // The left side is the file where its branch left main, read with git show and nothing else.
  assert.equal(left.scheme, 'entomatica-base');
  assert.equal(await s.contentProviders['entomatica-base'].provideTextDocumentContent(left), 'fn old() {}\n');
  assert.deepEqual(s.fake.sent('merge-base'), [['merge-base', 'main', 'entomatica/1']]);
  assert.deepEqual(s.fake.sent('show'), [['show', '0123456789abcdef0123456789abcdef01234567:src/a.rs']]);

  // A path the command did not list, or one that climbs out of the folder, opens nothing.
  await page.tell({ type: 'reviewDiff', id: 1, path: 'src/b.rs' });
  await page.tell({ type: 'reviewDiff', id: 1, path: '../outside.txt' });
  assert.equal(diffs().length, 1);
  assert.equal(s.fake.sent('show').length, 1);
});

test('with 0.8.0 an empty title box uses provider defaults and opens no Auto title terminal even if autoTitle is sent', async (t) => {
  const s = await open(t, true, { command: '0.8.0' });
  s.config.entomatica['usage.refreshMinutes'] = 0;
  const page = s.page();
  await page.tell({ type: 'add', title: 'Fix the build', untitled: true, autoTitle: true, provider: 'grok', prompt: 'Fix the build' });
  await page.tell({ type: 'add', title: 'Tidy the notes', untitled: true, autoTitle: false, provider: 'codex', prompt: 'Tidy the notes' });
  s.client.command = '0.7.0';
  await page.tell({ type: 'add', title: 'Older', untitled: true, autoTitle: true, provider: 'codex', prompt: 'Older' });
  assert.equal(s.fake.sent('add').length, 3);
  assert.equal(s.terminals.length, 0);
  assert.ok(s.fake.sent('add')[0].includes('--untitled'));
  assert.ok(s.fake.sent('add')[1].includes('--untitled'));
});

test('with 0.9.0 a task due for delivery is delivered once while it stays due, Controls sets the board\u2019s setting, and 0.8.0 does neither', async (t) => {
  const s = await open(t, true, { command: '0.9.0' });
  s.config.entomatica['usage.refreshMinutes'] = 0;
  const page = s.page();
  // A worktree task whose own setting differs from the board's (off) is given it right after the add.
  await page.tell({ type: 'add', title: 'Rename the page', prompt: 'Rename the page', worktree: true, deliver: 2 });
  assert.deepEqual(s.fake.sent('edit'), [['edit', '1', '--deliver', '2']]);

  // The board says it is due: delivered with --due, out of sight, and once while it stays due,
  // though the board is read again after it and on every refresh.
  Object.assign(s.fake.board.tasks[0], { state: 'review', group: 'review', deliver: 2, delivery_due: true });
  await s.say({ type: 'refresh' });
  await s.say({ type: 'refresh' });
  assert.deepEqual(s.fake.sent('deliver'), [['deliver', '1', '--due']]);
  assert.equal(s.terminals.length, 0);
  // Due again after it was not: asked again, once.
  s.fake.board.tasks[0].delivery_due = false;
  await s.say({ type: 'refresh' });
  s.fake.board.tasks[0].delivery_due = true;
  await s.say({ type: 'refresh' });
  await s.say({ type: 'refresh' });
  assert.deepEqual(s.fake.sent('deliver'), [['deliver', '1', '--due'], ['deliver', '1', '--due']]);

  // Controls' choice is the board's setting, including local/remote target.
  await page.tell({ type: 'deliverEvery', turns: 3 });
  await page.tell({ type: 'deliverTarget', target: 'both' });
  assert.deepEqual(s.fake.sent('deliver').slice(2), [['deliver', '--every', '3', '--all'], ['deliver', '--target', 'both']]);
  assert.ok(s.fake.sent('deliver').every((args) => !args.includes('--anyway')));

  // With 0.8.0 nothing is delivered, no setting is sent, and the editor says what it needs.
  s.client.command = '0.8.0';
  const sent = s.fake.calls.length;
  await page.tell({ type: 'add', title: 'Tidy the notes', prompt: 'Tidy the notes', worktree: true, deliver: 2 });
  Object.assign(s.fake.board.tasks[1], { state: 'review', group: 'review', deliver: 2, delivery_due: true });
  s.fake.board.tasks[0].delivery_due = false;
  await s.say({ type: 'refresh' });
  await page.tell({ type: 'deliverEvery', turns: 5 });
  await page.tell({ type: 'deliverNow', id: 2 });
  assert.deepEqual(s.fake.calls.slice(sent).map(([verb]) => verb), ['add']);
  assert.ok(s.shown.info.some((text) => /needs the entomatica command 0\.9\.0/.test(text)));
});

test('View transcript opens a read-only Markdown tab of a task\u2019s prompts, answers and timeline, read with show --json and nothing else', async (t) => {
  const s = await open(t, true, { command: '0.5.0' });
  await s.say({ type: 'add', title: 'Rename the page', prompt: 'Rename the page' });
  Object.assign(s.fake.board.tasks[0], { state: 'review', group: 'review', attempt: 2 });
  await s.say({ type: 'refresh' });
  s.fake.answers.task = {
    task: { id: 1, title: 'Rename the page', provider: 'claude', model: 'opus', state: 'review' },
    events: [],
    detail: {
      turns: [
        { id: 1, attempt: 1, at: 1766100000, prompt: 'Rename the page', reply: 'Renamed it.', replied: 1766100060 },
        { id: 2, attempt: 2, at: 1766100600, prompt: 'Use ```code``` too', reply: '', replied: 0 },
      ],
      timeline: [{ at: 1766100000, time: '10:00', text: 'Started on claude', n: 1 }, { at: 1766100600, time: '10:10', text: 'Turn ended', n: 2 }],
    },
  };
  const page = s.page();
  await s.settle();
  const before = s.fake.calls.length;
  await page.tell({ type: 'viewTranscript', id: 1 });
  // Only `show 1 --json` ran: nothing was started, resumed or asked of a provider.
  assert.deepEqual(s.fake.calls.slice(before), [['show', '1', '--json']]);
  assert.equal(s.terminals.length, 0);
  const opened = s.executed.filter(([name]) => name === 'vscode.open');
  assert.equal(opened.length, 1);
  const uri = opened[0][1];
  assert.equal(uri.scheme, 'entomatica-transcript');
  assert.match(uri.path, /\.md$/);
  const when = (seconds) => new Date(seconds * 1000).toLocaleString();
  const text = await s.contentProviders['entomatica-transcript'].provideTextDocumentContent(uri);
  assert.equal(text, [
    '# #1 Rename the page', '',
    'Claude \u00b7 opus \u00b7 review \u00b7 2 prompts', '',
    '_Read-only. Nothing was started or resumed to show it._', '',
    `## Prompt 1 \u00b7 ${when(1766100000)}`, '', '```text', 'Rename the page', '```', '',
    `### Answer \u00b7 ${when(1766100060)}`, '', 'Renamed it.', '',
    // A prompt with a run of backticks is fenced with a longer one.
    `## Prompt 2 \u00b7 ${when(1766100600)}`, '', '````text', 'Use ```code``` too', '````', '',
    '### Answer', '', '_No answer ended this turn._', '',
    '## Timeline', '', '- 10:00 Started on claude', '- 10:10 Turn ended (\u00d72)', '',
  ].join('\n'));
});

test('a newer sidebar installed beside this one reaches every page and Restart asks first, and a replaced command starts the feed again once', async (t) => {
  // This sidebar as VS Code installs it, a newer copy beside it, one VS Code marked for removal and
  // another extension whose id shares the same prefix.
  const extensions = fs.mkdtempSync(path.join(scratch, 'extensions-'));
  const copy = (name, version) => {
    fs.mkdirSync(path.join(extensions, name));
    fs.writeFileSync(path.join(extensions, name, 'package.json'), JSON.stringify({ name: 'entomatica', version }));
  };
  copy('r-spring.entomatica-0.6.3', '0.6.3');
  copy('r-spring.entomatica-0.6.4', '0.6.4');
  copy('r-spring.entomatica-0.6.9', '0.6.9');
  copy('r-spring.entomatica2-9.0.0', '9.0.0');
  fs.writeFileSync(path.join(extensions, '.obsolete'), JSON.stringify({ 'r-spring.entomatica-0.6.9': true }));
  const options = { command: '0.7.0', extensionFolder: path.join(extensions, 'r-spring.entomatica-0.6.3') };
  const s = await open(t, true, options);
  s.config.entomatica['usage.refreshMinutes'] = 0;
  let follows = 0;
  const follow = s.fake.follow;
  s.fake.follow = (args) => {
    follows += 1;
    return follow(args);
  };
  const page = s.page();
  await page.tell({ type: 'ready' });
  await new Promise((done) => setTimeout(done, 40));
  assert.equal(page.last('state').state.sidebar, '0.6.3');
  assert.equal(page.last('state').state.newer, '0.6.4');

  // Restart asks first, in a modal that says what happens. No answer restarts nothing, and nothing
  // ever reloads the window.
  const restarts = () => s.executed.filter(([name]) => /restartExtensionHost|reloadWindow/.test(name));
  await page.tell({ type: 'restartExtensions' });
  assert.equal(s.shown.asked.length, 1);
  assert.equal(s.shown.asked[0].modal, true);
  assert.match(s.shown.asked[0].detail, /Every extension in this window restarts/);
  assert.match(s.shown.asked[0].detail, /Terminals and the tasks running in them keep running/);
  assert.match(s.shown.asked[0].detail, /Claude\u2019s panel that is in the middle of a turn is interrupted/);
  assert.deepEqual(restarts(), []);
  s.answers.push('Restart extensions');
  await page.tell({ type: 'restartExtensions' });
  assert.deepEqual(restarts(), [['workbench.action.restartExtensionHost']]);

  // The command is replaced. An install takes the file away and writes it again, so the first look
  // that finds it changed only remembers it, and the feed that runs is left alone. A second look
  // that finds the same file, which answers --version, starts the feed again, once: the pages are
  // told the new version and the status bar says it. Nothing is asked.
  options.command = '0.8.0';
  fs.appendFileSync(cliFile, 'replaced');
  s.focus();
  await s.settle();
  assert.equal(follows, 0);
  s.focus();
  await s.settle();
  await s.settle();
  s.focus();
  await s.settle();
  assert.equal(follows, 1);
  assert.equal(s.fake.feeds.length, 1);
  assert.deepEqual(s.statusMessages, ['Entomatica: now using command 0.8.0']);
  assert.equal(page.last('state').state.command, '0.8.0');
  assert.equal(s.shown.asked.length, 2);
});

test('an order set on the page is kept by the board, survives a redraw and a reload, and a drag sends nothing but that pref', async (t) => {
  const order = require('../media/board/order.js');
  const s = await open(t);
  for (const title of ['One', 'Two', 'Three']) await s.say({ type: 'add', title, worktree: false, provider: '', place: 'terminal', prompt: '' });
  // The Queued lane as the page draws it: oldest first, each card with its attempt as the page reads it.
  const queued = () => s.fake.board.tasks.filter((x) => x.group === 'queued').map((x) => ({ n: x.id, attempt: x.attempt || 1 }));
  const drawn = (list) => order.arrange(queued(), list, true).map((c) => c.n);
  assert.deepEqual(drawn(undefined), [1, 2, 3]);

  // #3 is dragged above #1: the page sends the lane's new order as the pref ui.order, and nothing
  // else runs. No task is started, stopped, queued or moved to another lane.
  const page = s.page();
  await page.tell({ type: 'ready' });
  const before = s.fake.calls.length;
  const set = order.move(order.arrange(queued(), undefined, true), queued()[2], 1, false);
  await page.tell({ type: 'pref', key: 'ui.order', value: JSON.stringify({ queued: set }) });
  assert.deepEqual(s.fake.calls.slice(before).map(([verb, key]) => [verb, key]), [['pref', 'ui.order']]);
  assert.deepEqual(s.fake.board.tasks.map((x) => x.state), ['queued', 'queued', 'queued']);
  assert.equal(s.terminals.length, 0);

  // A reload: a page opened now is told the order the board keeps, and draws the lane the same way.
  const reloaded = s.page();
  await reloaded.tell({ type: 'ready' });
  const kept = order.take(JSON.parse(reloaded.last('prefs').prefs['ui.order']));
  assert.deepEqual(drawn(kept.queued), [3, 1, 2]);

  // A redraw after the board changed: a new card arrives last in Queued, and the placed ones keep
  // their places. A card that ran again since it was placed goes where an arrival goes.
  await s.say({ type: 'add', title: 'Four', worktree: false, provider: '', place: 'terminal', prompt: '' });
  assert.deepEqual(drawn(kept.queued), [3, 1, 2, 4]);
  s.fake.board.tasks[0].attempt = 2;
  assert.deepEqual(drawn(kept.queued), [3, 2, 1, 4]);
  // Where the newest lead, as in Done, a new card goes first and one older than every placed card
  // (past the most a list keeps) stays at the end.
  const card = (n) => ({ n, attempt: 1 });
  assert.deepEqual(order.arrange([card(9), card(8), card(7), card(6)], [[7, 1], [8, 1]], false).map((c) => c.n), [9, 7, 8, 6]);
  // What the board keeps is read with care: an unknown lane, a bad pair and a second copy are dropped.
  assert.deepEqual(order.take({ queued: [[1, 1], ['x', 1], [1, 2], [-3, 1]], sideways: [[1, 1]] }), { queued: [[1, 1]] });
});

test("a task added from one view makes the next view's form start on the same agent, sign-in and model, and an unsent draft still wins", async (t) => {
  const start = require('../media/board/form-start.js');
  const accounts = [{ name: 'work', provider: 'claude', dir: '' }, { name: 'home', provider: 'claude', dir: '' }];
  const s = await open(t, true, { command: '0.5.0', accounts });
  // One view adds a task as its form does: the add, then where the next task starts, as the pref
  // ui.new-task. The add itself runs only the command's add; the pref is the page's to send.
  const one = s.page();
  await one.tell({ type: 'ready' });
  const form = { provider: 'claude', account: 'work', model: 'opus', effort: 'high', permission: 'plan', ultracode: 'on', place: 'held', worktree: true, start: false };
  const before = s.fake.calls.length;
  await one.tell({ type: 'add', title: 'First', prompt: 'Look around', ...form });
  await one.tell({ type: 'pref', key: 'ui.new-task', value: JSON.stringify(start.of(form)) });
  assert.deepEqual(s.fake.calls.slice(before).map(([verb, key]) => [verb, key]), [['add', '--worktree'], ['pref', 'ui.new-task']]);
  assert.equal(s.terminals.length, 0, 'nothing is started');

  // Another view, or another window, opens: it is told the board's pref, and its empty form starts there.
  const two = s.page();
  await two.tell({ type: 'ready' });
  const kept = JSON.parse(two.last('prefs').prefs['ui.new-task']);
  assert.deepEqual(start.startsFrom(undefined, kept), form);
  assert.deepEqual(start.startsFrom({ provider: 'codex', title: '', prompt: '', own: false }, kept), form, 'a form left as the last add left it follows the board');

  // An unsent draft wins: one with words in it, or one you changed since its last add.
  assert.deepEqual(start.startsFrom({ provider: 'codex', model: 'gpt', prompt: 'Half written' }, kept),
    { provider: 'codex', account: '', model: 'gpt', effort: '', permission: '', ultracode: '', place: 'terminal', worktree: false, start: false });
  assert.equal(start.startsFrom({ provider: 'grok', own: true }, kept).provider, 'grok');
  // What the board keeps is read with care: nonsense is dropped.
  const read = start.take({ ...form, permission: 'sudo', account: 'a\nb', place: 'nowhere', provider: 'grok' });
  assert.deepEqual([read.permission, read.account, read.place], ['', '', 'terminal']);
  assert.equal(read.ultracode, '', 'Ultracode is Claude’s alone');
  assert.equal(start.take('nonsense'), null);

  // Each agent starts on what its own last task used, Bypass included. One with no task yet starts
  // on its most permissive permission.
  const last = { account: 'work', model: 'opus', effort: 'low', permission: 'bypass', ultracode: 'on', place: 'panel' };
  await one.tell({ type: 'pref', key: 'ui.last.claude', value: JSON.stringify(last) });
  const three = s.page();
  await three.tell({ type: 'ready' });
  const lastKept = JSON.parse(three.last('prefs').prefs['ui.last.claude']);
  assert.deepEqual(start.forProvider('claude', { last: lastKept, recent: kept }), last);
  assert.deepEqual(start.forProvider('codex', { recent: kept }), { account: '', model: '', effort: '', permission: 'bypass', ultracode: '', place: 'terminal' });
  // A setting fixed for an agent in Controls wins over its last task, for that agent alone. This
  // computer's own sign-in ('') is a choice too, and what cannot be used is left out.
  const defaults = { claude: { permission: 'plan', account: '', effort: 'no such effort', ultracode: 'off' } };
  assert.deepEqual(start.forProvider('claude', { defaults, last }), { ...last, permission: 'plan', account: '', ultracode: 'off' });
  assert.equal(start.forProvider('grok', { defaults }).permission, 'bypass');
  assert.equal(s.terminals.length, 0, 'nothing is started');
});

test('Resume queues a task again and starts it, Rename changes only its title, and Fix it leaves only what its failed checks said', async (t) => {
  const s = await open(t, true, { command: '0.4.0' });
  s.installed.add('anthropic.claude-code');
  s.config.claudeCode = { claudeProcessWrapper: wrapperFile };
  const page = s.page();
  await page.tell({ type: 'ready' });
  await page.tell({ type: 'add', title: 'In a terminal', provider: 'claude', place: 'terminal', prompt: 'Go' });
  await page.tell({ type: 'add', title: 'In the panel', provider: 'claude', place: 'panel', prompt: 'Go' });
  await page.tell({ type: 'add', title: 'No agent', provider: '', place: 'terminal', prompt: '' });
  for (const task of s.fake.board.tasks) Object.assign(task, { state: 'review', group: 'review', attempt: 1 });
  s.fake.board.tasks[1].session = 'session-7';
  await page.tell({ type: 'refresh' });
  // The feed has not caught up with the requeue: the task the window has is still in Review.
  const run = s.fake.run;
  s.fake.run = (argv, done) => {
    const [verb, ...rest] = argv[0] === '--project' ? argv.slice(2) : argv;
    if (verb !== 'requeue' || s.fake.refuse.has(verb)) return run(argv, done);
    s.fake.calls.push([verb, ...rest]);
    setImmediate(() => done(null, `#${rest[0]} moved to queued`, ''));
  };
  const asked = () => s.fake.calls.filter(([verb]) => ['requeue', 'start', 'edit', 'send'].includes(verb));

  // Resume: requeue, then the start path. A terminal task starts in a terminal of this window.
  await page.tell({ type: 'resume', id: 1 });
  assert.equal(s.client.task(1).state, 'review');
  assert.deepEqual(asked(), [['requeue', '1']]);
  assert.deepEqual(s.terminals.map((x) => x.options.shellArgs), [['--project', s.root, 'start', '1']]);
  // A panel task: start, then Claude's panel with its conversation.
  await page.tell({ type: 'resume', id: 2 });
  assert.deepEqual(asked().slice(1), [['requeue', '2'], ['start', '2']]);
  assert.deepEqual(s.executed.filter(([name]) => name === OPEN_PANEL), [[OPEN_PANEL, 'session-7']]);
  // Resuming a Done card also requeues and starts immediately; resuming a ticketed Claude card opens the panel without a second start.
  Object.assign(s.fake.board.tasks[1], { state: 'done', group: 'done', ticket: false });
  await page.tell({ type: 'refresh' });
  await page.tell({ type: 'resume', id: 2 });
  assert.deepEqual(asked().slice(3), [['requeue', '2'], ['start', '2']]);
  assert.equal(s.executed.filter(([name]) => name === OPEN_PANEL).length, 2);
  Object.assign(s.fake.board.tasks[1], { state: 'starting', group: 'running', ticket: true });
  await page.tell({ type: 'refresh' });
  await page.tell({ type: 'resume', id: 2 });
  assert.equal(asked().length, 5, 'ticketed card opens panel directly without requeue/start');
  assert.equal(s.executed.filter(([name]) => name === OPEN_PANEL).length, 3);
  // Nothing for a queued one or a running one; and no start when requeue fails.
  Object.assign(s.fake.board.tasks[1], { state: 'running', group: 'running', ticket: false });
  Object.assign(s.fake.board.tasks[0], { state: 'queued', group: 'queued' });
  await page.tell({ type: 'refresh' });
  for (const id of [1, 2]) await page.tell({ type: 'resume', id });
  assert.equal(asked().length, 5);
  Object.assign(s.fake.board.tasks[0], { state: 'review', group: 'review' });
  await page.tell({ type: 'refresh' });
  s.fake.refuse.set('requeue', 'Task #1 cannot be queued');
  await page.tell({ type: 'resume', id: 1 });
  s.fake.refuse.delete('requeue');
  assert.deepEqual(asked().slice(5), [['requeue', '1']]);
  assert.equal(s.terminals.length, 1);
  assert.equal(asked().filter(([verb]) => verb === 'start').length, 2);
  // One with no agent goes back to Queued too, and its start asks for the program.
  s.answers.push((items) => items[0]);
  await page.tell({ type: 'resume', id: 3 });
  assert.deepEqual(asked().slice(6), [['requeue', '3']]);
  assert.deepEqual(s.terminals[1].options.shellArgs.slice(2, 4), ['run', '3']);

  // Rename: the typed title, trimmed. Nothing when the box is cancelled, empty or unchanged, and
  // no box at all while a session runs.
  for (const typed of ['  A better name ', undefined, '   ', 'No agent']) {
    s.answers.push(typed);
    await page.tell({ type: 'rename', id: 3 });
  }
  assert.deepEqual(s.fake.sent('edit'), [['edit', '3', '--title', 'A better name']]);
  assert.equal(s.shown.inputs.length, 4);
  assert.equal(s.shown.inputs[0].value, 'No agent');
  await page.tell({ type: 'rename', id: 2 });
  assert.equal(s.shown.inputs.length, 4);

  // Fix it: only the failed commands, at most five, each with its exit code and the end of what it said.
  await page.tell({ type: 'detail', ids: [1, 3] });
  const ran = [
    { command: 'npm test', ok: false, code: 1, seconds: 3, tail: 'x'.repeat(1000) + 'y'.repeat(4000) },
    { command: 'cargo fmt --check', ok: true, code: 0, seconds: 1, tail: 'Passed and not sent' },
    { command: 'slow check', ok: false, code: null, seconds: 600, tail: '' },
    ...[3, 4, 5, 6].map((n) => ({ command: `check ${n}`, ok: false, code: n, seconds: 1, tail: `said ${n}` })),
  ];
  s.fake.feeds[0].say({ type: 'detail', id: 1, turns: [], checks: ran.map((r) => r.command), results: { passed: false, ran } });
  s.fake.feeds[0].say({ type: 'detail', id: 3, turns: [], checks: ['npm test'], results: { passed: true, ran: [{ command: 'npm test', ok: true, code: 0, seconds: 1, tail: '' }] } });
  await s.settle();
  await page.tell({ type: 'fixChecks', id: 1 });
  const left = s.fake.sent('send');
  assert.equal(left.length, 1);
  assert.deepEqual(left[0].slice(0, 2), ['send', '1']);
  assert.equal(left[0][2], '--text-file');
  const text = s.fake.messages[0];
  assert.match(text, /^The checks of this task failed the last time they ran\. Find the cause and fix it/);
  assert.deepEqual(text.split('\n').filter((line) => line.startsWith('$ ')), ['$ npm test', '$ slow check', '$ check 3', '$ check 4', '$ check 5']);
  assert.ok(text.includes('It ended with exit code 1.\n' + 'y'.repeat(4000)) && !text.includes('xy'), 'the tail is cut to its last 4,000 characters');
  assert.ok(text.includes('$ slow check\nIt was stopped before it finished.'));
  assert.ok(!text.includes('Passed and not sent') && !text.includes('check 6'));
  // Nothing when its kept results passed, or when there are none.
  await page.tell({ type: 'fixChecks', id: 3 });
  await page.tell({ type: 'fixChecks', id: 2 });
  assert.equal(s.fake.sent('send').length, 1);
});

test('Resume only queues a task that never ran or finds no slot, and at a usage limit it goes on now or after the reset, as the person says', async (t) => {
  const s = await open(t, true, { command: '0.16.0' });
  s.config.entomatica['usage.refreshMinutes'] = 0;
  await s.say({ type: 'add', title: 'Marked by mistake', provider: 'claude' });
  await s.say({ type: 'add', title: 'At its limit', provider: 'claude' });
  const [never, limited] = s.fake.board.tasks;
  const asked = () => s.fake.calls.filter(([verb]) => ['requeue', 'start', 'schedule'].includes(verb));
  Object.assign(never, { state: 'done', group: 'done' });
  await s.say({ type: 'refresh' });
  await s.say({ type: 'resume', id: 1 });
  assert.deepEqual(asked(), [['requeue', '1']]);
  assert.match(s.shown.info.pop(), /#1 Marked by mistake is in Queued\. It has not run yet\./);

  const stopped = async () => { Object.assign(limited, { state: 'review', group: 'review', attempt: 1, flag: 'limited' }); await s.say({ type: 'refresh' }); };
  await stopped();
  await s.say({ type: 'resume', id: 2 });
  assert.deepEqual(s.shown.asked[0].buttons, ['Resume now', 'Wait for the reset']);
  assert.match(s.shown.asked[0].detail, /opens it by itself once its sign-in’s limit resets, .* Nothing is sent to it then\.$/);
  assert.equal(asked().length, 1, 'neither: nothing is changed');
  s.answers.push('Wait for the reset');
  await s.say({ type: 'resume', id: 2 });
  assert.deepEqual(asked().slice(1), [['requeue', '2'], ['schedule', '2', '--after-reset']]);
  assert.equal(s.terminals.length, 0);
  await stopped();
  s.answers.push('Resume now');
  await s.say({ type: 'resume', id: 2 });
  assert.deepEqual(asked().slice(3), [['requeue', '2']]);
  assert.deepEqual(s.terminals[0].options.shellArgs.slice(-2), ['start', '2']);

  // Every slot in use: it waits in Queued, and the person is told why.
  s.fake.board.limit = 1;
  Object.assign(never, { state: 'running', group: 'running', attempt: 1 });
  Object.assign(limited, { state: 'review', group: 'review', flag: '' });
  await s.say({ type: 'refresh' });
  await s.say({ type: 'resume', id: 2 });
  assert.deepEqual(asked().slice(4), [['requeue', '2']]);
  assert.match(s.shown.info.pop(), /#2 At its limit is in Queued\. The one slot is in use\./);
  assert.equal(s.terminals.length, 1);
});

// A session goes on once a line reached it, and its board says so.
function goesOn(s) {
  const run = s.fake.run;
  s.fake.run = (argv, done) => {
    const at = argv.indexOf('type');
    if (at >= 0 && !s.fake.refuse.has('type')) s.fake.board.tasks.find((x) => x.id === Number(argv[at + 1])).attention = 'working';
    run(argv, done);
  };
}

test('Resume says “Resume.” to a session that waits at its prompt, wherever it runs, and neither queues nor starts it', async (t) => {
  const s = await open(t, true, { command: '0.29.0' });
  s.installed.add('anthropic.claude-code');
  s.config.claudeCode = { claudeProcessWrapper: wrapperFile };
  goesOn(s);
  await s.say({ type: 'add', title: 'In the panel', provider: 'claude', place: 'panel', prompt: 'Go' });
  await s.say({ type: 'add', title: 'Kept running', provider: 'grok', place: 'held', prompt: 'Go' });
  await s.say({ type: 'add', title: 'In a terminal', provider: 'claude', prompt: 'Go' });
  await s.say({ type: 'add', title: 'In another window', provider: 'claude', prompt: 'Go' });
  await s.say({ type: 'start', id: 3 });
  const [panel, held, own, elsewhere] = s.fake.board.tasks;
  const waits = async (task, more) => { Object.assign(task, { state: 'running', group: 'review', attention: 'idle', attempt: 1 }, more); await s.say({ type: 'refresh' }); };
  await waits(panel, { session: 'session-7' });
  await waits(held, { held: true });
  await waits(own);
  await waits(elsewhere);
  s.fake.calls.length = 0;
  const words = () => s.fake.typed.map((x) => x.text);

  // Claude's panel comes to the front, and the line goes through the board. Pressed twice, it goes once.
  await Promise.all([s.say({ type: 'resume', id: 1 }), s.say({ type: 'resume', id: 1 })]);
  assert.deepEqual(s.executed.filter(([name]) => name === OPEN_PANEL), [[OPEN_PANEL, 'session-7']]);
  assert.deepEqual(words(), ['Resume.']);
  assert.deepEqual(s.fake.sent('type').map((call) => [call[1], call[2], call[4]]), [['1', '--text-file', '--enter']]);
  // At work again, it is told nothing more.
  await s.say({ type: 'resume', id: 1 });
  assert.equal(words().length, 1);

  // A held session is shown in a terminal, and is typed into through the board too.
  await s.say({ type: 'resume', id: 2 });
  assert.deepEqual(s.terminals.at(-1).options.shellArgs.slice(-2), ['attach', '2']);
  assert.deepEqual(words(), ['Resume.', 'Resume.']);

  // A terminal of this window gets the words, then Enter. One of another window is left to the person.
  const line = [];
  s.terminals[0].sendText = (text, enter) => {
    line.push([text, enter]);
    if (enter) waits(own, { attention: 'working' });
  };
  await s.say({ type: 'resume', id: 3 });
  assert.deepEqual(line, [['Resume.', false], ['', true]]);
  await s.say({ type: 'resume', id: 4 });
  assert.match(s.shown.info.pop(), /#4 In another window runs in a terminal of another window\. Type there to go on\./);
  assert.equal(words().length, 2);

  // A conversation that takes no line, such as one opened before this version, is left in front to type in.
  await waits(panel);
  s.fake.refuse.set('type', 'it was opened by an older version');
  await s.say({ type: 'resume', id: 1 });
  assert.match(s.shown.warnings.pop(), /nothing was sent to #1 In the panel\. Type in its panel to go on\. .*it was opened by an older version/);
  s.fake.refuse.delete('type');

  // Under a Finish nothing is said.
  s.client.finishingIds.add(1);
  await s.say({ type: 'resume', id: 1 });
  assert.match(s.shown.info.pop(), /the Finish of #1 In the panel is under way, so nothing was resumed\./);
  assert.equal(words().length, 2);
  assert.deepEqual(s.fake.calls.filter(([verb]) => ['requeue', 'start'].includes(verb)), []);
});

test('Resume on a session that ended opens and focuses it again and says “Resume.” once it waits at its prompt (including Done), and nothing to one at work or in a new conversation', async (t) => {
  const s = await open(t, true, { command: '0.29.0' });
  s.installed.add('anthropic.claude-code');
  s.config.claudeCode = { claudeProcessWrapper: wrapperFile };
  goesOn(s);
  await s.say({ type: 'add', title: 'In the panel', provider: 'claude', place: 'panel', prompt: 'Go' });
  const [task] = s.fake.board.tasks;
  const wait = (ms) => new Promise((done) => setTimeout(done, ms));
  // Resumed from `state`, and open again as `back` says: how many lines it was sent.
  const resumed = async (state, back) => {
    Object.assign(task, { state, group: state, attempt: 1, attention: '', session: 'session-7', ticket: false });
    await s.say({ type: 'refresh' });
    const before = s.fake.typed.length;
    const opensBefore = s.executed.filter(([name]) => name === OPEN_PANEL).length;
    await s.say({ type: 'resume', id: 1 });
    await wait(100);
    assert.equal(s.fake.typed.length, before, 'nothing is sent before it says that it is open');
    Object.assign(task, { state: 'running', group: 'review', ticket: false, attempt: 2, ...back });
    await s.say({ type: 'refresh' });
    for (let i = 0; i < 100 && s.fake.typed.length === before && back.attention === 'idle' && !back.session; i += 1) await wait(20);
    await wait(200);
    assert.equal(s.client.goingOn.size, 0);
    const opensAfter = s.executed.filter(([name]) => name === OPEN_PANEL).length;
    if (back.attention === 'idle' && !back.session) {
      assert.ok(opensAfter >= opensBefore + 2, `expected panel open + focus before sending Resume. (before=${opensBefore}, after=${opensAfter})`);
    }
    return s.fake.typed.length - before;
  };
  assert.equal(await resumed('review', { attention: 'idle' }), 1);
  assert.equal(s.fake.typed[0].text, 'Resume.');
  assert.equal(await resumed('failed', { attention: 'idle' }), 1);
  assert.equal(await resumed('review', { attention: 'working' }), 0);
  assert.equal(await resumed('review', { attention: 'idle', session: 'session-8' }), 0);
  assert.equal(await resumed('done', { attention: 'idle' }), 1);
  assert.equal(s.fake.sent('requeue').length, 5);
});

test('with 0.14.0 Stop on a task in a terminal runs stop only after a yes, Rename on a running task runs edit --title and Mark done on a queued task runs done after a yes; 0.13.0 runs none of them', async (t) => {
  const tasks = async (command) => {
    const s = await open(t, true, { command });
    await s.say({ type: 'add', title: 'In a terminal', provider: 'claude', place: 'terminal', prompt: 'Go' });
    await s.say({ type: 'add', title: 'Not started', provider: 'codex', place: 'terminal', prompt: 'Later', worktree: true });
    Object.assign(s.fake.board.tasks[0], { state: 'running', group: 'running', attempt: 1, pid: 4242, attention: 'working' });
    s.fake.board.tasks[1].isolated = true;
    await s.say({ type: 'refresh' });
    return s;
  };
  const s = await tasks('0.14.0');

  // Stop: asked first, in words for a terminal. A no runs nothing; a yes runs the user's own stop,
  // and what the command answered is said.
  await s.say({ type: 'stop', id: 1 });
  assert.deepEqual(s.fake.sent('stop'), []);
  const question = s.shown.asked[0];
  assert.equal(question.modal, true);
  assert.equal(question.text, 'Stop task #1 In a terminal?');
  assert.deepEqual(question.buttons, ['Stop it']);
  assert.match(question.detail, /ends its program, and everything that program started, within a few seconds\. The task moves to Review\. Nothing is committed or merged/);
  s.answers.push('Stop it');
  await s.say({ type: 'stop', id: 1 });
  assert.deepEqual(s.fake.sent('stop'), [['stop', '1']]);
  assert.ok(s.shown.info.includes('Entomatica: #1 is stopping: the command that runs it in its terminal ends its program within a few seconds'));

  // Rename while it runs: the typed title and nothing else, and the box says a Claude conversation keeps its name.
  s.answers.push('  A running rename ');
  await s.say({ type: 'rename', id: 1 });
  assert.deepEqual(s.fake.sent('edit'), [['edit', '1', '--title', 'A running rename']]);
  assert.match(s.shown.inputs[0].prompt, /keeps the name it was started with/);

  // Mark done on a queued worktree task: asked first, naming its folder and branch and what deals with them.
  await s.say({ type: 'done', id: 2 });
  assert.deepEqual(s.fake.sent('done'), []);
  const asked = s.shown.asked[s.shown.asked.length - 1];
  assert.equal(asked.text, 'Mark task #2 Not started done?');
  assert.match(asked.detail, /\.entomatica\/worktrees\/2 and its branch entomatica\/2 stay as they are\. Finish\u2026 brings their work into the project; Delete\u2026 can remove them\./);
  s.answers.push('Mark done');
  await s.say({ type: 'done', id: 2 });
  assert.deepEqual(s.fake.sent('done'), [['done', '2']]);

  // 0.13.0: none of the three runs from those places, whatever is answered; each says what it needs.
  const old = await tasks('0.13.0');
  old.answers.push('Stop it', 'Old rename', 'Mark done');
  await old.say({ type: 'stop', id: 1 });
  await old.say({ type: 'rename', id: 1 });
  await old.say({ type: 'done', id: 2 });
  assert.deepEqual([old.fake.sent('stop'), old.fake.sent('edit'), old.fake.sent('done')], [[], [], []]);
  assert.equal(old.shown.inputs.length, 0);
  assert.equal(old.shown.info.filter((text) => /needs the entomatica command 0\.14\.0 or later/.test(text)).length, 2);
});

test('Refine draft runs refine in a terminal as picked, reads its result only after a 0, sends the answers in a second round and leaves no files; 0.11.1 runs nothing', async (t) => {
  const s = await open(t, true, { command: '0.12.0' });
  const page = s.page();
  await page.tell({ type: 'ready' });
  const folder = path.join(s.context.globalStorageUri.fsPath, 'refine');
  const round = (n) => {
    const args = s.terminals[n].options.shellArgs;
    const at = (flag) => (args.includes(flag) ? args[args.indexOf(flag) + 1] : undefined);
    return { args, draft: at('--draft-file'), answers: at('--answers-file'), result: at('--result-file') };
  };
  // The command in its terminal: it reads what it was given, may write its result, and ends.
  const command = (n, code, result) => {
    const r = round(n);
    const seen = { draft: fs.readFileSync(r.draft, 'utf8'), answers: r.answers ? JSON.parse(fs.readFileSync(r.answers, 'utf8')) : undefined };
    if (result) fs.writeFileSync(r.result, JSON.stringify(result));
    s.closeTerminal(s.terminals[n], code);
    return seen;
  };
  const proposals = () => page.posted.filter((m) => m.type === 'refined');

  // An empty draft: nothing runs.
  await page.tell({ type: 'refine', id: 'r0', draft: '  \n' });
  assert.equal(s.terminals.length, 0);
  assert.equal(page.last('refineFailed').why, 'Write a draft first.');

  // Refine draft: the command's default, so no provider. A result left in its file is not read
  // when the command ended with 1, and the round's files go.
  await page.tell({ type: 'refine', id: 'r1', draft: 'Rename the settings page' });
  let r = round(0);
  assert.deepEqual(r.args, ['--project', s.root, 'refine', '--draft-file', r.draft, '--result-file', r.result, '--pause']);
  assert.equal(path.dirname(path.dirname(r.draft)), folder);
  assert.deepEqual(page.last('refining'), { type: 'refining', id: 'r1', words: 'Claude, on its default sign-in, fable, max effort' });
  // One round at a time for each view.
  await page.tell({ type: 'refine', id: 'r1b', draft: 'Again' });
  assert.equal(s.terminals.length, 1);
  assert.match(page.last('refineFailed').why, /still running in its terminal/);
  assert.equal(command(0, 1, { kind: 'revision', revision: 'NOT READ', questions: [], assumptions: [], mode: 'draft' }).draft, 'Rename the settings page');
  assert.equal(proposals().length, 0);
  assert.deepEqual(page.last('refineFailed'), { type: 'refineFailed', id: 'r1', why: 'It ended with exit code 1.' });
  assert.deepEqual(fs.readdirSync(folder), []);

  // Whoever the button's arrow picked: Codex, a sign-in, a model and an effort, passed on as named,
  // with nothing asked in the editor.
  const pick = { provider: 'codex', account: 'work', model: 'gpt-6.2-sol', effort: 'high' };
  await page.tell({ type: 'refine', id: 'r2', draft: 'Rename it', pick });
  r = round(1);
  assert.deepEqual(r.args, ['--project', s.root, 'refine', '--draft-file', r.draft, '--result-file', r.result, '--provider', 'codex', '--account', 'work', '--model', 'gpt-6.2-sol', '--effort', 'high', '--pause']);
  assert.notEqual(r.result, round(0).result);
  assert.deepEqual(page.last('refining'), { type: 'refining', id: 'r2', words: 'Codex, on work, gpt-6.2-sol, high effort' });
  // Questions come back after a 0, to this view, with who was asked.
  const questions = [
    { question: 'Keep /settings working?', reason: 'Bookmarks link to it.', suggested: 'Yes, with a redirect.' },
    { question: 'Which tests?', reason: 'There are three test folders.', suggested: 'The nav tests.' },
  ];
  command(1, 0, { kind: 'questions', revision: '', questions, assumptions: [], mode: 'draft', receipt: path.join(s.root, 'receipt.json') });
  assert.deepEqual(page.last('refined'), { type: 'refined', id: 'r2', kind: 'questions', revision: '', questions, assumptions: [], mode: 'draft', pick });
  assert.deepEqual(fs.readdirSync(folder), []);

  // The second round: the same draft, the answers as given, whoever the first asked.
  const answers = [{ question: questions[0].question, answer: 'Yes, with a permanent redirect.' }, { question: questions[1].question, answer: '' }];
  await page.tell({ type: 'refine', id: 'r3', draft: 'Rename it', answers, pick });
  r = round(2);
  assert.deepEqual(r.args, ['--project', s.root, 'refine', '--draft-file', r.draft, '--answers-file', r.answers, '--result-file', r.result, '--provider', 'codex', '--account', 'work', '--model', 'gpt-6.2-sol', '--effort', 'high', '--pause']);
  const seen = command(2, 0, { kind: 'revision', revision: 'Rename the settings page to Preferences.', questions: [], assumptions: ['Only the nav links to it.'], mode: 'draft' });
  assert.deepEqual(seen, { draft: 'Rename it', answers });
  assert.deepEqual(page.last('refined'), { type: 'refined', id: 'r3', kind: 'revision', revision: 'Rename the settings page to Preferences.', questions: [], assumptions: ['Only the nav links to it.'], mode: 'draft', pick });
  assert.deepEqual(fs.readdirSync(folder), []);

  // A terminal closed before the command ended: no proposal.
  await page.tell({ type: 'refine', id: 'r4', draft: 'Rename it' });
  s.closeTerminal(s.terminals[3], undefined);
  assert.equal(proposals().length, 2);
  assert.equal(page.last('refineFailed').id, 'r4');
  assert.deepEqual(fs.readdirSync(folder), []);

  // With 0.11.1: no terminal, and the editor says what it needs.
  s.client.command = '0.11.1';
  await page.tell({ type: 'refine', id: 'r5', draft: 'Rename it', pick });
  assert.equal(s.terminals.length, 4);
  assert.ok(s.shown.info.some((text) => /Refine draft needs the entomatica command 0\.12\.0/.test(text)));
});

test('Attach sends back the paths of the files picked, and nothing when the dialog is closed', async (t) => {
  const s = await open(t, true, { command: '0.5.0' });
  const page = s.page();
  await page.tell({ type: 'ready' });
  const picked = [path.join(s.root, 'notes.md'), path.join(s.root, 'shots', 'one.png')];
  s.answers.push(picked.map((fsPath) => ({ fsPath })), undefined);
  await page.tell({ type: 'attach' });
  assert.ok(s.shown.dialogs[0].canSelectMany);
  assert.deepEqual(page.last('attached'), { type: 'attached', paths: picked });
  await page.tell({ type: 'attach' });
  assert.equal(page.posted.filter((m) => m.type === 'attached').length, 1);
});

// Dictate. A fixture recorder, Node writing loud audio until it is ended, stands in for the
// microphone, and a fake whisper-cli for the speech program: no microphone is opened and no speech
// program runs.
test('Dictate records only on a press and sends its words only to the box that asked', async (t) => {
  const s = await open(t);
  const { client, fake } = s;
  const fixture = path.join(scratch, 'fake-recorder.js');
  fs.writeFileSync(fixture, [
    'const chunk = Buffer.alloc(3200);',
    'for (let i = 0; i < 1600; i += 1) chunk.writeInt16LE(i % 20 < 10 ? 8000 : -8000, i * 2);',
    "process.stdout.on('error', () => process.exit(0));",
    'process.stdout.write(chunk);',
    'process.stdout.write(chunk);',
    'setInterval(() => process.stdout.write(chunk), 100);',
  ].join('\n'));
  client.speechRecorder = { file: process.execPath, args: [fixture] };
  // The recorder runs as a real child process, so that its end is seen. The speech program is a
  // stand-in that is started with the recorder and says what it was given on its input.
  const recorders = [];
  const heard = [];
  const engines = [];
  const follow = fake.follow;
  fake.follow = (args) => {
    if (args.includes('-m')) return engine(args);
    if (args[0] !== fixture) return follow(args);
    const child = realSpawn(process.execPath, args, { stdio: ['ignore', 'pipe', 'pipe'], windowsHide: true });
    recorders.push(child);
    return child;
  };
  // It writes its words to <-of>.txt, as the real ones do with -otxt, prints something else, and goes
  // on running after its report, as one that is letting go of the graphics card does.
  const engine = (args) => {
    const child = fakeChild();
    child.pid = 2 ** 30; // no such process: only this stand-in's kill is reached
    child.kill = () => {
      if (child.gone) return;
      child.gone = true;
      setImmediate(() => child.emit('close', null));
    };
    child.stdin.end = (wav) => {
      const text = args[args.indexOf('-of') + 1] + '.txt';
      heard.push({ text, wav: Buffer.from(wav) });
      fs.writeFileSync(text, '  Put the board\non the left.\n');
      child.stdout.emit('data', 'Not these words.\n');
      setImmediate(() => child.stderr.emit('data', 'whisper_print_timings:    total time =   900.00 ms\n'));
    };
    engines.push(child);
    assert.equal(args[args.indexOf('-f') + 1], '-', 'the audio is given on its input, not in a file');
    return child;
  };
  // Two copies of the board page, each with the listeners the editor gives it.
  const pageOf = () => {
    const posted = [], on = {};
    const webview = { cspSource: 'test:', asWebviewUri: (uri) => uri.fsPath, postMessage: (message) => void posted.push(message), onDidReceiveMessage: () => ({ dispose() {} }) };
    s.vscode.provider.resolveWebviewView({ webview, visible: true, onDidDispose: (listener) => (on.dispose = listener), onDidChangeVisibility: (listener) => (on.visibility = listener) });
    const tell = async (message) => {
      await s.settle();
      await client.handle(message, webview);
      await s.settle();
    };
    const words = () => posted.filter((m) => m.type === 'dictated');
    const recording = () => posted.filter((m) => m.type === 'dictating' && m.state === 'recording' && m.target === 'prompt').length;
    const lastState = () => posted.filter((m) => m.type === 'dictating').pop();
    return { webview, posted, on, tell, words, recording, lastState };
  };
  const until = async (what, check) => {
    for (let i = 0; i < 250 && !check(); i += 1) await new Promise((done) => setTimeout(done, 20));
    assert.ok(check(), what);
  };
  const wait = (ms) => new Promise((done) => setTimeout(done, ms));
  const audioFolder = path.join(s.context.globalStorageUri.fsPath, 'speech');
  const leftOver = () => (fs.existsSync(audioFolder) ? fs.readdirSync(audioFolder) : []);
  const ended = (child) => child.exitCode !== null || child.signalCode !== null;
  const a = pageOf(), b = pageOf();

  // Nothing set up: the first page to open is offered the setup, the other is not.
  const setups = (page) => page.posted.filter((m) => m.type === 'speechSetup' && m.open);
  await a.tell({ type: 'ready' });
  await b.tell({ type: 'ready' });
  assert.deepEqual([setups(a).length, setups(b).length], [1, 0]);
  assert.equal(setups(a)[0].first, true);

  // Dictate with nothing set up opens the setup on that page, and nothing is started.
  await a.tell({ type: 'dictate', target: 'prompt' });
  assert.equal(recorders.length, 0, 'nothing set up: no recorder');
  assert.equal(setups(a).length, 2);
  assert.equal(setups(a)[1].first, false);
  assert.equal(client.dictation, undefined);

  const programs = path.join(scratch, 'speech-programs');
  fs.mkdirSync(programs, { recursive: true });
  const whisper = path.join(programs, 'whisper-cli' + exe), model = path.join(programs, 'ggml-base.en.bin');
  fs.writeFileSync(whisper, '', { mode: 0o755 });
  fs.writeFileSync(model, '');
  await client.saveSpeech({ provider: 'local', whisperPath: whisper, modelPath: model });

  // Dictate, then Stop: one recorder, and the words go to that page's box only.
  await a.tell({ type: 'dictate', target: 'prompt' });
  await until('the recorder starts', () => a.recording() === 1);
  assert.equal(recorders.length, 1, 'one press, one recorder');
  assert.equal(engines.length, 1, 'the speech program loads while you speak');
  assert.equal(heard.length, 0, 'and is given nothing until Stop');
  assert.deepEqual(b.lastState(), { type: 'dictating', state: 'recording', target: '', elsewhere: true });
  await wait(300);
  const first = client.dictation;
  await a.tell({ type: 'dictate', target: 'prompt' });
  await first.closed;
  assert.deepEqual(a.words(), [{ type: 'dictated', target: 'prompt', text: 'Put the board on the left.' }]);
  assert.deepEqual(b.words(), [], 'no other page gets the words');
  assert.equal(heard.length, 1);
  assert.equal(heard[0].wav.toString('latin1', 0, 4), 'RIFF');
  assert.equal(heard[0].wav.readUInt32LE(40), heard[0].wav.length - 44, 'the speech program was given the audio');
  assert.equal(engines.length, 1, 'one speech program for one recording');
  assert.ok(engines[0].gone, 'it was ended once its words were read');
  assert.equal(fs.existsSync(heard[0].text), false, 'the text file is gone');
  assert.deepEqual(leftOver(), []);
  assert.ok(ended(recorders[0]), 'the recorder has ended');
  assert.equal(client.dictation, undefined);

  // Cancel: no words, nothing transcribed, the recorder ended and no audio left.
  await a.tell({ type: 'dictate', target: 'prompt' });
  await until('the recorder starts again', () => a.recording() === 2);
  const second = client.dictation;
  await wait(200);
  await a.tell({ type: 'dictateCancel' });
  await second.closed;
  assert.equal(recorders.length, 2);
  assert.ok(ended(recorders[1]), 'the cancelled recorder has ended');
  assert.equal(a.words().length, 1, 'Cancel sends no words');
  assert.equal(heard.length, 1, 'nothing more was transcribed');
  assert.ok(engines[1].gone, 'the cancelled speech program has ended');
  assert.deepEqual(leftOver(), []);
  assert.deepEqual(a.lastState(), { type: 'dictating', state: '', target: 'prompt', elsewhere: false, ended: 'cancelled' });

  // The page that asked is closed: its recorder is ended, and no words go anywhere.
  await a.tell({ type: 'dictate', target: 'prompt' });
  await until('the recorder starts a third time', () => a.recording() === 3);
  const third = client.dictation;
  await wait(200);
  a.on.dispose();
  await third.closed;
  assert.equal(recorders.length, 3);
  assert.ok(ended(recorders[2]), 'closing the page ended the recorder');
  assert.ok(engines[2].gone, 'and the speech program');
  assert.equal(heard.length, 1);
  assert.equal(a.words().length, 1);
  assert.deepEqual(b.words(), []);
  assert.deepEqual(b.lastState(), { type: 'dictating', state: '', target: '', elsewhere: false });
  assert.deepEqual(leftOver(), []);
  assert.deepEqual(s.shown.errors, []);
});

test('a command line is split the way a person would read it', () => {
  const { splitCommand } = loadExtension({});
  assert.deepEqual(splitCommand('claude --model opus'), ['claude', '--model', 'opus']);
  assert.deepEqual(splitCommand('"C:\\Program Files\\x\\agent.exe" --name "two words"'), ['C:\\Program Files\\x\\agent.exe', '--name', 'two words']);
});

test('Long Horizon: with its setting on, preview and task attachment route through native entomatica horizon CLI; off, the same clicks call nothing', async (t) => {
  const original = 'Validate a single schema record for alice@example.com';
  const prompt = original + '\n\n[Long Horizon v1]\nProvisional class · validation.\n[/Long Horizon]';
  const selected = { family: 'validation', operation: 'validate', complexity: 2, difficulty: 2, role: 'standalone', sources: 'single' };
  const previewJson = JSON.stringify({
    plan: 'Provisional class · validation.',
    question: 'Design one controlled validation test.',
    advisory: 'No recent routing evidence for this draft.',
    advisory_snapshot: { policy: 'shadow-3', through: 4 },
    pending: 1,
    live_pending: 2,
    bucket: selected,
    inferred: { ...selected, role: 'unknown' },
  });
  for (const on of [true, false]) {
    const s = await open(t);
    const seen = [];
    const origRun = command.run;
    command.run = (argv, done) => {
      const args = argv[0] === '--project' ? argv.slice(2) : argv;
      if (args[0] === 'horizon') {
        seen.push(args);
        const out = args[1] === 'preview' ? previewJson : '{}';
        return setImmediate(() => done(null, out, ''));
      }
      return origRun(argv, done);
    };
    if (on) s.config.entomatica['experimental.longHorizon'] = true;
    s.client.setState();
    const page = s.page();
    await page.tell({ type: 'ready' });
    assert.equal(page.last('state').state.longHorizon, on);
    await page.tell({ type: 'longHorizon', requestId: 'h1', prompt: original });
    const preview = page.last('longHorizonPreview');
    assert.equal(!!preview, on);
    await page.tell({ type: 'add', title: 'Secret title', provider: 'claude', place: 'terminal', prompt, longHorizon: { selected } });
    await s.settle();
    if (!on) {
      assert.deepEqual(seen, []);
      continue;
    }
    assert.equal(preview.livePending, 2);
    assert.deepEqual(preview.advisorySnapshot, { policy: 'shadow-3', through: 4 });
    assert.ok(preview.choices && Array.isArray(preview.choices.family));
    assert.equal(seen.length, 2);
    assert.deepEqual(seen[0].slice(0, 3), ['horizon', 'preview', '--prompt-file']);
    assert.ok(seen[0].includes('--json'));
    assert.deepEqual(seen[1].slice(0, 4), ['horizon', 'attach', '1', '--prompt-file']);
    const rawIdx = seen[1].indexOf('--raw-json');
    assert.ok(rawIdx > 0);
    assert.deepEqual(JSON.parse(seen[1][rawIdx + 1]), { selected });
    assert.deepEqual(s.shown.errors, []);
  }
});

test('with 0.16.0 a scheduled start is the person\u2019s: Schedule after reset and Cancel schedule run on a click, a window takes one whose time has come and starts it as Start does, and 0.15.0 runs none of it', async (t) => {
  const until = async (test, ms = 3000) => {
    const end = Date.now() + ms;
    while (!test() && Date.now() < end) await new Promise((done) => setTimeout(done, 5));
  };
  const nap = () => new Promise((done) => setTimeout(done, 60));
  const at = Math.floor(Date.now() / 1000);
  const later = { at: at + 3600, how: 'after-reset', provider: 'claude', account: '', dir: '', called: 'claude\u2019s own sign-in', window: '5-hour', why: 'the reset of its most-used window, 5-hour', made: at, due: false };
  const due = { ...later, at: at - 60, due: true };
  // The command's `schedule`, as its report words it: each flag answers with its sentence and its exit code.
  const scheduling = async (command) => {
    const s = await open(t, true, { command });
    s.config.entomatica['usage.refreshMinutes'] = 0;
    s.takes = [];
    s.takeCode = 0;
    const run = s.fake.run;
    s.fake.run = (argv, done) => {
      const [verb, ...rest] = argv[0] === '--project' ? argv.slice(2) : argv;
      if (verb !== 'schedule') return run(argv, done);
      s.fake.calls.push([verb, ...rest]);
      const task = s.fake.board.tasks.find((x) => x.id === Number(rest[0]));
      let said = '';
      let code = 0;
      if (rest[1] === '--after-reset') {
        task.schedule = { ...later };
        said = `#${task.id} starts after 14:30, the reset of its most-used window, 5-hour of claude\u2019s own sign-in. Nothing was started: an editor window with this board open starts it once that time has come and a slot is free. Start it now with  entomatica start ${task.id}, or cancel with  entomatica schedule ${task.id} --cancel`;
      } else if (rest[1] === '--cancel') {
        delete task.schedule;
        said = `#${task.id}\u2019s scheduled start was cancelled. It stays queued`;
      } else if (rest[1] === '--take') {
        s.takes.push(task.id);
        code = s.takeCode;
        if (code === 0 || code === 5) delete task.schedule;
        said = { 0: `#${task.id}\u2019s time has come and a slot is free: it is yours to start now, where it opens, as Start would. Its schedule is gone`, 3: `No free slot for #${task.id}. Nothing was changed: ask again when a slot is free`, 5: `#${task.id} has no scheduled start: it was taken, cancelled or started already` }[code];
      }
      setImmediate(() => {
        if (code === 0) s.boardNow();
        done(code ? Object.assign(new Error('exit ' + code), { code }) : null, code ? '' : said, code ? 'Entomatica: ' + said : '');
      });
    };
    s.boardNow = () => {
      for (const child of s.fake.feeds) child.say({ type: 'board', trusted: true, board: JSON.parse(JSON.stringify(s.fake.board)) });
    };
    return s;
  };
  const s = await scheduling('0.16.0');
  const said = () => s.shown.info.length + s.shown.warnings.length + s.shown.errors.length + s.shown.asked.length;
  await s.say({ type: 'add', title: 'Nightly checks', provider: 'claude', place: 'terminal', prompt: 'Run them' });

  // Schedule after reset and Cancel schedule: each runs its verb on the click, and the command's sentence is shown.
  await s.say({ type: 'schedule', id: 1, how: 'reset' });
  assert.deepEqual(s.fake.sent('schedule'), [['schedule', '1', '--after-reset']]);
  assert.match(s.shown.info[s.shown.info.length - 1], /^Entomatica: #1 starts after 14:30, the reset of its most-used window, 5-hour of claude.s own sign-in\. Nothing was started/);
  await nap();
  assert.deepEqual(s.takes, [], 'a schedule still to come is not taken');
  await s.say({ type: 'schedule', id: 1, how: 'cancel' });
  assert.deepEqual(s.fake.sent('schedule')[1], ['schedule', '1', '--cancel']);
  assert.equal(s.shown.info[s.shown.info.length - 1], 'Entomatica: #1\u2019s scheduled start was cancelled. It stays queued');

  // Its time has come: --take, then the same start as Start (a terminal running `start 1`), and one message.
  const before = said();
  s.fake.board.tasks[0].schedule = { ...due };
  s.boardNow();
  await until(() => s.terminals.length === 1);
  assert.deepEqual(s.takes, [1]);
  assert.deepEqual(s.terminals[0].options.shellArgs, ['--project', s.root, 'start', '1']);
  Object.assign(s.fake.board.tasks[0], { state: 'running', group: 'running', attempt: 1 });
  s.boardNow();
  await until(() => said() > before);
  await nap();
  const started = s.shown.asked[s.shown.asked.length - 1];
  assert.deepEqual([started.text, started.modal, started.buttons], ['Entomatica: #1 Nightly checks started by itself, as you scheduled it.', false, ['Open']]);
  assert.equal(said(), before + 1, 'one message');
  // Reading by itself is off: the task going Running asked no sign-in.
  assert.deepEqual(s.fake.sent('account'), []);

  // Exit 3, no free slot: nothing starts, and it is not asked again on the same board.
  await s.say({ type: 'add', title: 'Waits for a slot', provider: 'claude', place: 'terminal', prompt: 'Later' });
  s.takeCode = 3;
  s.fake.board.tasks[1].schedule = { ...due };
  s.boardNow();
  await until(() => s.takes.length === 2);
  s.boardNow();
  await nap();
  assert.deepEqual(s.takes, [1, 2]);
  assert.equal(s.terminals.length, 1);
  assert.equal(said(), before + 1);

  // Exit 5, another window took it: nothing more.
  await s.say({ type: 'add', title: 'Taken elsewhere', provider: 'claude', place: 'terminal', prompt: 'Later' });
  s.takeCode = 5;
  s.fake.board.tasks[2].schedule = { ...due };
  s.boardNow();
  await until(() => s.takes.length === 3);
  await nap();
  assert.deepEqual(s.takes, [1, 2, 3]);
  assert.equal(s.terminals.length, 1);
  assert.equal(said(), before + 1);

  // A task for Claude's panel, which is not connected: not taken, its schedule kept, said once without a question.
  await s.say({ type: 'add', title: 'In the panel', provider: 'claude', place: 'panel', prompt: 'Later' });
  s.installed.add('anthropic.claude-code');
  s.takeCode = 0;
  s.fake.board.tasks[3].schedule = { ...due };
  const asks = s.shown.asked.length;
  s.boardNow();
  await until(() => s.shown.asked.length > asks);
  s.boardNow();
  await nap();
  assert.deepEqual(s.takes, [1, 2, 3]);
  assert.equal(s.shown.asked.length, asks + 1);
  assert.equal(s.shown.asked[asks].modal, false);
  assert.equal(s.shown.asked[asks].text,'Entomatica: #4 In the panel was scheduled to start now, but it opens in Claude\u2019s panel, which is not connected to Entomatica yet. It waits for your Start, and its schedule is kept.');
  assert.equal(s.client.state.scheduleHeld['4'], 'it opens in Claude\u2019s panel, which is not connected to Entomatica yet.');
  assert.deepEqual(s.updates, [], 'no setting was changed');

  // Reading by itself on and answered: a task going Running asks its one sign-in, once within a minute.
  s.config.entomatica['usage.refreshMinutes'] = 15;
  await s.context.globalState.update('usageReadingTold', true);
  await s.say({ type: 'add', title: 'On work', provider: 'claude', place: 'terminal', prompt: 'Go' });
  Object.assign(s.fake.board.tasks[4], { account: 'work' });
  s.boardNow();
  await nap();
  Object.assign(s.fake.board.tasks[4], { state: 'running', group: 'running', attempt: 1 });
  s.boardNow();
  await until(() => s.fake.sent('account').length === 1);
  Object.assign(s.fake.board.tasks[4], { state: 'review', group: 'review' });
  s.boardNow();
  await nap();
  assert.deepEqual(s.fake.sent('account'), [['account', 'sync', '--provider', 'claude', '--account', 'work', '--fresh', '60']]);

  // 0.15.0: Schedule after reset is refused here with what it needs, and a schedule on its board is never taken.
  const old = await scheduling('0.15.0');
  await old.say({ type: 'add', title: 'Old command', provider: 'claude', place: 'terminal', prompt: 'Go' });
  await old.say({ type: 'schedule', id: 1, how: 'reset' });
  old.fake.board.tasks[0].schedule = { ...due };
  old.boardNow();
  await nap();
  assert.deepEqual(old.fake.sent('schedule'), []);
  assert.deepEqual(old.takes, []);
  assert.equal(old.terminals.length, 0);
  assert.ok(old.shown.info.some((text) => /needs the entomatica command 0\.16\.0 or later/.test(text)));
});

test('Stop also stops what the task\u2019s session started, at any depth, and nothing the person added; no delegation control runs anything', async (t) => {
  const s = await open(t, true, { command: '0.17.0' });
  for (const title of ['Lead', 'Child', 'Grandchild', 'Mine', 'Finished', 'Elsewhere', 'Waiting']) await s.say({ type: 'add', title, provider: 'claude', place: 'terminal', prompt: 'Go' });
  const set = (id, more) => Object.assign(s.fake.board.tasks[id - 1], { state: 'running', group: 'running', attempt: 1, pid: 4000 + id }, more);
  set(1, {});
  set(2, { parent: 1, opened_by: 1, delegated_under: 1 });
  set(3, { parent: 2, opened_by: 2, delegated_under: 1 });
  set(4, { parent: 1 });
  set(5, { parent: 1, opened_by: 1, delegated_under: 1, state: 'review', group: 'review' });
  set(6, {});
  set(7, { parent: 1, opened_by: 1, delegated_under: 1, state: 'starting', place: 'panel', ticket: true });
  await s.say({ type: 'refresh' });
  await s.say({ type: 'stop', id: 1 });
  assert.match(s.shown.asked[0].detail, /This also stops what it started: #2 Child, #7 Waiting, #3 Grandchild\.$/);
  assert.deepEqual(s.fake.sent('stop'), [], 'nothing runs on no');
  s.answers.push('Stop it');
  await s.say({ type: 'stop', id: 1 });
  assert.deepEqual(s.fake.sent('stop'), [['stop', '1'], ['stop', '2'], ['stop', '3']]);
  assert.deepEqual(s.fake.sent('requeue'), [['requeue', '7']]);

  // The board has no control over delegation any more.
  await s.say({ type: 'delegateForm', id: 1, open: 2, total: 100, depth: 4, running: 3 });
  await s.say({ type: 'delegateOff', id: 1 });
  assert.deepEqual(s.fake.sent('delegate'), []);

  // Who did what: an open card asks, and `show ID --json` is read and its record passed on as it is.
  const log = [{ at: 1766300100, by: 1, task: 2, text: 'Opened #2 "Page" under its delegation' }];
  s.fake.answers.task = { task: null, events: [], detail: { delegation_log: log } };
  const page = s.page();
  await page.tell({ type: 'delegationLog', id: 1 });
  assert.deepEqual(page.last('delegationLog'), { type: 'delegationLog', id: 1, log, error: '' });
});

test('Finish on a Needs you card ends an asking session, takes a failed one as it is, and asks first whether a lost one has stopped', async (t) => {
  const s = await open(t, true, { command: '0.26.0' });
  for (const title of ['Asking', 'Failed', 'Lost']) await s.say({ type: 'add', title, provider: 'claude', place: 'terminal', prompt: 'Go' });
  const [asking, failed, lost] = s.fake.board.tasks;
  Object.assign(asking, { state: 'running', group: 'needs-input', attention: 'asked', attempt: 1, pid: 4001 });
  Object.assign(failed, { state: 'failed', group: 'needs-input', attempt: 1 });
  Object.assign(lost, { state: 'interrupted', group: 'needs-input', attempt: 1 });
  await s.say({ type: 'refresh' });
  const run = s.fake.run;
  s.fake.run = (argv, done) => {
    if (argv.includes('stop')) Object.assign(asking, { state: 'review', group: 'review', attention: '' });
    if (argv.includes('resolve')) Object.assign(lost, { state: 'review', group: 'review' });
    return run(argv, done);
  };
  await s.say({ type: 'finish', id: 1 });
  await s.say({ type: 'finish', id: 2 });
  assert.deepEqual(s.fake.sent('stop'), [['stop', '1']]);
  assert.deepEqual(s.fake.sent('done'), [['done', '1'], ['done', '2']]);

  await s.say({ type: 'finish', id: 3 });
  assert.ok(!s.shown.asked.some((q) => /Has the program for task #3 stopped\?/.test(q.text)), 'Finish must not ask user to confirm stopped');
  assert.deepEqual(s.fake.sent('resolve'), [['resolve', '3']]);
  assert.deepEqual(s.fake.sent('done')[2], ['done', '3']);
});

test('Finish in Review stops, closes its panel first and streams what it says, and Fix error opens a fresh session', async (t) => {
  const s = await open(t, true, { command: '0.26.0' });
  const order = [];
  const closedTabs = [];
  const page = s.page();
  await page.tell({ type: 'ready' });
  await page.tell({ type: 'add', title: 'Review task', worktree: true, provider: 'antigravity', model: 'gemini', effort: 'high', permission: 'auto', place: 'panel', prompt: 'Do work' });
  const task = s.fake.board.tasks[0];
  Object.assign(task, { state: 'running', group: 'review', attention: 'idle', session: 'conv-abc123', attempt: 1, model: 'gemini', effort: 'high', permission: 'auto' });
  await page.tell({ type: 'refresh' });

  // Track panel tab disposal and tabGroups.close ordering.
  const tabObj = { disposed: false, dispose: () => { tabObj.disposed = true; order.push('tab-disposed'); } };
  s.client.agyTabs.set('conv-abc123', tabObj);
  const matchingTab = { label: '#1 Review task', input: { viewType: 'mainThreadWebview-entomatica.antigravityTab', conversationId: 'conv-abc123' } };
  s.vscode.window.tabGroups = {
    all: [{ tabs: [matchingTab] }],
    close: async (tabs) => { closedTabs.push(...tabs); order.push('tabGroups-close'); },
  };
  const ownerChild = Object.assign(new EventEmitter(), {
    pid: 999999,
    stdin: { end: () => { order.push('owner-stdin-end'); } },
    kill: () => { order.push('owner-kill'); },
  });
  const owner = { id: 1, kind: 'antigravity', conversation: 'conv-abc123', child: ownerChild, closing: false, gone: false, waiters: [] };
  s.client.owners.set(1, owner);

  const origRun = s.fake.run.bind(s.fake);
  s.fake.run = (argv, done) => {
    if (argv.includes('stop')) {
      order.push('stop');
      Object.assign(task, { state: 'review', group: 'review', attention: '' });
      return setImmediate(() => done(null, '#1 is stopping\n', ''));
    }
    if (argv.includes('continue')) {
      order.push('continue');
      return origRun(argv, done);
    }
    return origRun(argv, done);
  };
  s.fake.spawn = (argv) => {
    order.push('finish-spawn:' + argv.filter((a) => !a.includes(s.root)).join(' '));
    const child = fakeChild();
    setImmediate(() => {
      child.stdout.emit('data', '[finish] stage: committing the work\n');
      child.stderr.emit('data', 'Finish stopped while running the checks: test failed\n');
      child.emit('close', 1);
    });
    return child;
  };

  s.answers.push('Show Output');
  await page.tell({ type: 'finish', id: 1 });
  assert.equal(tabObj.disposed, true);
  assert.equal(closedTabs.length, 1);
  assert.ok(order.indexOf('stop') < order.indexOf('tab-disposed'), 'stops before closing panel');
  assert.ok(order.indexOf('tab-disposed') < order.findIndex((x) => x.startsWith('finish-spawn:')), 'closes panel before repo actions');
  assert.ok(order.indexOf('tabGroups-close') < order.findIndex((x) => x.startsWith('finish-spawn:')), 'closes matching tabs before repo actions');
  assert.ok(order.indexOf('owner-stdin-end') < order.findIndex((x) => x.startsWith('finish-spawn:')), 'stops helper owner before repo actions');
  const finishSpawn = order.find((x) => x.startsWith('finish-spawn:'));
  assert.match(finishSpawn, /finish 1 --push --stop --verbose --kill-helpers/);

  const finishOut = s.outputs.find((ch) => ch.name === 'Entomatica: Finish');
  assert.ok(finishOut && finishOut.shown, 'verbose Finish output channel is shown on failure');
  assert.match(finishOut.lines.join('\n'), /committing the work/);
  assert.match(finishOut.lines.join('\n'), /test failed/);
  assert.equal(page.last('finishLog').id, 1);
  assert.equal(page.last('finishLog').log.ok, false);

  // Fix error… is the Carry on form, starting from what Finish said. On the settings it has, in a terminal.
  const fix = (choice) => page.tell({ type: 'carryOn', id: 1, attempt: 1, state: 'review', choice: { from: 'finish', ...choice } });
  await fix({ provider: 'antigravity', model: 'gemini', effort: 'high', permission: 'auto', place: 'terminal', account: '' });
  const sameCall = s.fake.sent('continue')[0];
  assert.deepEqual(sameCall.slice(0, 6), ['continue', '1', '--no-handoff', '--place', 'terminal', '--prompt-file']);
  assert.match(s.fake.carried[0], /stopped with an error[\s\S]*test failed/);
  assert.deepEqual(s.terminals[0].options.shellArgs.slice(-2), ['start', '1']);

  // On another agent, with settings of its own.
  Object.assign(task, { state: 'review', group: 'review' });
  await page.tell({ type: 'refresh' });
  await fix({ provider: 'claude', model: 'sonnet', effort: 'medium', permission: 'auto', place: 'panel', account: 'acct1' });
  const customCall = s.fake.sent('continue')[1];
  assert.ok(customCall, 'continue called for a fix with other settings');
  assert.deepEqual(
    ['--provider', '--model', '--effort', '--permission', '--place', '--account'].map((flag) => customCall[customCall.indexOf(flag) + 1]),
    ['claude', 'sonnet', 'medium', 'auto', 'panel', 'acct1'],
  );
});

test('Finish finds an Antigravity tab restored by a reload and not shown since by the title Antigravity gave its conversation', async (t) => {
  const s = await open(t, true, { command: '0.26.0' });
  const task = { id: 4, title: 'Look around', provider: 'antigravity', place: 'panel', session: 'conv-abc123' };
  const tab = (label) => ({ label, input: { viewType: 'mainThreadWebview-entomatica.antigravityTab' } });
  const mine = tab('Tour of the project');
  const closed = [];
  s.vscode.window.tabGroups = { all: [{ tabs: [mine, tab('Another conversation')] }], close: async (tabs) => void closed.push(...tabs) };
  const listed = new Map([['conv-abc123', { title: 'Tour of the project' }], ['conv-other', { title: 'Another conversation' }]]);
  s.client.antigravity = () => ({ conversations: async () => listed });
  await s.client.closeTaskPanel(task, () => {});
  assert.deepEqual(closed, [mine]);

  // Two conversations with one title: neither tab is taken for the task's.
  closed.length = 0;
  listed.get('conv-other').title = 'Tour of the project';
  await s.client.closeTaskPanel(task, () => {});
  assert.deepEqual(closed, []);
});

test('Finish closes a running Claude card\u2019s tab, named by its title, before its process ends', async (t) => {
  const s = await open(t, true, { command: '0.26.0' });
  const page = s.page();
  await page.tell({ type: 'ready' });
  await page.tell({ type: 'add', title: 'Usage display settings for the sidebar', worktree: true, provider: 'claude', place: 'panel', prompt: 'Do work' });
  const task = s.fake.board.tasks[0];
  Object.assign(task, { state: 'running', group: 'review', attention: 'idle', session: 'abc12345-session', attempt: 1 });
  await page.tell({ type: 'refresh' });
  const tab = (label) => ({ label, input: { viewType: 'mainThreadWebview-claudeVSCodePanel' } });
  const mine = tab('Usage display settings fo\u2026');
  const group = { tabs: [mine, tab('Another conversation')] };
  const closed = [];
  let stateAtClose = '';
  s.vscode.window.tabGroups = {
    all: [group],
    close: async (tabs) => {
      closed.push(...tabs);
      group.tabs = group.tabs.filter((one) => !tabs.includes(one));
      stateAtClose = task.state;
      Object.assign(task, { state: 'review', attention: '' });
    },
  };
  const run = s.fake.run.bind(s.fake);
  s.fake.run = (argv, done) => (argv.includes('stop') ? setImmediate(() => done(null, '#1 is stopping\n', '')) : run(argv, done));
  s.fake.spawn = () => {
    const child = fakeChild();
    setImmediate(() => child.emit('close', 0));
    return child;
  };
  await page.tell({ type: 'finish', id: 1 });
  assert.deepEqual(closed, [mine]);
  assert.equal(stateAtClose, 'running', 'the tab goes before the session has ended');
});

test('Finish runs one at a time, broadcasts progress, and offers Finish, no push when the remote refused; the board\u2019s setting says whether it pushes', async (t) => {
  const s = await open(t, true, { command: '0.26.0' });
  const page = s.page();
  await page.tell({ type: 'ready' });
  await page.tell({ type: 'add', title: 'First card', worktree: true, provider: 'antigravity', place: 'panel', prompt: 'One' });
  await page.tell({ type: 'add', title: 'Second card', worktree: true, provider: 'antigravity', place: 'panel', prompt: 'Two' });
  Object.assign(s.fake.board.tasks[0], { state: 'review', group: 'review' });
  Object.assign(s.fake.board.tasks[1], { state: 'review', group: 'review' });
  await page.tell({ type: 'refresh' });

  const spawns = [];
  let inFlight = 0;
  let maxConcurrent = 0;
  s.fake.spawn = (argv) => {
    const clean = argv.filter((a) => !a.includes(s.root)).join(' ');
    spawns.push(clean);
    inFlight += 1;
    maxConcurrent = Math.max(maxConcurrent, inFlight);
    const child = fakeChild();
    setTimeout(() => {
      inFlight -= 1;
      if (clean.includes('finish 1 --push')) {
        child.stderr.emit('data', 'Finish stopped while pushing: origin/main and main have unrelated Git histories\n');
        child.emit('close', 1);
      } else {
        child.stdout.emit('data', '[finish] $ git worktree remove -- .entomatica/worktrees/1\n');
        child.emit('close', 0);
      }
    }, 20);
    return child;
  };

  // Start two finishes concurrently: they must serialize, and #1's remote failure must offer Finish, no push.
  const p1 = page.tell({ type: 'finish', id: 1 });
  const p2 = page.tell({ type: 'finish', id: 2 });
  await Promise.all([p1, p2]);
  assert.equal(maxConcurrent, 1, 'concurrent Finish runs must serialize');
  assert.ok(spawns.some((c) => /finish 1 --push --stop --verbose --kill-helpers/.test(c)));
  assert.ok(spawns.some((c) => /finish 2 --push --stop --verbose --kill-helpers/.test(c)));
  assert.equal(page.last('finishLog').id, 2);
  assert.equal(page.last('finishLog').log, null, 'successful finish clears finishLog');
  const err1 = s.client.finishLogs.get(1);
  assert.ok(err1 && err1.ok === false && err1.canFinishLocal === true, 'a refused push enables Finish, no push');
  assert.deepEqual(page.last('finishing').active, {}, 'finishing map clears when queue drains');

  // Finish, no push on #1: runs without --push and clears the error on success.
  await page.tell({ type: 'finishLocal', id: 1 });
  assert.ok(spawns.some((c) => /finish 1 --stop --verbose --kill-helpers/.test(c) && !c.includes('--push')));
  assert.equal(s.client.finishLogs.has(1), false);

  // The board's own setting: ask each time, and pushing is a separate answer.
  await page.tell({ type: 'pref', key: 'ui.finish-push', value: '"ask"' });
  await page.tell({ type: 'pref', key: 'ui.prune-worktree-on-finish', value: 'false' });
  await page.tell({ type: 'finish', id: 2 });
  const question = s.shown.asked[s.shown.asked.length - 1];
  assert.deepEqual(question.buttons, ['Finish, no push', 'Finish and push']);
  assert.match(question.detail, /marks it done, and keeps the task.s folder and branch/);
  const ran = spawns.length;
  s.answers.push('Finish, no push');
  await page.tell({ type: 'finish', id: 2 });
  assert.equal(s.terminals.length, 0, 'what it says goes to the output channel, not to a terminal');
  assert.deepEqual([spawns.length, spawns[ran].includes('--push')], [ran + 1, false]);
  // Push nothing: one click again. Work the project's branch already has needs no checks again.
  await page.tell({ type: 'pref', key: 'ui.finish-push', value: 'local' });
  const questions = s.shown.asked.length;
  await page.tell({ type: 'finish', id: 2 });
  assert.equal(s.shown.asked.length, questions);
  assert.match(spawns[ran + 1], /finish 2 --stop --verbose --kill-helpers/);
  s.fake.answers.changes = { id: 2, isolated: true, onto: 'main', has_branch: true, has_folder: true, ahead: 0, loose: [] };
  await page.tell({ type: 'finish', id: 2 });
  assert.match(spawns[ran + 2], /finish 2 --skip-checks --stop/);
});

test('Finish settles via show fallback when feed lags, offers Mark done when no branch, and Resume to fix keeps the conversation', async (t) => {
  const s = await open(t, true, { command: '0.26.0' });
  const page = s.page();
  await page.tell({ type: 'ready' });
  await page.tell({ type: 'add', title: 'Lagging Claude task', worktree: true, provider: 'claude', place: 'panel', prompt: 'Work' });
  const task = s.fake.board.tasks[0];
  Object.assign(task, { state: 'running', group: 'review', attention: 'idle', session: 'sess-lag-1', attempt: 1 });
  await page.tell({ type: 'refresh' });

  // Stop succeeds, feed stays stale (`running`), but direct `show` settles to `review`: Finish must proceed.
  const origRun = s.fake.run.bind(s.fake);
  let finishSpawns = 0;
  s.fake.run = (argv, done) => {
    if (argv.includes('stop')) return setImmediate(() => done(null, '#1 is stopping\n', ''));
    if (argv.includes('show')) {
      Object.assign(task, { state: 'review', attention: '' });
      return setImmediate(() => done(null, JSON.stringify({ task }), ''));
    }
    return origRun(argv, done);
  };
  s.fake.spawn = () => {
    finishSpawns += 1;
    const child = fakeChild();
    setImmediate(() => child.emit('close', 0));
    return child;
  };
  await s.client.finishReview(1, { push: false, stopWaitMs: 60 });
  assert.equal(finishSpawns, 1, 'Finish must proceed when direct show confirms the session already settled');

  // No-branch error sets canMarkDone and offers Mark done.
  Object.assign(task, { state: 'review', group: 'review' });
  await page.tell({ type: 'refresh' });
  s.fake.spawn = () => {
    const child = fakeChild();
    setImmediate(() => {
      child.stderr.emit('data', 'Finish stopped while checking the task: Task #1 has no branch.\n');
      child.emit('close', 1);
    });
    return child;
  };
  s.answers.push('Show Output');
  await page.tell({ type: 'finish', id: 1 });
  assert.equal(s.client.finishLogs.get(1)?.canMarkDone, true);
  assert.deepEqual(s.shown.asked[s.shown.asked.length - 1]?.buttons, ['Mark done', 'Show Output']);

  // Merge conflict on a resumable panel task offers Resume to fix and sends a single-line fix prompt.
  s.fake.spawn = () => {
    const child = fakeChild();
    setImmediate(() => {
      child.stderr.emit('data', "Finish stopped while merging the project's branch into the task's: main and entomatica/1 changed the same places: a.js\n");
      child.emit('close', 1);
    });
    return child;
  };
  s.answers.push('Show Output');
  await page.tell({ type: 'finish', id: 1 });
  assert.deepEqual(s.shown.asked[s.shown.asked.length - 1]?.buttons, ['Resume to fix', 'Show Output', 'Fix Error\u2026']);

  let resumedOpts;
  s.client.resumeTask = async (id, opts) => { resumedOpts = { id, opts }; };
  await page.tell({ type: 'resumeFixFinish', id: 1 });
  assert.equal(resumedOpts?.id, 1);
  assert.match(resumedOpts?.opts?.message || '', /Finish stopped.*entomatica show 1/);
  assert.equal(/[\r\n]/.test(resumedOpts?.opts?.message || ''), false, 'fix prompt must stay single-line for all panel providers');
});

test('Conflict radar drives Finish clean (skipping newly conflicted cards) and engine-prepared Resolve conflicts', async (t) => {
  const s = await open(t, true, { command: '0.30.1' });
  const page = s.page();
  await page.tell({ type: 'ready' });
  await page.tell({ type: 'add', title: 'Card A', worktree: true, provider: 'claude', place: 'panel', prompt: 'A' });
  await page.tell({ type: 'add', title: 'Card B', worktree: true, provider: 'claude', place: 'panel', prompt: 'B' });
  Object.assign(s.fake.board.tasks[0], { state: 'review', group: 'review', session: 'sess-a', attempt: 1 });
  Object.assign(s.fake.board.tasks[1], { state: 'review', group: 'review', session: 'sess-b', attempt: 1 });
  await page.tell({ type: 'refresh' });

  let conflictCalls = 0;
  let prepResponse = { id: 2, status: 'conflicts', onto: 'main', branch: 'entomatica/2', files: ['card.js', 'bar.js'] };
  const origRun = s.fake.run.bind(s.fake);
  s.fake.run = (argv, done) => {
    if (argv.includes('conflicts')) {
      conflictCalls += 1;
      // First radar: both #1 and #2 clean; after #1 finishes, #2 becomes conflicted.
      const radar = conflictCalls <= 1
        ? { onto: 'main', tasks: [{ id: 1, conflicts_with_main: [], conflicts_with: [] }, { id: 2, conflicts_with_main: [], conflicts_with: [] }], finish_order: [1, 2], clean_review: [1, 2] }
        : { onto: 'main', tasks: [{ id: 2, conflicts_with_main: ['card.js'], conflicts_with: [] }], finish_order: [2], clean_review: [] };
      return setImmediate(() => done(null, JSON.stringify(radar), ''));
    }
    if (argv.includes('prepare-resolve')) {
      return setImmediate(() => done(null, JSON.stringify(prepResponse), ''));
    }
    return origRun(argv, done);
  };
  const finishedIds = [];
  s.fake.spawn = (argv) => {
    const idx = argv.indexOf('finish');
    if (idx >= 0) finishedIds.push(Number(argv[idx + 1]));
    const child = fakeChild();
    setImmediate(() => child.emit('close', 0));
    return child;
  };

  await page.tell({ type: 'finishClean' });
  assert.deepEqual(finishedIds, [1], 'Finish clean must finish #1 and skip #2 once radar sees #2 conflicted');
  assert.equal(page.last('conflicts')?.conflicts?.tasks?.[0]?.id, 2);
  assert.ok(Math.abs(page.last('conflicts').conflicts.at - Date.now() / 1000) < 60, 'when it was read, in seconds, by which a card knows a stop from before it');

  // Resolve conflicts calls prepare-resolve and resumes with the marked file list.
  const resumed = [];
  s.client.resumeTask = async (id, opts) => { resumed.push({ id, opts }); };
  await page.tell({ type: 'resolveConflicts', id: 2 });
  assert.equal(resumed.length, 1);
  assert.equal(resumed[0].id, 2);
  assert.match(resumed[0].opts.message, /card\.js, bar\.js/);
  assert.equal(/[\r\n]/.test(resumed[0].opts.message), false);

  // When prepare-resolve merges cleanly, no model session is resumed.
  prepResponse = { id: 2, status: 'clean', onto: 'main', branch: 'entomatica/2', files: [] };
  await page.tell({ type: 'resolveConflicts', id: 2 });
  assert.equal(resumed.length, 1, 'clean prepare-resolve must not start a model session');
});

test('Finish on a conflicted idle panel keeps the session alive, prepares conflicts, and auto-finishes once committed', async (t) => {
  const s = await open(t, true, { command: '0.30.2' });
  const page = s.page();
  await page.tell({ type: 'ready' });
  await page.tell({ type: 'add', title: 'Conflicted panel card', worktree: true, provider: 'antigravity', place: 'panel', prompt: 'Work' });
  const task = s.fake.board.tasks[0];
  Object.assign(task, { state: 'running', group: 'review', attention: 'idle', session: 'agy-conv-1', attempt: 1 });
  await page.tell({ type: 'refresh' });

  let stopCalls = 0;
  let prepCalls = 0;
  let finishSpawns = 0;
  let resolved = false;
  const origRun = s.fake.run.bind(s.fake);
  s.fake.run = (argv, done) => {
    if (argv.includes('stop')) {
      stopCalls += 1;
      Object.assign(task, { state: 'review', attention: '' });
      return setImmediate(() => done(null, '#1 stopped\n', ''));
    }
    if (argv.includes('finish-check')) {
      const reply = resolved
        ? { id: 1, isolated: true, onto: 'main', branch: 'entomatica/1', has_branch: true, has_folder: true, head: 'merge-sha', midway: false, unmerged_files: [], marker_files: [], dirty: false, secret_files: [], conflicts_with_main: [], conflicts_with_remote: [], ancestors_ok: true, missing_ancestors: [], ready_to_finish: true }
        : { id: 1, isolated: true, onto: 'main', branch: 'entomatica/1', has_branch: true, has_folder: true, head: 'task-sha', midway: false, unmerged_files: [], marker_files: [], dirty: false, secret_files: [], conflicts_with_main: ['bar.js'], conflicts_with_remote: [], ancestors_ok: true, missing_ancestors: [], ready_to_finish: false };
      return setImmediate(() => done(null, JSON.stringify(reply), ''));
    }
    if (argv.includes('prepare-resolve')) {
      prepCalls += 1;
      assert.ok(argv.includes('--push'), 'prepare-resolve should include --push when pushing');
      return setImmediate(() => done(null, JSON.stringify({
        id: 1, status: 'conflicts', onto: 'main', target: 'main', branch: 'entomatica/1',
        task_tip: 'task-sha', base_tip: 'base-sha', files: ['bar.js'],
        ours_commits: ['aaa1111 Add feature'], theirs_commits: ['bbb2222 Main edit'],
      }), ''));
    }
    return origRun(argv, done);
  };
  s.fake.spawn = () => {
    finishSpawns += 1;
    const child = fakeChild();
    setImmediate(() => child.emit('close', 0));
    return child;
  };
  const sentPrompts = [];
  s.client.goOn = async (liveTask, show, msg) => { sentPrompts.push({ id: liveTask.id, show, msg }); };

  // One click on Finish: does NOT stop the idle session; prepares conflicts, sends prompt, arms auto-finish.
  await page.tell({ type: 'finish', id: 1 });
  assert.equal(stopCalls, 0, 'idle session must stay alive while resolving conflicts');
  assert.equal(prepCalls, 1);
  assert.equal(finishSpawns, 0);
  assert.equal(sentPrompts.length, 1);
  assert.match(sentPrompts[0].msg, /bar\.js/);
  assert.match(sentPrompts[0].msg, /aaa1111 Add feature/);
  assert.equal(/[\r\n]/.test(sentPrompts[0].msg), false, 'conflict prompt must stay single-line');
  assert.equal(s.client.pendingFinishes.has(1), true);
  assert.deepEqual(page.last('pendingFinishes')?.active?.['1']?.files, ['bar.js']);

  // Session works, commits merge, and ends its turn -> board update triggers auto-finish!
  Object.assign(task, { state: 'running', attention: '' });
  await page.tell({ type: 'refresh' });
  assert.equal(finishSpawns, 0, 'must not auto-finish while session is working');

  resolved = true;
  Object.assign(task, { state: 'running', attention: 'idle' });
  await page.tell({ type: 'refresh' });
  await new Promise((r) => setTimeout(r, 40));
  assert.equal(s.client.pendingFinishes.has(1), false, 'pending finish must disarm after auto-finish starts');
  assert.equal(finishSpawns, 1, 'auto-finish must run Finish automatically once conflict is committed');

  // Cancel auto-finish disarms cleanly, and ui.finish-conflicts=stop disables auto-resolve.
  s.client.armPendingFinish(1, { push: true, autoResolveAttempt: 0, taskTip: 'x', baseTip: 'y', onto: 'main', files: ['bar.js'], attemptBefore: 1, sawWorking: false });
  assert.equal(s.client.pendingFinishes.has(1), true);
  await page.tell({ type: 'cancelPendingFinish', id: 1 });
  assert.equal(s.client.pendingFinishes.has(1), false);

  resolved = false;
  Object.assign(task, { state: 'review', attention: '' });
  await page.tell({ type: 'pref', key: 'ui.finish-conflicts', value: 'stop' });
  await page.tell({ type: 'refresh' });
  await page.tell({ type: 'finish', id: 1 });
  assert.equal(prepCalls, 1, 'stop mode must not invoke prepare-resolve');
  assert.equal(finishSpawns, 2, 'stop mode must run Finish directly');
});

test('reconcileInterruptedPanels auto-resolves stopped Antigravity panel tasks and keeps running ones guarded', async (t) => {
  const s = await open(t, true, { command: '0.31.2' });
  s.installed.add('google.google-antigravity');
  await s.say({ type: 'add', title: 'Stopped panel task', prompt: 'p1', provider: 'antigravity', place: 'panel' });
  await s.say({ type: 'add', title: 'Active panel task', prompt: 'p2', provider: 'antigravity', place: 'panel' });
  Object.assign(s.fake.board.tasks[0], { state: 'interrupted', group: 'needs-input', provider: 'antigravity', place: 'panel', session: 'conv-stopped' });
  Object.assign(s.fake.board.tasks[1], { state: 'interrupted', group: 'needs-input', provider: 'antigravity', place: 'panel', session: 'conv-active' });
  s.client.agyPanel = {
    conversations: async () => new Map([
      ['conv-stopped', { running: false, waiting: false }],
      ['conv-active', { running: true, waiting: false }],
    ]),
  };
  await s.say({ type: 'refresh' });
  await new Promise((r) => setTimeout(r, 30));
  assert.deepEqual(s.fake.sent('resolve'), [['resolve', '1']]);
  assert.ok(s.client.reconcileTimer, 'reconcileTimer should stay armed while conv-active is running');
  clearTimeout(s.client.reconcileTimer);
  s.client.reconcileTimer = undefined;
});

test('a title that starts with -- is a title and never an option, and an older command that cannot tell refuses it', async (t) => {
  const s = await open(t, true, { command: '0.32.0' });
  await s.say({ type: 'add', title: '--start', provider: 'claude', place: 'terminal', prompt: 'hi' });
  assert.deepEqual(s.fake.sent('add'), [['add', '--provider', 'claude', '--prompt', 'hi', '--', '--start']]);
  const old = await open(t, true, { command: '0.31.2' });
  const page = old.page();
  await page.tell({ type: 'add', title: '--start', provider: 'claude', place: 'terminal', prompt: 'hi' });
  await page.tell({ type: 'add', title: 'Plain', provider: 'claude', place: 'terminal', prompt: 'hi' });
  assert.deepEqual(old.fake.sent('add'), [['add', '--provider', 'claude', '--prompt', 'hi', 'Plain']]);
  assert.match(page.last('addFailed').error, /0\.32\.0 or later/);
});

test('what the editor asks of a page that is still loading is done once the page is ready', async (t) => {
  const s = await open(t, true, { command: '0.32.0' });
  await s.say({ type: 'add', title: 'Stopped', provider: 'claude', place: 'terminal' });
  const page = s.page();
  s.answers.push('Fix Error\u2026');
  s.client.finishReviewFailed(1, s.client.task(1), 'a check failed', '');
  await s.settle();
  assert.equal(page.last('do'), undefined);
  await page.tell({ type: 'ready' });
  assert.deepEqual(page.posted.filter((m) => m.type === 'do'), [{ type: 'do', what: 'carryOn', value: { id: 1, from: 'finish' } }]);
  assert.ok(page.posted.findIndex((m) => m.type === 'board') < page.posted.findIndex((m) => m.type === 'do'));
  await s.client.pageDo('prs');
  assert.deepEqual(page.last('do'), { type: 'do', what: 'prs', value: undefined });
  assert.equal(page.posted.filter((m) => m.type === 'do').length, 2);
});

test('a page that waits for pull requests or daily usage is answered when they are refused', async (t) => {
  const s = await open(t, true, { command: '0.15.0' });
  const page = s.page();
  const ask = async () => {
    for (const message of [{ type: 'prList' }, { type: 'prPreview', id: 1, request: 3 }, { type: 'prCreate', id: 1, title: 'T' }, { type: 'prStatus', id: 1 }, { type: 'prTackle', number: 4 }, { type: 'usageDaily' }]) await page.tell(message);
    return ['prList', 'prPreview', 'prCreateError', 'prStatus', 'prTackleError', 'daily'].map((type) => page.last(type)?.error);
  };
  for (const error of await ask()) assert.match(error, /needs the entomatica command 0\.(21|16)\.0 or later/);
  assert.equal(page.last('prPreview').request, 3);
  await page.tell({ type: 'off' });
  for (const error of await ask()) assert.match(error, /is off in this folder/);
});

test('a folder that is turned off is left alone: no policy, no import, and no board from an answer that comes late', async (t) => {
  const s = await open(t, false);
  const run = s.fake.run;
  let answer;
  s.fake.run = (argv, done) => (argv.includes('list') ? void (answer = () => run(argv, done)) : run(argv, done));
  const polling = s.client.poll();
  await s.client.turnOff();
  answer();
  await polling;
  assert.deepEqual([s.client.state.mode, s.client.board], ['off', undefined]);
  s.fake.run = run;
  s.client.command = '0.32.0';
  s.config.entomatica['models.strict'] = true;
  await s.client.syncPolicyPrefs();
  await s.client.importEntomatical();
  assert.deepEqual([s.fake.sent('pref'), s.fake.sent('import-entomatical')], [[], []]);
});

test('a policy the busy board did not take is sent again', async (t) => {
  const s = await open(t, true, { command: '0.32.0' });
  s.fake.refuse.set('pref', 'database is locked');
  s.config.entomatica['models.strict'] = true;
  await s.client.syncPolicyPrefs();
  await s.client.syncPolicyPrefs();
  assert.equal(s.fake.sent('pref').length, 2);
});

test('with several folders open the board is the one of the first folder that has one', async (t) => {
  const s = await open(t);
  const [here] = s.vscode.workspace.workspaceFolders;
  const plain = { uri: { scheme: 'file', fsPath: fs.mkdtempSync(path.join(scratch, 'project-')) } };
  s.vscode.workspace.workspaceFolders = [plain, here];
  assert.equal(s.client.root(), s.root);
  s.vscode.workspace.workspaceFolders = [plain];
  assert.equal(s.client.root(), plain.uri.fsPath);
});

test('a timeline gets the whole record of the tasks it asks for, and of nothing else', async (t) => {
  const s = await open(t), page = s.page();
  await page.tell({ type: 'history', ids: [1, 1, -2, '3; x'] });
  assert.deepEqual(s.fake.sent('events'), [['events', '1']]);
  assert.deepEqual(page.posted.filter((m) => m.type === 'history').map((m) => [m.id, m.events.map((e) => e.id)]), [[1, [1, 2]]]);
});

test('Linux host parity: codexAuto ignores WSL setting on Linux, cardTerminalPaste bridges clipboard, and chooseProgram preserves spaces in SHELL', async (t) => {
  const s = await open(t, true, { command: '0.34.3' }), page = s.page();
  // UI-9: cardTerminalPaste is not swallowed by CardTerminalHost and returns clipboard text.
  s.vscode.env.clipboard.readText = async () => 'pasted from clipboard';
  await page.tell({ type: 'cardTerminalPaste', id: 7, gen: 3 });
  assert.deepEqual(page.last('cardTerminalPasted'), { type: 'cardTerminalPasted', id: 7, gen: 3, text: 'pasted from clipboard' });

  // VSC-6: chatgpt.runCodexInWindowsSubsystemForLinux must not disable codexAuto on native Linux.
  s.config.chatgpt = { runCodexInWindowsSubsystemForLinux: true };
  if (process.platform === 'win32') {
    assert.equal(s.client.codexAuto(), false);
  } else {
    assert.equal(s.client.codexAuto(), true);
  }

  // VSC-13: chooseProgram preserves a SHELL path containing whitespace on Unix.
  if (process.platform !== 'win32') {
    const dir = fs.mkdtempSync(path.join(scratch, 'shell with space-'));
    const fakeShell = path.join(dir, 'my sh');
    fs.writeFileSync(fakeShell, '#!/bin/sh\n', { mode: 0o755 });
    const prevShell = process.env.SHELL;
    process.env.SHELL = fakeShell;
    t.after(() => {
      if (prevShell === undefined) delete process.env.SHELL;
      else process.env.SHELL = prevShell;
    });
    s.answers.push((items) => items.find((i) => i.description === 'A plain shell with no agent'));
    const cmd = await s.client.chooseProgram({ id: 1, title: 'Shell' });
    assert.deepEqual(cmd, [fakeShell]);
  }
});

test('Linux host parity: prepareClaudePanelResume expands ~, probes ENTOMATICA_HOME sign-ins, falls back on EPERM link; isAllowedAgyFile handles symlinks and antigravity-cli', async (t) => {
  if (process.platform === 'win32') return;
  const s = await open(t, true, { command: '0.34.3' });
  const prevHome = process.env.ENTOMATICA_HOME;
  const prevClaudeDir = process.env.CLAUDE_CONFIG_DIR;
  const entoHome = fs.mkdtempSync(path.join(scratch, 'ento-home-'));
  const claudeTarget = fs.mkdtempSync(path.join(scratch, 'claude-ed-'));
  process.env.ENTOMATICA_HOME = entoHome;
  process.env.CLAUDE_CONFIG_DIR = claudeTarget;
  t.after(() => {
    if (prevHome === undefined) delete process.env.ENTOMATICA_HOME; else process.env.ENTOMATICA_HOME = prevHome;
    if (prevClaudeDir === undefined) delete process.env.CLAUDE_CONFIG_DIR; else process.env.CLAUDE_CONFIG_DIR = prevClaudeDir;
  });

  // VSC-7: session stored in <ENTOMATICA_HOME>/sign-ins/claude/work is located even before this.usage loads,
  // and copied atomically if fs.promises.link fails with EPERM (not only EXDEV).
  const session = 'sess-linux-resume-1234';
  const acctDir = path.join(entoHome, 'sign-ins', 'claude', 'work');
  const slug = s.root.replace(/[^A-Za-z0-9]/g, '-');
  const srcFile = path.join(acctDir, 'projects', slug, `${session}.jsonl`);
  fs.mkdirSync(path.dirname(srcFile), { recursive: true });
  fs.writeFileSync(srcFile, '{"type":"user","text":"hi"}\n');
  s.client.usage = undefined;
  const origLink = fs.promises.link;
  let linkAttempts = 0;
  fs.promises.link = async () => { linkAttempts += 1; throw Object.assign(new Error('EPERM'), { code: 'EPERM' }); };
  t.after(() => { fs.promises.link = origLink; });
  await s.client.prepareClaudePanelResume({ id: 1, session, account: 'work', isolated: false });
  assert.ok(linkAttempts >= 1);
  const copiedFile = path.join(claudeTarget, 'projects', slug, `${session}.jsonl`);
  assert.equal(fs.readFileSync(copiedFile, 'utf8'), '{"type":"user","text":"hi"}\n');

  // A removed alias can point somewhere entirely different from a folder of the same name.
  const aliasDir = fs.mkdtempSync(path.join(scratch, 'custom-account-')), hiddenSession = 'sess-hidden-1234';
  const hiddenFile = path.join(aliasDir, 'projects', slug, `${hiddenSession}.jsonl`);
  fs.mkdirSync(path.dirname(hiddenFile), { recursive: true });
  fs.writeFileSync(hiddenFile, '{"type":"user","text":"old conversation"}\n');
  s.client.accounts = []; s.client.usage = [];
  s.fake.answers.hidden = [{ provider: 'claude', name: 'work', dir: aliasDir, hidden: true }];
  await s.client.prepareClaudePanelResume({ id: 2, session: hiddenSession, account: 'work', isolated: false });
  assert.equal(fs.readFileSync(path.join(claudeTarget, 'projects', slug, `${hiddenSession}.jsonl`), 'utf8'), fs.readFileSync(hiddenFile, 'utf8'));
  assert.equal(fs.existsSync(path.join(acctDir, 'projects', slug, `${hiddenSession}.jsonl`)), false);

  // VSC-8: isAllowedAgyFile allows ~/.gemini/antigravity-cli, blocks symlink escape outside workspace,
  // and accepts canonical paths when workspace root is behind a symlink.
  assert.equal(s.client.isAllowedAgyFile(path.join(os.homedir(), '.gemini', 'antigravity-cli', 'brain', 'note.md')), true);
  const outsideFile = path.join(scratch, 'outside-secret.txt');
  fs.writeFileSync(outsideFile, 'secret');
  const escapeLink = path.join(s.root, 'escape-link.txt');
  fs.symlinkSync(outsideFile, escapeLink);
  assert.equal(s.client.isAllowedAgyFile(escapeLink), false);

  const realWs = fs.mkdtempSync(path.join(scratch, 'real-ws-'));
  const linkWs = path.join(scratch, 'link-ws-' + process.pid + '-' + Date.now());
  fs.symlinkSync(realWs, linkWs);
  const insideReal = path.join(realWs, 'sub', 'file.js');
  fs.mkdirSync(path.dirname(insideReal), { recursive: true });
  fs.writeFileSync(insideReal, 'ok');
  s.vscode.workspace.workspaceFolders = [{ uri: { scheme: 'file', fsPath: linkWs } }];
  assert.equal(s.client.isAllowedAgyFile(insideReal), true);
  assert.equal(s.client.isAllowedAgyFile(path.join(realWs, 'new-dir', 'future.js')), true);
});

test('extension host strips ENTOMATICA_TASK/ATTEMPT/PROJECT on follow, panel, and terminal launches while preserving ENTOMATICA_HOME', async (t) => {
  const keys = ['ENTOMATICA_TASK', 'ENTOMATICA_ATTEMPT', 'ENTOMATICA_PROJECT'];
  const prev = Object.fromEntries(keys.map((k) => [k, Object.hasOwn(process.env, k) ? process.env[k] : undefined]));
  process.env.ENTOMATICA_TASK = '9';
  process.env.ENTOMATICA_ATTEMPT = '2';
  process.env.ENTOMATICA_PROJECT = '/tmp/other';
  t.after(() => {
    for (const k of keys) {
      if (prev[k] === undefined) delete process.env[k];
      else process.env[k] = prev[k];
    }
  });

  const spawned = [];
  const origSpawn = cp.spawn;
  cp.spawn = (file, args, options) => {
    spawned.push({ args, options });
    return origSpawn(file, args, options);
  };
  t.after(() => { cp.spawn = origSpawn; });

  const s = await open(t, true, { command: '0.34.3' });
  const followSpawn = spawned.find((entry) => entry.args.includes('follow'));
  assert.ok(followSpawn, 'expected follow spawn');
  for (const k of keys) assert.equal(Object.hasOwn(followSpawn.options.env, k), false);
  assert.equal(followSpawn.options.env.ENTOMATICA_HOME, process.env.ENTOMATICA_HOME);

  const owner = s.client.spawnOwner(1, s.root, cliFile, 'antigravity');
  const panelSpawn = spawned.find((entry) => entry.args.includes('panel'));
  assert.ok(panelSpawn, 'expected panel spawn');
  for (const k of keys) assert.equal(Object.hasOwn(panelSpawn.options.env, k), false);
  assert.equal(panelSpawn.options.env.ENTOMATICA_HOME, process.env.ENTOMATICA_HOME);
  owner.child.emit('close', 0);

  s.client.openCliTerminal({ name: 'Test CLI', args: ['watch'] });
  const term = s.terminals.at(-1);
  assert.ok(term, 'expected terminal launch');
  assert.deepEqual(term.options.env, {
    ENTOMATICA_TASK: null,
    ENTOMATICA_ATTEMPT: null,
    ENTOMATICA_PROJECT: null,
  });

  assert.equal(process.env.ENTOMATICA_TASK, '9');
  assert.equal(process.env.ENTOMATICA_ATTEMPT, '2');
  assert.equal(process.env.ENTOMATICA_PROJECT, '/tmp/other');
});

test('Antigravity followPanels and reconcileInterruptedPanels hold running for downward agents/subcards without ancestor latching', async (t) => {
  const prevAgyHome = process.env.ENTOMATICA_AGY_HOME;
  const emptyAgy = fs.mkdtempSync(path.join(scratch, 'agy-empty-'));
  process.env.ENTOMATICA_AGY_HOME = emptyAgy;
  t.after(() => {
    if (prevAgyHome === undefined) delete process.env.ENTOMATICA_AGY_HOME;
    else process.env.ENTOMATICA_AGY_HOME = prevAgyHome;
  });

  const s = await open(t, true, { command: '0.34.3' });
  s.installed.add('google.google-antigravity');
  const convs = new Map([
    ['conv-parent', { running: false, waiting: false, killed: false, cancelled: false, failed: false, folders: [], title: 'Parent' }],
    ['conv-child', { running: false, waiting: false, killed: false, cancelled: false, failed: false, folders: [], title: 'Child' }],
  ]);
  s.client.agyPanel = {
    conversations: async () => convs,
    stop: async () => {},
    archive: async () => {},
  };
  s.fake.board.tasks = [
    { id: 1, title: 'Parent', provider: 'antigravity', place: 'panel', session: 'conv-parent', state: 'running', group: 'running', attention: 'idle', attempt: 1 },
    { id: 2, title: 'Child', provider: 'antigravity', place: 'panel', session: 'conv-child', state: 'running', group: 'running', attention: 'working', parent: 1, attempt: 1 },
  ];
  await s.say({ type: 'refresh' });
  await new Promise((r) => setTimeout(r, 30));

  const parentOwner = { id: 1, kind: 'antigravity', conversation: 'conv-parent', told: 'running', running: true, settle: 0, missing: 0, sending: 0, closing: false, gone: false, waiters: [], asked: [], child: { stdin: { write(line) { parentOwner.asked.push(JSON.parse(line)); } } } };
  const childOwner = { id: 2, kind: 'antigravity', conversation: 'conv-child', told: 'running', running: true, settle: 0, missing: 0, sending: 0, closing: false, gone: false, waiters: [], asked: [], child: { stdin: { write(line) { childOwner.asked.push(JSON.parse(line)); } } } };
  s.client.owners.set(1, parentOwner);
  s.client.owners.set(2, childOwner);

  // 1. Parent stays running while descendant child #2 is intrinsically active, and cancelled parent is NOT ended prematurely.
  convs.set('conv-parent', { running: false, waiting: false, killed: false, cancelled: true, failed: false, folders: [], title: 'Parent' });
  await s.client.followPanels();
  assert.equal(parentOwner.running, true);
  assert.equal(parentOwner.told, 'running');
  assert.ok(!parentOwner.asked.some((m) => m.end), 'cancelled parent must not end while child subcard is active');

  // 2. Anti-latch: parent #1 is working, but child #2 has finished its own work -> child MUST transition to idle.
  convs.set('conv-parent', { running: false, waiting: false, killed: false, cancelled: false, failed: false, folders: [], title: 'Parent' });
  s.fake.board.tasks[0].attention = s.client.board.tasks[0].attention = 'working';
  s.fake.board.tasks[1].attention = s.client.board.tasks[1].attention = 'idle';
  await s.client.followPanels();
  assert.equal(childOwner.running, false);
  assert.equal(childOwner.told, 'idle', 'active ancestor must never latch finished child tellState');

  // 3. Live subagent in feed.js keeps parent #1 running and schedules followSoon, then releases when completed.
  s.fake.board.tasks[0].attention = s.client.board.tasks[0].attention = 'idle';
  let wokeFollow = 0;
  const origFollowSoon = s.client.followSoon.bind(s.client);
  s.client.followSoon = (ms) => { wokeFollow += 1; return origFollowSoon(ms); };
  s.client.line(s.client.feed, { type: 'agents', id: 1, reset: true, agents: [{ id: 'a1', group: false, state: 'running' }], gone: [] });
  assert.ok(wokeFollow >= 1, 'agents running transition must poke followSoon');
  await s.client.followPanels();
  assert.equal(parentOwner.running, true);
  assert.equal(parentOwner.told, 'running');

  s.client.line(s.client.feed, { type: 'agents', id: 1, reset: false, agents: [{ id: 'a1', group: false, state: 'completed' }], gone: [] });
  await s.client.followPanels();
  assert.equal(parentOwner.running, false);
  assert.equal(parentOwner.told, 'idle', 'parent releases cleanly to idle once agents and descendants finish');

  // 4. reconcileInterruptedPanels does not resolve an interrupted parent to review while downward work is active.
  s.client.owners.clear();
  const origAttach = s.client.attachAntigravityOwner.bind(s.client);
  let attachArgs;
  s.client.attachAntigravityOwner = async (task, conv, opts) => { attachArgs = { id: task.id, conv, initialState: opts?.initialState }; return false; };
  s.client.agents.set(1, new Map([['a2', { id: 'a2', group: false, state: 'running' }]]));
  s.fake.board.tasks[0].state = s.client.board.tasks[0].state = 'interrupted';
  s.fake.board.tasks[0].group = s.client.board.tasks[0].group = 'needs-input';
  await s.client.reconcileInterruptedPanels();
  assert.deepEqual(attachArgs, { id: 1, conv: 'conv-parent', initialState: 'running' }, 'interrupted parent with active downward subagent re-attaches as running');
  assert.deepEqual(s.fake.sent('resolve'), [], 'must not resolve interrupted parent with active downward subagent');
  s.client.attachAntigravityOwner = origAttach;
  s.client.followSoon = origFollowSoon;
  clearTimeout(s.client.agyFollow);
  clearTimeout(s.client.reconcileTimer);
});

test('Resume focuses and resumes work across Antigravity, Codex (including Goal mode), Grok, CLI held/terminal (0.35.0 vs 0.30.0), and ticketed panels', async (t) => {
  const wait = (ms) => new Promise((r) => setTimeout(r, ms));
  const until = async (what, fn) => {
    for (let i = 0; i < 200 && !fn(); i += 1) await wait(10);
    assert.ok(fn(), what);
  };
  const home = process.env.ENTOMATICA_HOME;
  const codexAnn = path.join(home, 'codex-relay', `${process.pid}.json`);
  const grokAnn = path.join(home, 'grok-relay', `${process.pid}.json`);
  fs.mkdirSync(path.dirname(codexAnn), { recursive: true });
  fs.mkdirSync(path.dirname(grokAnn), { recursive: true });
  fs.writeFileSync(codexAnn, JSON.stringify({ relay: process.pid, window: process.pid, name: 'codex-stand-in', token: '0'.repeat(32) }));
  fs.writeFileSync(grokAnn, JSON.stringify({ relay: process.pid, window: process.pid, name: 'grok-stand-in', token: '1'.repeat(32) }));
  t.after(() => {
    fs.rmSync(path.dirname(codexAnn), { recursive: true, force: true });
    fs.rmSync(path.dirname(grokAnn), { recursive: true, force: true });
  });

  // 1. CLI held/terminal resume prompt gating: 0.35.0 passes --resume-prompt; 0.30.0 omits it.
  {
    const s = await open(t, true, { command: '0.35.0' });
    const rows = [
      { id: 1, title: 'Codex held', provider: 'codex', place: 'held', session: 'cx-1', state: 'review', group: 'review', attempt: 1, held: true, ready: true, needs: [] },
      { id: 2, title: 'Codex term', provider: 'codex', place: 'terminal', session: 'cx-2', state: 'failed', group: 'needs-input', attempt: 1, held: false, ready: true, needs: [] },
      { id: 3, title: 'Grok held', provider: 'grok', place: 'held', session: 'gk-1', state: 'done', group: 'done', attempt: 1, held: true, ready: true, needs: [] },
      { id: 4, title: 'Grok term', provider: 'grok', place: 'terminal', session: 'gk-2', state: 'review', group: 'review', attempt: 1, held: false, ready: true, needs: [] },
      { id: 5, title: 'Agy held', provider: 'antigravity', place: 'held', session: 'ag-1', state: 'done', group: 'done', attempt: 1, held: true, ready: true, needs: [] },
      { id: 6, title: 'Agy term', provider: 'antigravity', place: 'terminal', session: 'ag-2', state: 'review', group: 'review', attempt: 1, held: false, ready: true, needs: [] },
    ];
    s.fake.board.tasks.push(...rows);
    await s.say({ type: 'refresh' });
    for (const r of rows) await s.say({ type: 'resume', id: r.id });
    assert.deepEqual(
      s.terminals.map((term) => term.options.shellArgs.slice(2)),
      rows.map((r) => ['start', String(r.id), '--resume-prompt', 'Resume.']),
    );

    const old = await open(t, true, { command: '0.30.0' });
    old.fake.board.tasks.push({ id: 1, title: 'Codex old', provider: 'codex', place: 'held', session: 'cx-old', state: 'review', group: 'review', attempt: 1, held: true, ready: true, needs: [] });
    await old.say({ type: 'refresh' });
    await old.say({ type: 'resume', id: 1 });
    assert.deepEqual(old.terminals.map((term) => term.options.shellArgs.slice(2)), [['start', '1']]);
  }

  // 2. Antigravity panel: done unarchives + opens tab + focuses + sends "Resume."; running+idle without owner auto-attaches.
  {
    const s = await open(t, true, { command: '0.35.0' });
    s.installed.add('google.google-antigravity');
    await s.context.globalState.update('antigravityPanelAgreed', true);
    const hubPosts = [];
    const fileUri = (p) => 'file:///' + p.replace(/\\/g, '/').replace(/^\//, '');
    const summaries = {
      'conv-done': { status: 'CASCADE_RUN_STATUS_IDLE', annotations: { archived: true }, workspaces: [{ workspaceFolderAbsoluteUri: fileUri(s.root) }], trajectoryMetadata: { projectId: 'p1' } },
      'conv-live': { status: 'CASCADE_RUN_STATUS_IDLE', workspaces: [{ workspaceFolderAbsoluteUri: fileUri(s.root) }], trajectoryMetadata: { projectId: 'p1' } },
    };
    s.client.agyHost = {
      installed: (id) => s.installed.has(id),
      activate: async () => ({ port: 4100, csrfToken: 'tok' }),
      exportsIfActive: () => ({ port: 4100, csrfToken: 'tok' }),
      fileUri,
      sleep: async () => {},
      post: async (_url, _headers, body) => {
        const op = _url.split('/').pop();
        const req = JSON.parse(body);
        hubPosts.push({ op, req });
        if (op === 'GetAllCascadeTrajectories') return { status: 200, body: JSON.stringify({ trajectorySummaries: summaries }) };
        if (op === 'GetCascadeModelConfigData') return { status: 200, body: JSON.stringify({ clientModelConfigs: [{ modelId: 'gemini-4-neon-high', modelOrAlias: { model: 'NEON_HIGH' } }] }) };
        if (op === 'mint') return { status: 200, body: JSON.stringify({ bootstrapToken: 'bt-1' }) };
        return { status: 200, body: '{}' };
      },
    };
    const tabs = [];
    s.vscode.window.createWebviewPanel = (viewType, title, show, options) => {
      const tab = { viewType, title, show, options, active: true, revealed: 0, gone: [], told: [], webview: { html: '', postMessage: async (m) => void tab.told.push(m), onDidReceiveMessage: () => ({ dispose() {} }) } };
      tab.reveal = () => { tab.revealed += 1; tab.active = true; };
      tab.onDidDispose = (fn) => void tab.gone.push(fn);
      tab.dispose = () => tab.gone.forEach((fn) => fn());
      tabs.push(tab);
      return tab;
    };
    const agyDone = { id: 1, title: 'Agy done', provider: 'antigravity', place: 'panel', session: 'conv-done', state: 'done', group: 'done', attempt: 1, ready: true, needs: [] };
    const agyLive = { id: 2, title: 'Agy live', provider: 'antigravity', place: 'panel', session: 'conv-live', state: 'running', group: 'review', attention: 'idle', attempt: 1, ready: true, needs: [] };
    s.fake.board.tasks.push(agyDone, agyLive);
    await s.say({ type: 'refresh' });

    const pushBoard = () => s.fake.feeds[0]?.say({ type: 'board', trusted: true, board: JSON.parse(JSON.stringify(s.fake.board)) });
    const origFollow = s.fake.follow;
    const spawned = [];
    s.fake.follow = (args) => {
      if (!args.includes('panel')) return origFollow(args);
      const id = Number(args[args.indexOf('panel') + 1]);
      const task = s.fake.board.tasks.find((x) => x.id === id);
      const attach = args.includes('--attach');
      const child = fakeChild((line, me) => {
        if (line.conversation) {
          Object.assign(task, { state: 'running', group: 'review', ticket: false, session: line.conversation, attempt: attach ? task.attempt : task.attempt + 1 });
          me.say({ recorded: line.conversation });
          pushBoard();
        }
        if (line.state === 'idle' && task) { task.attention = 'idle'; pushBoard(); }
      });
      child.args = args;
      spawned.push(child);
      setImmediate(() => child.say({ ready: { task: id, attempt: attach ? task.attempt : task.attempt + 1, title: task.title, folder: s.root, project: s.root, prompt: '', conversation: task.session, permission_note: '' } }));
      return child;
    };

    await s.say({ type: 'resume', id: 1 });
    await until('agy done resumed and sent Resume.', () => hubPosts.some((p) => p.op === 'SendUserCascadeMessage' && p.req.cascadeId === 'conv-done'));
    assert.ok(hubPosts.some((p) => p.op === 'UpdateConversationAnnotations' && p.req.cascadeId === 'conv-done' && p.req.annotations.archived === false), 'archived Antigravity conversation must be unarchived on resume');
    assert.ok(tabs[0]?.told.some((m) => m.type === 'agyFocus'), 'Antigravity tab must be focused on resume');
    assert.equal(hubPosts.find((p) => p.op === 'SendUserCascadeMessage' && p.req.cascadeId === 'conv-done').req.items[0].text, 'Resume.');

    // Live running+idle task without a local owner auto-attaches, focuses, and sends "Resume.".
    assert.equal(s.client.owners.has(2), false);
    await s.say({ type: 'resume', id: 2 });
    await until('agy live auto-attached and sent Resume.', () => hubPosts.some((p) => p.op === 'SendUserCascadeMessage' && p.req.cascadeId === 'conv-live'));
    assert.ok(spawned.some((c) => c.args.includes('--attach') && c.args.includes('2')), 'running Antigravity panel without owner must auto-attach');
    assert.ok(tabs[1]?.told.some((m) => m.type === 'agyFocus'), 'attached Antigravity tab must be focused before sending');
    assert.equal(hubPosts.find((p) => p.op === 'SendUserCascadeMessage' && p.req.cascadeId === 'conv-live').req.items[0].text, 'Resume.');
  }

  // 3. Codex panel: done reopen focuses + sends Resume.; live without owner auto-attaches; Goal resume triggers { goal: 'resume' }.
  {
    const s = await open(t, true, { command: '0.35.0' });
    s.installed.add('openai.chatgpt');
    await s.context.globalState.update('codexPanelAgreed', true);
    s.config.chatgpt = { cliExecutable: path.join(home, 'entomatica-codex' + exe) };
    const cxDone = { id: 1, title: 'Codex done', provider: 'codex', place: 'panel', session: 'thr-done', state: 'done', group: 'done', attempt: 1, ready: true, needs: [] };
    const cxLive = { id: 2, title: 'Codex live', provider: 'codex', place: 'panel', session: 'thr-live', state: 'running', group: 'review', attention: 'idle', attempt: 1, ready: true, needs: [] };
    const cxGoal = { id: 3, title: 'Codex goal', provider: 'codex', place: 'panel', session: 'thr-goal', state: 'running', group: 'needs-input', attention: 'asked', attempt: 1, goal_mode: true, ready: true, needs: [] };
    const cxGoalReopen = { id: 4, title: 'Codex goal reopen', provider: 'codex', place: 'panel', session: 'thr-goal-2', state: 'review', group: 'review', attention: '', attempt: 1, goal_mode: true, ready: true, needs: [] };
    s.fake.board.tasks.push(cxDone, cxLive, cxGoal, cxGoalReopen);
    await s.say({ type: 'refresh' });

    const pushBoard = () => s.fake.feeds[0]?.say({ type: 'board', trusted: true, board: JSON.parse(JSON.stringify(s.fake.board)) });
    const origFollow = s.fake.follow;
    const ownersById = new Map();
    s.fake.follow = (args) => {
      if (!args.includes('panel')) return origFollow(args);
      const id = Number(args[args.indexOf('panel') + 1]);
      const task = s.fake.board.tasks.find((x) => x.id === id);
      const attach = args.includes('--attach');
      const child = fakeChild((line, me) => {
        if (typeof line.send === 'string') {
          task.attention = 'working';
          pushBoard();
          setImmediate(() => me.say({ sent: { turn: 't-res' } }));
        }
      });
      child.args = args;
      ownersById.set(id, child);
      setImmediate(() => {
        const nextAtt = attach ? task.attempt : task.attempt + 1;
        Object.assign(task, { state: 'running', group: 'review', ticket: false, attempt: nextAtt, attention: id === 3 ? 'asked' : 'idle' });
        pushBoard();
        child.say({ ready: { task: id, attempt: nextAtt, title: task.title, folder: s.root, project: s.root, prompt: '', conversation: task.session, permission_note: '' } });
        child.say({ open: { uri: `openai-codex://route/local/${task.session}`, editor: 'chatgpt.conversationEditor', thread: task.session } });
        if (id === 4) child.say({ goal: { status: 'paused', objective: 'Finish migration' } });
        child.say({ seen: true });
      });
      return child;
    };

    const opensFor = (thr) => s.executed.filter(([name, uri]) => name === 'vscode.openWith' && uri?.path === `/local/${thr}`).length;
    await s.say({ type: 'resume', id: 1 });
    await until('codex done reopened and sent Resume.', () => ownersById.get(1)?.asked.some((m) => m.send === 'Resume.'));
    assert.ok(opensFor('thr-done') >= 2, 'Codex done conversation must be opened and focused before sending Resume.');

    await s.say({ type: 'resume', id: 2 });
    await until('codex live auto-attached and sent Resume.', () => ownersById.get(2)?.asked.some((m) => m.send === 'Resume.'));
    assert.ok(ownersById.get(2).args.includes('--attach'));
    assert.ok(opensFor('thr-live') >= 1);

    // Goal badge resumeGoal on running paused goal without local owner auto-attaches + focuses + sends { goal: 'resume' }.
    s.client.codexGoals.set(3, { status: 'paused', objective: 'Ship it' });
    await s.say({ type: 'resumeGoal', id: 3, objective: 'Ship it' });
    await until('codex goal auto-attached and received resume', () => ownersById.get(3)?.asked.some((m) => m.goal === 'resume'));
    assert.ok(opensFor('thr-goal') >= 1);

    // Card Resume on running paused goal triggers { goal: 'resume' } instead of sending "Resume.".
    ownersById.get(3).asked.length = 0;
    await s.say({ type: 'resume', id: 3 });
    assert.deepEqual(ownersById.get(3).asked, [{ goal: 'resume' }]);

    // Reopening a Codex Goal task whose goal comes back paused triggers { goal: 'resume' }.
    await s.say({ type: 'resume', id: 4 });
    await until('codex goal reopen received { goal: resume }', () => ownersById.get(4)?.asked.some((m) => m.goal === 'resume'));
    assert.ok(!ownersById.get(4).asked.some((m) => m.send === 'Resume.'));
  }

  // 4. Grok panel: done reopen focuses + sends Resume.; live without owner auto-attaches; ticketed card sends once open.
  {
    const s = await open(t, true, { command: '0.35.0' });
    s.installed.add('pawelhuryn.grok-vscode-phuryn');
    s.config.grok = { cliPath: path.join(home, 'entomatica-grok' + exe) };
    const gkDone = { id: 1, title: 'Grok done', provider: 'grok', place: 'panel', session: 'gk-done', state: 'done', group: 'done', attempt: 1, ready: true, needs: [] };
    const gkLive = { id: 2, title: 'Grok live', provider: 'grok', place: 'panel', session: 'gk-live', state: 'running', group: 'review', attention: 'idle', attempt: 1, ready: true, needs: [] };
    const gkTicket = { id: 3, title: 'Grok ticket', provider: 'grok', place: 'panel', session: 'gk-ticket', state: 'starting', group: 'running', attention: '', attempt: 1, ticket: true, ready: true, needs: [] };
    s.fake.board.tasks.push(gkDone, gkLive, gkTicket);
    await s.say({ type: 'refresh' });

    const pushBoard = () => s.fake.feeds[0]?.say({ type: 'board', trusted: true, board: JSON.parse(JSON.stringify(s.fake.board)) });
    const origFollow = s.fake.follow;
    const ownersById = new Map();
    s.fake.follow = (args) => {
      if (!args.includes('panel')) return origFollow(args);
      const id = Number(args[args.indexOf('panel') + 1]);
      const task = s.fake.board.tasks.find((x) => x.id === id);
      const attach = args.includes('--attach');
      const child = fakeChild((line, me) => {
        if (typeof line.send === 'string') {
          task.attention = 'working';
          pushBoard();
          setImmediate(() => me.say({ sent: { session: task.session, id: 'ento-1' } }));
        }
      });
      child.args = args;
      ownersById.set(id, child);
      setImmediate(() => {
        const nextAtt = attach || id === 3 ? task.attempt : task.attempt + 1;
        Object.assign(task, { state: 'running', group: 'review', ticket: false, attempt: nextAtt, attention: 'idle' });
        pushBoard();
        child.say({ ready: { task: id, attempt: nextAtt, title: task.title, folder: s.root, project: s.root, prompt: '', conversation: task.session, permission_note: '' } });
        child.say({ open: { session: task.session, resume: true } });
        child.say({ seen: true });
      });
      return child;
    };

    const grokOpens = () => s.executed.filter(([name]) => name === 'grok.open').length;
    await s.say({ type: 'resume', id: 1 });
    await until('grok done reopened and sent Resume.', () => ownersById.get(1)?.asked.some((m) => m.send === 'Resume.'));
    assert.ok(grokOpens() >= 2, 'Grok panel must open and focus before sending Resume.');

    await s.say({ type: 'resume', id: 2 });
    await until('grok live auto-attached and sent Resume.', () => ownersById.get(2)?.asked.some((m) => m.send === 'Resume.'));
    assert.ok(ownersById.get(2).args.includes('--attach'));

    await s.say({ type: 'resume', id: 3 });
    await until('grok ticket opened and sent Resume.', () => ownersById.get(3)?.asked.some((m) => m.send === 'Resume.'));
    assert.ok(grokOpens() >= 3);
  }
});

test('account terminals use remote login only outside WSL, reuse open sign-ins and refresh on close', async (t) => {
  const s = await open(t, true, { command: '0.35.0' });
  const page = s.page();
  await page.tell({ type: 'ready' });
  s.answers.push('work', 'Log out', 'Sign out');
  const expectClear = (env) => {
    assert.equal(env.ENTOMATICA_TASK, null);
    assert.equal(env.ENTOMATICA_ATTEMPT, null);
    assert.equal(env.ENTOMATICA_PROJECT, null);
  };

  // Local login (remoteName: undefined) omits ENTOMATICA_REMOTE_LOGIN.
  s.vscode.env.remoteName = undefined;
  await page.tell({ type: 'accountLogin', provider: 'codex' });
  const localTerm = s.terminals.at(-1);
  assert.deepEqual(localTerm.options.shellArgs.slice(-4), ['login', '--provider', 'codex', '--pause']);
  assert.equal(localTerm.options.env.ENTOMATICA_REMOTE_LOGIN, undefined);
  expectClear(localTerm.options.env);
  await page.tell({ type: 'accountLogin', provider: 'codex' });
  await page.tell({ type: 'accountLogout', provider: 'codex' });
  assert.match(s.shown.warnings.at(-1), /Finish or close.*Sign in.*Sign out/);
  assert.equal(s.terminals.length, 1);
  s.closeTerminal(localTerm, 0);

  // Remote-SSH login and Add Account pass ENTOMATICA_REMOTE_LOGIN='1'.
  s.vscode.env.remoteName = 'ssh-remote';
  await page.tell({ type: 'accountLogin', provider: 'antigravity' });
  const sshTerm = s.terminals.at(-1);
  assert.deepEqual(sshTerm.options.shellArgs.slice(-4), ['login', '--provider', 'antigravity', '--pause']);
  assert.equal(sshTerm.options.env.ENTOMATICA_REMOTE_LOGIN, '1');
  expectClear(sshTerm.options.env);

  await page.tell({ type: 'accountAdd', provider: 'codex' });
  const addTerm = s.terminals.at(-1);
  assert.deepEqual(addTerm.options.shellArgs.slice(-6), ['login', '--provider', 'codex', '--account', 'work', '--pause']);
  assert.equal(addTerm.options.env.ENTOMATICA_REMOTE_LOGIN, '1');
  expectClear(addTerm.options.env);

  // Tunnel remote also sets ENTOMATICA_REMOTE_LOGIN='1'.
  s.vscode.env.remoteName = 'tunnel';
  await page.tell({ type: 'accountLogin', provider: 'codex' });
  const tunnelTerm = s.terminals.at(-1);
  assert.equal(tunnelTerm.options.env.ENTOMATICA_REMOTE_LOGIN, '1');
  expectClear(tunnelTerm.options.env);
  s.closeTerminal(tunnelTerm, 0);

  // Logout never sets ENTOMATICA_REMOTE_LOGIN even on ssh-remote.
  s.vscode.env.remoteName = 'ssh-remote';
  s.answers.length = 0;
  s.answers.push('Sign out');
  await page.tell({ type: 'accountLogout', provider: 'codex' });
  const outTerm = s.terminals.at(-1);
  assert.deepEqual(outTerm.options.shellArgs.slice(-4), ['logout', '--provider', 'codex', '--pause']);
  assert.equal(outTerm.options.env.ENTOMATICA_REMOTE_LOGIN, undefined);
  expectClear(outTerm.options.env);
  s.closeTerminal(outTerm, 0);

  // WSL shares localhost with the host so it omits ENTOMATICA_REMOTE_LOGIN.
  s.vscode.env.remoteName = 'wsl';
  await page.tell({ type: 'accountLogin', provider: 'codex' });
  const wslTerm = s.terminals.at(-1);
  assert.equal(wslTerm.options.env.ENTOMATICA_REMOTE_LOGIN, undefined);
  expectClear(wslTerm.options.env);

  // The command already checked this account. Closing should not ask the whole provider again.
  const feed = s.fake.feeds[0], before = feed.asked.length;
  s.closeTerminal(sshTerm, 0);
  await s.settle();
  assert.ok(feed.asked.slice(before).some((m) => m.type === 'refresh'));
  assert.deepEqual(s.fake.sent('account').filter((c) => c[1] === 'sync'), []);
});

test('Add account validates names and offers to reuse a matching sign-in only for this provider', async (t) => {
  const s = await open(t, true, { command: '0.35.2', accounts: [{ provider: 'claude', name: 'Work', found: true }] });
  const add = (provider) => s.say({ type: 'accountAdd', provider });
  s.answers.push(' work ', undefined);
  await add('claude');
  assert.match(s.shown.asked.at(-1).text, /Work is already/);
  assert.equal(s.terminals.length, 0);
  const check = s.shown.inputs.at(-1).validateInput;
  for (const bad of ['.secret', 'name.', '-option', 'a.lock', 'a.LOCK', 'CON.txt', 'lpt1', 'a b', 'x'.repeat(101)]) assert.ok(check(bad), bad);
  assert.equal(check('work+dev@example.com'), undefined);
  s.answers.push('WORK', 'Sign in');
  await add('claude');
  assert.deepEqual(s.terminals.at(-1).options.shellArgs.slice(-3), ['--account', 'Work', '--pause']);
  assert.deepEqual(s.fake.sent('account'), []);
  s.answers.push('work');
  await add('codex');
  assert.deepEqual(s.fake.sent('account'), [['account', 'new', 'work', '--provider', 'codex', '--json']]);
  assert.equal(s.terminals.length, 2);
  s.fake.refuse.set('account', 'Unable to make the folder');
  s.answers.push('unavailable');
  await add('grok');
  assert.match(s.shown.errors.at(-1), /Unable to make/);
  assert.equal(s.terminals.length, 2, 'a failed creation never starts login');
});

test('a removed account comes back through Add or the restore picker without opening a login terminal', async (t) => {
  const hidden = [{ provider: 'claude', name: 'Work', hidden: true }, { provider: 'grok', name: 'lab', hidden: true }, { provider: 'grok', name: '--help', hidden: true }];
  const s = await open(t, true, { command: '0.35.2', answers: { hidden } });
  s.answers.push('work');
  await s.say({ type: 'accountAdd', provider: 'claude' });
  assert.match(s.shown.info.at(-1), /Restored Work/);
  s.answers.push((items) => {
    assert.deepEqual(items.map((a) => a.label), ['Work', 'lab']);
    return items[1];
  });
  await s.say({ type: 'accountRestore' });
  assert.deepEqual(s.fake.sent('account').slice(-2), [['account', 'list', '--hidden', '--json'], ['account', 'restore', 'lab', '--provider', 'grok']]);
  assert.equal(s.terminals.length, 0);
});

test('an older command is never asked to move a discovered account as a fallback for hiding it', async (t) => {
  const s = await open(t, true, { command: '0.35.0', accounts: [{ provider: 'claude', name: 'work', found: true }] });
  await s.say({ type: 'accountRemove', provider: 'claude', account: 'work', managed: true });
  assert.match(s.shown.warnings.at(-1), /Update the Entomatica command/);
  assert.deepEqual(s.fake.sent('account'), []);
  s.fake.refuse.set('account', 'Unknown option --hidden');
  await s.say({ type: 'accountRestore' });
  assert.match(s.shown.warnings.at(-1), /Update.*restore/);
  assert.deepEqual(s.shown.errors, []);
  assert.equal(s.terminals.length, 0);
});

test('Remove explains the specific account, supports Undo and archives only on explicit confirmation', async (t) => {
  const accounts = [
    { provider: 'claude', name: 'work', found: true, managed: false, dir: 'studio' },
    { provider: 'codex', name: 'work', found: true, managed: true },
    { provider: 'grok', name: 'alias', managed: false },
  ];
  const s = await open(t, true, { command: '0.35.2', accounts });
  const remove = (provider, account = 'work') => s.say({ type: 'accountRemove', provider, account, managed: true });
  await remove('claude', '');
  await remove('claude', '--bad');
  assert.equal(s.shown.asked.length, 0);
  await remove('claude');
  assert.deepEqual(s.shown.asked.at(-1).buttons, ['Remove from list']);
  assert.match(s.shown.asked.at(-1).detail, /keeps your login/);
  assert.deepEqual(s.fake.sent('account'), []);
  s.fake.answers.hidden = [{ ...accounts[0], hidden: true }];
  s.answers.push('Remove from list', 'Undo');
  await remove('claude');
  assert.deepEqual(s.fake.sent('account'), [
    ['account', 'remove', 'work', '--provider', 'claude', '--hide'],
    ['account', 'list', '--hidden', '--json'],
    ['account', 'restore', 'work', '--provider', 'claude'],
  ]);
  for (const hidden of [[], [{ ...accounts[0], hidden: true, dir: 'other' }]]) {
    s.fake.answers.hidden = hidden;
    s.answers.push('Remove from list', 'Undo');
    await remove('claude');
    assert.deepEqual(s.fake.sent('account').at(-1), ['account', 'list', '--hidden', '--json'], 'a stale Undo cannot restore a different folder or an already restored account');
  }
  s.answers.push('Remove from list');
  await remove('grok', 'alias');
  assert.deepEqual(s.fake.sent('account').at(-1), ['account', 'remove', 'alias', '--provider', 'grok', '--hide']);
  assert.equal(s.terminals.length, 0);
  s.client.usage = [{ provider: 'codex', accounts: ['work'], default: true }];
  await remove('codex');
  assert.deepEqual(s.shown.asked.at(-1).buttons, ['Remove from list']);
  assert.match(s.shown.asked.at(-1).detail, /computer’s sign-in/);
  s.client.usage = [];
  s.client.board.tasks.push({ id: 1, provider: 'codex', account: 'work', state: 'running' });
  await remove('codex');
  assert.deepEqual(s.shown.asked.at(-1).buttons, ['Remove from list']);
  s.client.board.tasks.pop();
  s.answers.push('Sign out and archive');
  await remove('codex');
  assert.match(s.shown.asked.at(-1).detail, /moves the folder/);
  assert.deepEqual(s.terminals.at(-1).options.shellArgs.slice(2), ['account', 'remove', 'work', '--provider', 'codex', '--logout', '--pause']);
});

test('isGitAuthFinishError classifies Git auth/credential failures accurately without false positives on non-auth errors', () => {
  const { isGitAuthFinishError } = require('../host/finish.js');
  const authErrors = [
    [
      'Finish stopped while pushing: Git could not fetch origin/main. Without --push, finish asks the remote for nothing',
      "fatal: Unable to persist credentials with the 'wincredman' credential store.",
      'bash: line 1: /dev/tty: No such device or address',
      'error: failed to execute prompt script (exit code 1)',
      "fatal: could not read Username for 'https://github.com': No such file or directory",
    ].join('\n'),
    "fatal: could not read Username for 'https://github.com': terminal prompts disabled",
    "fatal: could not read Password for 'https://user@example.com': terminal prompts disabled",
    "remote: Invalid username or token. Password authentication is not supported for Git operations.\nfatal: Authentication failed for 'https://github.com/org/repo.git/'",
    'remote: Support for password authentication was removed on August 13, 2021.',
    'git@github.com: Permission denied (publickey).',
    'Permission denied (publickey,keyboard-interactive).',
    'Host key verification failed.\nfatal: Could not read from remote repository.',
    'fatal: Cannot prompt because user interactivity has been disabled. (GCM_INTERACTIVE=never)',
    'git-credential-manager: failed to open interactive prompt',
    'Could not open a connection to your authentication agent.',
    'Logon failed, use ctrl+c to cancel basic credential prompt.',
    'Finish stopped while pushing: Git could not authenticate non-interactively. Run entomatica finish 1 --push in an interactive terminal.',
  ];
  for (const sample of authErrors) {
    assert.equal(isGitAuthFinishError(sample), true, `expected auth error: ${sample}`);
  }

  const nonAuthErrors = [
    '',
    null,
    undefined,
    'Finish stopped while pushing: ! [rejected] main -> main (non-fast-forward)',
    'Finish stopped while pushing: remote: error: GH006: Protected branch update failed for refs/heads/main.',
    'Finish stopped while pushing: origin/main and main have unrelated Git histories',
    'Finish stopped while pushing: main follows no branch on a remote',
    "Finish stopped while merging the project's branch into the task's: main and entomatica/1 changed the same places: a.js",
    'Finish stopped while running the checks: Check 1 failed (bash: /dev/tty: No such device or address)',
    'Finish stopped while running the checks: test_auth expected Authentication failed',
    'Finish stopped while checking the task: Task #1 has no branch.',
    'Finish stopped while committing the work: secret-like file .env',
    'Finish stopped while pushing: The remote refused the push and the work is on this computer.',
  ];
  for (const sample of nonAuthErrors) {
    assert.equal(isGitAuthFinishError(sample), false, `expected non-auth error: ${String(sample)}`);
  }
});

test('Finish auth failures enable Finish in Terminal via notification and webview, scrub session env, preserve verdict, and enforce security guards', async (t) => {
  const s = await open(t, true, { command: '0.35.0' });
  const page = s.page();
  await page.tell({ type: 'ready' });
  await page.tell({ type: 'add', title: 'Remote push task', worktree: true, provider: 'claude', place: 'panel', prompt: 'Work' });
  await page.tell({ type: 'add', title: 'Project folder task', worktree: false, provider: 'claude', place: 'panel', prompt: 'Local' });
  Object.assign(s.fake.board.tasks[0], { state: 'review', group: 'review', isolated: true, attempt: 1 });
  Object.assign(s.fake.board.tasks[1], { state: 'review', group: 'review', isolated: false, attempt: 1 });
  await page.tell({ type: 'refresh' });
  s.vscode.workspace.isTrusted = true;

  const prevLower = process.env.entomatica_task;
  process.env.entomatica_task = '99';
  t.after(() => {
    if (prevLower === undefined) delete process.env.entomatica_task;
    else process.env.entomatica_task = prevLower;
  });

  const failFinishWith = (stderr) => {
    s.fake.spawn = () => {
      const child = fakeChild();
      setImmediate(() => {
        child.stderr.emit('data', stderr + '\n');
        child.emit('close', 1);
      });
      return child;
    };
  };

  // 1. Real wincredman + /dev/tty trace sets canFinishInTerminal + canFinishLocal and opens terminal from notification click.
  const wincredTrace = [
    'Finish stopped while pushing: Git could not fetch origin/main. Without --push, finish asks the remote for nothing',
    "fatal: Unable to persist credentials with the 'wincredman' credential store.",
    'bash: line 1: /dev/tty: No such device or address',
    'error: failed to execute prompt script (exit code 1)',
    "fatal: could not read Username for 'https://github.com': No such file or directory",
  ].join('\n');
  failFinishWith(wincredTrace);
  s.answers.push('Finish in Terminal');
  await page.tell({ type: 'finish', id: 1 });
  await s.settle();

  const wincredAsked = s.shown.asked.at(-1);
  assert.deepEqual(wincredAsked.buttons, ['Finish in Terminal', 'Finish, no push', 'Show Output']);
  assert.match(wincredAsked.text, /Git could not authenticate non-interactively/);
  const finishLogEvents = page.posted.filter((m) => m.type === 'finishLog' && m.id === 1);
  const failedLogMsg = finishLogEvents.find((m) => m.log && m.log.ok === false);
  assert.ok(failedLogMsg, 'finishLog failure posted to webview');
  assert.equal(failedLogMsg.log.canFinishInTerminal, true);
  assert.equal(failedLogMsg.log.canFinishLocal, true);
  assert.equal(failedLogMsg.log.canMarkDone, false);

  assert.equal(s.terminals.length, 1, 'clicking Finish in Terminal creates one guarded terminal');
  const term1 = s.terminals[0];
  assert.equal(term1.options.name, 'Entomatica Finish #1');
  assert.equal(term1.options.shellPath, cliFile);
  assert.deepEqual(term1.options.shellArgs, ['--project', s.root, 'finish', '1', '--push', '--stop', '--verbose', '--kill-helpers']);
  assert.equal(term1.options.cwd, s.root);
  assert.equal(term1.options.isTransient, true);
  assert.equal(term1.options.env.ENTOMATICA_TASK, null);
  assert.equal(term1.options.env.ENTOMATICA_ATTEMPT, null);
  assert.equal(term1.options.env.ENTOMATICA_PROJECT, null);
  assert.equal(term1.options.env.entomatica_task, null);
  assert.equal(s.client.finishLogs.has(1), false, 'launching Finish in Terminal clears stale finishLog');
  assert.equal(page.last('finishLog').log, null);

  // Closing the Finish terminal posts ended and wakes the feed.
  const endedBefore = page.posted.filter((m) => m.type === 'ended' && m.id === 1).length;
  const wakesBefore = s.fake.feeds[0].asked.filter((m) => m.type === 'wake').length;
  s.closeTerminal(term1, 0);
  await s.settle();
  assert.equal(page.posted.filter((m) => m.type === 'ended' && m.id === 1).length, endedBefore + 1);
  assert.ok(s.fake.feeds[0].asked.filter((m) => m.type === 'wake').length > wakesBefore);

  // 2. Other auth errors also set canFinishInTerminal: true and canFinishLocal: true.
  for (const err of [
    "Finish stopped while pushing: fatal: could not read Username for 'https://github.com': terminal prompts disabled",
    "Finish stopped while pushing: fatal: Authentication failed for 'https://github.com/org/repo.git/'",
    'Finish stopped while pushing: git@github.com: Permission denied (publickey).',
    'Finish stopped while pushing: Host key verification failed.\nfatal: Could not read from remote repository.',
  ]) {
    failFinishWith(err);
    s.answers.push('Show Output');
    await page.tell({ type: 'finish', id: 1 });
    await s.settle();
    const entry = s.client.finishLogs.get(1);
    assert.equal(entry?.canFinishInTerminal, true, `canFinishInTerminal for: ${err}`);
    assert.equal(entry?.canFinishLocal, true, `canFinishLocal for: ${err}`);
    assert.deepEqual(s.shown.asked.at(-1).buttons, ['Finish in Terminal', 'Finish, no push', 'Show Output']);
  }

  // 3. Non-auth push errors set canFinishLocal: true and canFinishInTerminal: false.
  for (const err of [
    'Finish stopped while pushing: ! [rejected] main -> main (non-fast-forward)',
    'Finish stopped while pushing: remote: error: GH006: Protected branch update failed for refs/heads/main.',
    'Finish stopped while pushing: origin/main and main have unrelated Git histories',
    'Finish stopped while pushing: main follows no branch on a remote',
  ]) {
    failFinishWith(err);
    s.answers.push('Show Output');
    await page.tell({ type: 'finish', id: 1 });
    await s.settle();
    const entry = s.client.finishLogs.get(1);
    assert.equal(entry?.canFinishLocal, true, `canFinishLocal for: ${err}`);
    assert.equal(entry?.canFinishInTerminal, false, `canFinishInTerminal must be false for: ${err}`);
    assert.deepEqual(s.shown.asked.at(-1).buttons, ['Finish, no push', 'Show Output', 'Fix Error\u2026']);
  }

  // 4. Local-only finish (push: false) never sets canFinishInTerminal even if stderr mentions /dev/tty.
  failFinishWith('bash: /dev/tty: No such device or address');
  s.answers.push('Show Output');
  await s.client.finishReview(1, { push: false });
  await s.settle();
  assert.equal(s.client.finishLogs.get(1)?.canFinishInTerminal, false);

  // 5. Webview { type: 'finishInTerminal', id } launches terminal and preserves verdict from failed Finish.
  failFinishWith(wincredTrace);
  s.answers.push('Show Output');
  await s.client.finishReview(1, { push: true, verdict: 'pass' });
  await s.settle();
  assert.equal(s.client.finishLogs.get(1)?.verdict, 'pass');
  const termsBefore = s.terminals.length;
  await page.tell({ type: 'finishInTerminal', id: 1 });
  assert.equal(s.terminals.length, termsBefore + 1);
  assert.deepEqual(s.terminals.at(-1).options.shellArgs, ['--project', s.root, 'finish', '1', '--push', '--pass', '--stop', '--verbose', '--kill-helpers']);

  // Older CLI (<0.26.0) omits --verbose and --kill-helpers.
  const prevCmd = s.client.command;
  s.client.command = '0.25.0';
  await page.tell({ type: 'finishInTerminal', id: 1, verdict: 'miss' });
  assert.deepEqual(s.terminals.at(-1).options.shellArgs, ['--project', s.root, 'finish', '1', '--push', '--miss', '--stop']);
  s.client.command = prevCmd;

  // 6. Security guards: untrusted workspace, workspace entomatica.path overrides, unsafe chars/${...}, non-isolated task.
  failFinishWith(wincredTrace);
  s.answers.push('Show Output');
  await page.tell({ type: 'finish', id: 1 });
  await s.settle();
  assert.equal(s.client.finishLogs.has(1), true);

  for (const trustVal of [false, undefined]) {
    s.vscode.workspace.isTrusted = trustVal;
    const beforeTerms = s.terminals.length;
    const beforeWarns = s.shown.warnings.length;
    await page.tell({ type: 'finishInTerminal', id: 1 });
    assert.equal(s.terminals.length, beforeTerms, `untrusted workspace (${String(trustVal)}) must not open terminal`);
    assert.equal(s.shown.warnings.length, beforeWarns + 1);
    assert.match(s.shown.warnings.at(-1), /trusted project/);
    assert.equal(s.client.finishLogs.has(1), true, 'rejected launch keeps finishLog');
  }
  s.vscode.workspace.isTrusted = true;

  const origGetConfig = s.vscode.workspace.getConfiguration;
  for (const overrideField of ['workspaceValue', 'workspaceFolderValue', 'workspaceRemoteValue', 'workspaceFolderRemoteValue']) {
    s.vscode.workspace.getConfiguration = (section) => {
      const base = origGetConfig(section);
      if (section !== 'entomatica') return base;
      return { ...base, inspect: (key) => (key === 'path' ? { key, globalValue: cliFile, [overrideField]: '/evil/entomatica' } : base.inspect(key)) };
    };
    const beforeTerms = s.terminals.length;
    const beforeWarns = s.shown.warnings.length;
    await page.tell({ type: 'finishInTerminal', id: 1 });
    assert.equal(s.terminals.length, beforeTerms, `${overrideField} override must not open terminal`);
    assert.equal(s.shown.warnings.length, beforeWarns + 1);
    assert.match(s.shown.warnings.at(-1), /workspace override for entomatica\.path/);
    assert.equal(s.client.finishLogs.has(1), true);
  }
  s.vscode.workspace.getConfiguration = origGetConfig;

  const origRoot = s.client.root.bind(s.client);
  for (const badRoot of ['/tmp/${workspaceFolder}/proj', '/tmp/proj\nbad']) {
    s.client.root = () => badRoot;
    const beforeTerms = s.terminals.length;
    const beforeWarns = s.shown.warnings.length;
    await page.tell({ type: 'finishInTerminal', id: 1 });
    assert.equal(s.terminals.length, beforeTerms, `unsafe root ${JSON.stringify(badRoot)} must not open terminal`);
    assert.equal(s.shown.warnings.length, beforeWarns + 1);
    assert.match(s.shown.warnings.at(-1), /control characters or editor variables/);
    assert.equal(s.client.finishLogs.has(1), true);
  }
  s.client.root = origRoot;

  // Non-isolated task is refused cleanly without opening a terminal.
  const termsBeforeNonIso = s.terminals.length;
  await page.tell({ type: 'finishInTerminal', id: 2 });
  assert.equal(s.terminals.length, termsBeforeNonIso);
  assert.match(s.shown.info.at(-1), /works in the project folder/);
});

test('card finishStopView renders Finish in Terminal as primary button on auth failures and keeps Finish, no push primary on non-auth push failures', () => {
  const vm = require('vm');
  const cardSrc = fs.readFileSync(path.join(__dirname, '..', 'media', 'board', 'card.js'), 'utf8').replace(/\r\n/g, '\n');
  const extract = (start) => {
    const at = cardSrc.indexOf('\n' + start);
    assert.ok(at >= 0, start);
    const rest = cardSrc.slice(at + 1);
    return start.startsWith('function') ? rest.slice(0, rest.indexOf('\n}\n') + 3) : rest.slice(0, rest.indexOf('\n') + 1);
  };
  const renderStop = ({ finishLogs = {}, detailFinish = null, isolated = true } = {}) => {
    const buttons = [];
    const recordBtn = (label, type, title, kind) => {
      const btn = { label, type, title, kind };
      buttons.push(btn);
      return btn;
    };
    const context = vm.createContext({
      state: { finishLogs, conflicts: null, pendingFinishes: {} },
      detailOf: () => (detailFinish ? { finish: detailFinish } : null),
      el: (_tag, _props, ...kids) => ({ kids }),
      icon: () => null,
      clock: () => '12:00',
      send() {},
      button: (label, _fn, title, kind) => recordBtn(label, 'button', title, kind),
      taskAction: (_t, label, type, title, kind) => recordBtn(label, type, title, kind),
      carryOnButton: (_t, label, _from, title, kind) => recordBtn(label, 'carryOn', title, kind),
      finishing: () => true,
      handing: () => true,
      landed: () => false,
      changesOf: () => null,
      renderOwnSet: new Set(),
    });
    vm.runInContext([
      'let conflictsRef',
      'const REMOTE_FINISH_RE',
      'function conflictOf',
      'function conflictFixed',
      'function finishStopped',
      'function finishStopView',
    ].map(extract).join('\n'), context);
    context.finishStopView({ id: '1', n: 1, isolated, state: 'review', runs: 1, sessionId: 'sess-1' });
    return buttons;
  };

  // Host flagged canFinishInTerminal: true -> Finish in Terminal is primary (b-pri), Finish, no push is secondary (b-sec).
  const authBtns = renderStop({
    finishLogs: {
      1: {
        ok: false, at: 100, error: "fatal: Unable to persist credentials with the 'wincredman' credential store.",
        canFinishInTerminal: true, canFinishLocal: true, canMarkDone: false,
      },
    },
  });
  const termBtn = authBtns.find((b) => b.label === 'Finish in Terminal');
  const localBtn = authBtns.find((b) => b.label === 'Finish, no push');
  assert.ok(termBtn, 'Finish in Terminal button rendered');
  assert.equal(termBtn.type, 'finishInTerminal');
  assert.equal(termBtn.kind, 'b-pri');
  assert.match(termBtn.title, /integrated terminal.*authenticate and push/i);
  assert.ok(localBtn, 'Finish, no push button rendered');
  assert.equal(localBtn.kind, 'b-sec');

  // Host flagged canFinishInTerminal: false, canFinishLocal: true -> no Finish in Terminal; Finish, no push is primary (b-pri).
  const nonAuthBtns = renderStop({
    finishLogs: {
      1: {
        ok: false, at: 100, error: 'Finish stopped while pushing: ! [rejected] main -> main (non-fast-forward)',
        canFinishInTerminal: false, canFinishLocal: true, canMarkDone: false,
      },
    },
  });
  assert.equal(nonAuthBtns.some((b) => b.label === 'Finish in Terminal'), false);
  assert.equal(nonAuthBtns.find((b) => b.label === 'Finish, no push')?.kind, 'b-pri');

  // Persisted detail.finish after window reload (no finishLogs in memory) still detects remote auth error.
  const reloadedAuthBtns = renderStop({
    detailFinish: {
      ok: false, at: 100,
      text: "Finish stopped while pushing: fatal: Unable to persist credentials with the 'wincredman' credential store.\nbash: line 1: /dev/tty: No such device or address",
    },
  });
  assert.equal(reloadedAuthBtns.find((b) => b.label === 'Finish in Terminal')?.kind, 'b-pri');
  assert.equal(reloadedAuthBtns.find((b) => b.label === 'Finish, no push')?.kind, 'b-sec');

  // Persisted check failure mentioning /dev/tty must NOT show Finish in Terminal or Finish, no push.
  const checkBtns = renderStop({
    detailFinish: {
      ok: false, at: 100,
      text: 'Finish stopped while running the checks: Check 1 failed: bash: /dev/tty: No such device or address',
    },
  });
  assert.equal(checkBtns.some((b) => b.label === 'Finish in Terminal'), false);
  assert.equal(checkBtns.some((b) => b.label === 'Finish, no push'), false);
});
