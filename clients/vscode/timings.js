'use strict';
// Host polish helpers for the Entomatica sidebar: timings in the Output channel (F145) and the
// settings menu with Speech / Dictate settings (F128).
// Adapted from r-spring/entomatical (src/extension.ts openSettings, development/entomatica at
// 1a7e7f0, GPL-3.0). Zero deps; timing lines never carry prompts, tokens, or secrets.

const EXTENSION_ID = 'r-spring.entomatica';
// eslint-disable-next-line no-control-regex
const CONTROL = /[\u0000-\u001f\u007f-\u009f\u2028\u2029]+/g;
const clean = (v, limit) => { const s = String(v ?? '').replace(CONTROL, ' ').replace(/\s+/g, ' ').trim(); return s.length > limit ? s.slice(0, limit - 1) + '\u2026' : s; };
const defaultNow = () => (typeof performance !== 'undefined' && typeof performance?.now === 'function' ? performance.now() : Date.now());

function formatTimingLine(op, id, ms, extra) {
  const name = clean(op, 60) || 'operation';
  const idText = id === undefined || id === null || id === '' ? '' : ` #${clean(id, 40)}`;
  const n = Number(ms), elapsed = Number.isFinite(n) && n >= 0 ? Math.round(n) : 0, note = clean(extra, 80);
  return `[timing] ${name}${idText}: ${elapsed} ms${note ? ' ' + note : ''}`;
}

async function measureTiming(outputChannel, op, id, fn, nowFn) {
  const now = typeof nowFn === 'function' ? nowFn : defaultNow, start = now();
  let failed = false;
  try { return await fn(); } catch (err) { failed = true; throw err; } finally {
    let elapsed = 0;
    try { elapsed = now() - start; } catch { elapsed = 0; }
    try { outputChannel?.appendLine?.(formatTimingLine(op, id, elapsed, failed ? '(failed)' : '')); } catch {}
  }
}

const SETTINGS_TOPICS = [
  { topic: 'usageMeters', label: 'Usage Meters', keyword: 'usage', description: 'Turn each provider\u2019s usage meters on or off' },
  { topic: 'all', label: 'All Entomatica Settings', keyword: '', description: 'Every setting of this extension' },
  { topic: 'speech', label: 'Speech / Dictate Settings', keyword: 'speech', description: 'Which program, which language, and how long a pause ends it' },
  { topic: 'cardTerminal', label: 'Card Terminal', keyword: 'cardTerminal', description: 'The terminal inside a card' },
  { topic: 'usage', label: 'Usage & Limits', keyword: 'usage', description: 'How often usage is refreshed' },
  { topic: 'terminal', label: 'Terminal & Tabs', keyword: 'terminal', description: 'Where task terminals open' },
  { topic: 'notifications', label: 'Notifications', keyword: 'notifications', description: 'Which events notify you' },
  { topic: 'programs', label: 'Programs & Paths', keyword: 'programs', description: 'Where each provider\u2019s program is' },
];

const settingsQuickPickItems = () => SETTINGS_TOPICS.map(({ label, description, topic }) => ({ label, description, topic }));
const settingsQuery = (topic, extensionId) => {
  const id = typeof extensionId === 'string' && /^[A-Za-z0-9._-]+$/.test(extensionId) ? extensionId : EXTENSION_ID;
  const found = SETTINGS_TOPICS.find((t) => t.topic === topic);
  return `@ext:${id}${found?.keyword ? ' ' + found.keyword : ''}`;
};

async function openSettingsMenu(vscode, openSettingsFn) {
  const picked = await vscode.window.showQuickPick(settingsQuickPickItems(), { title: 'Entomatica Settings', placeHolder: 'Which settings?' });
  if (!picked?.topic) return undefined;
  return typeof openSettingsFn === 'function' ? openSettingsFn(picked.topic) : vscode.commands.executeCommand('workbench.action.openSettings', settingsQuery(picked.topic));
}

module.exports = { EXTENSION_ID, SETTINGS_TOPICS, formatTimingLine, measureTiming, settingsQuickPickItems, settingsQuery, openSettingsMenu };
