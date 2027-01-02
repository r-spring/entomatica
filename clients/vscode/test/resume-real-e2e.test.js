'use strict';
// Real-binary headless end-to-end Resume verification:
// drives the REAL compiled `entomatica`, `entomatica-claude`, `entomatica-codex`, and
// `entomatica-grok` binaries through the REAL VS Code extension host `Client` with ZERO mocks
// on child_process. Only lightweight stand-in provider programs (never real provider CLIs or
// networks) and a local 127.0.0.1 HTTP stand-in for Antigravity's RPC server are used.
const test = require('node:test');
const assert = require('node:assert/strict');
const cp = require('node:child_process');
const fs = require('node:fs');
const http = require('node:http');
const os = require('node:os');
const path = require('node:path');
const Module = require('module');
const { DatabaseSync } = require('node:sqlite');

const WINDOWS = process.platform === 'win32';
const EXE = WINDOWS ? '.exe' : '';
const OPEN_PANEL = 'claude-vscode.editor.open';

function execTmpRoot() {
  if (WINDOWS) return os.tmpdir();
  for (const base of [os.tmpdir(), '/var/tmp', __dirname]) {
    const probe = path.join(base, `.ento-e2e-${process.pid}-${Date.now()}`);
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

function realBins() {
  const named = process.env.ENTOMATICA_TEST_COMMAND;
  const cli = named && named !== '1'
    ? named
    : path.join(named ? path.join(os.homedir(), '.cargo', 'bin') : path.join(__dirname, '..', '..', '..', 'target', 'debug'), 'entomatica' + EXE);
  if (!fs.existsSync(cli)) return null;
  const ver = cp.spawnSync(cli, ['--version'], { encoding: 'utf8', windowsHide: true }).stdout || '';
  if (!named && !ver.trim().endsWith(' ' + require('../package.json').version)) return null;
  const dir = path.dirname(cli);
  const bins = {
    cli,
    claude: path.join(dir, 'entomatica-claude' + EXE),
    codex: path.join(dir, 'entomatica-codex' + EXE),
    grok: path.join(dir, 'entomatica-grok' + EXE),
  };
  for (const file of Object.values(bins)) if (!fs.existsSync(file)) return null;
  return bins;
}

const STAND_IN_JS = String.raw`'use strict';
const cp = require('node:child_process');
const fs = require('node:fs');
const path = require('node:path');
const readline = require('node:readline');

const name = process.argv[2];
const args = process.argv.slice(3);
const record = process.env.E2E_RECORD;
const task = process.env.ENTOMATICA_TASK || 'none';

if (args.includes('--version') || args.includes('--help') || args.includes('-V') || args.includes('-h')) {
  process.stdout.write(name + ' stand-in 0.0.0\n');
  process.exit(0);
}

function writeJson(file, value) {
  const dst = path.join(record, file);
  const tmp = dst + '.' + process.pid + '.tmp';
  fs.writeFileSync(tmp, JSON.stringify(value));
  fs.renameSync(tmp, dst);
}

function appendJson(file, value) {
  fs.appendFileSync(path.join(record, file), JSON.stringify(value) + '\n');
}

function argValue(flag) {
  const i = args.indexOf(flag);
  return i >= 0 ? args[i + 1] : undefined;
}

function splitHookCommand(raw) {
  const s = String(raw || '').trim();
  const m = /^(?:"([^"]+)"|'([^']+)'|(\S+))(?:\s+(.*))?$/.exec(s);
  if (!m) return null;
  const exe = m[1] ?? m[2] ?? m[3];
  const rest = (m[4] || '').trim();
  const restArgs = rest ? (rest.match(/"[^"]*"|'[^']*'|\S+/g) || []).map((t) => t.replace(/^["']|["']$/g, '')) : [];
  return { exe, args: restArgs };
}

function runClaudeHook(event) {
  const settingsFile = argValue('--settings');
  if (!settingsFile) return;
  const settings = JSON.parse(fs.readFileSync(settingsFile, 'utf8'));
  const entry = settings?.hooks?.[event.hook_event_name]?.[0]?.hooks?.[0];
  if (!entry) return;
  let res;
  if (Array.isArray(entry.args)) {
    res = cp.spawnSync(entry.command, entry.args, { input: JSON.stringify(event), encoding: 'utf8', windowsHide: true });
  } else if (process.platform === 'win32') {
    const parsed = splitHookCommand(entry.command);
    if (!parsed) return;
    res = cp.spawnSync(parsed.exe, parsed.args, { input: JSON.stringify(event), encoding: 'utf8', windowsHide: true });
  } else {
    res = cp.spawnSync('/bin/sh', ['-c', entry.command], { input: JSON.stringify(event), encoding: 'utf8' });
  }
  if (res.status !== 0) process.stderr.write(res.stderr || '');
}

if (name === 'codex' && args.includes('--analytics-default-enabled')) {
  let goal = { threadId: 'thr-goal-1', objective: 'Ship goal', status: 'paused', tokensUsed: 1200, timeUsedSeconds: 90, tokenBudget: 5000 };
  let turnSeq = 0;
  const send = (m) => process.stdout.write(JSON.stringify(m) + '\n');
  const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
  rl.on('line', (line) => {
    if (!line.trim()) return;
    let m;
    try { m = JSON.parse(line); } catch { return; }
    appendJson('codex-server.jsonl', m);
    const id = m.id;
    switch (m.method) {
      case 'initialize': send({ jsonrpc: '2.0', id, result: { userAgent: 'codex-e2e' } }); break;
      case 'thread/start': send({ jsonrpc: '2.0', id, result: { thread: { id: 'thr-new-1' } } }); break;
      case 'thread/name/set': send({ jsonrpc: '2.0', id, result: {} }); break;
      case 'thread/resume': send({ jsonrpc: '2.0', id, result: { thread: { id: m.params?.threadId || '' } } }); break;
      case 'turn/start': {
        const turnId = 'turn-' + (++turnSeq);
        const tid = m.params?.threadId || '';
        send({ jsonrpc: '2.0', id, result: { turn: { id: turnId } } });
        send({ jsonrpc: '2.0', method: 'turn/started', params: { threadId: tid, turn: { id: turnId } } });
        break;
      }
      case 'thread/goal/get':
        send({ jsonrpc: '2.0', id, result: { goal: { ...goal, threadId: m.params?.threadId || goal.threadId } } });
        break;
      case 'thread/goal/set':
        goal = {
          ...goal,
          threadId: m.params?.threadId || goal.threadId,
          ...(typeof m.params?.status === 'string' ? { status: m.params.status } : {}),
          ...(typeof m.params?.objective === 'string' ? { objective: m.params.objective } : {}),
        };
        send({ jsonrpc: '2.0', id, result: { goal } });
        break;
      case 'test/turn-complete':
        send({ jsonrpc: '2.0', method: 'turn/completed', params: { threadId: m.params?.threadId || '', turn: { id: 'turn-' + turnSeq, status: 'completed', items: [] } } });
        break;
      default:
        if (id !== undefined) send({ jsonrpc: '2.0', id, result: {} });
        break;
    }
  });
  return;
}

if (name === 'grok' && args.includes('stdio')) {
  let newSeq = 0;
  const send = (m) => process.stdout.write(JSON.stringify(m) + '\n');
  send({ jsonrpc: '2.0', method: 'stand-in/ready' });
  const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
  rl.on('line', (line) => {
    if (!line.trim()) return;
    let m;
    try { m = JSON.parse(line); } catch { return; }
    appendJson('grok-server.jsonl', m);
    const id = m.id;
    const sid = m.params?.sessionId;
    switch (m.method) {
      case 'initialize': send({ jsonrpc: '2.0', id, result: { protocolVersion: 1 } }); break;
      case 'session/new': send({ jsonrpc: '2.0', id, result: { sessionId: 'new-' + (++newSeq) } }); break;
      case 'session/load':
        send({ jsonrpc: '2.0', method: 'session/update', params: { sessionId: sid, update: { sessionUpdate: 'user_message_chunk', content: { type: 'text', text: 'prev' } } } });
        send({ jsonrpc: '2.0', id, result: { modes: null, loadedCwd: m.params?.cwd } });
        break;
      case 'session/prompt':
        send({ jsonrpc: '2.0', id, result: { stopReason: 'end_turn', _got: m.params?.prompt?.[0]?.text } });
        break;
      case 'session/cancel':
        send({ jsonrpc: '2.0', method: 'stand-in/cancelled', params: { sessionId: sid } });
        break;
      default:
        if (id !== undefined) send({ jsonrpc: '2.0', id, result: {} });
        break;
    }
  });
  return;
}

if (name === 'claude' && argValue('--input-format')) {
  const resumed = argValue('--resume') || 'claude-panel-sess';
  writeJson('claude-panel-start-' + task + '.json', { args, task, attempt: process.env.ENTOMATICA_ATTEMPT || '' });
  if (argValue('--resume')) {
    runClaudeHook({ hook_event_name: 'SessionStart', source: 'resume', session_id: resumed });
  }
  const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
  rl.on('line', (line) => {
    if (!line.trim()) return;
    let parsed;
    try { parsed = JSON.parse(line); } catch { parsed = { raw: line }; }
    appendJson('claude-panel-stdin-' + task + '.jsonl', parsed);
  });
  return;
}

writeJson(name + '-start-' + task + '.json', { args, task, attempt: process.env.ENTOMATICA_ATTEMPT || '', cwd: process.cwd() });
process.stdout.write(name + '-ready\n');
if (name === 'claude') {
  const resumed = argValue('--resume');
  runClaudeHook({ hook_event_name: 'SessionStart', source: resumed ? 'resume' : 'startup', session_id: resumed || 'claude-cli-sess' });
}
const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
rl.on('line', (line) => {
  const clean = line.replace(/\x1b\[200~/g, '').replace(/\x1b\[201~/g, '').trim();
  if (!clean) return;
  if (clean === 'quit') process.exit(0);
  appendJson(name + '-typed-' + task + '.jsonl', clean);
  process.stdout.write('got ' + clean + '\n');
});
`;

function writeStandIns(dir, scriptPath) {
  fs.mkdirSync(dir, { recursive: true });
  fs.writeFileSync(scriptPath, STAND_IN_JS, 'utf8');
  const out = {};
  for (const name of ['claude', 'codex', 'grok', 'agy']) {
    if (WINDOWS) {
      const modDir = path.join(dir, 'node_modules', 'stand-in');
      fs.mkdirSync(modDir, { recursive: true });
      const shimJs = path.join(modDir, `${name}.js`);
      fs.writeFileSync(
        shimJs,
        `process.argv.splice(2, 0, ${JSON.stringify(name)});\nrequire(${JSON.stringify(scriptPath)});\n`,
        'utf8',
      );
      const file = path.join(dir, `${name}.cmd`);
      fs.writeFileSync(
        file,
        `@ECHO off\r\nSETLOCAL\r\nSET "dp0=%~dp0"\r\n"${process.execPath}" "%dp0%\\node_modules\\stand-in\\${name}.js" %*\r\n`,
        'utf8',
      );
      out[name] = file;
    } else {
      const file = path.join(dir, name);
      fs.writeFileSync(file, `#!/bin/sh\nexec "${process.execPath}" "${scriptPath}" ${name} "$@"\n`, { mode: 0o755 });
      out[name] = file;
    }
  }
  return out;
}

function readJsonl(file) {
  if (!fs.existsSync(file)) return [];
  return fs.readFileSync(file, 'utf8').split(/\r?\n/).filter(Boolean).map((l) => {
    try { return JSON.parse(l); } catch { return null; }
  }).filter(Boolean);
}

function readJsonSafe(file) {
  try { return JSON.parse(fs.readFileSync(file, 'utf8')); } catch { return null; }
}

async function until(what, fn, timeoutMs = 15000) {
  const end = Date.now() + timeoutMs;
  for (;;) {
    let val;
    try { val = await fn(); } catch { val = false; }
    if (val) return val;
    if (Date.now() > end) throw new Error(`Timed out waiting for ${what}`);
    await new Promise((r) => setTimeout(r, 40));
  }
}

function loadExtension(vscode) {
  const file = require.resolve('../extension.js');
  delete require.cache[file];
  const load = Module._load;
  Module._load = (request, ...rest) => (request === 'vscode' ? vscode : load(request, ...rest));
  try { return require(file); } finally { Module._load = load; }
}

function httpPostJson(urlStr, headers, body, timeoutMs = 5000) {
  return new Promise((resolve, reject) => {
    const u = new URL(urlStr);
    const req = http.request({
      hostname: u.hostname,
      port: u.port,
      path: u.pathname + u.search,
      method: 'POST',
      headers: { ...headers, 'Content-Length': Buffer.byteLength(body) },
      timeout: timeoutMs,
    }, (res) => {
      const chunks = [];
      res.on('data', (c) => chunks.push(c));
      res.on('end', () => resolve({ status: res.statusCode || 0, body: Buffer.concat(chunks).toString('utf8') }));
    });
    req.on('error', reject);
    req.on('timeout', () => { req.destroy(new Error('HTTP timeout')); });
    req.write(body);
    req.end();
  });
}

test('real compiled binaries + real VS Code Client execute Resume end-to-end across all providers and modes', async (t) => {
  const bins = realBins();
  if (!bins) {
    t.skip('compiled entomatica binaries of this version are missing; run cargo build --locked');
    return;
  }

  const scratch = fs.mkdtempSync(path.join(execTmpRoot(), 'ento-resume-e2e-'));
  const home = path.join(scratch, 'home');
  const user = path.join(scratch, 'user');
  const project = path.join(scratch, 'project');
  const record = path.join(scratch, 'record');
  const agyEmpty = path.join(scratch, 'agy-empty');
  const standInDir = path.join(scratch, 'stand-ins');
  for (const d of [home, user, project, record, agyEmpty, standInDir]) fs.mkdirSync(d, { recursive: true });
  const standIns = writeStandIns(standInDir, path.join(scratch, 'stand-in.js'));
  fs.writeFileSync(path.join(home, 'codex-program'), standIns.codex + '\n', 'utf8');
  fs.writeFileSync(path.join(home, 'grok-program'), standIns.grok + '\n', 'utf8');

  const prevEnv = { ...process.env };
  const ENV_MANAGED = new Set([
    'PATH', 'HOME', 'USERPROFILE', 'ENTOMATICA_HOME', 'ENTOMATICA_AGY_HOME',
    'ENTOMATICA_HORIZON_DIR', 'E2E_RECORD', 'ENTOMATICA_TASK', 'ENTOMATICA_ATTEMPT',
    'ENTOMATICA_PROJECT', 'CLAUDE_CONFIG_DIR', 'CODEX_HOME', 'GROK_HOME',
  ]);
  const basePath = process.env.PATH || process.env.Path || '';
  const cleanEnv = {};
  for (const [k, v] of Object.entries(process.env)) {
    if (!ENV_MANAGED.has(k.toUpperCase()) && v !== undefined) cleanEnv[k] = v;
  }
  cleanEnv.PATH = standInDir + path.delimiter + path.dirname(bins.cli) + path.delimiter + path.dirname(process.execPath) + path.delimiter + basePath;
  cleanEnv.HOME = user;
  cleanEnv.USERPROFILE = user;
  cleanEnv.ENTOMATICA_HOME = home;
  cleanEnv.ENTOMATICA_AGY_HOME = agyEmpty;
  cleanEnv.ENTOMATICA_HORIZON_DIR = path.join(scratch, 'horizon');
  cleanEnv.E2E_RECORD = record;
  for (const k of Object.keys(process.env)) {
    if (ENV_MANAGED.has(k.toUpperCase())) delete process.env[k];
  }
  Object.assign(process.env, cleanEnv);

  const spawnedProcs = [];
  const trackProc = (child) => {
    if (child && !spawnedProcs.includes(child)) spawnedProcs.push(child);
    return child;
  };
  const killProc = (child) => {
    if (!child || child.exitCode !== null || child.killed) return;
    try { child.stdin?.end(); } catch { /* ignore */ }
    try { child.kill('SIGTERM'); } catch { /* ignore */ }
  };

  // Local 127.0.0.1 Antigravity Language Server stand-in.
  const agyRequests = [];
  const fileUri = (p) => 'file:///' + p.replace(/\\/g, '/').replace(/^\//, '');
  const agySummaries = {
    'conv-done': { status: 'CASCADE_RUN_STATUS_IDLE', annotations: { archived: true }, workspaces: [{ workspaceFolderAbsoluteUri: fileUri(project) }], trajectoryMetadata: { projectId: 'p1' } },
    'conv-live': { status: 'CASCADE_RUN_STATUS_IDLE', workspaces: [{ workspaceFolderAbsoluteUri: fileUri(project) }], trajectoryMetadata: { projectId: 'p1' } },
    'conv-ticket': { status: 'CASCADE_RUN_STATUS_IDLE', workspaces: [{ workspaceFolderAbsoluteUri: fileUri(project) }], trajectoryMetadata: { projectId: 'p1' } },
  };
  const agyServer = http.createServer((req, res) => {
    const chunks = [];
    req.on('data', (c) => chunks.push(c));
    req.on('end', () => {
      const op = req.url.split('/').pop();
      const body = JSON.parse(Buffer.concat(chunks).toString('utf8') || '{}');
      agyRequests.push({ op, body });
      let reply = {};
      if (op === 'GetAllCascadeTrajectories') reply = { trajectorySummaries: agySummaries };
      else if (op === 'GetCascadeModelConfigData') reply = { clientModelConfigs: [{ modelId: 'gemini-4-neon-high', modelOrAlias: { model: 'NEON_HIGH' } }] };
      else if (op === 'UpdateConversationAnnotations' && body.cascadeId && agySummaries[body.cascadeId]) {
        agySummaries[body.cascadeId].annotations = { ...(agySummaries[body.cascadeId].annotations || {}), ...(body.annotations || {}) };
      } else if (op === 'mint') reply = { bootstrapToken: 'bt-e2e' };
      res.writeHead(200, { 'Content-Type': 'application/json' });
      res.end(JSON.stringify(reply));
    });
  });
  await new Promise((resolve) => agyServer.listen(0, '127.0.0.1', resolve));
  const agyPort = agyServer.address().port;

  let client;
  let context;
  let db;
  const heldIds = [];
  t.after(async () => {
    for (const id of heldIds) {
      try {
        cp.spawnSync(bins.cli, ['--project', project, 'stop', String(id)], { env: cleanEnv, windowsHide: true, timeout: 5000 });
      } catch { /* best-effort holder stop */ }
    }
    for (const item of context?.subscriptions || []) item.dispose();
    for (const child of spawnedProcs) killProc(child);
    await new Promise((resolve) => setTimeout(resolve, 150));
    for (const child of spawnedProcs) if (child.exitCode === null) try { child.kill('SIGKILL'); } catch { /* ignore */ }
    await new Promise((resolve) => agyServer.close(() => resolve()));
    try { db?.close(); } catch { /* ignore */ }
    for (const k of Object.keys(process.env)) if (!(k in prevEnv)) delete process.env[k];
    Object.assign(process.env, prevEnv);
    try {
      fs.rmSync(scratch, { recursive: true, force: true, maxRetries: 10, retryDelay: 200 });
    } catch { /* Windows temp cleanup */ }
  });

  const cliRun = (...args) => {
    const out = cp.execFileSync(bins.cli, ['--project', project, ...args], { env: cleanEnv, encoding: 'utf8' });
    return out;
  };
  cliRun('init', '24');
  const dbPath = path.join(project, '.entomatica', 'board.sqlite3');
  db = new DatabaseSync(dbPath);
  const addTask = (args) => {
    const out = cliRun('add', ...args);
    const m = /Queued #(\d+)/.exec(out);
    assert.ok(m, `Expected Queued #ID from add ${args.join(' ')}: ${out}`);
    return Number(m[1]);
  };
  const setTask = (id, state, attempt, session, attention = '', extra = {}) => {
    db.prepare('UPDATE tasks SET state=?, attempt=?, session=?, attention=?, flag=?, pid=? WHERE id=?')
      .run(state, attempt, session, attention, extra.flag || '', extra.pid ?? null, id);
    if (extra.external) {
      db.prepare('INSERT OR REPLACE INTO facts(task, key, value) VALUES (?, ?, ?)').run(id, 'external.session', '1');
    }
  };
  const taskState = (id) => JSON.parse(cliRun('show', String(id), '--json')).task;

  // Seed all panel and CLI tasks via the real CLI.
  const clRev = addTask(['--provider', 'claude', '--place', 'panel', '--prompt', 'Init', 'Claude panel review']);
  const clDone = addTask(['--provider', 'claude', '--place', 'panel', '--prompt', 'Init', 'Claude panel done']);
  const clLive = addTask(['--provider', 'claude', '--place', 'panel', '--prompt', 'Init', 'Claude panel live']);
  const clTicket = addTask(['--provider', 'claude', '--place', 'panel', '--prompt', 'Init', 'Claude panel ticket']);

  const cxDone = addTask(['--provider', 'codex', '--place', 'panel', '--prompt', 'Init', 'Codex panel done']);
  const cxLive = addTask(['--provider', 'codex', '--place', 'panel', '--prompt', 'Init', 'Codex panel live']);
  const cxTicket = addTask(['--provider', 'codex', '--place', 'panel', '--prompt', 'Init', 'Codex panel ticket']);
  const cxGoal = addTask(['--provider', 'codex', '--place', 'panel', '--goal', '--prompt', 'Ship goal', 'Codex goal paused']);

  const gkDone = addTask(['--provider', 'grok', '--place', 'panel', '--prompt', 'Init', 'Grok panel done']);
  const gkLive = addTask(['--provider', 'grok', '--place', 'panel', '--prompt', 'Init', 'Grok panel live']);
  const gkTicket = addTask(['--provider', 'grok', '--place', 'panel', '--prompt', 'Init', 'Grok panel ticket']);

  const agDone = addTask(['--provider', 'antigravity', '--place', 'panel', '--prompt', 'Init', 'Agy panel done']);
  const agLive = addTask(['--provider', 'antigravity', '--place', 'panel', '--prompt', 'Init', 'Agy panel live']);
  const agTicket = addTask(['--provider', 'antigravity', '--place', 'panel', '--prompt', 'Init', 'Agy panel ticket']);

  const cxHeld = addTask(['--provider', 'codex', '--place', 'held', '--prompt', 'Init', 'Codex held']);
  const cxTerm = addTask(['--provider', 'codex', '--place', 'terminal', '--prompt', 'Init', 'Codex term']);
  const gkHeld = addTask(['--provider', 'grok', '--place', 'held', '--prompt', 'Init', 'Grok held']);
  const gkTerm = addTask(['--provider', 'grok', '--place', 'terminal', '--prompt', 'Init', 'Grok term']);
  const agHeld = addTask(['--provider', 'antigravity', '--place', 'held', '--goal', '--swarm', '--prompt', 'Init', 'Agy held']);
  const agTerm = addTask(['--provider', 'antigravity', '--place', 'terminal', '--goal', '--swarm', '--prompt', 'Init', 'Agy term']);
  const clHeld = addTask(['--provider', 'claude', '--place', 'held', '--prompt', 'Init', 'Claude held']);
  const clTerm = addTask(['--provider', 'claude', '--place', 'terminal', '--prompt', 'Init', 'Claude term']);
  heldIds.push(cxHeld, gkHeld, agHeld, clHeld);

  setTask(clRev, 'review', 1, 'cl-sess-rev');
  setTask(clDone, 'done', 1, 'cl-sess-done');
  setTask(clLive, 'review', 1, 'cl-sess-live');
  setTask(clTicket, 'review', 1, 'cl-sess-ticket');

  setTask(cxDone, 'done', 1, 'thr-cx-done');
  setTask(cxLive, 'running', 1, 'thr-cx-live', 'idle', { pid: process.pid, external: true });
  setTask(cxTicket, 'review', 1, 'thr-cx-ticket');
  setTask(cxGoal, 'running', 1, 'thr-goal-1', 'asked', { pid: process.pid, external: true });
  db.prepare('INSERT OR REPLACE INTO facts(task, key, value) VALUES (?, ?, ?)').run(
    cxGoal, 'codex.goal',
    JSON.stringify({ threadId: 'thr-goal-1', objective: 'Ship goal', status: 'paused', tokensUsed: 1200, timeUsedSeconds: 90, tokenBudget: 5000 }),
  );

  setTask(gkDone, 'done', 1, 'gk-sess-a');
  setTask(gkLive, 'running', 1, 'gk-sess-live', 'idle', { pid: process.pid, external: true });
  setTask(gkTicket, 'review', 1, 'gk-sess-ticket');

  setTask(agDone, 'done', 1, 'conv-done');
  setTask(agLive, 'running', 1, 'conv-live', 'idle', { pid: process.pid, external: true });
  setTask(agTicket, 'review', 1, 'conv-ticket');

  setTask(cxHeld, 'review', 1, 'cx-held-sess');
  setTask(cxTerm, 'review', 1, 'cx-term-sess');
  setTask(gkHeld, 'done', 1, 'gk-held-sess');
  setTask(gkTerm, 'review', 1, 'gk-term-sess');
  setTask(agHeld, 'done', 1, 'ag-held-sess');
  setTask(agTerm, 'review', 1, 'ag-term-sess');
  setTask(clHeld, 'review', 1, 'cl-held-sess');
  setTask(clTerm, 'review', 1, 'cl-term-sess');

  // Issue real tickets for the three starting+ticket panel cases via `entomatica start`.
  for (const id of [clTicket, cxTicket, gkTicket, agTicket]) {
    cliRun('requeue', String(id));
    cliRun('start', String(id));
  }

  const stderrLogs = new Map();
  const captureStderr = (label, child) => {
    let buf = '';
    stderrLogs.set(label, () => buf);
    child.stderr?.setEncoding?.('utf8');
    child.stderr?.on?.('data', (c) => { buf = (buf + c).slice(-4000); });
    return child;
  };
  const dumpStderr = () => {
    const parts = [];
    for (const [k, get] of stderrLogs) { const s = get().trim(); if (s) parts.push(`[${k}] ${s}`); }
    return parts.join('\n');
  };

  // Start real entomatica-codex and entomatica-grok relays as child processes of this test PID.
  const codexRelay = captureStderr('codexRelay', trackProc(cp.spawn(bins.codex, ['-c', 'features.code_mode_host=true', 'app-server', '--analytics-default-enabled'], {
    cwd: project, env: cleanEnv, stdio: ['pipe', 'pipe', 'pipe'], windowsHide: true,
  })));
  const codexOut = [];
  let codexBuf = '';
  codexRelay.stdout.setEncoding('utf8');
  codexRelay.stdout.on('data', (chunk) => {
    codexBuf += chunk;
    const lines = codexBuf.split('\n');
    codexBuf = lines.pop() || '';
    for (const l of lines) if (l.trim()) try { codexOut.push(JSON.parse(l)); } catch { /* ignore */ }
  });
  let codexReqId = 1;
  const codexExtSend = (m) => codexRelay.stdin.write(JSON.stringify(m) + '\n');
  codexExtSend({ id: codexReqId++, method: 'initialize', params: {} });
  await until('real entomatica-codex announcement & init', () => (
    fs.existsSync(path.join(home, 'codex-relay', `${process.pid}.json`))
    && codexOut.some((m) => m.id === 1)
  ));

  const grokRelay = captureStderr('grokRelay', trackProc(cp.spawn(bins.grok, ['agent', 'stdio'], {
    cwd: project, env: cleanEnv, stdio: ['pipe', 'pipe', 'pipe'], windowsHide: true,
  })));
  const grokOut = [];
  let grokBuf = '';
  grokRelay.stdout.setEncoding('utf8');
  grokRelay.stdout.on('data', (chunk) => {
    grokBuf += chunk;
    const lines = grokBuf.split('\n');
    grokBuf = lines.pop() || '';
    for (const l of lines) if (l.trim()) try { grokOut.push(JSON.parse(l)); } catch { /* ignore */ }
  });
  let grokReqId = 1;
  const grokExtSend = (m) => grokRelay.stdin.write(JSON.stringify(m) + '\n');
  await until('grok stand-in ready', () => grokOut.some((m) => m.method === 'stand-in/ready'));
  grokExtSend({ id: grokReqId++, method: 'initialize', params: {} });
  await until('grok initialize reply', () => grokOut.some((m) => m.id === 1));
  // Load gk-sess-a first, then create new-1 so gk-sess-a is behind another active session in front!
  grokExtSend({ id: grokReqId++, method: 'session/load', params: { sessionId: 'gk-sess-a', cwd: project, mcpServers: [] } });
  await until('grok loaded gk-sess-a', () => grokOut.some((m) => m.id === 2));
  grokExtSend({ id: grokReqId++, method: 'session/new', params: { cwd: project, mcpServers: [] } });
  await until('grok switched active to new-1', () => grokOut.some((m) => m.id === 3 && m.result?.sessionId === 'new-1'));
  await until('real entomatica-grok announcement', () => fs.existsSync(path.join(home, 'grok-relay', `${process.pid}.json`)));

  // Fake VS Code shell that delegates every real CLI/relay/wrapper command directly to disk binaries.
  const executed = [];
  const terminals = [];
  const termByTask = new Map();
  const claudeProcs = new Map();
  const agyTabs = [];
  const shown = { errors: [], warnings: [], info: [] };
  const memory = () => {
    const m = new Map();
    return { get: (k, d) => (m.has(k) ? m.get(k) : d), update: async (k, v) => void m.set(k, v) };
  };
  const config = {
    entomatica: { path: bins.cli, 'terminal.location': 'editor', 'antigravity.archiveWhenDone': false, 'usage.refreshMinutes': 0 },
    claudeCode: { claudeProcessWrapper: bins.claude },
    chatgpt: { cliExecutable: bins.codex },
    grok: { cliPath: bins.grok },
  };
  const installed = new Set(['anthropic.claude-code', 'openai.chatgpt', 'pawelhuryn.grok-vscode-phuryn', 'google.google-antigravity']);
  const spawnClaudeWrapper = (session) => {
    const child = captureStderr(`claude:${session}`, trackProc(cp.spawn(
      bins.claude,
      [standIns.claude, '--output-format', 'stream-json', '--input-format', 'stream-json', '--resume', session],
      { cwd: project, env: cleanEnv, stdio: ['pipe', 'pipe', 'pipe'], windowsHide: true },
    )));
    child.stdin.write('{"type":"control_request"}\n');
    claudeProcs.set(session, child);
    return child;
  };
  const never = () => ({ dispose() {} });
  const vscode = {
    StatusBarAlignment: { Left: 1 },
    ViewColumn: { Active: -1 },
    TerminalLocation: { Editor: 2, Panel: 1 },
    ConfigurationTarget: { Global: 1, Workspace: 2, WorkspaceFolder: 3 },
    ColorThemeKind: { Dark: 2, Light: 1, HighContrastLight: 4 },
    ThemeIcon: class {},
    Uri: {
      joinPath: (base, ...parts) => ({ fsPath: path.join(base.fsPath, ...parts) }),
      file: (fsPath) => ({ fsPath }),
      parse: (text) => ({ text }),
      from: (parts) => ({ ...parts }),
    },
    env: { clipboard: { writeText: async () => {}, readText: async () => '' }, openExternal: async () => {} },
    window: {
      activeColorTheme: { kind: 2 },
      terminals,
      createStatusBarItem: () => ({ show() {}, hide() {}, dispose() {} }),
      setStatusBarMessage: () => never(),
      onDidChangeWindowState: never,
      onDidCloseTerminal: never,
      registerWebviewViewProvider: (_id, provider) => { vscode.provider = provider; return never(); },
      createOutputChannel: (name) => ({ name, lines: [], appendLine(l) { this.lines.push(l); }, clear() { this.lines.length = 0; }, show() {}, dispose() {} }),
      showErrorMessage: async (t) => { shown.errors.push(t); },
      showWarningMessage: async (t) => { shown.warnings.push(t); },
      showInformationMessage: async (t) => { shown.info.push(t); },
      createWebviewPanel: (viewType, title, show, options) => {
        const tab = {
          viewType, title, show, options, active: true, revealed: 0, gone: [], told: [],
          webview: { html: '', postMessage: async (m) => void tab.told.push(m), onDidReceiveMessage: () => never() },
          reveal() { this.revealed += 1; this.active = true; },
          onDidDispose(fn) { this.gone.push(fn); },
          dispose() { this.gone.forEach((fn) => fn()); },
        };
        agyTabs.push(tab);
        return tab;
      },
      createTerminal: (options) => {
        const term = {
          options, shows: 0, typed: [],
          show() { this.shows += 1; vscode.window.activeTerminal = term; },
          sendText(text, enter) {
            this.typed.push({ text, enter });
            if (term.proc?.stdin?.writable) term.proc.stdin.write(text + (enter ? '\n' : ''));
          },
          dispose() { killProc(term.proc); },
        };
        const termEnv = { ...cleanEnv };
        for (const [k, v] of Object.entries(options.env || {})) {
          const up = k.toUpperCase();
          for (const existing of Object.keys(termEnv)) {
            if (existing.toUpperCase() === up) delete termEnv[existing];
          }
          if (v !== null && v !== undefined) termEnv[k] = String(v);
        }
        const ptyBridge = (!WINDOWS && options.shellArgs.includes('start'))
          ? [
              '-c',
              [
                'import os, pty, select, signal, sys',
                'pid, fd = pty.fork()',
                'if pid == 0: os.execvp(sys.argv[1], sys.argv[1:])',
                'def bye(*_):',
                '    try: os.kill(pid, signal.SIGTERM)',
                '    except OSError: pass',
                'signal.signal(signal.SIGTERM, bye)',
                'open_in = True',
                'while True:',
                '    r, _, _ = select.select([fd, 0] if open_in else [fd], [], [], 0.2)',
                '    if fd in r:',
                '        try: data = os.read(fd, 4096)',
                '        except OSError: break',
                '        if not data: break',
                '        if b"\\x1b[6n" in data:',
                '            try: os.write(fd, b"\\x1b[1;1R")',
                '            except OSError: pass',
                '        try: os.write(1, data)',
                '        except OSError: break',
                '    if open_in and 0 in r:',
                '        try: data = os.read(0, 4096)',
                '        except OSError: open_in = False; continue',
                '        if not data: open_in = False; continue',
                '        try: os.write(fd, data)',
                '        except OSError: open_in = False',
                '    wp, st = os.waitpid(pid, os.WNOHANG)',
                '    if wp == pid:',
                '        sys.exit(os.waitstatus_to_exitcode(st))',
                '_, st = os.waitpid(pid, 0)',
                'sys.exit(os.waitstatus_to_exitcode(st))',
              ].join('\n'),
              options.shellPath,
              ...options.shellArgs,
            ]
          : null;
        const spawnFile = ptyBridge ? 'python3' : options.shellPath;
        const spawnArgs = ptyBridge || options.shellArgs;
        term.proc = captureStderr(`term:${options.name}`, trackProc(cp.spawn(spawnFile, spawnArgs, {
          cwd: project, env: termEnv, stdio: ['pipe', 'pipe', 'pipe'], windowsHide: true,
        })));
        term.proc.stdout.resume();
        terminals.push(term);
        const startIdx = options.shellArgs.indexOf('start');
        if (startIdx >= 0 && options.shellArgs[startIdx + 1]) termByTask.set(Number(options.shellArgs[startIdx + 1]), term);
        return term;
      },
    },
    workspace: {
      workspaceFolders: [{ uri: { scheme: 'file', fsPath: project } }],
      getConfiguration: (sec) => {
        const vals = config[sec] || (config[sec] = {});
        return { get: (k, d) => (vals[k] !== undefined ? vals[k] : d), inspect: (k) => ({ key: k, globalValue: vals[k] }), update: async (k, v) => { vals[k] = v; } };
      },
      onDidChangeWorkspaceFolders: never,
      onDidChangeConfiguration: never,
      registerTextDocumentContentProvider: never,
    },
    extensions: { getExtension: (id) => (installed.has(id) ? { id, extensionPath: scratch, isActive: true } : undefined) },
    commands: {
      registerCommand: never,
      executeCommand: async (name, ...args) => {
        executed.push([name, ...args]);
        if (name === OPEN_PANEL && typeof args[0] === 'string' && !claudeProcs.has(args[0])) {
          spawnClaudeWrapper(args[0]);
        } else if (name === 'vscode.openWith' && args[0]?.path?.startsWith('/local/')) {
          const threadId = args[0].path.slice('/local/'.length);
          codexExtSend({ id: codexReqId++, method: 'thread/resume', params: { threadId } });
        } else if (name === 'grok.newSession') {
          grokExtSend({ id: grokReqId++, method: 'session/new', params: { cwd: project, mcpServers: [] } });
        }
      },
    },
  };
  context = {
    subscriptions: [],
    extensionUri: { fsPath: path.join(__dirname, '..') },
    globalStorageUri: { fsPath: path.join(scratch, 'storage') },
    workspaceState: memory(),
    globalState: memory(),
  };
  await context.globalState.update('antigravityPanelAgreed', true);
  await context.globalState.update('codexPanelAgreed', true);

  client = loadExtension(vscode).activate(context);
  client.agyHost = {
    installed: (id) => installed.has(id),
    activate: async () => ({ port: agyPort, csrfToken: 'tok-e2e' }),
    exportsIfActive: () => ({ port: agyPort, csrfToken: 'tok-e2e' }),
    fileUri,
    sleep: async () => {},
    post: httpPostJson,
  };
  const posted = [];
  const webview = { cspSource: 'test:', asWebviewUri: (u) => u.fsPath, postMessage: (m) => void posted.push(m), onDidReceiveMessage: () => never() };
  vscode.provider.resolveWebviewView({ webview, visible: true, onDidDispose() {}, onDidChangeVisibility() {} });
  await client.handle({ type: 'ready' }, webview);
  await until('real follow feed delivered the board', () => client.state?.mode === 'board' && client.board?.tasks?.length === 22);

  // Start a real wrapper for clLive before resuming it as running+idle.
  cliRun('requeue', String(clLive));
  cliRun('start', String(clLive));
  spawnClaudeWrapper('cl-sess-live');
  await until('clLive running+idle via real entomatica-claude wrapper', () => {
    const t = client.task(clLive);
    return t?.state === 'running' && t.attention === 'idle';
  }).catch((e) => { throw new Error(`${e.message}\n${dumpStderr()}`); });

  // 1. Claude panel: review, done, running+idle, starting+ticket.
  const expectClaudePrompt = (id, session) => until(
    `claude panel #${id} received Resume.`,
    () => readJsonl(path.join(record, `claude-panel-stdin-${id}.jsonl`)).some((m) => m?.message?.content === 'Resume.')
      && executed.some(([cmd, sess]) => cmd === OPEN_PANEL && sess === session),
  ).catch((e) => {
    const facts = db.prepare('SELECT key, value FROM facts WHERE task=?').all(id);
    const evs = db.prepare('SELECT at, kind, data FROM events WHERE task=? ORDER BY id').all(id);
    throw new Error(`${e.message}\ntask=${JSON.stringify(taskState(id))}\nfacts=${JSON.stringify(facts)}\nevents=${JSON.stringify(evs)}\nstdin=${JSON.stringify(readJsonl(path.join(record, `claude-panel-stdin-${id}.jsonl`)))}\nexecuted=${JSON.stringify(executed)}\nshown=${JSON.stringify(shown)}\n${dumpStderr()}`);
  });
  for (const [id, sess] of [[clRev, 'cl-sess-rev'], [clDone, 'cl-sess-done'], [clLive, 'cl-sess-live'], [clTicket, 'cl-sess-ticket']]) {
    await client.handle({ type: 'resume', id }, webview);
    await expectClaudePrompt(id, sess);
  }

  // 2. Codex panel: done, running+idle auto-attach, starting+ticket, and paused Goal (resumeGoal + Resume).
  const codexServerLines = () => readJsonl(path.join(record, 'codex-server.jsonl'));
  const expectCodexPrompt = (threadId) => until(
    `codex panel ${threadId} received turn/start Resume.`,
    () => codexServerLines().some((m) => m.method === 'turn/start' && m.params?.threadId === threadId && m.params?.input?.[0]?.text === 'Resume.')
      && executed.some(([cmd, uri]) => cmd === 'vscode.openWith' && uri?.path === `/local/${threadId}`),
  );
  await client.handle({ type: 'resume', id: cxDone }, webview);
  await expectCodexPrompt('thr-cx-done');

  await client.handle({ type: 'resume', id: cxLive }, webview);
  await expectCodexPrompt('thr-cx-live');
  assert.ok(client.owners.has(cxLive), 'codex live must auto-attach real owner');

  await client.handle({ type: 'resume', id: cxTicket }, webview);
  await expectCodexPrompt('thr-cx-ticket');

  // Goal badge resumeGoal on paused Codex Goal without local owner auto-attaches + focuses + sends thread/goal/set active.
  await client.handle({ type: 'resumeGoal', id: cxGoal, objective: 'Ship goal' }, webview);
  // The stand-in logs the request before replying. Wait for the owner to apply
  // the response before checking the database, including on a busy test host.
  await until('codex goal resumed via real thread/goal/set', () => (
    client.owners.get(cxGoal)?.goal?.status === 'active'
    && codexServerLines().some((m) => m.method === 'thread/goal/set' && m.params?.threadId === 'thr-goal-1' && m.params?.status === 'active')
    && executed.some(([cmd, uri]) => cmd === 'vscode.openWith' && uri?.path === '/local/thr-goal-1')
  )).catch((e) => {
    const owner = client.owners.get(cxGoal);
    const requests = codexServerLines().filter((m) => m.params?.threadId === 'thr-goal-1').map((m) => m.method);
    const progress = { attached: !!owner, seen: owner?.seen, thread: owner?.thread, goal: owner?.goal?.status, requests, shown };
    throw new Error(`${e.message}\n${JSON.stringify(progress)}\n${dumpStderr()}`);
  });
  assert.equal(JSON.parse(db.prepare("SELECT value FROM facts WHERE task=? AND key='codex.goal'").get(cxGoal).value).status, 'active');

  // Card Resume on the same task when goal is paused again triggers thread/goal/set active instead of turn/start.
  client.tellOwner(client.owners.get(cxGoal), { goal: 'pause', objective: 'Ship goal' });
  await until('codex goal paused again', () => client.resumableCodexGoal(cxGoal)?.status === 'paused');
  const setBefore = codexServerLines().filter((m) => m.method === 'thread/goal/set' && m.params?.status === 'active').length;
  const turnsBefore = codexServerLines().filter((m) => m.method === 'turn/start' && m.params?.threadId === 'thr-goal-1').length;
  await client.handle({ type: 'resume', id: cxGoal }, webview);
  await until('card Resume reactivated paused goal', () => (
    codexServerLines().filter((m) => m.method === 'thread/goal/set' && m.params?.status === 'active').length > setBefore
  ));
  assert.equal(codexServerLines().filter((m) => m.method === 'turn/start' && m.params?.threadId === 'thr-goal-1').length, turnsBefore);

  // 3. Grok panel: multi-session switch from new-1 back to gk-sess-a, running+idle auto-attach, starting+ticket.
  const grokServerLines = () => readJsonl(path.join(record, 'grok-server.jsonl'));
  const expectGrokPrompt = (sessionId) => until(
    `grok panel ${sessionId} received session/prompt Resume.`,
    () => grokServerLines().some((m) => m.method === 'session/prompt' && m.params?.sessionId === sessionId && m.params?.prompt?.[0]?.text === 'Resume.')
      && executed.some(([cmd]) => cmd === 'grok.open'),
  );
  await client.handle({ type: 'resume', id: gkDone }, webview);
  await expectGrokPrompt('gk-sess-a');
  assert.ok(grokServerLines().some((m) => m.method === 'session/load' && m.params?.sessionId === 'gk-sess-a'), 'entomatica-grok must switch from new-1 back to gk-sess-a');

  await client.handle({ type: 'resume', id: gkLive }, webview);
  await expectGrokPrompt('gk-sess-live');
  assert.ok(client.owners.has(gkLive), 'grok live must auto-attach real owner');

  await client.handle({ type: 'resume', id: gkTicket }, webview);
  await expectGrokPrompt('gk-sess-ticket');

  // 4. Antigravity panel: done (unarchives + focuses + sends), running+idle auto-attach, starting+ticket.
  const expectAgySend = (convId) => until(
    `agy panel ${convId} received SendUserCascadeMessage Resume.`,
    () => agyRequests.some((r) => r.op === 'SendUserCascadeMessage' && r.body?.cascadeId === convId && r.body?.items?.[0]?.text === 'Resume.'),
  );
  await client.handle({ type: 'resume', id: agDone }, webview);
  await expectAgySend('conv-done');
  assert.ok(agyRequests.some((r) => r.op === 'UpdateConversationAnnotations' && r.body?.cascadeId === 'conv-done' && r.body?.annotations?.archived === false), 'done agy task must unarchive');
  assert.ok(agyTabs.some((tab) => tab.told.some((m) => m.type === 'agyFocus')), 'agy tab must receive agyFocus');

  await client.handle({ type: 'resume', id: agLive }, webview);
  await expectAgySend('conv-live');
  assert.ok(client.owners.has(agLive), 'agy live must auto-attach real owner');

  await client.handle({ type: 'resume', id: agTicket }, webview);
  await expectAgySend('conv-ticket');

  // 5. CLI held & terminal across all 4 providers.
  // On headless Windows there is no Python `pty.fork()` bridge for `place = 'terminal'` (so `session::run`
  // refuses redirected stdio); Windows still exercises all 12 panel cases + all 4 `place = 'held'` real ConPTY cases.
  const cliCases = (held, term) => (WINDOWS ? [held] : [held, term]);
  for (const id of [...cliCases(cxHeld, cxTerm), ...cliCases(gkHeld, gkTerm), ...cliCases(agHeld, agTerm), ...cliCases(clHeld, clTerm)]) {
    await client.handle({ type: 'resume', id }, webview);
  }

  const step5Until = (what, fn) => until(what, fn).catch((e) => {
    throw new Error(`${e.message}\nshown=${JSON.stringify(shown)}\n${dumpStderr()}`);
  });
  for (const [id, sess] of cliCases([cxHeld, 'cx-held-sess'], [cxTerm, 'cx-term-sess'])) {
    const started = await step5Until(`codex CLI #${id} launched`, () => readJsonSafe(path.join(record, `codex-start-${id}.json`)));
    assert.equal(started.args[0], 'resume', JSON.stringify(started.args));
    assert.deepEqual(started.args.slice(-3), ['--', sess, 'Resume. ']);
  }
  for (const [id, sess] of cliCases([gkHeld, 'gk-held-sess'], [gkTerm, 'gk-term-sess'])) {
    const started = await step5Until(`grok CLI #${id} launched`, () => readJsonSafe(path.join(record, `grok-start-${id}.json`)));
    const idx = started.args.indexOf('--resume');
    assert.ok(idx >= 0 && started.args[idx + 1] === sess, JSON.stringify(started.args));
    assert.deepEqual(started.args.slice(-2), ['--', 'Resume. ']);
  }
  for (const [id, sess] of cliCases([agHeld, 'ag-held-sess'], [agTerm, 'ag-term-sess'])) {
    const started = await step5Until(`agy CLI #${id} launched`, () => readJsonSafe(path.join(record, `agy-start-${id}.json`)));
    assert.ok(started.args.includes(`--conversation=${sess}`), JSON.stringify(started.args));
    assert.ok(started.args.includes('--prompt-interactive=Resume.'), JSON.stringify(started.args));
    assert.ok(!started.args.some((a) => a.includes('/goal') || a.includes('/swarm')), JSON.stringify(started.args));
  }
  await step5Until('claude held #clHeld resumed and typed Resume.', () => (
    readJsonSafe(path.join(record, `claude-start-${clHeld}.json`))?.args?.includes('--resume')
    && readJsonl(path.join(record, `claude-typed-${clHeld}.jsonl`)).includes('Resume.')
  ));
  assert.ok((termByTask.get(clHeld)?.shows || 0) >= 1, 'claude held terminal must be focused');
  if (!WINDOWS) {
    await step5Until('claude term #clTerm resumed and sent Resume.', () => (
      readJsonSafe(path.join(record, `claude-start-${clTerm}.json`))?.args?.includes('--resume')
      && readJsonl(path.join(record, `claude-typed-${clTerm}.jsonl`)).includes('Resume.')
    ));
    assert.ok((termByTask.get(clTerm)?.shows || 0) >= 1, 'claude terminal must be focused');
  }

  // Verify no unexpected errors from Client.
  assert.deepEqual(shown.errors, [], `unexpected client errors: ${shown.errors.join(' | ')}`);
  assert.equal(taskState(clRev).session, 'cl-sess-rev');
});
