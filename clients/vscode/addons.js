'use strict';

const fs = require('fs');
// The webview selects an action only. Package location, trust and approval
// come from native editor dialogs. Never turn an add-on message into argv.
const actions = new Set(['status', 'grants', 'verify', 'start', 'stop', 'revoke', 'purge']);
const changes = {
  stop: ['Stop the add-on?', 'Delivery stops. Already delivered data cannot be recalled.', 'Stop'],
  revoke: ['Revoke add-on access?', 'Stop delivery and invalidate the grant and its cursors. Data already delivered cannot be recalled.', 'Revoke'],
  purge: ['Delete stored measurements?', 'Remove this host’s retained status and any interrupted temporary board log. Deleted pages, backups and exported copies may remain.', 'Delete stored measurements'],
};
const hex = (value) => typeof value === 'string' && /^[0-9a-f]{64}$/.test(value);
const topics = (values) => Array.isArray(values) ? values.join(', ') || 'None' : 'Unknown';

async function manage(client, vscode, cliPath, action, webview) {
  if (!actions.has(action)) return;
  const root = client.root(), cli = cliPath();
  const current = () => root && cli && client.on() && client.root() === root && cliPath() === cli &&
    !client.gone && vscode.workspace.isTrusted === true;
  const report = (error) => webview.postMessage({ type: 'addonStatus', error });
  if (!current()) return report('Open a trusted project with Entomatica enabled and the command installed.');
  const config = vscode.workspace.getConfiguration('entomatica').inspect('path');
  if (
    config?.workspaceValue !== undefined
    || config?.workspaceFolderValue !== undefined
    || config?.workspaceRemoteValue !== undefined
    || config?.workspaceFolderRemoteValue !== undefined
  ) {
    return report('Remove the workspace override for entomatica.path before managing add-ons. Choose the command in user settings.');
  }
  const read = async (...args) => {
    if (!current()) return;
    const timeout = args[0] === 'verify' ? 60000 : 15000;
    const { data } = await client.cliJson(['addons', ...args], { quiet: true, timeout });
    return current() ? data : undefined;
  };
  if (action === 'verify' || action === 'start') {
    const trusted = () => current() && client.trusted === true;
    if (!trusted()) return client.warn('Trust this board before selecting an add-on.');
    const start = action === 'start';
    if (start && (await read('status'))?.available !== true) return client.warn('Add-on isolation is unavailable. Nothing started.');
    const [dir] = await vscode.window.showOpenDialog({
      title: 'Choose an installed add-on outside your projects', canSelectFiles: false,
      canSelectFolders: true, canSelectMany: false, openLabel: 'Choose package',
    }) || [];
    if (!dir || dir.scheme !== 'file' || !trusted()) return;
    const rawKey = await vscode.window.showInputBox({
      title: 'Trusted publisher public key',
      prompt: 'Use the Ed25519 public key you independently confirmed with the publisher.',
      validateInput: (v) => hex(typeof v === 'string' ? v.trim() : '') ? undefined : 'Enter 64 lowercase hexadecimal characters.',
    });
    const key = typeof rawKey === 'string' ? rawKey.trim() : '';
    if (!hex(key) || !trusted()) return;
    let packageDir = dir.fsPath;
    try { packageDir = fs.realpathSync(dir.fsPath); } catch { /* leave original for CLI error */ }
    const selection = ['--package', packageDir, '--publisher', key];
    const pkg = await read('verify', ...selection);
    if (!trusted()) return;
    if (pkg?.publisher !== key || !hex(pkg.digest) || !Array.isArray(pkg.requires) || !Array.isArray(pkg.optional)) {
      return client.warn('Package verification failed. Check the folder, publisher key and package inventory.');
    }
    const allowed = pkg.available === true && pkg.compatible === true && pkg.protocol === 1 &&
      pkg.requires.every((x) => x === 'task.lifecycle') && [...pkg.requires, ...pkg.optional].includes('task.lifecycle');
    const details = [
      `${pkg.id} ${pkg.version} · ${pkg.platform} · protocol ${pkg.protocol}\n${packageDir}`,
      `Publisher  ${key}\nDigest  ${pkg.digest}\nBoard  ${root}`,
      `Required  ${topics(pkg.requires)}\nOptional  ${topics(pkg.optional)}`,
      'Only task lifecycle is supported. The local add-on receives scoped task and event IDs, revision, state and elapsed milliseconds for this session. No titles, prompts or network access.',
      'Starting requires separate terminal consent for a temporary board log of up to 256 task IDs and state changes. It clears on stop. After a crash recording expires within 15 seconds. Delete stored measurements to clean up.',
      `Example  ${JSON.stringify(pkg.sample)}`,
      allowed ? 'Stop ends delivery. Revoke also invalidates access. Neither recalls data already sent.' : 'Isolation or protocol support is unavailable. This package cannot start.',
    ];
    if (!start || !allowed) return vscode.window.showInformationMessage('Package verified. No access granted.', { modal: true, detail: details.join('\n\n') });
    if (!(await client.confirmModal('Allow task.lifecycle for this session?', details, 'Continue in terminal')) || !trusted()) return;
    // Launch the command directly as a visible foreground process. The
    // engine verifies the approved digest again and requires terminal consent.
    const args = ['--project', root, 'addons', 'start', ...selection, '--grant', 'task.lifecycle', '--digest', pkg.digest];
    if ([cli, ...args].some((s) => /\$\{|[\x00-\x1f\x7f\u0080-\u009f]/.test(s))) return client.warn('Choose a path without control characters or editor variables.');
    const terminal = vscode.window.createTerminal({
      name: 'Entomatica · Add-on', shellPath: cli, shellArgs: args, cwd: root, isTransient: true,
    });
    if (typeof vscode.window.onDidCloseTerminal === 'function') {
      const sub = vscode.window.onDidCloseTerminal((closed) => {
        if (closed === terminal) {
          sub?.dispose?.();
          if (current()) void manage(client, vscode, cliPath, 'status', webview).catch(() => {});
        }
      });
    }
    terminal.show();
    return;
  }
  if (Object.hasOwn(changes, action)) {
    const [question, detail, label] = changes[action];
    if (!(await client.confirmModal(question, [root, detail], label))) return;
  }
  const data = await read(action);
  if (!current()) return;
  if (!data || !Array.isArray(data.topics) || typeof data.state !== 'string') {
    return report('The command could not complete this action. Check add-on support and refresh the status.');
  }
  // Forward only the status projection, never package paths or diagnostics.
  const { state, id, version, lag, gaps, last_stop, isolation, available, retention, cleanup_required } = data;
  client.post({ type: 'addonStatus', status: { state, id, version, lag, gaps, last_stop, isolation, available, retention, cleanup_required, topics: topics(data.topics) } });
}

module.exports = { manage };
