'use strict';
// SPDX-License-Identifier: GPL-3.0-only
// Integration helpers for Obsidian context, Asana context/refresh, GitHub issues, and encrypted
// vault uploads.
//
// Zero runtime dependencies: `vscode`, `cli`, `awake`, and `confirm` are injected so Node tests
// load this module without VS Code. All CLI invocations pass argv arrays (never shell strings),
// validate inputs strictly, check `awake()` before running anything, parse JSON inside `try/catch`
// with clear user-facing errors, and require an explicit modal confirmation before `vault upload`.

const path = require('path');

const DEFAULT_TIMEOUT_MS = 30_000;
const VAULT_TIMEOUT_MS = 600_000;
const VAULT_CONFIRM_LABEL = 'Upload';

const CONTROL_CHAR_RE = /[\x00-\x1F\x7F]/;
const PROMPT_CONTROL_RE = /[\x00-\x08\x0B\x0C\x0E-\x1F\x7F]/;
const SHELL_UNSAFE_RE = /[`$;|&<>]|\$\(/;
const PATH_BAD_CHARS_RE = /[*?]/;
const TRAVERSAL_RE = /(?:^|[\\/])\.\.(?:[\\/]|$)/;
const DRIVE_PREFIX_RE = /^[A-Za-z]:/;
const TASK_ID_RE = /^[1-9]\d{0,9}$/;
const GID_RE = /^[A-Za-z0-9_][A-Za-z0-9_-]{0,63}$/;
const REMOTE_HOST_RE = /^[A-Za-z0-9._:/-]+$/;

const ISSUE_STATES = Object.freeze(['open', 'closed', 'all']);
const OBSIDIAN_ACTIONS = Object.freeze(['link', 'create', 'unlink']);
const ASANA_CONTEXT_ACTIONS = Object.freeze(['link', 'unlink']);
const ASANA_REFRESH_ACTIONS = Object.freeze(['workspaces', 'projects', 'tasks']);

function isPlainObject(value) {
  return value !== null && typeof value === 'object' && !Array.isArray(value);
}

function requirePlainObject(value, label) {
  if (!isPlainObject(value)) {
    throw new Error(`${label}: expected an arguments object.`);
  }
  return value;
}

function requireCleanString(value, label, opts) {
  const {
    maxLen = 4096,
    allowNewlines = false,
    rejectShellChars = true,
    rejectLeadingDash = true,
  } = opts || {};
  if (typeof value !== 'string') {
    throw new Error(`${label}: expected a string.`);
  }
  if (!value.trim()) {
    throw new Error(`${label}: must not be empty.`);
  }
  if (value.length > maxLen) {
    throw new Error(`${label}: exceeds maximum length of ${maxLen} characters.`);
  }
  const ctrl = allowNewlines ? PROMPT_CONTROL_RE : CONTROL_CHAR_RE;
  if (ctrl.test(value)) {
    throw new Error(`${label}: contains disallowed control characters.`);
  }
  if (rejectLeadingDash && value.startsWith('-')) {
    throw new Error(`${label}: must not start with '-'.`);
  }
  if (rejectShellChars && SHELL_UNSAFE_RE.test(value)) {
    throw new Error(`${label}: contains disallowed shell metacharacters.`);
  }
  return value;
}

function requireTaskId(value, label = 'id') {
  if (typeof value === 'number') {
    if (!Number.isInteger(value) || value <= 0 || value > 0xFFFFFFFF) {
      throw new Error(`${label}: expected a positive integer task id.`);
    }
    return String(value);
  }
  if (typeof value === 'string') {
    const trimmed = value.trim();
    if (CONTROL_CHAR_RE.test(value) || !TASK_ID_RE.test(trimmed)) {
      throw new Error(`${label}: expected a positive integer task id.`);
    }
    const n = Number(trimmed);
    if (!Number.isInteger(n) || n <= 0 || n > 0xFFFFFFFF) {
      throw new Error(`${label}: expected a positive integer task id.`);
    }
    return trimmed;
  }
  throw new Error(`${label}: expected a positive integer task id.`);
}

function requireAbsPath(value, label) {
  const v = requireCleanString(value, label, { maxLen: 1024, rejectShellChars: true, rejectLeadingDash: true });
  if (PATH_BAD_CHARS_RE.test(v)) {
    throw new Error(`${label}: contains disallowed wildcard characters.`);
  }
  if (TRAVERSAL_RE.test(v)) {
    throw new Error(`${label}: must not contain '..' path traversal segments.`);
  }
  if (!path.win32.isAbsolute(v) && !path.posix.isAbsolute(v)) {
    throw new Error(`${label}: must be an absolute path.`);
  }
  return v;
}

function requireRelNotePath(value, label = 'note') {
  const v = requireCleanString(value, label, { maxLen: 512, rejectShellChars: true, rejectLeadingDash: true });
  if (PATH_BAD_CHARS_RE.test(v)) {
    throw new Error(`${label}: contains disallowed wildcard characters.`);
  }
  if (TRAVERSAL_RE.test(v)) {
    throw new Error(`${label}: must not contain '..' path traversal segments.`);
  }
  if (path.win32.isAbsolute(v) || path.posix.isAbsolute(v) || DRIVE_PREFIX_RE.test(v) || /^[\\/]/.test(v)) {
    throw new Error(`${label}: must be a relative path inside the vault.`);
  }
  return v;
}

function requireGid(value, label) {
  if (typeof value !== 'string') {
    throw new Error(`${label}: expected an Asana GID string.`);
  }
  if (CONTROL_CHAR_RE.test(value) || !GID_RE.test(value)) {
    throw new Error(`${label}: invalid Asana GID.`);
  }
  return value;
}

function requireHttpUrl(value, label = 'url') {
  const v = requireCleanString(value, label, { maxLen: 2048, rejectShellChars: false, rejectLeadingDash: true });
  if (/[\s`<>]/.test(v)) {
    throw new Error(`${label}: contains disallowed URL characters.`);
  }
  let parsed;
  try {
    parsed = new URL(v);
  } catch {
    throw new Error(`${label}: must be a valid http or https URL.`);
  }
  if (parsed.protocol !== 'https:' && parsed.protocol !== 'http:') {
    throw new Error(`${label}: must use http or https.`);
  }
  return v;
}

function optionalBoolean(value, label) {
  if (value === undefined) return false;
  if (typeof value !== 'boolean') {
    throw new Error(`${label}: expected a boolean.`);
  }
  return value;
}

function requireArgv(args) {
  if (!Array.isArray(args) || args.length === 0) {
    throw new Error('CLI invocation requires a non-empty argv array.');
  }
  for (let i = 0; i < args.length; i++) {
    const part = args[i];
    if (typeof part !== 'string') {
      throw new Error(`CLI argv[${i}] must be a string.`);
    }
    if (PROMPT_CONTROL_RE.test(part)) {
      throw new Error(`CLI argv[${i}] contains disallowed control characters.`);
    }
  }
  return args;
}

function parseJsonOutput(raw, label) {
  if (typeof raw !== 'string') {
    throw new Error(`${label}: expected JSON text from the entomatica command.`);
  }
  let parsed;
  try {
    parsed = JSON.parse(raw);
  } catch (err) {
    const detail = err && typeof err.message === 'string' ? err.message : String(err);
    throw new Error(`${label}: the entomatica command returned invalid JSON (${detail}).`);
  }
  if (!isPlainObject(parsed)) {
    throw new Error(`${label}: expected a JSON object from the entomatica command.`);
  }
  return parsed;
}

function errorMessage(err) {
  if (err && typeof err.message === 'string' && err.message.trim()) return err.message.trim();
  return String(err);
}

/**
 * Create integration command wrappers with injected editor and CLI dependencies.
 *
 * @param {{
 *   cli: (args: string[], timeoutMs?: number) => Promise<string | { ok: boolean, stdout?: string, stderr?: string, error?: string } | undefined>,
 *   vscode?: { window?: { showWarningMessage?: Function } },
 *   awake?: () => boolean,
 *   confirm?: (message: string, options: { modal: boolean, detail: string }, label: string) => Promise<boolean | string | undefined>,
 * }} deps
 */
function createIntegrations(deps) {
  const host = requirePlainObject(deps, 'createIntegrations');
  if (typeof host.cli !== 'function') {
    throw new Error('createIntegrations: `cli` must be a function.');
  }
  const checkAwake = host.awake === undefined ? () => true : host.awake;
  if (typeof checkAwake !== 'function') {
    throw new Error('createIntegrations: `awake` must be a function.');
  }
  if (host.confirm !== undefined && typeof host.confirm !== 'function') {
    throw new Error('createIntegrations: `confirm` must be a function.');
  }

  const isAwake = () => Boolean(checkAwake());

  async function runCli(argv, label, timeoutMs = DEFAULT_TIMEOUT_MS) {
    requireArgv(argv);
    const out = await host.cli(argv, timeoutMs);
    if (out === undefined) return undefined;
    if (typeof out === 'string') return out;
    if (isPlainObject(out) && typeof out.ok === 'boolean') {
      if (!out.ok) {
        const why = typeof out.error === 'string' && out.error.trim()
          ? out.error.trim()
          : typeof out.stderr === 'string' && out.stderr.trim()
            ? out.stderr.trim()
            : 'command failed';
        throw new Error(`${label}: ${why}`);
      }
      return typeof out.stdout === 'string' ? out.stdout : '';
    }
    throw new Error(`${label}: unexpected CLI runner response.`);
  }

  async function requestConfirm(message, detail, label) {
    const options = { modal: true, detail };
    if (typeof host.confirm === 'function') {
      const answer = await host.confirm(message, options, label);
      return answer === true || answer === label;
    }
    const showWarning = host.vscode && host.vscode.window && host.vscode.window.showWarningMessage;
    if (typeof showWarning === 'function') {
      const answer = await showWarning.call(host.vscode.window, message, options, label);
      return answer === label;
    }
    throw new Error('Vault upload requires a modal confirmation handler.');
  }

  /**
   * Scan an Obsidian vault folder for Markdown notes.
   * CLI: `entomatica context obsidian scan --folder DIR --json`
   */
  async function obsidianScan(args) {
    if (!isAwake()) return undefined;
    const input = requirePlainObject(args, 'obsidianScan');
    const folder = requireAbsPath(input.folder, 'obsidianScan.folder');
    const raw = await runCli(['context', 'obsidian', 'scan', '--folder', folder, '--json'], 'Obsidian scan');
    if (raw === undefined) return undefined;
    const parsed = parseJsonOutput(raw, 'Obsidian scan');
    if (!Array.isArray(parsed.notes)) {
      throw new Error('Obsidian scan: response is missing the `notes` array.');
    }
    return parsed;
  }

  /**
   * Link, create, or unlink an Obsidian note for a task.
   * CLI:
   * - `link`: `entomatica context obsidian link ID --folder DIR --note PATH [--write-back]`
   * - `create`: `entomatica context obsidian create ID --folder DIR --title T [--prompt P | --prompt-file F] [--write-back]`
   * - `unlink`: `entomatica context obsidian unlink ID`
   */
  async function obsidianContext(args) {
    if (!isAwake()) return undefined;
    const input = requirePlainObject(args, 'obsidianContext');
    const action = requireCleanString(input.action, 'obsidianContext.action', { maxLen: 32 });
    if (!OBSIDIAN_ACTIONS.includes(action)) {
      throw new Error(`obsidianContext.action: must be one of ${OBSIDIAN_ACTIONS.join(', ')}.`);
    }
    const id = requireTaskId(input.id, 'obsidianContext.id');
    const argv = ['context', 'obsidian', action, id];
    if (action === 'link') {
      argv.push('--folder', requireAbsPath(input.folder, 'obsidianContext.folder'));
      argv.push('--note', requireRelNotePath(input.note, 'obsidianContext.note'));
      if (optionalBoolean(input.writeBack, 'obsidianContext.writeBack')) argv.push('--write-back');
    } else if (action === 'create') {
      argv.push('--folder', requireAbsPath(input.folder, 'obsidianContext.folder'));
      argv.push('--title', requireCleanString(input.title, 'obsidianContext.title', { maxLen: 300 }));
      const hasPrompt = input.prompt !== undefined;
      const hasPromptFile = input.promptFile !== undefined;
      if (hasPrompt && hasPromptFile) {
        throw new Error('obsidianContext: provide either `prompt` or `promptFile`, not both.');
      }
      if (hasPrompt) {
        argv.push('--prompt', requireCleanString(input.prompt, 'obsidianContext.prompt', {
          maxLen: 32_768,
          allowNewlines: true,
          rejectShellChars: false,
          rejectLeadingDash: true,
        }));
      }
      if (hasPromptFile) {
        argv.push('--prompt-file', requireAbsPath(input.promptFile, 'obsidianContext.promptFile'));
      }
      if (optionalBoolean(input.writeBack, 'obsidianContext.writeBack')) argv.push('--write-back');
    }
    const raw = await runCli(argv, 'Obsidian context');
    if (raw === undefined) return undefined;
    return { ok: true, action, id: Number(id), message: raw.trim() };
  }

  /**
   * Refresh live Asana workspaces, projects, or open tasks.
   * CLI:
   * - `workspaces`: `entomatica context asana workspaces`
   * - `projects`: `entomatica context asana projects --workspace GID`
   * - `tasks`: `entomatica context asana tasks --project GID`
   */
  async function asanaRefresh(args = {}) {
    if (!isAwake()) return undefined;
    const input = requirePlainObject(args, 'asanaRefresh');
    let action;
    if (input.action !== undefined) {
      action = requireCleanString(input.action, 'asanaRefresh.action', { maxLen: 32 });
      if (!ASANA_REFRESH_ACTIONS.includes(action)) {
        throw new Error(`asanaRefresh.action: must be one of ${ASANA_REFRESH_ACTIONS.join(', ')}.`);
      }
    } else if (input.project !== undefined) {
      action = 'tasks';
    } else if (input.workspace !== undefined) {
      action = 'projects';
    } else {
      action = 'workspaces';
    }
    const argv = ['context', 'asana', action];
    if (action === 'projects') {
      argv.push('--workspace', requireGid(input.workspace, 'asanaRefresh.workspace'));
    } else if (action === 'tasks') {
      argv.push('--project', requireGid(input.project, 'asanaRefresh.project'));
    }
    const raw = await runCli(argv, 'Asana refresh');
    if (raw === undefined) return undefined;
    const parsed = parseJsonOutput(raw, 'Asana refresh');
    if (!Array.isArray(parsed.items)) {
      throw new Error('Asana refresh: response is missing the `items` array.');
    }
    return { action, ...parsed };
  }

  /**
   * Link or unlink an Asana task for a board task.
   * CLI:
   * - `link`: `entomatica context asana link ID --task GID [--project GID] [--name N] [--url U] [--write-back]`
   * - `unlink`: `entomatica context asana unlink ID`
   */
  async function asanaContext(args) {
    if (!isAwake()) return undefined;
    const input = requirePlainObject(args, 'asanaContext');
    const action = requireCleanString(input.action, 'asanaContext.action', { maxLen: 32 });
    if (!ASANA_CONTEXT_ACTIONS.includes(action)) {
      throw new Error(`asanaContext.action: must be one of ${ASANA_CONTEXT_ACTIONS.join(', ')}.`);
    }
    const id = requireTaskId(input.id, 'asanaContext.id');
    const argv = ['context', 'asana', action, id];
    if (action === 'link') {
      argv.push('--task', requireGid(input.task, 'asanaContext.task'));
      if (input.project !== undefined) {
        argv.push('--project', requireGid(input.project, 'asanaContext.project'));
      }
      if (input.name !== undefined) {
        argv.push('--name', requireCleanString(input.name, 'asanaContext.name', { maxLen: 300 }));
      }
      if (input.url !== undefined) {
        argv.push('--url', requireHttpUrl(input.url, 'asanaContext.url'));
      }
      if (optionalBoolean(input.writeBack, 'asanaContext.writeBack')) argv.push('--write-back');
    }
    const raw = await runCli(argv, 'Asana context');
    if (raw === undefined) return undefined;
    return { ok: true, action, id: Number(id), message: raw.trim() };
  }

  /**
   * List repository issues via `entomatica issues list --json`.
   * CLI: `entomatica issues list [--state open|closed|all] [--limit N] [--search Q] [--remote R] [--host H] --json`
   */
  async function issuesList(args = {}) {
    if (!isAwake()) return undefined;
    const input = requirePlainObject(args, 'issuesList');
    const argv = ['issues', 'list'];
    if (input.state !== undefined) {
      const state = requireCleanString(input.state, 'issuesList.state', { maxLen: 16 });
      if (!ISSUE_STATES.includes(state)) {
        throw new Error(`issuesList.state: must be one of ${ISSUE_STATES.join(', ')}.`);
      }
      argv.push('--state', state);
    }
    if (input.limit !== undefined) {
      if (!Number.isInteger(input.limit) || input.limit < 1 || input.limit > 1000) {
        throw new Error('issuesList.limit: expected an integer between 1 and 1000.');
      }
      argv.push('--limit', String(input.limit));
    }
    if (input.search !== undefined) {
      argv.push('--search', requireCleanString(input.search, 'issuesList.search', { maxLen: 256 }));
    }
    if (input.remote !== undefined) {
      const remote = requireCleanString(input.remote, 'issuesList.remote', { maxLen: 128 });
      if (!REMOTE_HOST_RE.test(remote)) {
        throw new Error('issuesList.remote: invalid remote name.');
      }
      argv.push('--remote', remote);
    }
    if (input.host !== undefined) {
      const hostName = requireCleanString(input.host, 'issuesList.host', { maxLen: 255 });
      if (!REMOTE_HOST_RE.test(hostName)) {
        throw new Error('issuesList.host: invalid host name.');
      }
      argv.push('--host', hostName);
    }
    argv.push('--json');
    const raw = await runCli(argv, 'Issues list');
    if (raw === undefined) return undefined;
    const parsed = parseJsonOutput(raw, 'Issues list');
    if (!Array.isArray(parsed.issues)) {
      throw new Error('Issues list: response is missing the `issues` array.');
    }
    return parsed;
  }

  /**
   * Run an encrypted vault upload for a task after explicit modal confirmation.
   * CLI: `entomatica vault upload ID --json`
   */
  async function vaultUpload(args) {
    if (!isAwake()) return undefined;
    const input = requirePlainObject(args, 'vaultUpload');
    const id = requireTaskId(input.id, 'vaultUpload.id');
    const confirmed = await requestConfirm(
      `Upload task #${id} to the configured encrypted vault?`,
      'This runs the configured external vault helper for this trusted board. Cancel leaves the board and git unchanged.',
      VAULT_CONFIRM_LABEL,
    );
    if (!confirmed) {
      return { cancelled: true };
    }
    const raw = await runCli(['vault', 'upload', id, '--json'], 'Vault upload', VAULT_TIMEOUT_MS);
    if (raw === undefined) return undefined;
    try {
      return parseJsonOutput(raw, 'Vault upload');
    } catch (err) {
      throw new Error(`Vault upload finished, but its status could not be parsed: ${errorMessage(err)}`);
    }
  }

  return {
    obsidianContext,
    obsidianScan,
    asanaContext,
    asanaRefresh,
    issuesList,
    vaultUpload,
  };
}

module.exports = {
  DEFAULT_TIMEOUT_MS,
  VAULT_TIMEOUT_MS,
  VAULT_CONFIRM_LABEL,
  createIntegrations,
  parseJsonOutput,
};
