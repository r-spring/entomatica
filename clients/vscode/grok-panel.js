'use strict';
// Grok's own panel: connecting the Grok extension (pawelhuryn.grok-vscode-phuryn) to Entomatica's
// relay, entomatica-grok, through its one setting grok.cliPath, and talking to that relay once it
// announced this window.
//
// Everything this file needs from the editor, the file system and the network is handed to it, so
// Node tests load it without VS Code. It changes exactly two things, and only after the person's
// yes in a modal that names the setting, what it names now and what it will name: the setting
// grok.cliPath (Global), and Entomatica's own note of what it named before
// (<ENTOMATICA_HOME>/grok-panel-before.json). It never writes under ~/.grok or another provider's
// folder, never writes a grok-program file, and never answers an approval for the panel.
//
// Adapted from Robert's own Entomatical (the reference snapshot in this repository, imported from
// Entomatical's repository r-spring/entomatical, branch development/entomatica, at
// 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee, GNU GPL version 3 by its LICENSE file):
//   src/providerPanel.ts  (GROK_EXTENSION, the Grok relay's announcement
//                                                folder, the relay command with its 5 s wait and
//                                                its plain errors, the session id check)
// and from this repository's clients/vscode/extension.js (itself adapted from the same source):
//   Codex Connect/Disconnect (codexSetting, codexAnnounced, codexPanelState, codexBefore,
//   connectCodexPanel, disconnectCodexPanel, about L5078-5290), isOurRelay, isEntomaticalRelay,
//   relayBeside (about L338-341) and spawnOwner (about L4694).
// Changed: Grok's setting, extension and relay names; no bundled program file, so Connect writes
// only the before note and the setting. The modal's text and the writes are built by pure
// functions (connectPlan, disconnectPlan) that tests read without asking anyone. The relay is
// Entomatica's Rust relay: a named pipe on Windows or a socket file elsewhere, opened with a token
// line, answering sent/armed/refused lines in place of Entomatical's ok/error. The owner is always
// told --window, is never detached, and the process id, kill and platform are passed in.

const path = require('path');

const GROK_EXTENSION = 'pawelhuryn.grok-vscode-phuryn';
const GROK_SECTION = 'grok';
const GROK_KEY = 'cliPath';
const GROK_SETTING = `${GROK_SECTION}.${GROK_KEY}`;
const GROK_RELAYS = 'grok-relay';
const GROK_BEFORE = 'grok-panel-before.json';
const RELAY_TIMEOUT_MS = 5000;
const MAX_RELAY_REST = 16 * 1024 * 1024;
const SESSION_RE = /^[A-Za-z0-9][A-Za-z0-9._-]{0,99}$/;
const RESERVED_SESSION_RE = /^(?:pending|(?:taken|failed)-)/;

const message = (e) => (e && typeof e.message === 'string' ? e.message : String(e));
const positive = (n) => Number.isInteger(n) && n > 0;
const nonEmptyString = (value) => typeof value === 'string' && value.trim().length > 0;
const baseOf = (value) => path.win32.basename(path.posix.basename(value.trim()));
const samePath = (a, b, windows) => {
  if (!a || !b) return false;
  const p = windows ? path.win32 : path.posix;
  const na = p.resolve(a);
  const nb = p.resolve(b);
  return windows ? na.toLowerCase() === nb.toLowerCase() : na === nb;
};

const isOurGrokRelay = (value) => typeof value === 'string' && /^entomatica-grok(\.exe)?$/i.test(baseOf(value));
// The original app's relay, named only so that the person is told whose setting is taken.
const isEntomaticalGrokRelay = (value) => typeof value === 'string' && /^entomatical-grok(\.exe|\.cmd|\.js)?$/i.test(baseOf(value));

function relayBeside(cli, windows) {
  const p = windows ? path.win32 : path.posix;
  return p.join(p.dirname(cli), windows ? 'entomatica-grok.exe' : 'entomatica-grok');
}

// What grok.cliPath names for every profile: its user value, or '' when it has none.
function grokSetting(vscode) {
  try {
    const inspected = vscode.workspace.getConfiguration(GROK_SECTION).inspect(GROK_KEY) || {};
    return typeof inspected.globalValue === 'string' ? inspected.globalValue.trim() : '';
  } catch {
    return '';
  }
}

// The relay's announcement of this window, <home>/grok-relay/<pid>.json, or null. Only read.
function readAnnouncement(home, pid, fsImpl) {
  const fs = fsImpl || require('fs');
  if (!home || !positive(pid)) return null;
  try {
    const said = JSON.parse(fs.readFileSync(path.join(home, GROK_RELAYS, `${pid}.json`), 'utf8'));
    if (
      !said
      || typeof said !== 'object'
      || said.window !== pid
      || !positive(said.relay)
      || !nonEmptyString(said.name)
      || !nonEmptyString(said.token)
    ) return null;
    return said;
  } catch {
    return null;
  }
}

// Whether Grok in this window runs through entomatica-grok now: its relay announced this window and
// is still running.
function grokAnnounced(home, pid, kill, fsImpl) {
  const said = readAnnouncement(home, pid, fsImpl);
  if (!said) return false;
  const probe = typeof kill === 'function' ? kill : (p, s) => process.kill(p, s);
  try {
    probe(said.relay, 0);
  } catch (error) {
    // A relay that was killed leaves its file behind.
    if (error && error.code === 'ESRCH') return false;
  }
  return true;
}

// 'missing' without the Grok extension; 'off' while the setting names something else; 'restart'
// while it names entomatica-grok but Grok here has not started through it; 'connected' once the
// relay announced this window.
function grokPanelState({ extensionInstalled, setting, announced }) {
  if (!extensionInstalled) return 'missing';
  if (!isOurGrokRelay(setting)) return 'off';
  return announced ? 'connected' : 'restart';
}

// What Connect kept: { value } with '' for a setting that named nothing, or undefined.
function readBefore(fs, file) {
  try {
    const kept = JSON.parse(fs.readFileSync(file, 'utf8'));
    return kept && typeof kept === 'object' && (typeof kept.value === 'string' || kept.value === null) ? { value: kept.value || '' } : undefined;
  } catch {
    return undefined;
  }
}

// The question, its detail and the writes for Connect. `kept` is what the before note holds, read
// only when the setting names entomatica-grok already.
function connectPlan({ current, relay, beforeFile, kept }) {
  const now = current || '';
  const ours = isOurGrokRelay(now);
  const previous = now
    ? isEntomaticalGrokRelay(now)
      ? `It names Entomatical\u2019s relay now: ${now}.`
      : `It names ${now} now.`
    : 'It names nothing now, so Grok starts its own program.';
  const keeping = ours
    ? kept && kept.value
      ? `What it named before Connect, ${kept.value}, stays kept in ${beforeFile}.`
      : kept
        ? `That it named nothing before Connect stays kept in ${beforeFile}.`
        : 'What it named before Entomatica took it was not kept, so Disconnect would remove the setting.'
    : now
      ? `What it names now is kept in ${beforeFile}, and Disconnect puts it back.`
      : `That it names nothing is kept in ${beforeFile}, and Disconnect removes it again.`;
  const detail = [
    `The setting ${GROK_SETTING} changes. ${previous} It will name entomatica-grok: ${relay}.`,
    `${GROK_SETTING} is one setting for every VS Code profile on this PC, so Grok\u2019s panel in every window starts through entomatica-grok from its next start. entomatica-grok passes everything between the panel and Grok through unchanged and adds only what a board task asks for. It never answers an approval or a question.`,
    keeping,
    'Nothing under ~/.grok or any other provider\u2019s folder is written.',
    'Grok has to start again for this to take effect.',
  ];
  const writes = [];
  if (!ours) writes.push({ op: 'writeFile', path: beforeFile, content: JSON.stringify({ value: now || null }) + '\n' });
  writes.push({ op: 'setting', section: GROK_SECTION, key: GROK_KEY, value: relay, target: 'Global' });
  return { question: 'Connect Grok\u2019s panel to Entomatica?', detail, writes };
}

// The question, its detail and the writes for Disconnect. `kept` is what the before note holds.
function disconnectPlan({ current, beforeFile, kept }) {
  const back = kept && kept.value && !isOurGrokRelay(kept.value) ? kept.value : '';
  const detail = [
    back
      ? `The setting ${GROK_SETTING} goes back from ${current || 'nothing'} to what it named before Connect${isEntomaticalGrokRelay(back) ? ', Entomatical\u2019s relay' : ''}: ${back}.`
      : `The setting ${GROK_SETTING} is removed (it names ${current || 'nothing'} now), so Grok\u2019s panel starts its own program.`,
    `It is one setting for every VS Code profile on this PC, so this holds in every window from Grok\u2019s next start there. ${beforeFile} is deleted.`,
    'A task set to open in Grok\u2019s panel cannot start there until you connect it again.',
  ];
  const writes = [
    { op: 'setting', section: GROK_SECTION, key: GROK_KEY, value: back || undefined, target: 'Global' },
    { op: 'delete', path: beforeFile },
  ];
  return { question: 'Disconnect Grok\u2019s panel from Entomatica?', detail, writes };
}

const inside = (home, file) => {
  const rel = path.relative(path.resolve(home), path.resolve(file));
  return !!rel && !rel.startsWith('..') && !path.isAbsolute(rel);
};

// Carries out a plan's writes. Files only inside Entomatica's own home; the setting only grok.cliPath.
async function applyWrites(host, writes) {
  const { vscode, fs, home } = host;
  for (const w of writes) {
    if (w.op === 'setting') {
      if (w.section !== GROK_SECTION || w.key !== GROK_KEY) throw new Error(`Refusing to change ${w.section}.${w.key}.`);
      await vscode.workspace.getConfiguration(GROK_SECTION).update(GROK_KEY, w.value, vscode.ConfigurationTarget.Global);
    } else if (w.op === 'writeFile' || w.op === 'delete') {
      if (!inside(home, w.path)) throw new Error(`Refusing to touch ${w.path}: it is outside Entomatica\u2019s own folder.`);
      if (w.op === 'writeFile') {
        fs.mkdirSync(path.dirname(w.path), { recursive: true, mode: 0o700 });
        fs.writeFileSync(w.path, w.content, { encoding: 'utf8', mode: 0o600 });
      } else {
        fs.rmSync(w.path, { force: true });
      }
    } else {
      throw new Error(`Unknown write ${w.op}.`);
    }
  }
}

const log = (host, text) => {
  try {
    if (typeof host.log === 'function') host.log(text);
  } catch {
    // A log that cannot be written is not worth stopping for.
  }
};

// Changes grok.cliPath to entomatica-grok, only after the person's yes. host = { vscode, fs, home,
// cli, windows, log }. Answers true when it is connected afterwards.
async function connectGrokPanel(host) {
  const { vscode, fs, home, cli, windows } = host;
  if (!vscode.extensions.getExtension(GROK_EXTENSION)) {
    vscode.window.showErrorMessage(`Entomatica: the Grok extension (${GROK_EXTENSION}) is not installed in this VS Code profile.`);
    return false;
  }
  if (!cli) {
    vscode.window.showErrorMessage('Entomatica: the entomatica command was not found. Install it first.');
    return false;
  }
  if (!home || !path.isAbsolute(home)) {
    vscode.window.showErrorMessage('Entomatica: ENTOMATICA_HOME must be a full path.');
    return false;
  }
  // Naming a program that is not there would break Grok's panel in every window.
  const relay = relayBeside(cli, windows);
  if (!fs.existsSync(relay)) {
    vscode.window.showErrorMessage(`Entomatica: entomatica-grok was not found beside the entomatica command, at ${relay}.`);
    return false;
  }
  const current = grokSetting(vscode);
  if (samePath(current, relay, windows)) {
    vscode.window.showInformationMessage(`Entomatica: ${GROK_SETTING} names entomatica-grok already.`);
    return true;
  }
  const beforeFile = path.join(home, GROK_BEFORE);
  const kept = isOurGrokRelay(current) ? readBefore(fs, beforeFile) : { value: current };
  const plan = connectPlan({ current, relay, beforeFile, kept });
  const yes = 'Connect';
  const answer = await vscode.window.showWarningMessage(plan.question, { modal: true, detail: plan.detail.join('\n\n') }, yes);
  if (answer !== yes) return false;
  try {
    await applyWrites(host, plan.writes);
  } catch (error) {
    vscode.window.showErrorMessage('Entomatica: Grok\u2019s panel could not be connected. ' + message(error));
    return false;
  }
  log(host, `connected: ${GROK_SETTING} names ${relay} (it named ${current || 'nothing'})`);
  return true;
}

// Puts grok.cliPath back to what Connect kept, or removes it, only after the person's yes.
async function disconnectGrokPanel(host) {
  const { vscode, fs, home } = host;
  const current = grokSetting(vscode);
  if (!isOurGrokRelay(current)) {
    vscode.window.showInformationMessage(`Entomatica: Grok\u2019s panel is not connected: ${GROK_SETTING} does not name entomatica-grok.`);
    return false;
  }
  if (!home || !path.isAbsolute(home)) {
    vscode.window.showErrorMessage('Entomatica: ENTOMATICA_HOME must be a full path.');
    return false;
  }
  const beforeFile = path.join(home, GROK_BEFORE);
  const kept = readBefore(fs, beforeFile);
  const plan = disconnectPlan({ current, beforeFile, kept });
  const yes = 'Disconnect';
  const answer = await vscode.window.showWarningMessage(plan.question, { modal: true, detail: plan.detail.join('\n\n') }, yes);
  if (answer !== yes) return false;
  try {
    await applyWrites(host, plan.writes);
  } catch (error) {
    vscode.window.showErrorMessage('Entomatica: Grok\u2019s panel could not be disconnected. ' + message(error));
    return false;
  }
  log(host, `disconnected: ${GROK_SETTING} ${plan.writes[0].value ? `names ${plan.writes[0].value}` : 'removed'}`);
  return true;
}

// A Grok task's owner: `entomatica --project <root> panel <id> --window <pid>`.
const ownerArgs = (root, id, pid) => ['--project', root, 'panel', String(id), '--window', String(pid)];

// Starts the owner, attached and in the open: never detached, its pipes kept by the caller.
function spawnGrokOwner(cp, cli, root, id, pid) {
  return cp.spawn(cli, ownerArgs(root, id, pid), { cwd: root, windowsHide: true, stdio: ['pipe', 'pipe', 'pipe'] });
}

function checkSession(sessionId) {
  if (typeof sessionId !== 'string' || !SESSION_RE.test(sessionId) || RESERVED_SESSION_RE.test(sessionId)) {
    throw new Error('This Grok session is not open in this window; open it in the Grok panel first.');
  }
  return sessionId;
}

function promptMessage(seq, sessionId, text, brief) {
  checkSession(sessionId);
  const body = brief ? `${brief}\n\n${text}` : text;
  return { id: `ento-${seq}`, method: 'session/prompt', params: { sessionId, prompt: [{ type: 'text', text: body }] }, quote: text };
}

const cancelMessage = (sessionId) => ({ method: 'session/cancel', params: { sessionId: checkSession(sessionId) } });

const resumeMessage = (sessionId, cwd) => ({ op: 'resume', sessionId: checkSession(sessionId), ...(cwd ? { cwd } : {}) });

const relayAddress = (name, platform) => (platform === 'win32' ? '\\\\.\\pipe\\' + name : name);

// Sends one line to the relay that announced this window and waits for its answer: resolves with
// the {sent} or {armed} line, rejects with the relay's why on {refused}, on timeout or on close.
function relayCommand(net, announcement, msg, opts) {
  const { timeoutMs = RELAY_TIMEOUT_MS, platform = process.platform } = opts || {};
  return new Promise((resolve, reject) => {
    if (!announcement || !nonEmptyString(announcement.name) || !nonEmptyString(announcement.token)) {
      reject(new Error('This window\u2019s Grok relay has not announced itself; Grok has to start through entomatica-grok first.'));
      return;
    }
    let done = false;
    let rest = '';
    let timer = null;
    let socket = null;
    const end = (error, value) => {
      if (done) return;
      done = true;
      if (timer) clearTimeout(timer);
      try {
        if (socket) socket.destroy();
      } catch {
        // Already gone.
      }
      if (error) reject(error);
      else resolve(value);
    };
    timer = setTimeout(() => end(new Error(`The Grok relay did not answer in ${Math.round(timeoutMs / 1000)} s.`)), timeoutMs);
    try {
      socket = net.connect(relayAddress(announcement.name, platform));
    } catch (error) {
      end(error);
      return;
    }
    socket.on('connect', () => {
      socket.write(announcement.token + '\n' + JSON.stringify(msg) + '\n');
    });
    if (typeof socket.setEncoding === 'function') socket.setEncoding('utf8');
    socket.on('data', (chunk) => {
      if (done) return;
      const combined = rest + chunk;
      if (combined.length > MAX_RELAY_REST) {
        end(new Error('The Grok relay response exceeded the 16 MiB limit.'));
        return;
      }
      const lines = combined.split('\n');
      rest = lines.pop();
      for (const line of lines) {
        if (!line.trim()) continue;
        let a;
        try {
          a = JSON.parse(line);
        } catch {
          continue;
        }
        if (!a || typeof a !== 'object') continue;
        if (a.sent && typeof a.sent === 'object') return end(null, a);
        if (a.armed && typeof a.armed === 'object') return end(null, a);
        if (a.refused && typeof a.refused === 'object') {
          return end(new Error(typeof a.refused.why === 'string' && a.refused.why ? a.refused.why : 'The Grok relay refused the command.'));
        }
        // Anything else (its {relay:{ready,sessions}} greeting) is not the answer.
      }
    });
    socket.on('error', (e) => end(e && (e.code === 'ENOENT' || e.code === 'ECONNREFUSED') ? new Error('This window\u2019s Grok relay is not running; start Grok again.') : e));
    socket.on('close', () => end(new Error('The Grok relay closed the connection without an answer.')));
  });
}

module.exports = {
  GROK_EXTENSION,
  GROK_SECTION,
  GROK_KEY,
  GROK_RELAYS,
  GROK_BEFORE,
  MAX_RELAY_REST,
  isOurGrokRelay,
  isEntomaticalGrokRelay,
  relayBeside,
  grokSetting,
  readAnnouncement,
  grokAnnounced,
  grokPanelState,
  readBefore,
  connectPlan,
  disconnectPlan,
  applyWrites,
  connectGrokPanel,
  disconnectGrokPanel,
  ownerArgs,
  spawnGrokOwner,
  promptMessage,
  cancelMessage,
  resumeMessage,
  relayAddress,
  relayCommand,
};
