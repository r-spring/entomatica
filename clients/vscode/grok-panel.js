'use strict';
// Grok's own panel: connects `pawelhuryn.grok-vscode-phuryn` to `entomatica-grok` via `grok.cliPath`
// and talks to the relay once announced. Only changes `grok.cliPath` (Global) and
// `<ENTOMATICA_HOME>/grok-panel-before.json` after explicit modal confirmation.

const path = require('path');
const {
  cliEnv, inside, isUncPath, parseJson, samePath, setTimer, reason, relayBeside: utilRelayBeside, relaySetting, defaultRelayMaxAgeMs,
  readRelayAnnouncement, relayAnnounced, relayBefore, relayConnectPlan, relayDisconnectPlan,
} = require('./host-util');
const { keepGrokRelayAsync, grokRelayIn } = require('./codex-relay');

const GROK_EXTENSION = 'pawelhuryn.grok-vscode-phuryn', GROK_SECTION = 'grok', GROK_KEY = 'cliPath';
const GROK_SETTING = `${GROK_SECTION}.${GROK_KEY}`, GROK_RELAYS = 'grok-relay', GROK_BEFORE = 'grok-panel-before.json';
const RELAY_TIMEOUT_MS = 5000, MAX_RELAY_REST = 16 * 1024 * 1024;
const SESSION_RE = /^[A-Za-z0-9][A-Za-z0-9._-]{0,99}$/, RESERVED_SESSION_RE = /^(?:pending|(?:taken|failed)-)/;

const nonEmpty = (v) => typeof v === 'string' && v.trim().length > 0;
const baseOf = (v) => path.win32.basename(path.posix.basename(v.trim()));
const isOurGrokRelay = (v) => typeof v === 'string' && /^entomatica-grok(\.exe)?$/i.test(baseOf(v));
// A bare name deliberately resolves in each extension host's PATH. Never replace
// that choice or a synced path from another OS during automatic staging.
function canRefreshGrokRelay(setting, windows = process.platform === 'win32') {
  if (!isOurGrokRelay(setting)) return false;
  const value = setting.trim();
  if (windows) return /^[a-z]:[\\/]/i.test(value) || isUncPath(value);
  return !isUncPath(value) && path.posix.isAbsolute(value) && path.posix.basename(value) === 'entomatica-grok';
}
const isEntomaticalGrokRelay = (v) => typeof v === 'string' && /^entomatical-grok(\.exe|\.cmd|\.js)?$/i.test(baseOf(v));
const relayBeside = (cli, windows) => utilRelayBeside(cli, 'entomatica-grok', Boolean(windows));
const grokSetting = (vscode) => relaySetting(vscode, GROK_SECTION, GROK_KEY);
const readAnnouncement = (home, pid, fsImpl, maxAgeMs = 0) => readRelayAnnouncement(home ? path.join(home, GROK_RELAYS) : '', pid, { fs: fsImpl, requireEndpoint: true, maxAgeMs });
const grokAnnounced = (home, pid, kill, fsImpl, maxAgeMs = defaultRelayMaxAgeMs()) => relayAnnounced(home ? path.join(home, GROK_RELAYS) : '', pid, { kill, fs: fsImpl, requireEndpoint: true, maxAgeMs });
function grokPanelState({ extensionInstalled, setting, announced, windows = process.platform === 'win32' }) {
  if (!extensionInstalled) return 'missing';
  if (!isOurGrokRelay(setting)) return 'off';
  // A change in another window does not invalidate an already live conversation.
  if (announced) return 'connected';
  const bare = windows ? /^entomatica-grok(\.exe)?$/i.test(setting.trim()) : setting.trim() === 'entomatica-grok';
  return bare || canRefreshGrokRelay(setting, windows) ? 'restart' : 'off';
}
const readBefore = (fsImpl, file) => relayBefore(file, '', fsImpl);

const PLAN_BASE = { label: 'Grok', section: GROK_SECTION, key: GROK_KEY, binName: 'entomatica-grok', isOurs: isOurGrokRelay, isTheirs: isEntomaticalGrokRelay };
const connectPlan = (o) => relayConnectPlan({ ...PLAN_BASE, ...o, tailDetail: ['Nothing under ~/.grok or any other provider\u2019s folder is written.', 'Grok has to start again for this to take effect.'] });
const disconnectPlan = (o) => { const { question, detail, writes } = relayDisconnectPlan({ ...PLAN_BASE, ...o }); return { question, detail, writes }; };

async function applyWrites({ vscode, fs, home }, writes) {
  for (const w of writes) {
    if (w.op === 'setting') {
      if (w.section !== GROK_SECTION || w.key !== GROK_KEY) throw new Error(`Refusing to change ${w.section}.${w.key}.`);
      await vscode.workspace.getConfiguration(GROK_SECTION).update(GROK_KEY, w.value, vscode.ConfigurationTarget.Global);
    } else if (w.op === 'writeFile' || w.op === 'delete') {
      if (!inside(home, w.path)) throw new Error(`Refusing to touch ${w.path}: it is outside Entomatica\u2019s own folder.`);
      if (w.op === 'writeFile') { fs.mkdirSync(path.dirname(w.path), { recursive: true, mode: 0o700 }); fs.writeFileSync(w.path, w.content, { encoding: 'utf8', mode: 0o600 }); }
      else fs.rmSync(w.path, { force: true });
    } else throw new Error(`Unknown write ${w.op}.`);
  }
}

const log = (host, text) => { try { host.log?.(text); } catch {} };

async function confirmAndApply(host, plan, current, yes, verb, beforeApply) {
  if (await host.vscode.window.showWarningMessage(plan.question, { modal: true, detail: plan.detail.join('\n\n') }, yes) !== yes) return false;
  try {
    if (typeof beforeApply === 'function') await beforeApply();
    if (grokSetting(host.vscode) !== current) throw new Error('grok.cliPath changed while the dialog was open. Review the new value and try again.');
    await applyWrites(host, plan.writes);
    return true;
  } catch (err) {
    host.vscode.window.showErrorMessage(`Entomatica: Grok\u2019s panel could not be ${verb}. ${reason(err)}`);
    return false;
  }
}

async function connectGrokPanel(host) {
  const { vscode, fs, home, cli, windows, version } = host;
  const err = (m) => { vscode.window.showErrorMessage(`Entomatica: ${m}`); return false; };
  if (!vscode.extensions.getExtension(GROK_EXTENSION)) return err(`the Grok extension (${GROK_EXTENSION}) is not installed in this VS Code profile.`);
  if (!cli) return err('the entomatica command was not found. Install it first.');
  if (!home || !path.isAbsolute(home)) return err('ENTOMATICA_HOME must be a full path.');
  const isExecPath = (p) => {
    if (typeof fs.statSync === 'function') {
      try { if (!fs.statSync(p).isFile()) return false; } catch { return false; }
    } else if (!fs.existsSync(p)) {
      return false;
    }
    if (windows || typeof fs.accessSync !== 'function' || !fs.constants?.X_OK) return true;
    try { fs.accessSync(p, fs.constants.X_OK); return true; } catch { return false; }
  };
  const beside = relayBeside(cli, windows);
  if (!isExecPath(beside)) return err(`entomatica-grok was not found beside the entomatica command, at ${beside}.`);
  const relay = grokRelayIn(home, Boolean(windows));
  const current = grokSetting(vscode);
  const needsStage = !samePath(beside, relay, Boolean(windows));
  if (samePath(current, relay, Boolean(windows)) && isExecPath(relay)) {
    if (needsStage && typeof fs.statSync === 'function') {
      try { await keepGrokRelayAsync(beside, home, version || '', cli); } catch { /* best-effort refresh */ }
    }
    vscode.window.showInformationMessage(`Entomatica: ${GROK_SETTING} names entomatica-grok already.`);
    return true;
  }
  const beforeFile = path.join(home, GROK_BEFORE);
  const plan = connectPlan({ current, relay, beforeFile, kept: isOurGrokRelay(current) ? readBefore(fs, beforeFile) : { value: current } });
  const stage = async () => {
    if (needsStage && typeof fs.statSync === 'function') await keepGrokRelayAsync(beside, home, version || '', cli);
  };
  if (!await confirmAndApply(host, plan, current, 'Connect', 'connected', stage)) return false;
  log(host, `connected: ${GROK_SETTING} names ${relay} (it named ${current || 'nothing'})`);
  return true;
}

async function disconnectGrokPanel(host) {
  const { vscode, fs, home } = host, current = grokSetting(vscode);
  if (!isOurGrokRelay(current)) { vscode.window.showInformationMessage(`Entomatica: Grok\u2019s panel is not connected: ${GROK_SETTING} does not name entomatica-grok.`); return false; }
  if (!home || !path.isAbsolute(home)) { vscode.window.showErrorMessage('Entomatica: ENTOMATICA_HOME must be a full path.'); return false; }
  const beforeFile = path.join(home, GROK_BEFORE);
  const plan = disconnectPlan({ current, beforeFile, kept: readBefore(fs, beforeFile) });
  if (!await confirmAndApply(host, plan, current, 'Disconnect', 'disconnected')) return false;
  log(host, `disconnected: ${GROK_SETTING} ${plan.writes[0].value ? `names ${plan.writes[0].value}` : 'removed'}`);
  return true;
}

const ownerArgs = (root, id, pid, attach = false) => ['--project', root, 'panel', String(id), ...(attach ? ['--attach'] : []), '--window', String(pid)];
const spawnGrokOwner = (cp, cli, root, id, pid, attach = false) => cp.spawn(cli, ownerArgs(root, id, pid, attach), { cwd: root, env: cliEnv(), windowsHide: true, stdio: ['pipe', 'pipe', 'pipe'] });
function checkSession(id) {
  if (typeof id !== 'string' || !SESSION_RE.test(id) || RESERVED_SESSION_RE.test(id)) throw new Error('This Grok session is not open in this window; open it in the Grok panel first.');
  return id;
}
const promptMessage = (seq, sessionId, text, brief) => (checkSession(sessionId), { id: `ento-${seq}`, method: 'session/prompt', params: { sessionId, prompt: [{ type: 'text', text: brief ? `${brief}\n\n${text}` : text }] }, quote: text });
const cancelMessage = (sessionId) => ({ method: 'session/cancel', params: { sessionId: checkSession(sessionId) } });
const resumeMessage = (sessionId, cwd) => ({ op: 'resume', sessionId: checkSession(sessionId), ...(cwd ? { cwd } : {}) });
const relayAddress = (name, platform) => (platform === 'win32' ? '\\\\.\\pipe\\' + name : name);

function relayCommand(net, announcement, msg, { timeoutMs = RELAY_TIMEOUT_MS, platform = process.platform } = {}) {
  return new Promise((resolve, reject) => {
    if (!announcement || !nonEmpty(announcement.name) || !nonEmpty(announcement.token)) {
      return reject(new Error('This window\u2019s Grok relay has not announced itself; Grok has to start through entomatica-grok first.'));
    }
    let done = false, rest = '', socket = null;
    const end = (error, value) => {
      if (done) return;
      done = true; clearTimeout(timer);
      try { socket?.destroy(); } catch {}
      if (error) reject(error); else resolve(value);
    };
    const timer = setTimer(() => end(new Error(`The Grok relay did not answer in ${Math.round(timeoutMs / 1000)} s.`)), timeoutMs);
    const handleLine = (line) => {
      const a = !done && line.trim() ? parseJson(line, null) : null;
      if (!a || typeof a !== 'object') return;
      if ((a.sent && typeof a.sent === 'object') || (a.armed && typeof a.armed === 'object')) return end(null, a);
      if (a.refused && typeof a.refused === 'object') return end(new Error(nonEmpty(a.refused.why) ? a.refused.why : 'The Grok relay refused the command.'));
    };
    try { socket = net.connect(relayAddress(announcement.name, platform)); } catch (err) { return end(err); }
    socket.on('connect', () => socket.write(`${announcement.token}\n${JSON.stringify(msg)}\n`));
    socket.setEncoding?.('utf8');
    socket.on('data', (chunk) => {
      if (done) return;
      const combined = rest + chunk;
      if (combined.length > MAX_RELAY_REST) return end(new Error('The Grok relay response exceeded the 16 MiB limit.'));
      const lines = combined.split('\n'); rest = lines.pop();
      for (const line of lines) handleLine(line);
    });
    socket.on('end', () => { if (!done && rest) { const tail = rest; rest = ''; handleLine(tail); } });
    socket.on('error', (e) => end(e && (e.code === 'ENOENT' || e.code === 'ECONNREFUSED') ? new Error('This window\u2019s Grok relay is not running; start Grok again.') : e));
    socket.on('close', () => {
      if (!done && rest) { const tail = rest; rest = ''; handleLine(tail); }
      end(new Error('The Grok relay closed the connection without an answer.'));
    });
  });
}

module.exports = {
  GROK_EXTENSION, GROK_SECTION, GROK_KEY, GROK_RELAYS, GROK_BEFORE, MAX_RELAY_REST,
  isOurGrokRelay, canRefreshGrokRelay, isEntomaticalGrokRelay, relayBeside, grokSetting, readAnnouncement, grokAnnounced,
  grokPanelState, readBefore, connectPlan, disconnectPlan, applyWrites, connectGrokPanel,
  disconnectGrokPanel, ownerArgs, spawnGrokOwner, promptMessage, cancelMessage, resumeMessage,
  relayAddress, relayCommand,
};
