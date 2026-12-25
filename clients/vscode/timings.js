'use strict';
// Host polish helpers for the Entomatica sidebar: timings in the Output channel (F145), the
// settings menu with Speech / Dictate settings (F128) and the Close (work landed) dialog (F120).
//
// Adapted from Robert's own Entomatical board (the reference snapshot in this repository, imported
// from r-spring/entomatical development/entomatica at 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee,
// GNU GPL version 3 by its LICENSE file):
//   src/extension.ts (openSettings, its settings topics, the confirm dialogs)
// Changed: written as a small CommonJS module with no dependencies so it can be tested without a
// VS Code host; the settings topics follow this extension's SETTINGS_FOR map plus speech and
// cardTerminal; the timing line is new to this project and never carries prompts or tokens.
// This file is GPLv3, as the source it adapts.

const EXTENSION_ID = 'r-spring.entomatica';

// Control characters (newlines included) are turned into spaces so a line stays one line.
// eslint-disable-next-line no-control-regex
const CONTROL = /[\u0000-\u001f\u007f-\u009f\u2028\u2029]+/g;

function clean(value, limit) {
  const text = String(value === undefined || value === null ? '' : value).replace(CONTROL, ' ').replace(/\s+/g, ' ').trim();
  return text.length > limit ? text.slice(0, limit - 1) + '\u2026' : text;
}

// One line for the Output channel, e.g. "[timing] show #7: 14 ms". Only the operation name, the
// task id, the elapsed time and a short note are printed: never a prompt, a token or a secret.
function formatTimingLine(op, id, ms, extra) {
  const name = clean(op, 60) || 'operation';
  const idText = id === undefined || id === null || id === '' ? '' : ` #${clean(id, 40)}`;
  const n = Number(ms);
  const elapsed = Number.isFinite(n) && n >= 0 ? Math.round(n) : 0;
  const note = clean(extra, 80);
  return `[timing] ${name}${idText}: ${elapsed} ms${note ? ' ' + note : ''}`;
}

function defaultNow() {
  if (typeof performance !== 'undefined' && performance && typeof performance.now === 'function') return performance.now();
  return Date.now();
}

function appendSafely(outputChannel, line) {
  try {
    if (outputChannel && typeof outputChannel.appendLine === 'function') outputChannel.appendLine(line);
  } catch {
    // A closed or broken channel never breaks the operation it was timing.
  }
}

// Runs fn, then writes how long it took. A throw is noted as "(failed)" and rethrown unchanged.
async function measureTiming(outputChannel, op, id, fn, nowFn) {
  const now = typeof nowFn === 'function' ? nowFn : defaultNow;
  const start = now();
  let failed = false;
  try {
    return await fn();
  } catch (err) {
    failed = true;
    throw err;
  } finally {
    let elapsed = 0;
    try { elapsed = now() - start; } catch { elapsed = 0; }
    appendSafely(outputChannel, formatTimingLine(op, id, elapsed, failed ? '(failed)' : ''));
  }
}

// The settings menu. Topic ids match extension.js openSettings(about) where they overlap.
const SETTINGS_TOPICS = [
  { topic: 'usageMeters', label: 'Usage Meters', keyword: 'usage', description: 'Turn each provider\u2019s usage meters on or off' },
  { topic: 'all', label: 'All Entomatica Settings', keyword: '', description: 'Every setting of this extension' },
  { topic: 'speech', label: 'Speech / Dictate Settings', keyword: 'speech', description: 'Dictation provider, models and language' },
  { topic: 'cardTerminal', label: 'Card Terminal', keyword: 'cardTerminal', description: 'The terminal inside a card' },
  { topic: 'usage', label: 'Usage & Limits', keyword: 'usage', description: 'How often usage is refreshed' },
  { topic: 'terminal', label: 'Terminal & Tabs', keyword: 'terminal', description: 'Where task terminals open' },
  { topic: 'notifications', label: 'Notifications', keyword: 'notifications', description: 'Which events notify you' },
  { topic: 'programs', label: 'Programs & Paths', keyword: 'programs', description: 'Where each provider\u2019s program is' },
];

function settingsQuickPickItems() {
  return SETTINGS_TOPICS.map((t) => ({ label: t.label, description: t.description, topic: t.topic }));
}

// The VS Code Settings search for a topic; an unknown topic shows all of this extension's settings.
function settingsQuery(topic, extensionId) {
  const id = typeof extensionId === 'string' && /^[A-Za-z0-9._-]+$/.test(extensionId) ? extensionId : EXTENSION_ID;
  const found = SETTINGS_TOPICS.find((t) => t.topic === topic);
  const keyword = found ? found.keyword : '';
  return `@ext:${id}${keyword ? ' ' + keyword : ''}`;
}

async function openSettingsMenu(vscode, openSettingsFn) {
  const picked = await vscode.window.showQuickPick(settingsQuickPickItems(), {
    title: 'Entomatica Settings',
    placeHolder: 'Which settings?',
  });
  if (!picked || !picked.topic) return undefined;
  if (typeof openSettingsFn === 'function') return openSettingsFn(picked.topic);
  return vscode.commands.executeCommand('workbench.action.openSettings', settingsQuery(picked.topic));
}

// Close (work landed): asks in a modal dialog the board page cannot answer.
async function confirmCloseLanded(vscode, task) {
  const id = clean(task && task.id, 40);
  const title = clean(task && task.title, 60);
  const detail = [
    'Only work that is already in the project\u2019s branch is closed.',
    'The task\u2019s worktree and branch are removed.',
    'Nothing is committed, merged, or pushed.',
  ].join('\n\n');
  const answer = await vscode.window.showWarningMessage(
    `Close task #${id}${title ? ' ' + title : ''}?`,
    { modal: true, detail },
    'Close',
  );
  return answer === 'Close';
}

module.exports = {
  EXTENSION_ID,
  formatTimingLine,
  measureTiming,
  settingsQuickPickItems,
  settingsQuery,
  openSettingsMenu,
  confirmCloseLanded,
};
