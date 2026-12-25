'use strict';
// Shared VS Code host utilities for Entomatica: semver, filesystem/atomic JSON, child-process
// streams/shutdown, and shared panel-relay helpers. Zero external dependencies (Node built-ins).
//
// Entomatica's own code (GNU GPL version 3; see LICENSE). Consolidated from clients/vscode/
// extension.js, grok-panel.js, codex-relay.js, card-terminal.js, speech.js, speech-install.js,
// and antigravity.js (carrying forward GPL-3.0-only attribution from r-spring/entomatical,
// branch development/entomatica, revision 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee, GPL-3.0).

const crypto = require('crypto');
const fs = require('fs');
const path = require('path');
const { StringDecoder } = require('string_decoder');

const SEMVER_RE = /^v?(\d+)\.(\d+)\.(\d+)/;
const endingChildren = new WeakSet();
const isObj = (v) => Boolean(v && typeof v === 'object' && !Array.isArray(v));
const isPosInt = (n) => Number.isInteger(n) && n > 0;

// ---- Semver -------------------------------------------------------------------------------------

function parseVersion(v) {
  if (typeof v !== 'string') return null;
  const m = SEMVER_RE.exec(v.trim());
  return m ? [Number(m[1]), Number(m[2]), Number(m[3])] : null;
}

function compareVersions(a, b) {
  const pa = Array.isArray(a) ? a : parseVersion(a);
  const pb = Array.isArray(b) ? b : parseVersion(b);
  if (!pa || !pb) return !pa && !pb ? 0 : !pa ? -1 : 1;
  for (let i = 0; i < Math.max(pa.length, pb.length); i += 1) {
    const d = (pa[i] ?? -1) - (pb[i] ?? -1);
    if (d !== 0) return d < 0 ? -1 : 1;
  }
  return 0;
}

function atLeast(v, min) {
  const have = Array.isArray(v) ? v : parseVersion(v);
  const want = Array.isArray(min) ? min : parseVersion(min);
  return Boolean(have && want && compareVersions(have, want) >= 0);
}

// ---- Filesystem & JSON --------------------------------------------------------------------------

function isFile(p, exec = false) {
  if (typeof p !== 'string' || !p) return false;
  try {
    if (!fs.statSync(p).isFile()) return false;
    if (exec && process.platform !== 'win32') fs.accessSync(p, fs.constants.X_OK);
    return true;
  } catch { return false; }
}

function samePath(a, b, win = process.platform === 'win32') {
  if (typeof a !== 'string' || typeof b !== 'string' || !a || !b) return false;
  const mod = win ? path.win32 : path.posix;
  const [na, nb] = [mod.resolve(a), mod.resolve(b)];
  return win ? na.toLowerCase() === nb.toLowerCase() : na === nb;
}

function parseJson(s, fallback = null) {
  if (typeof s !== 'string') return fallback;
  try { return JSON.parse(s.replace(/^\uFEFF/, '')); } catch { return fallback; }
}

function readJson(p, fallback = null, fsImpl = fs) {
  if (typeof p !== 'string' || !p) return fallback;
  try { return parseJson(fsImpl.readFileSync(p, 'utf8'), fallback); } catch { return fallback; }
}

function writeJsonAtomic(p, val, indent = 2, opts = {}) {
  const fsImpl = (opts && opts.fs) || fs;
  const mode = opts && opts.mode !== undefined ? opts.mode : 0o600;
  const dirOpts = opts && opts.dirMode !== undefined ? { recursive: true, mode: opts.dirMode } : { recursive: true };
  const data = JSON.stringify(val, null, indent) + '\n';
  fsImpl.mkdirSync(path.dirname(p), dirOpts);
  if (typeof fsImpl.renameSync !== 'function') {
    fsImpl.writeFileSync(p, data, { encoding: 'utf8', mode });
    return;
  }
  const tmp = `${p}.${process.pid}.${crypto.randomBytes(6).toString('hex')}.tmp`;
  try {
    fsImpl.writeFileSync(tmp, data, { encoding: 'utf8', mode });
    fsImpl.renameSync(tmp, p);
  } catch (err) {
    try {
      if (typeof fsImpl.rmSync === 'function') fsImpl.rmSync(tmp, { force: true });
      else if (typeof fsImpl.unlinkSync === 'function') fsImpl.unlinkSync(tmp);
    } catch { /* best-effort temp cleanup */ }
    throw err;
  }
}

const reason = (err) => (err && typeof err.message === 'string' && err.message ? err.message : String(err));

function clampInt(v, min, max, fallback) {
  if (v === null || v === undefined || v === '' || typeof v === 'boolean') return fallback;
  const n = Number(v);
  return Number.isFinite(n) ? Math.max(min, Math.min(max, Math.round(n))) : fallback;
}

// ---- Child process helpers ----------------------------------------------------------------------

function pipeJsonLines(stream, onMsg, onErr, maxBuf = 4 * 1024 * 1024) {
  if (!stream || typeof stream.on !== 'function') return () => {};
  const decoder = new StringDecoder('utf8');
  let buf = '';
  let stopped = false;
  const dispatch = (line) => {
    const trimmed = line.trim();
    if (!trimmed) return;
    let msg;
    try { msg = JSON.parse(trimmed); } catch (err) {
      if (typeof onErr === 'function') onErr(err, trimmed);
      return;
    }
    if (isObj(msg) && typeof onMsg === 'function') onMsg(msg);
  };
  const onData = (chunk) => {
    if (stopped) return;
    buf += typeof chunk === 'string' ? chunk : decoder.write(chunk);
    if (buf.length > maxBuf) {
      stopped = true;
      buf = '';
      if (typeof onErr === 'function') onErr(Object.assign(new Error(`JSON line buffer exceeded ${maxBuf} bytes`), { code: 'EOVERFLOW' }));
      return;
    }
    const lines = buf.split('\n');
    buf = lines.pop();
    for (const line of lines) {
      if (stopped) return;
      dispatch(line);
    }
  };
  const onEnd = () => {
    if (stopped) return;
    buf += decoder.end();
    if (buf) dispatch(buf);
    buf = '';
  };
  stream.on('data', onData);
  stream.on('end', onEnd);
  return () => {
    stopped = true;
    buf = '';
    const off = stream.off || stream.removeListener;
    if (typeof off === 'function') { off.call(stream, 'data', onData); off.call(stream, 'end', onEnd); }
  };
}

function endChild(child, graceMs = 1500, killFn) {
  if (!child || endingChildren.has(child)) return () => {};
  endingChildren.add(child);
  const done = (child.exitCode !== null && child.exitCode !== undefined)
    || (child.signalCode !== null && child.signalCode !== undefined) || Boolean(child.killed);
  if (done) return () => {};
  const doKill = typeof killFn === 'function' ? () => killFn(child) : () => {
    try {
      if ((child.exitCode === null || child.exitCode === undefined) && !child.killed && typeof child.kill === 'function') child.kill();
    } catch { /* already gone */ }
  };
  let timer = setTimeout(() => { timer = undefined; doKill(); }, graceMs);
  if (timer && typeof timer.unref === 'function') timer.unref();
  const clear = () => { if (timer !== undefined) { clearTimeout(timer); timer = undefined; } };
  if (typeof child.once === 'function') { child.once('close', clear); child.once('exit', clear); }
  if (child.stdin && typeof child.stdin.end === 'function') {
    try { child.stdin.end(); } catch { clear(); doKill(); }
  } else { clear(); doKill(); }
  return clear;
}

// ---- Shared panel relay helpers -----------------------------------------------------------------

function relayBeside(cliPath, binName, win = process.platform === 'win32') {
  const mod = win ? path.win32 : path.posix;
  return mod.join(mod.dirname(cliPath), win && !/\.exe$/i.test(binName) ? `${binName}.exe` : binName);
}

function readJsonc(text) {
  const stripped = String(text)
    .replace(/^\uFEFF/, '')
    .replace(/"(?:\\.|[^"\\])*"|\/\/[^\n]*|\/\*[\s\S]*?(?:\*\/|$)/g, (m) => (m[0] === '"' ? m : ''))
    .replace(/"(?:\\.|[^"\\])*"|,(\s*[}\]])/g, (m, close) => close || m);
  return JSON.parse(stripped);
}

function readSettingFromJsonc(filePath, key, fsImpl = fs) {
  if (typeof filePath !== 'string' || !filePath || typeof key !== 'string') return undefined;
  try {
    const obj = readJsonc(fsImpl.readFileSync(filePath, 'utf8'));
    return isObj(obj) ? obj[key] : undefined;
  } catch { return undefined; }
}

function relaySetting(vscode, section, key) {
  try {
    const cfg = vscode && vscode.workspace && vscode.workspace.getConfiguration(section);
    const inspected = (cfg && typeof cfg.inspect === 'function' && cfg.inspect(key)) || {};
    return typeof inspected.globalValue === 'string' ? inspected.globalValue.trim() : '';
  } catch { return ''; }
}

function readRelayAnnouncement(dir, pid, opts = {}) {
  if (!dir || !isPosInt(pid)) return null;
  const fsImpl = (opts && opts.fs) || fs;
  const file = path.join(dir, `${pid}.json`);
  if (opts && typeof opts.maxAgeMs === 'number' && opts.maxAgeMs > 0) {
    try { if (Date.now() - fsImpl.statSync(file).mtimeMs > opts.maxAgeMs) return null; } catch { return null; }
  }
  const said = readJson(file, null, fsImpl);
  if (!isObj(said) || said.window !== pid || !isPosInt(said.relay)) return null;
  if (opts && opts.requireEndpoint && (typeof said.name !== 'string' || !said.name.trim() || typeof said.token !== 'string' || !said.token.trim())) return null;
  return said;
}

function relayAnnounced(dir, pid = process.pid, maxAgeMs = 0, opts = {}) {
  const o = maxAgeMs && typeof maxAgeMs === 'object' ? maxAgeMs : { ...opts, maxAgeMs };
  const said = readRelayAnnouncement(dir, pid, o);
  if (!said) return false;
  const probe = typeof o.kill === 'function' ? o.kill : (p, s) => process.kill(p, s);
  try { probe(said.relay, 0); } catch (err) { if (err && err.code === 'ESRCH') return false; }
  return true;
}

const beforePath = (dir, key) => (!key ? dir : path.join(dir, key.endsWith('.json') ? key : `${key}-panel-before.json`));

function relayBefore(dir, key, fsImpl = fs) {
  if (!dir) return undefined;
  const kept = readJson(beforePath(dir, key), null, fsImpl);
  return isObj(kept) && (typeof kept.value === 'string' || kept.value === null) ? { value: kept.value || '' } : undefined;
}

function saveRelayBefore(dir, key, val, opts = {}) {
  const file = beforePath(dir, key);
  writeJsonAtomic(file, { value: val || null }, 0, { mode: 0o600, dirMode: 0o700, fs: opts && opts.fs });
  return file;
}

function relayConnectPlan({
  label, section, key, binName, current = '', relay, beforeFile, kept,
  isOurs, isTheirs, lead = '', disconnectLabel = 'Disconnect', middleDetail = [], tailDetail,
}) {
  const [setting, now] = [`${section}.${key}`, current || ''];
  const [ours, theirs] = [typeof isOurs === 'function' && Boolean(isOurs(now)), typeof isTheirs === 'function' && Boolean(isTheirs(now))];
  const previous = !now ? `It names nothing now, so ${label} starts its own program.`
    : theirs ? `It names Entomatical\u2019s relay now: ${now}.`
    : ours ? `It names ${binName} already: ${now}.`
    : `It names ${now} now.`;
  const keeping = ours
    ? kept && kept.value ? `What it named before Connect, ${kept.value}, stays kept in ${beforeFile}.`
    : kept ? `That it named nothing before Connect stays kept in ${beforeFile}.`
    : 'What it named before Entomatica took it was not kept, so Disconnect would remove the setting.'
    : now ? `What it names now is kept in ${beforeFile}, and ${disconnectLabel} puts it back.`
    : `That it names nothing is kept in ${beforeFile}, and ${disconnectLabel} removes it again.`;
  const detail = [
    `The setting ${setting} changes. ${previous} It will name ${binName}: ${relay}.`,
    `${setting} is one setting for every VS Code profile on this PC, so ${label}\u2019s panel in every window starts through ${binName} from its next start. ${binName} passes everything between the panel and ${label} through unchanged and adds only what a board task asks for. It never answers an approval or a question.`,
    ...middleDetail, keeping,
    ...(tailDetail !== undefined ? tailDetail : [`${label} has to start again for this to take effect.`]),
  ].filter(Boolean);
  const writes = [
    ...(!ours && beforeFile ? [{ op: 'writeFile', path: beforeFile, content: JSON.stringify({ value: now || null }) + '\n' }] : []),
    { op: 'setting', section, key, value: relay, target: 'Global' },
  ];
  return { question: `${lead ? lead + ' ' : ''}Connect ${label}\u2019s panel to Entomatica?`, detail, writes };
}

function relayDisconnectPlan({
  label, section, key, binName, current = '', beforeFile = '', kept,
  isOurs, isTheirs, joined = false, middleDetail = [], tailDetail,
}) {
  const setting = `${section}.${key}`;
  const oursFn = typeof isOurs === 'function' ? isOurs : () => false;
  const theirsFn = typeof isTheirs === 'function' ? isTheirs : () => false;
  const back = joined ? current : (kept && kept.value && !oursFn(kept.value) ? kept.value : '');
  const first = joined
    ? `The setting ${setting} stays as it is: it names Entomatical\u2019s relay, ${current}, which runs ${binName} and keeps working.`
    : back
      ? `The setting ${setting} goes back from ${current || 'nothing'} to what it named before Connect${theirsFn(back) ? ', Entomatical\u2019s relay' : ''}: ${back}.`
      : `The setting ${setting} is removed (it names ${current || 'nothing'} now), so ${label}\u2019s panel starts its own program.`;
  const detail = [
    first,
    joined ? '' : `It is one setting for every VS Code profile on this PC, so this holds in every window from ${label}\u2019s next start there.${beforeFile ? ` ${beforeFile} is deleted.` : ''}`,
    ...middleDetail,
    ...(tailDetail !== undefined ? tailDetail : [`A task set to open in ${label}\u2019s panel cannot start there until you connect it again.`]),
  ].filter(Boolean);
  const writes = [
    ...(!joined ? [{ op: 'setting', section, key, value: back || undefined, target: 'Global' }] : []),
    ...(beforeFile ? [{ op: 'delete', path: beforeFile }] : []),
  ];
  return { question: `Disconnect ${label}\u2019s panel from Entomatica?`, detail, writes, back };
}

module.exports = {
  parseVersion, compareVersions, atLeast,
  isFile, samePath, parseJson, readJson, writeJsonAtomic, reason, clampInt,
  pipeJsonLines, endChild,
  relayBeside, readJsonc, readSettingFromJsonc, relaySetting,
  readRelayAnnouncement, relayAnnounced, relayBefore, saveRelayBefore,
  relayConnectPlan, relayDisconnectPlan,
};
