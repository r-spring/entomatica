'use strict';
// SPDX-License-Identifier: GPL-3.0-only
// Integration helpers for Obsidian context, Asana context/refresh, GitHub issues, and encrypted
// vault uploads. Zero runtime deps (`vscode`, `cli`, `awake`, `confirm` injected); argv arrays only,
// strict input validation, `awake()` guard, safe JSON parsing, and modal confirm before `vault upload`.

const os = require('os');
const path = require('path');
const { isUncPath, reason } = require('./host-util');

const DEFAULT_TIMEOUT_MS = 30_000, VAULT_TIMEOUT_MS = 600_000, VAULT_CONFIRM_LABEL = 'Upload';
const CTRL_RE = /[\x00-\x1F\x7F]/, PROMPT_CTRL_RE = /[\x00-\x08\x0B\x0C\x0E-\x1F\x7F]/;
const PATH_BAD_RE = /[*?]/, TRAVERSAL_RE = /(?:^|[\\/])\.\.(?:[\\/]|$)/, TASK_ID_RE = /^[1-9]\d{0,9}$/;
const GID_RE = /^[A-Za-z0-9_][A-Za-z0-9_-]{0,63}$/, REMOTE_HOST_RE = /^[A-Za-z0-9._:/-]+$/;
const ISSUE_STATES = Object.freeze(['open', 'closed', 'all']);
const OBSIDIAN_ACTIONS = Object.freeze(['link', 'create', 'unlink']);
const ASANA_CONTEXT_ACTIONS = Object.freeze(['link', 'unlink']);
const ASANA_REFRESH_ACTIONS = Object.freeze(['workspaces', 'projects', 'tasks']);

const isObj = (v) => v !== null && typeof v === 'object' && !Array.isArray(v);
const reqObj = (v, l) => { if (!isObj(v)) throw new Error(`${l}: expected an arguments object.`); return v; };
const optBool = (v, l) => { if (v === undefined) return false; if (typeof v !== 'boolean') throw new Error(`${l}: expected a boolean.`); return v; };

function reqStr(v, l, { maxLen = 4096, allowNewlines = false, rejectLeadingDash = true } = {}) {
  if (typeof v !== 'string') throw new Error(`${l}: expected a string.`);
  if (!v.trim()) throw new Error(`${l}: must not be empty.`);
  if (v.length > maxLen) throw new Error(`${l}: exceeds maximum length of ${maxLen} characters.`);
  if ((allowNewlines ? PROMPT_CTRL_RE : CTRL_RE).test(v)) throw new Error(`${l}: contains disallowed control characters.`);
  if (rejectLeadingDash && v.startsWith('-')) throw new Error(`${l}: must not start with '-'.`);
  return v;
}

const reqOneOf = (v, list, l, maxLen = 32) => {
  const s = reqStr(v, l, { maxLen });
  if (!list.includes(s)) throw new Error(`${l}: must be one of ${list.join(', ')}.`);
  return s;
};

function reqTaskId(v, l = 'id') {
  const s = typeof v === 'number' ? (Number.isInteger(v) ? String(v) : '') : typeof v === 'string' && !CTRL_RE.test(v) ? v.trim() : '';
  const n = TASK_ID_RE.test(s) ? Number(s) : 0;
  if (!Number.isInteger(n) || n <= 0 || n > 0xFFFFFFFF) throw new Error(`${l}: expected a positive integer task id.`);
  return s;
}

function reqPath(v, l, rel = false) {
  let s = reqStr(v, l, { maxLen: rel ? 512 : 1024 });
  if (!rel && (s === '~' || s.startsWith('~/') || (process.platform === 'win32' && s.startsWith('~\\')))) {
    s = s === '~' ? os.homedir() : path.join(os.homedir(), s.slice(2));
  }
  if (isUncPath(s)) throw new Error(`${l}: network (UNC) paths are not allowed.`);
  if (PATH_BAD_RE.test(s)) throw new Error(`${l}: contains disallowed wildcard characters.`);
  if (TRAVERSAL_RE.test(s)) throw new Error(`${l}: must not contain '..' path traversal segments.`);
  if (rel) {
    const anyAbs = path.win32.isAbsolute(s) || path.posix.isAbsolute(s);
    if (anyAbs || /^[A-Za-z]:/.test(s) || /^[\\/]/.test(s)) throw new Error(`${l}: must be a relative path inside the vault.`);
  } else if (!path.isAbsolute(s)) {
    throw new Error(`${l}: must be an absolute path.`);
  }
  return s;
}

function reqGid(v, l) {
  if (typeof v !== 'string') throw new Error(`${l}: expected an Asana GID string.`);
  if (CTRL_RE.test(v) || !GID_RE.test(v)) throw new Error(`${l}: invalid Asana GID.`);
  return v;
}

function reqUrl(v, l = 'url') {
  const s = reqStr(v, l, { maxLen: 2048 });
  if (/[\s`<>]/.test(s)) throw new Error(`${l}: contains disallowed URL characters.`);
  let u; try { u = new URL(s); } catch { throw new Error(`${l}: must be a valid http or https URL.`); }
  if (u.protocol !== 'https:' && u.protocol !== 'http:') throw new Error(`${l}: must use http or https.`);
  return s;
}

function reqArgv(args) {
  if (!Array.isArray(args) || !args.length) throw new Error('CLI invocation requires a non-empty argv array.');
  for (let i = 0; i < args.length; i++) {
    if (typeof args[i] !== 'string') throw new Error(`CLI argv[${i}] must be a string.`);
    if (PROMPT_CTRL_RE.test(args[i])) throw new Error(`CLI argv[${i}] contains disallowed control characters.`);
  }
  return args;
}

function parseJsonOutput(raw, label) {
  if (typeof raw !== 'string') throw new Error(`${label}: expected JSON text from the entomatica command.`);
  let parsed;
  try { parsed = JSON.parse(raw); } catch (err) { throw new Error(`${label}: the entomatica command returned invalid JSON (${reason(err)}).`); }
  if (!isObj(parsed)) throw new Error(`${label}: expected a JSON object from the entomatica command.`);
  return parsed;
}

function addFlags(argv, input, prefix, specs) {
  for (const [key, flag, check, required] of specs) {
    const label = `${prefix}.${key}`;
    if (check === 'bool') { if (optBool(input[key], label)) argv.push(flag); continue; }
    if (required || input[key] !== undefined) argv.push(flag, check(input[key], label));
  }
  return argv;
}

const V = {
  absPath: (v, l) => reqPath(v, l, false), relNote: (v, l) => reqPath(v, l, true), gid: reqGid, url: reqUrl,
  title: (v, l) => reqStr(v, l, { maxLen: 300 }),
  prompt: (v, l) => reqStr(v, l, { maxLen: 32_768, allowNewlines: true, rejectLeadingDash: false }),
  search: (v, l) => reqStr(v, l, { maxLen: 256 }),
  state: (v, l) => reqOneOf(v, ISSUE_STATES, l, 16),
  limit: (v, l) => { if (!Number.isInteger(v) || v < 1 || v > 1000) throw new Error(`${l}: expected an integer between 1 and 1000.`); return String(v); },
  named: (maxLen, kind) => (v, l) => { const s = reqStr(v, l, { maxLen }); if (!REMOTE_HOST_RE.test(s)) throw new Error(`${l}: invalid ${kind} name.`); return s; },
};

const FLAGS = {
  obsidianLink: [['folder', '--folder', V.absPath, true], ['note', '--note', V.relNote, true], ['writeBack', '--write-back', 'bool']],
  obsidianCreate: [['folder', '--folder', V.absPath, true], ['title', '--title', V.title, true], ['prompt', '--prompt', V.prompt], ['promptFile', '--prompt-file', V.absPath], ['writeBack', '--write-back', 'bool']],
  asanaLink: [['task', '--task', V.gid, true], ['project', '--project', V.gid], ['name', '--name', V.title], ['url', '--url', V.url], ['writeBack', '--write-back', 'bool']],
  issuesList: [['state', '--state', V.state], ['limit', '--limit', V.limit], ['search', '--search', V.search], ['remote', '--remote', V.named(128, 'remote')], ['host', '--host', V.named(255, 'host')]],
};

function createIntegrations(deps) {
  const host = reqObj(deps, 'createIntegrations');
  if (typeof host.cli !== 'function') throw new Error('createIntegrations: `cli` must be a function.');
  const checkAwake = host.awake === undefined ? () => true : host.awake;
  if (typeof checkAwake !== 'function') throw new Error('createIntegrations: `awake` must be a function.');
  if (host.confirm !== undefined && typeof host.confirm !== 'function') throw new Error('createIntegrations: `confirm` must be a function.');
  const isAwake = () => Boolean(checkAwake());

  async function runCli(argv, label, timeoutMs = DEFAULT_TIMEOUT_MS) {
    const out = await host.cli(reqArgv(argv), timeoutMs);
    if (out === undefined || typeof out === 'string') return out;
    if (isObj(out) && typeof out.ok === 'boolean') {
      if (!out.ok) {
        const why = [out.error, out.stderr].find((s) => typeof s === 'string' && s.trim());
        throw new Error(`${label}: ${why ? why.trim() : 'command failed'}`);
      }
      return typeof out.stdout === 'string' ? out.stdout : '';
    }
    throw new Error(`${label}: unexpected CLI runner response.`);
  }

  async function runJson(argv, label, arrayKey, timeoutMs) {
    const raw = await runCli(argv, label, timeoutMs);
    if (raw === undefined) return undefined;
    const parsed = parseJsonOutput(raw, label);
    if (arrayKey && !Array.isArray(parsed[arrayKey])) throw new Error(`${label}: response is missing the \`${arrayKey}\` array.`);
    return parsed;
  }

  async function requestConfirm(message, detail, label) {
    const opts = { modal: true, detail };
    if (typeof host.confirm === 'function') { const a = await host.confirm(message, opts, label); return a === true || a === label; }
    const warn = host.vscode?.window?.showWarningMessage;
    if (typeof warn === 'function') return (await warn.call(host.vscode.window, message, opts, label)) === label;
    throw new Error('Vault upload requires a modal confirmation handler.');
  }

  async function contextAction(args, sub, allowed, prefix, label, flagMap) {
    if (!isAwake()) return undefined;
    const input = reqObj(args, prefix);
    const action = reqOneOf(input.action, allowed, `${prefix}.action`);
    const id = reqTaskId(input.id, `${prefix}.id`);
    if (sub === 'obsidian' && action === 'create' && input.prompt !== undefined && input.promptFile !== undefined) {
      throw new Error('obsidianContext: provide either `prompt` or `promptFile`, not both.');
    }
    const argv = ['context', sub, action, id];
    if (flagMap[action]) addFlags(argv, input, prefix, flagMap[action]);
    const raw = await runCli(argv, label);
    return raw === undefined ? undefined : { ok: true, action, id: Number(id), message: raw.trim() };
  }

  return {
    obsidianScan: async (args) => (!isAwake() ? undefined : runJson(['context', 'obsidian', 'scan', '--folder', V.absPath(reqObj(args, 'obsidianScan').folder, 'obsidianScan.folder'), '--json'], 'Obsidian scan', 'notes')),
    obsidianContext: (args) => contextAction(args, 'obsidian', OBSIDIAN_ACTIONS, 'obsidianContext', 'Obsidian context', { link: FLAGS.obsidianLink, create: FLAGS.obsidianCreate }),
    asanaContext: (args) => contextAction(args, 'asana', ASANA_CONTEXT_ACTIONS, 'asanaContext', 'Asana context', { link: FLAGS.asanaLink }),
    async asanaRefresh(args = {}) {
      if (!isAwake()) return undefined;
      const input = reqObj(args, 'asanaRefresh');
      const action = input.action !== undefined ? reqOneOf(input.action, ASANA_REFRESH_ACTIONS, 'asanaRefresh.action')
        : input.project !== undefined ? 'tasks' : input.workspace !== undefined ? 'projects' : 'workspaces';
      const argv = ['context', 'asana', action];
      if (action === 'projects') argv.push('--workspace', V.gid(input.workspace, 'asanaRefresh.workspace'));
      else if (action === 'tasks') argv.push('--project', V.gid(input.project, 'asanaRefresh.project'));
      const parsed = await runJson(argv, 'Asana refresh', 'items');
      return parsed === undefined ? undefined : { action, ...parsed };
    },
    async issuesList(args = {}) {
      if (!isAwake()) return undefined;
      const argv = addFlags(['issues', 'list'], reqObj(args, 'issuesList'), 'issuesList', FLAGS.issuesList);
      argv.push('--json');
      return runJson(argv, 'Issues list', 'issues');
    },
    async vaultUpload(args) {
      if (!isAwake()) return undefined;
      const id = reqTaskId(reqObj(args, 'vaultUpload').id, 'vaultUpload.id');
      const ok = await requestConfirm(`Upload task #${id} to the configured encrypted vault?`,
        'This runs the configured external vault helper for this trusted board. Cancel leaves the board and git unchanged.', VAULT_CONFIRM_LABEL);
      if (!ok) return { cancelled: true };
      const raw = await runCli(['vault', 'upload', id, '--json'], 'Vault upload', VAULT_TIMEOUT_MS);
      if (raw === undefined) return undefined;
      try { return parseJsonOutput(raw, 'Vault upload'); } catch (err) {
        throw new Error(`Vault upload finished, but its status could not be parsed: ${reason(err)}`);
      }
    },
  };
}

module.exports = { DEFAULT_TIMEOUT_MS, VAULT_TIMEOUT_MS, VAULT_CONFIRM_LABEL, createIntegrations, parseJsonOutput };
