'use strict';

const os = require('os');
const path = require('path');

// The webview selects an action only. Providers, permissions, how long to keep, and where a summary
// is saved come from native editor dialogs. Never turn a measurement message into argv.
const actions = new Set(['status', 'start', 'pause', 'resume', 'stop', 'fields', 'export', 'delete']);
const states = new Set(['off', 'active', 'paused', 'interrupted']);
const providers = [
  { label: 'Codex', id: 'codex', transcript: true },
  { label: 'Claude', id: 'claude', transcript: true },
  { label: 'Antigravity', id: 'antigravity', transcript: true, unversioned: true },
  { label: 'Grok', id: 'grok', unversioned: true },
];
const permissions = [
  { label: 'Read the transcript of each measured session', flag: '--read-transcripts', detail: 'Codex, Claude and Antigravity write their usage figures as lines in the session’s transcript, so they need this. Grok’s are in a separate usage file. Text is never kept.' },
  { label: 'Count task starts on this board', flag: '--count-starts', detail: 'Without it, how much of the board’s work was measured is unknown.' },
  { label: 'Include readings from provider versions nobody has reviewed', flag: '--allow-unreviewed', detail: 'Without it, those readings are set aside and only counted. Antigravity and Grok never state a version, so they need this.' },
];
const keeping = [{ label: 'Do not keep (default)', days: 0 }, ...[7, 30, 90].map((days) => ({ label: `${days} days`, days }))];
const OLD = 'This command does not have measurement yet. Update Entomatica.';
const isOld = (out) => /unknown command/i.test(out?.error || '');
const count = (value) => Number.isSafeInteger(value) && value >= 0 ? value : null;

// Forward only these fields, never paths or diagnostics. A number that is missing stays unknown.
function project(data) {
  const stored = data.stored || {};
  return {
    state: data.state,
    providers: providers.filter((p) => Array.isArray(data.providers) && data.providers.includes(p.id)).map((p) => p.id),
    transcripts: data.transcripts === true, starts_counted: data.starts_counted === true, unreviewed: data.unreviewed === true,
    keep_days: count(data.keep_days), tasks: count(data.tasks), calls: count(data.calls), readings: count(data.readings),
    set_aside: count(data.set_aside), gaps: count(data.gaps), last_stop: typeof data.last_stop === 'string' ? data.last_stop.slice(0, 300) : '',
    stored: { days: count(stored.days), bytes: count(stored.bytes), oldest: /^\d{4}-\d{2}-\d{2}$/.test(stored.oldest) ? stored.oldest : null },
  };
}

async function manage(client, vscode, cliPath, action, webview) {
  if (!actions.has(action)) return;
  const root = client.root(), cli = cliPath();
  const current = () => root && cli && client.on() && client.root() === root && cliPath() === cli &&
    !client.gone && vscode.workspace.isTrusted === true;
  const report = (error) => webview.postMessage({ type: 'measureStatus', error });
  if (!current()) return report('Open a trusted project with Entomatica enabled and the command installed.');
  const config = vscode.workspace.getConfiguration('entomatica').inspect('path');
  if (config?.workspaceValue !== undefined || config?.workspaceFolderValue !== undefined) {
    return report('Remove the workspace override for entomatica.path before using measurement. Choose the command in user settings.');
  }
  const read = async (what) => {
    if (!current()) return {};
    const { data, out } = await client.cliJson(['measure', what], { quiet: true, timeout: 15000 });
    return { data, out };
  };
  const failed = (text, out) => client.err(isOld(out) ? OLD : [text, out?.error].filter(Boolean).join(' '));

  if (action === 'fields') {
    const { data, out } = await read('fields');
    if (!current()) return;
    if (!data) return failed('The measured fields could not be read.', out);
    const document = await vscode.workspace.openTextDocument({ language: 'json', content: JSON.stringify(data, null, 2) + '\n' });
    if (current()) await vscode.window.showTextDocument(document);
    return;
  }
  if (action === 'export') {
    const now = await read('status');
    if (!current()) return;
    if (now.data?.stored?.days === 0) return client.warn('No measurements are kept for this board, so there is nothing to export. You choose how long to keep them when you start measuring.');
    const { data, out } = await read('export');
    if (!current()) return;
    if (!data) return failed('The summary was not exported.', out);
    const target = await vscode.window.showSaveDialog({
      title: 'Export measurement summary (private: it describes your work)', filters: { JSON: ['json'] },
      defaultUri: vscode.Uri.file(path.join(os.homedir(), 'entomatica-measurement.json')),
    });
    if (!target || !current()) return;
    try { await vscode.workspace.fs.writeFile(target, Buffer.from(JSON.stringify(data, null, 2) + '\n', 'utf8')); }
    catch (error) { client.err('The summary was not saved. ' + (error?.message || error)); }
    return;
  }
  if (action === 'start') {
    const trusted = () => current() && client.trusted === true;
    if (!trusted()) return client.warn('Trust this board before starting measurement.');
    const { data: now, out } = await read('status');
    if (!trusted()) return;
    if (!now) return failed('Measurement status could not be read. Nothing started.', out);
    if (now.state !== 'off' && now.state !== 'interrupted') return client.warn('Measurement is already running or paused on this board. Stop it before starting again.');
    const chosen = await vscode.window.showQuickPick(providers, { canPickMany: true, title: 'Measure which providers?', placeHolder: 'Only the providers you select are measured.' });
    if (!chosen || !trusted()) return;
    if (!chosen.length) return client.warn('No provider was selected. Nothing started.');
    const allowed = await vscode.window.showQuickPick(permissions, { canPickMany: true, title: 'What may measurement do?', placeHolder: 'Nothing is allowed until you select it.' });
    if (!allowed || !trusted()) return;
    const may = (flag) => allowed.some((p) => p.flag === flag);
    const names = (list) => list.map((p) => p.label).join(', ');
    const needs = chosen.filter((p) => p.transcript);
    if (needs.length && !may('--read-transcripts')) {
      return client.warn(`Nothing started. The usage figures of ${names(needs)} are lines in the session’s transcript, so measuring needs “${permissions[0].label}”.`);
    }
    let days = 0;
    if (now.can_keep === true) {
      const keep = await vscode.window.showQuickPick(keeping, { title: 'Keep measurements on this computer?', placeHolder: 'Kept measurements are deleted after the days you choose.' });
      if (!keep || !trusted()) return;
      days = keep.days;
    }
    const aside = may('--allow-unreviewed') ? [] : chosen.filter((p) => p.unversioned);
    const details = [
      `Board  ${root}\nProviders  ${names(chosen)}`,
      `Allowed\n${allowed.map((p) => `• ${p.label}`).join('\n') || '• Nothing more'}`,
      may('--count-starts') ? '' : 'Task starts are not counted, so how much of the board’s work was measured stays unknown.',
      aside.length ? `Readings from ${names(aside)} will be set aside and only counted, because no provider version is stated.` : '',
      days ? `Measurements are kept on this computer for ${days} days.` : now.can_keep === true ? 'Measurements are not kept.' : 'Measurements are not kept. This computer cannot keep them.',
      'Nothing leaves this computer and no model is called. Only sessions started or continued from now on are measured.',
      'The terminal asks you once more before anything is measured.',
    ];
    if (!(await client.confirmModal('Start measurement on this board?', details, 'Continue in terminal')) || !trusted()) return;
    // Launch the command directly as a visible foreground process. The engine asks for consent there.
    const args = ['--project', root, 'measure', 'start', ...chosen.flatMap((p) => ['--provider', p.id]),
      ...allowed.map((p) => p.flag), ...(days ? ['--keep', String(days)] : [])];
    if ([cli, ...args].some((s) => /\$\{|[\x00-\x1f]/.test(s))) return client.warn('Choose a path without control characters or editor variables.');
    vscode.window.createTerminal({
      name: 'Entomatica · Measurement', shellPath: cli, shellArgs: args, cwd: root, isTransient: true,
    }).show();
    return;
  }
  if (action === 'delete' && !(await client.confirmModal('Delete kept measurements?',
    [root, 'Remove every kept measurement of this board from this computer. Copies you already exported stay.'], 'Delete kept measurements'))) return;
  const { data, out } = await read(action);
  if (!current()) return;
  if (!data || !states.has(data.state)) {
    if (action !== 'status') return failed('The command could not complete this action. Refresh the status.', out);
    return report(isOld(out) ? OLD : 'Measurement status could not be read. Choose Refresh to try again.');
  }
  client.post({ type: 'measureStatus', status: project(data) });
}

module.exports = { manage };
