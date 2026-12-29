'use strict';

const crypto = require('node:crypto');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { guardTrustedCli, samePath } = require('./host-util');

// Entomatica Add-on System v2 host manager.
// Webview messages select an action and validated identifiers only.
// Package paths, trust decisions, and capability grants come from native editor dialogs.
const ACTIONS = new Set([
  'list', 'status', 'grants', 'install', 'enable', 'disable',
  'start', 'stop', 'revoke', 'purge-data', 'uninstall', 'open-panel', 'slot-event',
]);
const NEEDS_ID = new Set([
  'enable', 'disable', 'start', 'stop', 'revoke', 'purge-data', 'uninstall', 'open-panel', 'slot-event',
]);
const ID_RE = /^[a-z][a-z0-9-]*(?:\.[a-z][a-z0-9-]*)+$/;
const EVENT_RE = /^[a-zA-Z0-9._:-]{1,64}$/;
const PANEL_ID_RE = /^[a-z][a-z0-9-]{0,63}$/;
const RETENTIONS = new Set(['volatile', '7d', '30d', '90d', 'keep']);
const TONES = new Set(['neutral', 'ok', 'warn', 'error']);
const ADVISOR_STATUSES = new Set(['recommend', 'retain', 'clarify', 'deterministic', 'abstain']);
const ADVISOR_ACTIONS = new Set(['accept_suggestion', 'dismiss', 'open_panel']);
const SECTION_ROW_KINDS = new Set(['toggle', 'select', 'number', 'action']);
const FORBIDDEN_KEYS = new Set([
  'html', 'innerhtml', 'outerhtml', 'dangerouslysetinnerhtml', 'markup', 'script', 'style', 'svg', 'rawhtml',
]);
const CSS_VAR_RE = /^--ea-[a-z0-9-]+$/i;
const BAD_CSS_VALUE = /[;<>{}]|<\/style|url\s*\(|expression\s*\(/i;
const HTML_TAG_RE = /<\/?[a-zA-Z!][^>]*>/;
const BAD_URL_RE = /(?:javascript|vbscript)\s*:|data\s*:\s*text\/html/i;
const SLOT_MOUNTS = new Set(['bar.pill', 'card.badge', 'composer.advisor', 'composer.action', 'settings.section']);
const SLOT_ID_RE = /^[a-zA-Z0-9._-]{1,64}$/;
const PANEL_HTML_MAX_BYTES = 256 * 1024;

const CAPABILITIES = Object.freeze({
  'telemetry.lifecycle': [1, 'Observe anonymous task state changes and durations.'],
  'telemetry.shape': [1, 'Observe task type and difficulty scores (no prompt text).'],
  'telemetry.model': [1, 'Observe which model, effort, and permission class ran.'],
  'telemetry.usage': [1, 'Observe token counts, latency breakdowns, and data gaps.'],
  'telemetry.outcome': [1, 'Observe pass/miss verdicts, check totals, and rework counts.'],
  'board.tasks': [2, 'Read live task cards, titles, worktrees, and dependencies.'],
  'board.processes': [2, 'Watch child processes each task starts (secrets redacted).'],
  'board.activity': [2, 'Watch subagents, active tools, file touches, clashes, and context usage.'],
  'board.multi': [2, 'Access all trusted Entomatica boards (not just one).'],
  'inspect.ondemand': [2, 'Load redacted chat, terminal, tool output, or diffs only on click.'],
  'action.focus': [3, 'Jump to a task’s session or open its files on double-click.'],
  'action.advise': [3, 'Show advisory recommendations in New task and cards.'],
  'action.propose_plan': [3, 'Send a draft plan into Plan Review for editing and confirmation.'],
  'action.record_verdict': [3, 'Save a verdict or tag you explicitly pick back to the board.'],
  'ui.slots': [4, 'Add declarative controls and badges inside the board UI.'],
  'ui.panel': [4, 'Open an interactive view inside Entomatica.'],
});

const TIER_LABELS = {
  1: 'Tier 1 — Sanitized telemetry',
  2: 'Tier 2 — Rich local workspace',
  3: 'Tier 3 — Gated host actions',
  4: 'Tier 4 — UI extension points',
};

const CONFIRMS = {
  stop: ['Stop add-on?', 'Gracefully stop this add-on. Already delivered data cannot be recalled.', 'Stop'],
  revoke: ['Revoke add-on access?', 'Bump grant_epoch, close active streams, invalidate cursors, and stop delivery. Already delivered data cannot be recalled.', 'Revoke'],
  'purge-data': ['Delete add-on data?', 'Remove this add-on’s private data folder outside your repos. Exported files elsewhere are unaffected.', 'Delete data'],
  uninstall: ['Uninstall add-on?', 'Stop, revoke access, and remove the installed bundle and registry entry.', 'Uninstall'],
};

const validId = (v) => typeof v === 'string' && v.length >= 3 && v.length <= 64 && ID_RE.test(v);
const isPlainObject = (v) => !!v && typeof v === 'object' && !Array.isArray(v);
const safeStr = (v, max = 200) => (typeof v === 'string' ? v.slice(0, max) : undefined);
const safeNum = (v) => (typeof v === 'number' && Number.isFinite(v) ? v : undefined);
const escapeHtml = (s) => String(s).replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
const escapeAttr = (s) => String(s).replace(/[&<>"]/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;' }[c]));
const escapesRel = (rel) => !rel || rel === '..' || rel.startsWith('..' + path.sep) || path.isAbsolute(rel);
const insideRel = (rel) => rel === '' || (rel !== '..' && !rel.startsWith('..' + path.sep) && !path.isAbsolute(rel));

function sanitizeBoardScope(rawScope) {
  if (typeof rawScope === 'string') return safeStr(rawScope, 64);
  if (Array.isArray(rawScope)) return rawScope.filter((x) => typeof x === 'string').map((x) => safeStr(x, 64)).slice(0, 16);
  if (isPlainObject(rawScope)) {
    if (rawScope.kind === 'all') return 'all';
    if (rawScope.kind === 'specific' && Array.isArray(rawScope.boards)) {
      return rawScope.boards.filter((x) => typeof x === 'string').map((x) => safeStr(x, 64)).slice(0, 16);
    }
  }
  return undefined;
}

function trustedBoardId(root) {
  if (!root) return undefined;
  const envHome = process.env.ENTOMATICA_HOME;
  const home = envHome ? (path.isAbsolute(envHome) ? envHome : '') : path.join(os.homedir(), '.entomatica');
  if (!home) return undefined;
  const boardsDir = path.join(home, 'boards');
  let realRoot = path.resolve(root);
  try { realRoot = fs.realpathSync(root); } catch { /* synthetic */ }
  let entries;
  try { entries = fs.readdirSync(boardsDir, { withFileTypes: true }); } catch { return undefined; }
  for (const entry of entries) {
    if (!/^[0-9a-f]{32}$/.test(entry.name) || entry.isSymbolicLink() || !entry.isFile()) continue;
    try {
      const raw = fs.readFileSync(path.join(boardsDir, entry.name), 'utf8').trim().replace(/^\\\\\?\\/, '');
      if (!raw) continue;
      let realTarget = path.resolve(raw);
      try { realTarget = fs.realpathSync(raw); } catch { /* synthetic */ }
      if (samePath(realTarget, realRoot)) return entry.name;
    } catch { /* ignore */ }
  }
  return undefined;
}

function capList(values) {
  if (!Array.isArray(values)) return [];
  return [...new Set(values.filter((c) => typeof c === 'string' && Object.hasOwn(CAPABILITIES, c)))];
}

function formatCapGroups(caps) {
  const byTier = { 1: [], 2: [], 3: [], 4: [] };
  for (const cap of capList(caps)) {
    const [tier, summary] = CAPABILITIES[cap];
    byTier[tier].push(`  • ${cap} — ${summary}`);
  }
  const lines = [];
  for (const tier of [1, 2, 3, 4]) {
    if (byTier[tier].length) lines.push(`${TIER_LABELS[tier]}\n${byTier[tier].join('\n')}`);
  }
  return lines.length ? lines.join('\n\n') : 'No capabilities requested.';
}

function sanitizePanel(p) {
  if (!isPlainObject(p) || !PANEL_ID_RE.test(p.id || '')) return null;
  const title = safeStr(p.title, 64) || p.id;
  const placement = ['tab', 'floating', 'sidebar'].includes(p.placement) ? p.placement : 'tab';
  return { id: p.id, title, placement };
}

function sanitizeAddon(raw) {
  if (!isPlainObject(raw)) return null;
  const granted = capList(raw.granted || raw.topics);
  const requires = capList(raw.requires);
  const optional = capList(raw.optional);
  const tiers = [...new Set(granted.map((c) => CAPABILITIES[c][0]))].sort((a, b) => a - b);
  const panels = Array.isArray(raw.panels) ? raw.panels.map(sanitizePanel).filter(Boolean) : [];
  const slots = Array.isArray(raw.slots)
    ? raw.slots
      .filter((s) => isPlainObject(s) && typeof s.id === 'string' && s.id.length <= 64)
      .map((s) => ({ id: s.id, mount: safeStr(s.mount, 40) || '' }))
    : [];
  const out = {
    id: validId(raw.id) ? raw.id : safeStr(raw.id, 64),
    name: safeStr(raw.name, 64),
    version: safeStr(raw.version, 32),
    description: safeStr(raw.description, 280),
    mode: ['bundle', 'companion', 'hybrid'].includes(raw.mode) ? raw.mode : undefined,
    state: safeStr(raw.state, 32) || 'unknown',
    enabled: raw.enabled === true,
    auto_start: raw.auto_start === true,
    unsigned: raw.unsigned === true || raw.publisher_key === null,
    publisher: safeStr(raw.publisher_name || (typeof raw.publisher === 'string' ? raw.publisher : raw.publisher?.name), 64),
    granted,
    requires,
    optional,
    tiers,
    topics: granted.length ? granted.join(', ') : 'None',
    board_scope: sanitizeBoardScope(raw.board_scope),
    retention: RETENTIONS.has(raw.retention) ? raw.retention : undefined,
    grant_epoch: safeNum(raw.grant_epoch),
    lag: safeNum(raw.lag),
    gaps: safeNum(raw.gaps),
    last_stop: safeStr(raw.last_stop, 120),
    available: typeof raw.available === 'boolean' ? raw.available : undefined,
    cleanup_required: raw.cleanup_required === true ? true : undefined,
    panels,
    slots,
  };
  return Object.fromEntries(Object.entries(out).filter(([, v]) => v !== undefined));
}

function hasUnsafeContent(value, depth = 0) {
  if (depth > 8) return true;
  if (typeof value === 'string') return HTML_TAG_RE.test(value) || BAD_URL_RE.test(value);
  if (Array.isArray(value)) return value.some((v) => hasUnsafeContent(v, depth + 1));
  if (isPlainObject(value)) {
    for (const [k, v] of Object.entries(value)) {
      if (FORBIDDEN_KEYS.has(k.toLowerCase())) return true;
      if (hasUnsafeContent(v, depth + 1)) return true;
    }
  }
  return false;
}

function boundedString(v, min, max) {
  if (typeof v !== 'string') return null;
  if (v.length < min || v.length > max) return null;
  if (HTML_TAG_RE.test(v) || BAD_URL_RE.test(v)) return null;
  return v;
}

function validateSlotDescriptor(desc) {
  if (!isPlainObject(desc) || typeof desc.kind !== 'string') return null;
  if (hasUnsafeContent(desc)) return null;

  const tone = desc.tone === undefined ? 'neutral' : (TONES.has(desc.tone) ? desc.tone : null);
  if (!tone) return null;

  const tooltip = desc.tooltip === undefined ? undefined : boundedString(desc.tooltip, 0, 200);
  if (desc.tooltip !== undefined && tooltip === null) return null;

  switch (desc.kind) {
    case 'pill': {
      const text = boundedString(desc.text, 1, 48);
      if (text === null) return null;
      const out = { kind: 'pill', text, tone };
      if (desc.badge !== undefined) {
        if (typeof desc.badge !== 'number' || !Number.isFinite(desc.badge) || desc.badge < 0 || desc.badge > 99999) return null;
        out.badge = Math.floor(desc.badge);
      }
      if (tooltip !== undefined) out.tooltip = tooltip;
      if (desc.action !== undefined) {
        if (!isPlainObject(desc.action)) return null;
        if (desc.action.type === 'open_panel' && PANEL_ID_RE.test(desc.action.panel_id || '')) {
          out.action = { type: 'open_panel', panel_id: desc.action.panel_id };
        } else if (desc.action.type === 'emit_event' && EVENT_RE.test(desc.action.event || '')) {
          out.action = { type: 'emit_event', event: desc.action.event };
        } else {
          return null;
        }
      }
      return out;
    }
    case 'badge': {
      const text = boundedString(desc.text, 1, 24);
      if (text === null) return null;
      const out = { kind: 'badge', text, tone };
      if (tooltip !== undefined) out.tooltip = tooltip;
      return out;
    }
    case 'advisor': {
      if (!ADVISOR_STATUSES.has(desc.status)) return null;
      const headline = boundedString(desc.headline, 1, 120);
      if (headline === null) return null;
      const out = { kind: 'advisor', status: desc.status, headline, tone };
      if (desc.rows !== undefined) {
        if (!Array.isArray(desc.rows) || desc.rows.length > 8) return null;
        const rows = [];
        for (const r of desc.rows) {
          if (!isPlainObject(r)) return null;
          const label = boundedString(r.label, 1, 40);
          const value = boundedString(String(r.value ?? ''), 0, 80);
          if (label === null || value === null) return null;
          rows.push({ label, value });
        }
        out.rows = rows;
      }
      if (desc.actions !== undefined) {
        if (!Array.isArray(desc.actions) || desc.actions.length > 4) return null;
        const actions = [];
        for (const a of desc.actions) {
          if (!isPlainObject(a) || !ADVISOR_ACTIONS.has(a.type)) return null;
          const item = { type: a.type };
          if (a.label !== undefined) {
            const label = boundedString(a.label, 1, 40);
            if (label === null) return null;
            item.label = label;
          }
          if (a.type === 'open_panel') {
            if (!PANEL_ID_RE.test(a.panel_id || '')) return null;
            item.panel_id = a.panel_id;
          }
          actions.push(item);
        }
        out.actions = actions;
      }
      return out;
    }
    case 'button': {
      const label = boundedString(desc.label, 1, 40);
      if (label === null || !EVENT_RE.test(desc.event || '')) return null;
      const out = { kind: 'button', label, event: desc.event };
      if (tooltip !== undefined) out.tooltip = tooltip;
      return out;
    }
    case 'section': {
      if (!Array.isArray(desc.rows) || desc.rows.length > 16) return null;
      const rows = [];
      for (const r of desc.rows) {
        if (!isPlainObject(r) || !SECTION_ROW_KINDS.has(r.kind)) return null;
        const id = boundedString(r.id, 1, 64);
        const label = boundedString(r.label, 1, 64);
        if (id === null || label === null) return null;
        const item = { kind: r.kind, id, label };
        if (r.kind === 'toggle' && r.value !== undefined) {
          if (typeof r.value !== 'boolean') return null;
          item.value = r.value;
        }
        if (r.kind === 'number') {
          if (r.value !== undefined && safeNum(r.value) === undefined) return null;
          if (r.min !== undefined && safeNum(r.min) === undefined) return null;
          if (r.max !== undefined && safeNum(r.max) === undefined) return null;
          if (r.value !== undefined) item.value = r.value;
          if (r.min !== undefined) item.min = r.min;
          if (r.max !== undefined) item.max = r.max;
        }
        if (r.kind === 'select') {
          if (!Array.isArray(r.options) || r.options.length > 32) return null;
          const opts = [];
          for (const opt of r.options) {
            const s = boundedString(opt, 1, 64);
            if (s === null) return null;
            opts.push(s);
          }
          item.options = opts;
          if (r.value !== undefined) {
            const val = boundedString(r.value, 1, 64);
            if (val === null) return null;
            item.value = val;
          }
        }
        rows.push(item);
      }
      return { kind: 'section', rows };
    }
    default:
      return null;
  }
}

function sanitizeSlotUpdates(rawSlots) {
  if (!Array.isArray(rawSlots)) return [];
  const out = [];
  for (const item of rawSlots) {
    if (out.length >= 64) break;
    if (!isPlainObject(item)) continue;
    const addonId = item.addonId ?? item.addon_id;
    const slotId = item.slotId ?? item.slot_id;
    const mount = item.mount;
    if (!validId(addonId) || typeof slotId !== 'string' || !SLOT_ID_RE.test(slotId) || !SLOT_MOUNTS.has(mount)) continue;
    const descriptor = validateSlotDescriptor(item.descriptor);
    if (!descriptor) continue;
    const entry = { addonId, slotId, mount, descriptor };
    const taskId = item.taskId ?? item.task_id;
    if (taskId !== undefined && taskId !== null && taskId !== '') {
      const tid = String(taskId).trim();
      if (/^[1-9]\d{0,8}$/.test(tid)) entry.taskId = tid;
      else continue;
    }
    out.push(entry);
  }
  return out;
}

function resolvePanelEntry(addon, panelDecl) {
  const installDir = addon?.install_dir || addon?.dir;
  const entry = panelDecl?.entry;
  if (typeof installDir !== 'string' || !installDir) throw new Error('Add-on install directory is unavailable.');
  if (typeof entry !== 'string' || !entry) throw new Error('Panel entry path is missing.');
  if (entry.includes('\\') || entry.includes('\0') || entry.includes('://') || entry.startsWith('/') || /^[a-zA-Z]:/.test(entry)) {
    throw new Error('Panel entry path is invalid.');
  }
  const segments = entry.split('/');
  if (segments[0] !== 'ui' || segments.length < 2 || segments.some((s) => !s || s === '.' || s === '..')) {
    throw new Error('Panel entry must stay strictly inside ui/.');
  }
  const uiRoot = path.resolve(installDir, 'ui');
  const target = path.resolve(installDir, ...segments);
  const rel = path.relative(uiRoot, target);
  if (escapesRel(rel)) {
    throw new Error('Panel entry escapes the add-on ui/ directory.');
  }
  return { uiRoot, target, rel: rel.split(path.sep).join('/') };
}

function formatThemeVars(themeCssVars) {
  if (!isPlainObject(themeCssVars)) return '';
  const lines = [];
  for (const [k, v] of Object.entries(themeCssVars)) {
    if (!CSS_VAR_RE.test(k) || typeof v !== 'string' || v.length > 128 || BAD_CSS_VALUE.test(v)) continue;
    lines.push(`${k}: ${v};`);
  }
  return lines.join(' ');
}

function buildBootstrapScript(safeNonce) {
  return [
    `<script nonce="${safeNonce}">`,
    '(() => {',
    '  const api = typeof acquireVsCodeApi === "function" ? acquireVsCodeApi() : null;',
    '  const listeners = new Set();',
    '  window.addEventListener("message", (e) => {',
    '    const m = e && e.data;',
    '    if (m && m.type === "addonPanelMessage") listeners.forEach((fn) => fn(m.message));',
    '  });',
    '  const post = (event, payload) => {',
    '    if (!api || typeof event !== "string" || !/^[a-zA-Z0-9._:-]{1,64}$/.test(event)) return;',
    '    api.postMessage({ type: "addonEvent", event, payload: payload && typeof payload === "object" ? payload : {} });',
    '  };',
    '  const emit = (a, b) => {',
    '    if (typeof a === "string") { post(a, b); return; }',
    '    if (a && typeof a === "object" && typeof a.type === "string") post(a.type, a);',
    '  };',
    '  window.entomaticaAddon = Object.freeze({',
    '    post,',
    '    emit,',
    '    onMessage(fn) { if (typeof fn === "function") listeners.add(fn); return () => listeners.delete(fn); },',
    '  });',
    '})();',
    '</script>',
  ].join('\n');
}

function resolveBundleAsset(rawRef, baseDir, realInstall, webview, mkUri) {
  const ref = String(rawRef || '').trim();
  if (!ref || ref.includes('\0') || ref.startsWith('/') || ref.startsWith('\\') || ref.startsWith('//')
    || /^[a-zA-Z]:/.test(ref) || /^[a-zA-Z][a-zA-Z0-9+.-]*:/.test(ref)) {
    throw new Error(`Disallowed panel asset reference: ${ref.slice(0, 80)}`);
  }
  const clean = ref.split(/[?#]/)[0];
  if (!clean || clean.includes('\\')) {
    throw new Error(`Invalid panel asset path: ${ref.slice(0, 80)}`);
  }
  const resolved = path.resolve(baseDir, clean);
  const rel = path.relative(realInstall, resolved);
  if (escapesRel(rel)) {
    throw new Error('Panel asset escapes the add-on directory.');
  }
  let finalPath = resolved;
  if (fs.existsSync(resolved)) {
    finalPath = fs.realpathSync(resolved);
    const realRel = path.relative(realInstall, finalPath);
    if (escapesRel(realRel)) {
      throw new Error('Panel asset resolves outside the add-on directory.');
    }
  }
  return webview?.asWebviewUri ? String(webview.asWebviewUri(mkUri(finalPath))) : '';
}

function renderPanelHtml(addon, panelDecl, themeCssVars, webview, nonce, toUri) {
  const { uiRoot, target, rel: entryRel } = resolvePanelEntry(addon, panelDecl);
  const safeNonce = typeof nonce === 'string' && /^[A-Za-z0-9+/=_-]{16,128}$/.test(nonce)
    ? nonce
    : crypto.randomBytes(16).toString('base64');
  const cspSource = String(webview?.cspSource || '');
  const csp = `default-src 'none'; img-src ${cspSource} data: blob:; style-src ${cspSource} 'unsafe-inline'; script-src 'nonce-${safeNonce}' ${cspSource}; font-src ${cspSource}; connect-src 'none';`;
  const vars = formatThemeVars(themeCssVars);
  const mkUri = typeof toUri === 'function' ? toUri : (fsPath) => ({ scheme: 'file', fsPath });
  const bootstrap = buildBootstrapScript(safeNonce);

  if (fs.existsSync(target) && fs.existsSync(uiRoot)) {
    const installDir = path.resolve(addon.install_dir || addon.dir);
    const realInstall = fs.realpathSync(installDir);
    const realUi = fs.realpathSync(uiRoot);
    const realTarget = fs.realpathSync(target);
    const relUi = path.relative(realUi, realTarget);
    if (escapesRel(relUi)) {
      throw new Error('Panel entry resolves outside the add-on ui/ directory.');
    }
    const stat = fs.statSync(realTarget);
    if (stat.isFile()) {
      if (stat.size > PANEL_HTML_MAX_BYTES) {
        throw new Error('Panel entry exceeds 256 KiB limit.');
      }
      const baseDir = path.dirname(realTarget);
      let raw = fs.readFileSync(realTarget, 'utf8');
      raw = raw.replace(/<meta\b[^>]*http-equiv\s*=\s*(?:"Content-Security-Policy"|'Content-Security-Policy'|Content-Security-Policy)[^>]*>/gi, '');
      raw = raw.replace(/<link\b([^>]*)>/gi, (full, attrs) => {
        if (!/\brel\s*=\s*(?:"stylesheet"|'stylesheet'|stylesheet(?:\s|$))/i.test(attrs)) return full;
        const hrefMatch = /\bhref\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+))/i.exec(attrs);
        if (!hrefMatch) return full;
        const ref = hrefMatch[1] ?? hrefMatch[2] ?? hrefMatch[3] ?? '';
        const uri = resolveBundleAsset(ref, baseDir, realInstall, webview, mkUri);
        const nextAttrs = attrs.replace(/\bhref\s*=\s*(?:"[^"]*"|'[^']*'|[^\s>]+)/i, `href="${escapeAttr(uri)}"`);
        return `<link${nextAttrs}>`;
      });
      raw = raw.replace(/<script\b([^>]*)>/gi, (full, attrs) => {
        const srcMatch = /\bsrc\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+))/i.exec(attrs);
        if (!srcMatch) return full;
        const ref = srcMatch[1] ?? srcMatch[2] ?? srcMatch[3] ?? '';
        const uri = resolveBundleAsset(ref, baseDir, realInstall, webview, mkUri);
        const cleaned = attrs
          .replace(/\bsrc\s*=\s*(?:"[^"]*"|'[^']*'|[^\s>]+)/i, `src="${escapeAttr(uri)}"`)
          .replace(/\s*\bnonce\s*=\s*(?:"[^"]*"|'[^']*'|[^\s>]+)/gi, '');
        const sep = cleaned && !/^\s/.test(cleaned) ? ' ' : '';
        return `<script nonce="${safeNonce}"${sep}${cleaned}>`;
      });
      const hostHeadInject = [
        `<meta http-equiv="Content-Security-Policy" content="${escapeAttr(csp)}">`,
        `<style nonce="${safeNonce}">:root { ${vars} }</style>`,
        bootstrap,
      ].join('\n');
      if (/<head\b[^>]*>/i.test(raw)) {
        return raw.replace(/<head\b[^>]*>/i, (m) => `${m}\n${hostHeadInject}`);
      }
      return `${hostHeadInject}\n${raw}`;
    }
  }

  const title = escapeHtml(panelDecl?.title || addon?.name || addon?.id || 'Add-on');
  const addonId = escapeHtml(addon?.id || '');
  const panelId = escapeHtml(panelDecl?.id || '');
  const fallbackPath = fs.existsSync(uiRoot) ? path.resolve(fs.realpathSync(uiRoot), ...entryRel.split('/')) : target;
  const entryUri = webview?.asWebviewUri ? String(webview.asWebviewUri(mkUri(fallbackPath))) : '';

  return [
    '<!DOCTYPE html>',
    '<html lang="en">',
    '<head>',
    '<meta charset="utf-8">',
    `<meta http-equiv="Content-Security-Policy" content="${escapeAttr(csp)}">`,
    `<title>${title}</title>`,
    `<style nonce="${safeNonce}">:root { ${vars} } html, body { margin: 0; padding: 0; background: var(--ea-bg, transparent); color: var(--ea-fg, inherit); font-family: var(--vscode-font-family, sans-serif); } iframe { border: 0; width: 100%; height: 100vh; }</style>`,
    '</head>',
    `<body data-addon-id="${addonId}" data-panel-id="${panelId}" data-entry="${escapeHtml(entryUri)}">`,
    '<div id="entomatica-addon-root"></div>',
    bootstrap,
    '</body>',
    '</html>',
  ].join('\n');
}

function openPanel(client, vscode, addon, panelDecl, themeCssVars = {}) {
  if (!validId(addon?.id)) throw new Error('Invalid add-on id.');
  if (!PANEL_ID_RE.test(panelDecl?.id || '')) throw new Error('Invalid panel id.');
  const { uiRoot, target } = resolvePanelEntry(addon, panelDecl);
  const installDir = path.resolve(addon.install_dir || addon.dir);
  // Reject symlinks/reparse escapes when opening real files on disk.
  if (fs.existsSync(uiRoot) && fs.existsSync(target)) {
    const realRoot = fs.realpathSync(uiRoot);
    const realTarget = fs.realpathSync(target);
    const rel = path.relative(realRoot, realTarget);
    if (escapesRel(rel)) {
      throw new Error('Panel entry resolves outside the add-on ui/ directory.');
    }
  }
  const realInstall = fs.existsSync(installDir) ? fs.realpathSync(installDir) : installDir;
  const realUi = fs.existsSync(uiRoot) ? fs.realpathSync(uiRoot) : uiRoot;
  const extraRoots = [];
  for (const sub of ['media', 'lib']) {
    const dir = path.join(installDir, sub);
    try {
      if (!fs.existsSync(dir) || !fs.statSync(dir).isDirectory()) continue;
      const realDir = fs.realpathSync(dir);
      const rel = path.relative(realInstall, realDir);
      if (escapesRel(rel)) continue;
      extraRoots.push(realDir);
      if (!samePath(dir, realDir)) extraRoots.push(dir);
    } catch { /* ignore */ }
  }
  const resourceRoots = [...new Set([realUi, ...(samePath(uiRoot, realUi) ? [] : [uiRoot]), ...extraRoots])];
  const nonce = crypto.randomBytes(16).toString('base64');
  const title = safeStr(panelDecl.title, 64) || addon.name || addon.id;
  const panel = vscode.window.createWebviewPanel(
    `entomatica.addonPanel.${addon.id}.${panelDecl.id}`,
    title,
    vscode.ViewColumn.Active,
    {
      enableScripts: true,
      retainContextWhenHidden: true,
      localResourceRoots: resourceRoots.map((dir) => vscode.Uri.file(dir)),
    },
  );
  const key = `${addon.id}:${panelDecl.id}`;
  if (client) {
    if (!(client.addonPanels instanceof Map)) client.addonPanels = new Map();
    client.addonPanels.set(key, panel);
    if (typeof panel.onDidDispose === 'function') {
      panel.onDidDispose(() => {
        if (client.addonPanels?.get(key) === panel) client.addonPanels.delete(key);
      });
    }
  }
  panel.webview.html = renderPanelHtml(addon, panelDecl, themeCssVars, panel.webview, nonce, (fsPath) => vscode.Uri.file(fsPath));
  panel.webview.onDidReceiveMessage((msg) => {
    if (!isPlainObject(msg) || msg.type !== 'addonEvent') return;
    if (!EVENT_RE.test(msg.event || '')) return;
    const payload = isPlainObject(msg.payload) ? msg.payload : {};
    let serialized = '{}';
    try { serialized = JSON.stringify(payload); } catch { return; }
    if (serialized.length > 16384 || hasUnsafeContent(payload)) return;
    if (typeof client?.onAddonPanelEvent === 'function') {
      client.onAddonPanelEvent({ id: addon.id, panelId: panelDecl.id, event: msg.event, payload: JSON.parse(serialized) });
    }
  });
  return panel;
}

function postSanitized(client, data) {
  if (Array.isArray(data)) {
    const addons = data.map(sanitizeAddon).filter(Boolean);
    client.post({ type: 'addonList', addons });
    client.post({ type: 'addonStatus', list: addons, status: addons[0] || null });
    return true;
  }
  if (isPlainObject(data) && Array.isArray(data.addons)) {
    const addons = data.addons.map(sanitizeAddon).filter(Boolean);
    client.post({ type: 'addonList', addons });
    client.post({ type: 'addonStatus', list: addons, status: addons[0] || null });
    return true;
  }
  if (isPlainObject(data) && typeof data.state === 'string') {
    const status = sanitizeAddon(data);
    client.post({ type: 'addonStatus', status });
    return true;
  }
  return false;
}

async function manage(client, vscode, cliPath, message, webview) {
  const msg = typeof message === 'string' ? { action: message } : (isPlainObject(message) ? message : {});
  const action = msg.action;
  if (!ACTIONS.has(action)) return;

  const guard = guardTrustedCli(client, vscode, cliPath, webview, 'addonStatus', 'managing add-ons');
  if (!guard) return;
  const { root, current, report } = guard;

  const id = msg.id;
  if (NEEDS_ID.has(action) && !validId(id)) {
    return report('Invalid add-on identifier.');
  }
  if (id !== undefined && !validId(id)) {
    return report('Invalid add-on identifier.');
  }
  const read = async (...args) => {
    if (!current()) return;
    const timeout = args[0] === 'install' ? 60000 : 15000;
    const { data } = await client.cliJson(['addons', ...args], { quiet: true, timeout });
    return current() ? data : undefined;
  };
  if (action === 'list') {
    const data = await read('list');
    if (!current()) return;
    if (!postSanitized(client, data)) return report('Could not read installed add-ons. Check add-on support and refresh.');
    return;
  }

  if (action === 'status' || action === 'grants') {
    const args = id ? [action, id] : [action];
    const data = await read(...args);
    if (!current()) return;
    if (!postSanitized(client, data)) {
      if (action === 'grants' && isPlainObject(data)) {
        client.post({ type: 'addonStatus', status: sanitizeAddon({ ...data, state: data.state || 'installed' }) });
        return;
      }
      return report('The command could not complete this action. Check add-on support and refresh.');
    }
    return;
  }

  if (action === 'install') {
    const [dir] = await vscode.window.showOpenDialog({
      title: 'Choose an add-on folder outside your projects',
      canSelectFiles: false,
      canSelectFolders: true,
      canSelectMany: false,
      openLabel: 'Install add-on',
    }) || [];
    if (!dir || dir.scheme !== 'file' || !current()) return;
    if (/\$\{|[\x00-\x1f\x7f\u0080-\u009f]/.test(dir.fsPath)) {
      return client.warn('Choose a path without control characters or editor variables.');
    }
    let realRoot = path.resolve(root);
    try { realRoot = fs.realpathSync(root); } catch { /* synthetic path */ }
    let realDir = path.resolve(dir.fsPath);
    try { realDir = fs.realpathSync(dir.fsPath); } catch { /* synthetic path */ }
    const rel = path.relative(realRoot, realDir);
    if (insideRel(rel)) {
      return client.warn('Choose an add-on folder outside this project repository.');
    }
    const data = await read('install', realDir);
    if (!current()) return;
    if (!data || !isPlainObject(data)) {
      return report('Add-on installation failed. Check the folder and manifest.json.');
    }
    const target = Array.isArray(data.addons) ? data.addons.find((a) => a?.id === data.id) || data : data;
    const pubText = target.unsigned === true || target.publisher_key === null || target.publisher?.ed25519 === null
      ? 'Unsigned local package (SHA-256 pinned)'
      : `Publisher: ${safeStr(target.publisher_name || target.publisher?.name, 64) || 'Signed publisher'}`;
    const req = capList(target.requires);
    const opt = capList(target.optional);
    const detail = [
      `${safeStr(target.name, 64) || safeStr(target.id, 64) || 'Add-on'} ${safeStr(target.version, 32) || ''}`.trim(),
      pubText,
      req.length ? `Required capabilities:\n${formatCapGroups(req)}` : 'Required capabilities: None',
      opt.length ? `Optional capabilities (off by default):\n${formatCapGroups(opt)}` : 'Optional capabilities: None',
      'Installed disabled by default. Enable it to review and grant capabilities.',
    ].join('\n\n');
    await vscode.window.showInformationMessage('Add-on installed.', { modal: true, detail });
    postSanitized(client, data);
    return;
  }

  if (action === 'enable') {
    const trusted = () => current() && client.trusted === true;
    if (!trusted()) return client.warn('Trust this board before enabling an add-on.');
    let requestedCaps = Array.isArray(msg.caps) ? capList(msg.caps) : null;
    if (Array.isArray(msg.caps) && requestedCaps.length !== msg.caps.length) {
      return report('One or more requested capabilities are not recognized.');
    }
    if (!requestedCaps) {
      let info = await read('status', id);
      if (!trusted()) return;
      if (!Array.isArray(info?.requires)) {
        const listed = await read('list');
        if (!trusted()) return;
        const found = Array.isArray(listed?.addons) ? listed.addons.find((a) => a?.id === id) : undefined;
        if (found) info = { ...(isPlainObject(info) ? info : {}), ...found };
      }
      requestedCaps = capList(info?.requires);
    }
    const allBoards = msg.allBoards === true;
    const autoStart = msg.autoStart === true;
    const retention = RETENTIONS.has(msg.retention) ? msg.retention : undefined;
    const boardId = allBoards ? undefined : trustedBoardId(root);
    const detail = [
      formatCapGroups(requestedCaps),
      `Board scope: ${allBoards ? 'All trusted boards on this machine' : 'This board only'}`,
      `Retention: ${retention || 'add-on default'}`,
      `Auto-start with board: ${autoStart ? 'yes' : 'no'}`,
    ];
    if (!(await client.confirmModal(`Enable ${id}?`, detail, 'Enable')) || !trusted()) return;
    const grantArgs = [
      ...requestedCaps.flatMap((c) => ['--grant', c]),
      ...(allBoards ? ['--all-boards'] : boardId ? ['--board', boardId] : []),
      ...(autoStart ? ['--auto-start'] : []),
      ...(retention ? ['--keep', retention] : []),
    ];
    const data = await read('enable', id, ...grantArgs);
    if (!trusted()) return;
    if (!postSanitized(client, data)) return report('Could not enable the add-on. Check its required capabilities and refresh.');
    return;
  }

  if (action === 'disable') {
    const data = await read('disable', id);
    if (!current()) return;
    if (!postSanitized(client, data)) return report('Could not disable the add-on.');
    return;
  }

  if (action === 'start') {
    const trusted = () => current() && client.trusted === true;
    if (!trusted()) return client.warn('Trust this board before starting an add-on.');
    const data = await read('start', id);
    if (!trusted()) return;
    if (!postSanitized(client, data)) return report('Could not start the add-on. Ensure it is enabled and installed.');
    return;
  }

  if (Object.hasOwn(CONFIRMS, action)) {
    const [question, detail, label] = CONFIRMS[action];
    const extra = action === 'uninstall' && msg.deleteData === true ? ['--delete-data'] : [];
    const lines = action === 'uninstall' && msg.deleteData === true
      ? [id, detail, 'Private add-on data will also be deleted.']
      : [id, detail];
    if (!(await client.confirmModal(question, lines, label)) || !current()) return;
    const data = await read(action, id, ...extra);
    if (!current()) return;
    if (postSanitized(client, data)) return;
    const acked = isPlainObject(data) && (
      (action === 'stop' && data.stopped === true)
      || (action === 'purge-data' && typeof data.purged === 'boolean')
      || (action === 'uninstall' && data.uninstalled === true)
    );
    if (acked) {
      const list = await read('list');
      if (!current()) return;
      if (postSanitized(client, list)) return;
      client.post({
        type: 'addonStatus',
        status: sanitizeAddon({ id, state: action === 'uninstall' ? 'uninstalled' : action === 'stop' ? 'stopped' : 'installed' }),
      });
      return;
    }
    return report('The command could not complete this action. Refresh the add-on list.');
  }

  if (action === 'open-panel') {
    const trusted = () => current() && client.trusted === true;
    if (!trusted()) return client.warn('Trust this board before opening an add-on panel.');
    let info = await read('status', id);
    if (!trusted() || !isPlainObject(info)) return report('Could not load add-on panel details.');
    if (!Array.isArray(info.panels) || (!info.install_dir && !info.dir)) {
      const listed = await read('list');
      if (!trusted()) return;
      const found = Array.isArray(listed?.addons) ? listed.addons.find((a) => a?.id === id) : undefined;
      if (found) info = { ...found, ...info, panels: Array.isArray(info.panels) ? info.panels : found.panels, install_dir: info.install_dir || info.dir || found.install_dir || found.dir };
    }
    const panels = Array.isArray(info.panels) ? info.panels : [];
    const chosen = msg.panelId ? panels.find((p) => p?.id === msg.panelId) : panels[0];
    if (!chosen) return report('This add-on does not declare that panel.');
    try {
      const themeVars = typeof client.addonThemeVars === 'function' ? client.addonThemeVars() : {};
      openPanel(client, vscode, info, chosen, themeVars);
    } catch (err) {
      return report(safeStr(err?.message, 120) || 'Could not open the add-on panel.');
    }
    return;
  }

  if (action === 'slot-event') {
    if (!EVENT_RE.test(msg.event || '')) return report('Invalid slot event.');
    const payload = isPlainObject(msg.payload) ? msg.payload : {};
    let serialized = '{}';
    try { serialized = JSON.stringify(payload); } catch { return report('Invalid slot event payload.'); }
    if (serialized.length > 16384 || hasUnsafeContent(payload)) return report('Slot event payload rejected.');
    if (typeof client?.onAddonSlotEvent === 'function') {
      client.onAddonSlotEvent({ id, slotId: safeStr(msg.slotId, 64), event: msg.event, payload: JSON.parse(serialized) });
    }
  }
}

module.exports = { manage, openPanel, validateSlotDescriptor, sanitizeSlotUpdates, renderPanelHtml };
