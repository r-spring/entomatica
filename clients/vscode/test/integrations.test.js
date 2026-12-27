'use strict';
// SPDX-License-Identifier: GPL-3.0-only
// Focused unit tests for clients/vscode/integrations.js with stand-in CLI and confirmation hooks.
const test = require('node:test');
const assert = require('node:assert/strict');
const { createIntegrations, VAULT_CONFIRM_LABEL, VAULT_TIMEOUT_MS } = require('../integrations.js');

function makeHarness({ awake = true, respond = () => '', confirmResult = VAULT_CONFIRM_LABEL, useVscodeWarning = false } = {}) {
  const calls = [];
  const confirms = [];
  const cli = async (args, timeoutMs) => {
    calls.push({ args, timeoutMs });
    return respond(args, timeoutMs);
  };
  const deps = {
    cli,
    awake: () => awake,
  };
  if (useVscodeWarning) {
    deps.vscode = {
      window: {
        showWarningMessage: async (msg, opts, label) => {
          confirms.push({ via: 'vscode', msg, opts, label });
          return confirmResult;
        },
      },
    };
  } else {
    deps.confirm = async (msg, opts, label) => {
      confirms.push({ via: 'confirm', msg, opts, label });
      return confirmResult;
    };
  }
  return { api: createIntegrations(deps), calls, confirms };
}

test('obsidianScan: builds argv and parses VaultScan JSON', async () => {
  const vault = process.platform === 'win32' ? 'C:\\vault' : '/tmp/vault';
  const scan = { root: vault, notes: [{ rel_path: 'a.md', size_bytes: 12 }], truncated: false, dirs_visited: 1, skipped_symlinks: 0, skipped_oversized: 0 };
  const h = makeHarness({ respond: () => JSON.stringify(scan) });
  const out = await h.api.obsidianScan({ folder: vault });
  assert.deepEqual(out, scan);
  assert.deepEqual(h.calls[0].args, ['context', 'obsidian', 'scan', '--folder', vault, '--json']);
});

test('obsidianContext: link, create, unlink argv mappings and validation', async () => {
  const vault = process.platform === 'win32' ? 'C:\\vault' : '/tmp/vault';
  const h = makeHarness({ respond: () => 'Linked Obsidian note to task #7.\n' });
  const linked = await h.api.obsidianContext({ action: 'link', id: 7, folder: vault, note: 'notes/a.md', writeBack: true });
  assert.deepEqual(linked, { ok: true, action: 'link', id: 7, message: 'Linked Obsidian note to task #7.' });
  assert.deepEqual(h.calls[0].args, ['context', 'obsidian', 'link', '7', '--folder', vault, '--note', 'notes/a.md', '--write-back']);

  await h.api.obsidianContext({ action: 'create', id: '8', folder: '/tmp/vault', title: 'Sprint plan', prompt: 'Line 1\nLine 2' });
  assert.deepEqual(h.calls[1].args, ['context', 'obsidian', 'create', '8', '--folder', '/tmp/vault', '--title', 'Sprint plan', '--prompt', 'Line 1\nLine 2']);

  await h.api.obsidianContext({ action: 'unlink', id: 8 });
  assert.deepEqual(h.calls[2].args, ['context', 'obsidian', 'unlink', '8']);

  await assert.rejects(() => h.api.obsidianContext({ action: 'create', id: 1, folder: '/v', title: 'T', prompt: 'a', promptFile: '/p.md' }), /not both/);
  await assert.rejects(() => h.api.obsidianContext({ action: 'link', id: 1, folder: '/v', note: '../secret.md' }), /traversal/);
  await assert.rejects(() => h.api.obsidianContext({ action: 'link', id: 1, folder: '/v', note: '/abs.md' }), /relative/);
  await assert.rejects(() => h.api.obsidianContext({ action: 'bogus', id: 1 }), /must be one of/);
});

test('asanaRefresh & asanaContext: valid calls and GID validation', async () => {
  const h = makeHarness({
    respond: (args) => {
      if (args[2] === 'workspaces') return JSON.stringify({ items: [{ gid: 'ws_1', name: 'Main' }], truncated: false });
      if (args[2] === 'projects') return JSON.stringify({ items: [{ gid: 'p_1', name: 'Board' }], truncated: false });
      if (args[2] === 'tasks') return JSON.stringify({ items: [{ gid: 't_1', name: 'Fix bug' }], truncated: false });
      return 'ok\n';
    },
  });

  const ws = await h.api.asanaRefresh();
  assert.equal(ws.action, 'workspaces');
  assert.deepEqual(h.calls[0].args, ['context', 'asana', 'workspaces']);

  const projs = await h.api.asanaRefresh({ workspace: 'ws_1' });
  assert.equal(projs.action, 'projects');
  assert.deepEqual(h.calls[1].args, ['context', 'asana', 'projects', '--workspace', 'ws_1']);

  const tasks = await h.api.asanaRefresh({ action: 'tasks', project: 'p_1' });
  assert.equal(tasks.action, 'tasks');
  assert.deepEqual(h.calls[2].args, ['context', 'asana', 'tasks', '--project', 'p_1']);

  const linkRes = await h.api.asanaContext({
    action: 'link',
    id: 3,
    task: 't_1',
    project: 'p_1',
    name: 'Fix bug',
    url: 'https://app.asana.com/0/1/2?f=1&k=2',
    writeBack: true,
  });
  assert.equal(linkRes.ok, true);
  assert.deepEqual(h.calls[3].args, [
    'context', 'asana', 'link', '3',
    '--task', 't_1',
    '--project', 'p_1',
    '--name', 'Fix bug',
    '--url', 'https://app.asana.com/0/1/2?f=1&k=2',
    '--write-back',
  ]);

  await h.api.asanaContext({ action: 'unlink', id: 3 });
  assert.deepEqual(h.calls[4].args, ['context', 'asana', 'unlink', '3']);

  await assert.rejects(() => h.api.asanaRefresh({ workspace: '../bad' }), /invalid Asana GID/);
  await assert.rejects(() => h.api.asanaContext({ action: 'link', id: 3, task: 't_1', url: 'file:///etc/passwd' }), /http or https/);
});

test('issuesList: valid options, defaults, and invalid input rejection', async () => {
  const payload = { repo: { nameWithOwner: 'r-spring/entomatica' }, issues: [{ number: 12, title: 'Bug', state: 'OPEN', url: 'https://example.test/12', labels: [] }] };
  const h = makeHarness({ respond: () => JSON.stringify(payload) });
  const out = await h.api.issuesList({ state: 'open', limit: 20, search: 'sidebar', remote: 'origin', host: 'github.com' });
  assert.deepEqual(out, payload);
  assert.deepEqual(h.calls[0].args, ['issues', 'list', '--state', 'open', '--limit', '20', '--search', 'sidebar', '--remote', 'origin', '--host', 'github.com', '--json']);

  await h.api.issuesList();
  assert.deepEqual(h.calls[1].args, ['issues', 'list', '--json']);

  await assert.rejects(() => h.api.issuesList({ state: 'merged' }), /must be one of/);
  await assert.rejects(() => h.api.issuesList({ limit: 0 }), /between 1 and 1000/);
  await assert.rejects(() => h.api.issuesList({ search: 'foo\nbar' }), /control characters/);
  await assert.rejects(() => h.api.issuesList('bad'), /arguments object/);
});

test('strict input validation rejects non-object args, relative paths, control chars, shell patterns', async () => {
  const h = makeHarness();
  await assert.rejects(() => h.api.obsidianScan(null), /arguments object/);
  await assert.rejects(() => h.api.obsidianScan([]), /arguments object/);
  await assert.rejects(() => h.api.obsidianScan({ folder: 'relative/path' }), /absolute path/);
  await assert.rejects(() => h.api.obsidianScan({ folder: '/vault\n--bad' }), /control characters/);
  await assert.rejects(() => h.api.obsidianScan({ folder: '\\\\server\\share\\vault' }), /UNC|network/i);
  await assert.rejects(() => h.api.obsidianScan({ folder: '--help' }), /must not start with/);
  await assert.rejects(() => h.api.obsidianScan({ folder: '/vault/../other' }), /traversal/);
  await assert.rejects(() => h.api.vaultUpload({ id: -1 }), /positive integer/);
  await assert.rejects(() => h.api.vaultUpload({ id: '1;echo' }), /positive integer/);
  assert.equal(h.calls.length, 0);
});

test('malformed JSON returns clear user-facing errors', async () => {
  const h = makeHarness({ respond: () => '{not valid json' });
  await assert.rejects(() => h.api.obsidianScan({ folder: '/vault' }), /Obsidian scan:.*invalid JSON/);
  await assert.rejects(() => h.api.asanaRefresh(), /Asana refresh:.*invalid JSON/);
  await assert.rejects(() => h.api.issuesList(), /Issues list:.*invalid JSON/);
  await assert.rejects(() => h.api.vaultUpload({ id: 5 }), /Vault upload finished.*invalid JSON/);
});

test('vaultUpload: modal confirm runs CLI, modal cancel skips CLI, missing confirm fails closed', async () => {
  const rec = { state: 'uploaded', sha: 'abc', branch: 'main', attempts: 1, uncertain: false };
  const ok = makeHarness({ respond: () => JSON.stringify(rec), useVscodeWarning: true, confirmResult: VAULT_CONFIRM_LABEL });
  const out = await ok.api.vaultUpload({ id: 4 });
  assert.deepEqual(out, rec);
  assert.equal(ok.confirms.length, 1);
  assert.equal(ok.confirms[0].via, 'vscode');
  assert.equal(ok.confirms[0].opts.modal, true);
  assert.deepEqual(ok.calls[0].args, ['vault', 'upload', '4', '--json']);
  assert.equal(ok.calls[0].timeoutMs, VAULT_TIMEOUT_MS);

  const cancelled = makeHarness({ confirmResult: null });
  const res = await cancelled.api.vaultUpload({ id: 4 });
  assert.deepEqual(res, { cancelled: true });
  assert.equal(cancelled.confirms.length, 1);
  assert.equal(cancelled.calls.length, 0);

  const noConfirm = createIntegrations({ cli: async () => JSON.stringify(rec) });
  await assert.rejects(() => noConfirm.vaultUpload({ id: 4 }), /modal confirmation handler/);
});

test('awake() false skips every command and never prompts or invokes CLI', async () => {
  const h = makeHarness({ awake: false });
  assert.equal(await h.api.obsidianScan({ folder: '/vault' }), undefined);
  assert.equal(await h.api.obsidianContext({ action: 'unlink', id: 1 }), undefined);
  assert.equal(await h.api.asanaRefresh(), undefined);
  assert.equal(await h.api.asanaContext({ action: 'unlink', id: 1 }), undefined);
  assert.equal(await h.api.issuesList(), undefined);
  assert.equal(await h.api.vaultUpload({ id: 1 }), undefined);
  assert.equal(h.confirms.length, 0);
  assert.equal(h.calls.length, 0);
});

test('runQuiet-style { ok, stdout, error } CLI runner results are handled', async () => {
  const hOk = makeHarness({ respond: () => ({ ok: true, stdout: JSON.stringify({ repo: {}, issues: [] }) }) });
  assert.deepEqual(await hOk.api.issuesList(), { repo: {}, issues: [] });

  const hErr = makeHarness({ respond: () => ({ ok: false, error: 'gh not signed in' }) });
  await assert.rejects(() => hErr.api.issuesList(), /Issues list: gh not signed in/);
});
