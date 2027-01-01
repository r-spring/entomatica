'use strict';

const crypto = require('node:crypto');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { compareVersions, guardTrustedCli, samePath, stripErr } = require('./host-util');
const store = require('./addon-store');

// Entomatica Add-on System v2 host manager.
// Webview messages select an action and validated identifiers only.
// Package paths, trust decisions, and capability grants come from native editor dialogs.
const ACTIONS = new Set([
  'list', 'status', 'grants', 'install', 'link', 'enable', 'disable',
  'start', 'stop', 'revoke', 'purge-data', 'uninstall', 'open-panel', 'open-web', 'slot-event', 'get', 'check-updates',
]);
const READS = new Set(['list', 'status', 'grants']);
const NEEDS_ID = new Set([
  'enable', 'disable', 'start', 'stop', 'revoke', 'purge-data', 'uninstall', 'open-panel', 'open-web', 'slot-event', 'get',
]);
const ID_RE = /^[a-z][a-z0-9-]*(?:\.[a-z][a-z0-9-]*)+$/;
const EVENT_RE = /^[a-zA-Z0-9._:-]{1,64}$/;
const PANEL_ID_RE = /^[a-z][a-z0-9_-]{0,63}$/;
const RETENTIONS = new Set(['volatile', '7d', '30d', '90d', 'keep']);
const TONES = new Set(['neutral', 'ok', 'warn', 'error']);
const ADVISOR_STATUSES = new Set(['recommend', 'retain', 'clarify', 'deterministic', 'abstain']);
const ADVISOR_ACTIONS = new Set(['accept_suggestion', 'dismiss', 'open_panel']);
const SECTION_ROW_KINDS = new Set(['toggle', 'select', 'number', 'action']);
const FORBIDDEN_KEYS = new Set([
  'html', 'innerhtml', 'outerhtml', 'dangerouslysetinnerhtml', 'markup', 'script', 'style', 'svg', 'rawhtml',
]);
const PROTO_KEYS = new Set(['__proto__', 'constructor', 'prototype']);
const CSS_VAR_RE = /^--ea-[a-z0-9-]+$/i;
const BAD_CSS_VALUE = /[;<>{}]|<\/style|url\s*\(|expression\s*\(/i;
const HTML_TAG_RE = /<\/?[a-zA-Z!][^>]*>/;
const BAD_URL_RE = /(?:javascript|vbscript)\s*:|data\s*:\s*text\/html/i;
const LOCAL_WEB_URL_RE = /^http:\/\/(?:127\.0\.0\.1|localhost):\d{1,5}(?:\/[^\x00-\x1f\x7f\s]*)?$/i;
const SLOT_MOUNTS = new Set(['bar.pill', 'card.badge', 'composer.advisor', 'composer.action', 'settings.section']);
const SLOT_ID_RE = /^[a-zA-Z0-9._-]{1,64}$/;
const PLACEMENTS = new Set(['tab', 'floating', 'sidebar']);
const PANEL_HTML_MAX_BYTES = 256 * 1024;
const PANEL_EVENT_MAX_BYTES = 4 * 1024 * 1024;
const SLOT_EVENT_MAX_BYTES = 64 * 1024;
const MAX_PAYLOAD_DEPTH = 32;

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

function sanitizeLocalWebUrl(raw) {
  if (typeof raw !== 'string') return undefined;
  const trimmed = raw.trim();
  return LOCAL_WEB_URL_RE.test(trimmed) ? trimmed : undefined;
}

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

function resolvePlacement(p) {
  if (!isPlainObject(p)) return 'tab';
  if (PLACEMENTS.has(p.default_placement)) return p.default_placement;
  if (PLACEMENTS.has(p.placement)) return p.placement;
  if (Array.isArray(p.placements)) {
    const first = p.placements.find((x) => PLACEMENTS.has(x));
    if (first) return first;
  }
  return 'tab';
}

function sanitizePanel(p) {
  if (!isPlainObject(p) || !PANEL_ID_RE.test(p.id || '')) return null;
  const title = safeStr(p.title, 64) || p.id;
  const placement = resolvePlacement(p);
  const placements = Array.isArray(p.placements) ? [...new Set(p.placements.filter((x) => PLACEMENTS.has(x)))] : undefined;
  return {
    id: p.id,
    title,
    placement,
    ...(placements && placements.length ? { placements } : {}),
  };
}

function sanitizeAddon(raw) {
  if (!isPlainObject(raw)) return null;
  const granted = capList(raw.granted || raw.topics);
  const requires = capList(raw.requires);
  const optional = capList(raw.optional);
  const tiers = [...new Set(granted.map((c) => CAPABILITIES[c][0]))].sort((a, b) => a - b);
  const rawPanels = Array.isArray(raw.panels) ? raw.panels : (Array.isArray(raw.ui?.panels) ? raw.ui.panels : []);
  const rawSlots = Array.isArray(raw.slots) ? raw.slots : (Array.isArray(raw.ui?.slots) ? raw.ui.slots : []);
  const panels = rawPanels.map(sanitizePanel).filter(Boolean);
  const slots = rawSlots
    .filter((s) => isPlainObject(s) && typeof s.id === 'string' && s.id.length <= 64)
    .map((s) => ({ id: s.id, mount: safeStr(s.mount, 40) || '' }));
  const out = {
    id: validId(raw.id) ? raw.id : safeStr(raw.id, 64),
    name: safeStr(raw.name, 64),
    version: safeStr(raw.version, 32),
    description: safeStr(raw.description, 280),
    mode: ['bundle', 'companion', 'hybrid'].includes(raw.mode) ? raw.mode : undefined,
    state: safeStr(raw.state, 32) || 'unknown',
    enabled: raw.enabled === true,
    running: typeof raw.running === 'boolean' ? raw.running : undefined,
    connected: typeof raw.connected === 'boolean' ? raw.connected : undefined,
    linked: raw.linked === true ? true : undefined,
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
    pid: safeNum(raw.pid),
    restarts: safeNum(raw.restarts),
    lag: safeNum(raw.lag),
    gaps: safeNum(raw.gaps),
    dropped: safeNum(raw.dropped),
    last_stop: safeStr(raw.last_stop, 120),
    last_error: safeStr(raw.last_error, 200),
    web_url: sanitizeLocalWebUrl(raw.web_url),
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
      if (PROTO_KEYS.has(k) || FORBIDDEN_KEYS.has(k.toLowerCase())) return true;
      if (hasUnsafeContent(v, depth + 1)) return true;
    }
  }
  return false;
}

// Structured panel/event payload guard: allows arbitrary code/diff strings (including `<...>`
// generics and benign keys like `style`), while strictly rejecting prototype-pollution keys
// and excessive nesting depth.
function hasProtoPollutionKey(value, depth = 0) {
  if (depth > MAX_PAYLOAD_DEPTH) return true;
  if (Array.isArray(value)) return value.some((v) => hasProtoPollutionKey(v, depth + 1));
  if (value && typeof value === 'object') {
    for (const key of Object.keys(value)) {
      if (PROTO_KEYS.has(key)) return true;
      if (hasProtoPollutionKey(value[key], depth + 1)) return true;
    }
  }
  return false;
}

function cloneSafePayload(value, depth = 0) {
  if (depth > MAX_PAYLOAD_DEPTH) return null;
  if (value === null || typeof value === 'string' || typeof value === 'boolean') return value;
  if (typeof value === 'number') return Number.isFinite(value) ? value : null;
  if (Array.isArray(value)) return value.map((v) => cloneSafePayload(v, depth + 1));
  if (value && typeof value === 'object') {
    const out = {};
    for (const key of Object.keys(value)) {
      if (PROTO_KEYS.has(key)) return null;
      const v = value[key];
      if (v === undefined) continue;
      out[key] = cloneSafePayload(v, depth + 1);
    }
    return out;
  }
  return null;
}

function sanitizePanelPayload(payload) {
  if (!isPlainObject(payload)) return null;
  if (hasProtoPollutionKey(payload)) return null;
  return cloneSafePayload(payload);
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
        if (desc.action.type === 'open_panel' && (desc.action.panel_id === undefined || PANEL_ID_RE.test(desc.action.panel_id || ''))) {
          out.action = desc.action.panel_id ? { type: 'open_panel', panel_id: desc.action.panel_id } : { type: 'open_panel' };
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
  const installDir = addon?.install_dir || addon?.dir || addon?.root;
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
  return { installDir, uiRoot, target, rel: rel.split(path.sep).join('/') };
}

function sanitizeThemeVars(themeCssVars) {
  const out = {};
  if (!isPlainObject(themeCssVars)) return out;
  for (const [k, v] of Object.entries(themeCssVars)) {
    if (!CSS_VAR_RE.test(k) || typeof v !== 'string' || v.length > 128 || BAD_CSS_VALUE.test(v)) continue;
    out[k] = v;
  }
  return out;
}

function formatThemeVars(themeCssVars) {
  const clean = sanitizeThemeVars(themeCssVars);
  return Object.entries(clean).map(([k, v]) => `${k}: ${v};`).join(' ');
}

function safeInlineJson(value) {
  return JSON.stringify(value).replace(/</g, '\\u003c').replace(/>/g, '\\u003e').replace(/&/g, '\\u0026');
}

function buildBootstrapScript(safeNonce, meta = {}) {
  const addonId = typeof meta.addonId === 'string' ? meta.addonId : '';
  const panelId = typeof meta.panelId === 'string' ? meta.panelId : '';
  const initialTheme = sanitizeThemeVars(meta.themeVars);
  return [
    `<script nonce="${safeNonce}">`,
    '(() => {',
    '  const api = typeof acquireVsCodeApi === "function" ? acquireVsCodeApi() : null;',
    '  const listeners = new Set();',
    `  const addonId = ${safeInlineJson(addonId)};`,
    `  const panelId = ${safeInlineJson(panelId)};`,
    `  let currentTheme = Object.assign({}, ${safeInlineJson(initialTheme)});`,
    '  const applyTheme = (vars) => {',
    '    if (!vars || typeof vars !== "object") return;',
    '    const next = Object.assign({}, currentTheme);',
    '    for (const [k, v] of Object.entries(vars)) {',
    '      if (/^--ea-[a-z0-9-]+$/i.test(k) && typeof v === "string" && v.length <= 128 && !/[;<>{}]|<\\/style|url\\s*\\(|expression\\s*\\(/i.test(v)) {',
    '        next[k] = v;',
    '        try { document.documentElement.style.setProperty(k, v); } catch {}',
    '      }',
    '    }',
    '    currentTheme = next;',
    '    try { window.dispatchEvent(new CustomEvent("entomatica-theme", { detail: Object.assign({}, currentTheme) })); } catch {}',
    '    listeners.forEach((fn) => { try { fn({ v: 1, type: "theme-vars", vars: Object.assign({}, currentTheme) }); } catch {} });',
    '  };',
    '  window.addEventListener("message", (e) => {',
    '    const m = e && e.data;',
    '    if (!m || typeof m !== "object") return;',
    '    if (m.type === "addonPanelMessage") listeners.forEach((fn) => { try { fn(m.message); } catch {} });',
    '    else if (m.type === "addonThemeVars") applyTheme(m.vars);',
    '  });',
    '  const post = (event, payload) => {',
    '    if (!api || typeof event !== "string" || !/^[a-zA-Z0-9._:-]{1,64}$/.test(event)) return;',
    '    api.postMessage({ type: "addonEvent", event, payload: payload && typeof payload === "object" ? payload : {} });',
    '  };',
    '  const emit = (a, b) => {',
    '    if (typeof a === "string") { post(a, b); return; }',
    '    if (a && typeof a === "object") {',
    '      const ev = typeof a.type === "string" && /^[a-zA-Z0-9._:-]{1,64}$/.test(a.type) ? a.type : "message";',
    '      post(ev, a);',
    '    }',
    '  };',
    '  window.entomaticaAddon = Object.freeze({',
    '    post,',
    '    emit,',
    '    onMessage(fn) { if (typeof fn === "function") listeners.add(fn); return () => listeners.delete(fn); },',
    '    addonId,',
    '    panelId,',
    '    get theme() { return Object.assign({}, currentTheme); },',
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
  const { installDir, uiRoot, target, rel: entryRel } = resolvePanelEntry(addon, panelDecl);
  const safeNonce = typeof nonce === 'string' && /^[A-Za-z0-9+/=_-]{16,128}$/.test(nonce)
    ? nonce
    : crypto.randomBytes(16).toString('base64');
  const cspSource = String(webview?.cspSource || '');
  const csp = `default-src 'none'; img-src ${cspSource} data: blob:; style-src 'nonce-${safeNonce}' ${cspSource} 'unsafe-inline'; script-src 'nonce-${safeNonce}' ${cspSource}; font-src ${cspSource} data:; connect-src 'none';`;
  const vars = formatThemeVars(themeCssVars);
  const mkUri = typeof toUri === 'function' ? toUri : (fsPath) => ({ scheme: 'file', fsPath });
  const bootstrap = buildBootstrapScript(safeNonce, { addonId: addon?.id || '', panelId: panelDecl?.id || '', themeVars: themeCssVars });

  if (fs.existsSync(target) && fs.existsSync(uiRoot)) {
    const resolvedInstall = path.resolve(installDir);
    const realInstall = fs.realpathSync(resolvedInstall);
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
        if (!/\brel\s*=\s*(?:"(?:stylesheet|icon|shortcut icon)"|'(?:stylesheet|icon|shortcut icon)'|(?:stylesheet|icon)(?:\s|$))/i.test(attrs)) return full;
        const hrefMatch = /\bhref\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+))/i.exec(attrs);
        if (!hrefMatch) return full;
        const ref = hrefMatch[1] ?? hrefMatch[2] ?? hrefMatch[3] ?? '';
        const uri = resolveBundleAsset(ref, baseDir, realInstall, webview, mkUri);
        const nextAttrs = attrs.replace(/\bhref\s*=\s*(?:"[^"]*"|'[^']*'|[^\s>]+)/i, `href="${escapeAttr(uri)}"`);
        return `<link${nextAttrs}>`;
      });
      raw = raw.replace(/<img\b([^>]*)>/gi, (full, attrs) => {
        const srcMatch = /\bsrc\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+))/i.exec(attrs);
        if (!srcMatch) return full;
        const ref = (srcMatch[1] ?? srcMatch[2] ?? srcMatch[3] ?? '').trim();
        if (!ref || /^(?:data:|blob:)/i.test(ref)) return full;
        const uri = resolveBundleAsset(ref, baseDir, realInstall, webview, mkUri);
        const nextAttrs = attrs.replace(/\bsrc\s*=\s*(?:"[^"]*"|'[^']*'|[^\s>]+)/i, `src="${escapeAttr(uri)}"`);
        return `<img${nextAttrs}>`;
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

function sanitizeFileFilters(raw) {
  if (!isPlainObject(raw)) return undefined;
  const out = {};
  let count = 0;
  for (const [label, exts] of Object.entries(raw)) {
    if (count >= 8) break;
    if (typeof label !== 'string' || !label.trim() || label.length > 64 || !Array.isArray(exts)) continue;
    const cleanExts = exts
      .filter((e) => typeof e === 'string' && /^[a-zA-Z0-9._-]{1,24}$/.test(e))
      .slice(0, 8);
    if (cleanExts.length) {
      out[label.trim()] = cleanExts;
      count += 1;
    }
  }
  return count ? out : undefined;
}

async function handlePanelFileDialog(vscode, panel, event, payload) {
  const requestId = typeof payload.requestId === 'string' ? payload.requestId.slice(0, 64) : undefined;
  const filters = sanitizeFileFilters(payload.filters);
  const reply = (message) => {
    try {
      panel?.webview?.postMessage?.({ type: 'addonPanelMessage', message });
    } catch { /* panel disposed */ }
  };

  if (event === 'export_file') {
    if (typeof vscode?.window?.showSaveDialog !== 'function') {
      reply({ v: 1, type: 'export-file-result', requestId, ok: false, error: 'Save dialog unavailable' });
      return;
    }
    const content = typeof payload.content === 'string' ? payload.content : '';
    if (!content || Buffer.byteLength(content, 'utf8') > PANEL_EVENT_MAX_BYTES) {
      reply({ v: 1, type: 'export-file-result', requestId, ok: false, error: 'Export payload is empty or exceeds 4 MiB' });
      return;
    }
    const rawName = typeof payload.filename === 'string' ? path.basename(payload.filename.trim()) : '';
    const safeName = rawName && !/[<>:"/\\|?*\x00-\x1f]/.test(rawName) ? rawName.slice(0, 128) : 'export.json';
    const defaultUri = vscode.Uri?.file ? vscode.Uri.file(path.join(os.homedir(), safeName)) : undefined;
    const target = await vscode.window.showSaveDialog({
      ...(defaultUri ? { defaultUri } : {}),
      ...(filters ? { filters } : {}),
      saveLabel: 'Export',
    });
    if (!target || target.scheme !== 'file' || !target.fsPath) {
      reply({ v: 1, type: 'export-file-result', requestId, ok: false, cancelled: true });
      return;
    }
    try {
      try {
        if (fs.lstatSync(target.fsPath).isSymbolicLink()) {
          reply({ v: 1, type: 'export-file-result', requestId, ok: false, error: 'Refusing to overwrite symlink' });
          return;
        }
      } catch (err) {
        if (err?.code !== 'ENOENT') throw err;
      }
      await fs.promises.writeFile(target.fsPath, content, { encoding: 'utf8', mode: 0o600 });
      reply({ v: 1, type: 'export-file-result', requestId, ok: true, name: path.basename(target.fsPath) });
    } catch (err) {
      reply({ v: 1, type: 'export-file-result', requestId, ok: false, error: safeStr(err?.message, 120) || 'Write failed' });
    }
    return;
  }

  if (event === 'import_file') {
    if (typeof vscode?.window?.showOpenDialog !== 'function') {
      reply({ v: 1, type: 'import-file-result', requestId, ok: false, error: 'Open dialog unavailable' });
      return;
    }
    const [picked] = await vscode.window.showOpenDialog({
      canSelectFiles: true,
      canSelectFolders: false,
      canSelectMany: false,
      openLabel: 'Import',
      ...(filters ? { filters } : {}),
    }) || [];
    if (!picked || picked.scheme !== 'file' || !picked.fsPath) {
      reply({ v: 1, type: 'import-file-result', requestId, ok: false, cancelled: true });
      return;
    }
    try {
      const st = fs.lstatSync(picked.fsPath);
      if (st.isSymbolicLink() || !st.isFile()) {
        reply({ v: 1, type: 'import-file-result', requestId, ok: false, error: 'Choose a regular file' });
        return;
      }
      if (st.size > PANEL_EVENT_MAX_BYTES) {
        reply({ v: 1, type: 'import-file-result', requestId, ok: false, error: 'File exceeds 4 MiB limit' });
        return;
      }
      const content = await fs.promises.readFile(picked.fsPath, 'utf8');
      reply({ v: 1, type: 'import-file-result', requestId, ok: true, name: path.basename(picked.fsPath), content });
    } catch (err) {
      reply({ v: 1, type: 'import-file-result', requestId, ok: false, error: safeStr(err?.message, 120) || 'Read failed' });
    }
  }
}

function pushThemeVarsToPanels(client, themeCssVars) {
  if (!(client?.addonPanels instanceof Map)) return 0;
  const vars = sanitizeThemeVars(themeCssVars);
  let sent = 0;
  for (const panel of client.addonPanels.values()) {
    try {
      if (panel?.webview?.postMessage) {
        panel.webview.postMessage({ type: 'addonThemeVars', vars });
        sent += 1;
      }
    } catch { /* panel disposed */ }
  }
  return sent;
}

function openPanel(client, vscode, addon, panelDecl, themeCssVars = {}) {
  if (!validId(addon?.id)) throw new Error('Invalid add-on id.');
  if (!PANEL_ID_RE.test(panelDecl?.id || '')) throw new Error('Invalid panel id.');

  const key = `${addon.id}:${panelDecl.id}`;
  const existing = client?.addonPanels instanceof Map ? client.addonPanels.get(key) : undefined;
  if (existing) {
    try {
      existing.reveal?.();
      const vars = sanitizeThemeVars(themeCssVars);
      if (Object.keys(vars).length && existing.webview?.postMessage) {
        existing.webview.postMessage({ type: 'addonThemeVars', vars });
      }
      if (typeof client?.onAddonPanelEvent === 'function') {
        client.onAddonPanelEvent({ id: addon.id, panelId: panelDecl.id, event: 'panel_opened', payload: { revealed: true } });
      }
      return existing;
    } catch {
      client.addonPanels.delete(key);
    }
  }

  const { installDir, uiRoot, target } = resolvePanelEntry(addon, panelDecl);
  const resolvedInstall = path.resolve(installDir);
  // Reject symlinks/reparse escapes when opening real files on disk.
  if (fs.existsSync(uiRoot) && fs.existsSync(target)) {
    const realRoot = fs.realpathSync(uiRoot);
    const realTarget = fs.realpathSync(target);
    const rel = path.relative(realRoot, realTarget);
    if (escapesRel(rel)) {
      throw new Error('Panel entry resolves outside the add-on ui/ directory.');
    }
  }
  const realInstall = fs.existsSync(resolvedInstall) ? fs.realpathSync(resolvedInstall) : resolvedInstall;
  const realUi = fs.existsSync(uiRoot) ? fs.realpathSync(uiRoot) : uiRoot;
  const extraRoots = [];
  for (const sub of ['media', 'lib', 'assets']) {
    const dir = path.join(resolvedInstall, sub);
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
  const placement = resolvePlacement(panelDecl);
  const column = placement === 'sidebar'
    ? (vscode.ViewColumn?.Beside ?? vscode.ViewColumn?.Two ?? vscode.ViewColumn?.Active ?? -1)
    : (vscode.ViewColumn?.Active ?? -1);

  const panel = vscode.window.createWebviewPanel(
    `entomatica.addonPanel.${addon.id}.${panelDecl.id}`,
    title,
    column,
    {
      enableScripts: true,
      retainContextWhenHidden: true,
      localResourceRoots: resourceRoots.map((dir) => vscode.Uri.file(dir)),
    },
  );
  if (client) {
    if (!(client.addonPanels instanceof Map)) client.addonPanels = new Map();
    client.addonPanels.set(key, panel);
    if (typeof panel.onDidDispose === 'function') {
      panel.onDidDispose(() => {
        if (client.addonPanels?.get(key) === panel) client.addonPanels.delete(key);
        if (typeof client?.onAddonPanelEvent === 'function') {
          client.onAddonPanelEvent({ id: addon.id, panelId: panelDecl.id, event: 'panel_closed', payload: {} });
        }
      });
    }
  }
  panel.webview.html = renderPanelHtml(addon, panelDecl, themeCssVars, panel.webview, nonce, (fsPath) => vscode.Uri.file(fsPath));
  panel.webview.onDidReceiveMessage((msg) => {
    if (!isPlainObject(msg) || msg.type !== 'addonEvent') return;
    if (!EVENT_RE.test(msg.event || '')) return;
    const rawPayload = isPlainObject(msg.payload) ? msg.payload : {};
    if (hasProtoPollutionKey(rawPayload)) return;
    const cleanPayload = sanitizePanelPayload(rawPayload);
    if (!cleanPayload) return;
    let serialized = '{}';
    try { serialized = JSON.stringify(cleanPayload); } catch { return; }
    if (Buffer.byteLength(serialized, 'utf8') > PANEL_EVENT_MAX_BYTES) return;
    if (msg.event === 'export_file' || msg.event === 'import_file') {
      handlePanelFileDialog(vscode, panel, msg.event, cleanPayload).catch(() => {});
      return;
    }
    if (typeof client?.onAddonPanelEvent === 'function') {
      client.onAddonPanelEvent({ id: addon.id, panelId: panelDecl.id, event: msg.event, payload: cleanPayload });
    }
  });

  // Floating placement: best-effort move to a new window, NEVER disposing the panel on failure.
  if (placement === 'floating' && typeof vscode.commands?.executeCommand === 'function') {
    Promise.resolve()
      .then(() => vscode.commands.executeCommand('workbench.action.moveEditorToNewWindow'))
      .catch(() => {});
  }

  if (typeof client?.onAddonPanelEvent === 'function') {
    client.onAddonPanelEvent({ id: addon.id, panelId: panelDecl.id, event: 'panel_opened', payload: { placement } });
  }
  return panel;
}

function mergeLiveStatus(client, item) {
  if (!isPlainObject(item) || !item.id) return item;
  const live = client?.addonBus?.getLiveStatus?.(item.id);
  if (!isPlainObject(live)) return item;
  return {
    ...item,
    ...live,
    panels: Array.isArray(item.panels) ? item.panels : live.panels,
    slots: Array.isArray(item.slots) ? item.slots : live.slots,
    requires: Array.isArray(item.requires) ? item.requires : live.requires,
    optional: Array.isArray(item.optional) ? item.optional : live.optional,
    granted: Array.isArray(item.granted) ? item.granted : live.granted,
  };
}

function postSanitized(client, data) {
  if (Array.isArray(data)) {
    const addons = data.map((a) => sanitizeAddon(mergeLiveStatus(client, a))).filter(Boolean);
    client.post({ type: 'addonList', addons });
    client.post({ type: 'addonStatus', list: addons, status: addons[0] || null });
    return true;
  }
  if (isPlainObject(data) && Array.isArray(data.addons)) {
    const addons = data.addons.map((a) => sanitizeAddon(mergeLiveStatus(client, a))).filter(Boolean);
    client.post({ type: 'addonList', addons });
    client.post({ type: 'addonStatus', list: addons, status: addons[0] || null });
    return true;
  }
  if (isPlainObject(data) && typeof data.state === 'string') {
    const status = sanitizeAddon(mergeLiveStatus(client, data));
    client.post({ type: 'addonStatus', status });
    return true;
  }
  return false;
}

const storeState = (client) => (client.addonStore ||= { busy: {}, updates: {}, note: '' });
const postStore = (client) => { const { busy, updates, note } = storeState(client); client.post({ type: 'addonStore', offers: store.offers(), busy: { ...busy }, updates: { ...updates }, note }); };

async function syncBusStatusCache(client) {
  if (!client?.addonBus?.connected) return;
  try {
    const res = await client.addonBus.controlStatus();
    if (!isPlainObject(res)) return;
    const rows = Array.isArray(res.addons) ? res.addons : (res.id ? [res] : []);
    for (const row of rows) {
      if (isPlainObject(row) && validId(row.id || row.addon_id)) {
        client.addonBus._handleAddonStatus(row);
      }
    }
  } catch { /* best-effort live status refresh */ }
}

async function manage(client, vscode, cliPath, message, webview) {
  const msg = typeof message === 'string' ? { action: message } : (isPlainObject(message) ? message : {});
  const action = msg.action;
  if (!ACTIONS.has(action)) return;

  const guard = guardTrustedCli(client, vscode, cliPath, webview, 'addonStatus', 'managing add-ons');
  if (!guard) return;
  const { root, current } = guard;
  // Shown last, because reading the list again clears the error before it.
  let failed;
  const report = (error) => { failed = error; };

  const id = msg.id;
  if (NEEDS_ID.has(action) && !validId(id)) {
    return guard.report('Invalid add-on identifier.');
  }
  if (id !== undefined && !validId(id)) {
    return guard.report('Invalid add-on identifier.');
  }
  // why: what the command said when it failed. changed: whether the list has to be read again.
  let why = '', changed = false;
  const read = async (...args) => {
    if (!current()) return;
    const timeout = args[0] === 'install' ? 60000 : 15000;
    if (!READS.has(args[0])) changed = true;
    const { data, out } = await client.cliJson(['addons', ...args], { quiet: true, timeout });
    why = data ? '' : safeStr(stripErr(out?.error), 300) || '';
    return current() ? data : undefined;
  };
  await perform();
  if (changed && current()) {
    const list = await read('list');
    if (current()) postSanitized(client, list);
  }
  if (failed) guard.report(failed);

  // Asks before anything is granted. `about` says where the add-on came from.
  async function turnOn(id, { caps, allBoards, autoStart, retention, name, about }) {
    const trusted = () => current() && client.trusted === true;
    const boardId = allBoards ? undefined : trustedBoardId(root);
    const detail = [
      about,
      formatCapGroups(caps),
      `Board scope: ${allBoards ? 'All trusted boards on this machine' : 'This board only'}`,
      `Retention: ${retention || 'add-on default'}`,
      `Start by itself: ${autoStart ? 'yes' : 'no'}`,
    ];
    if (!(await client.confirmModal(`Turn on ${name || id}?`, detail, 'Turn on')) || !trusted()) return;
    const data = await read('enable', id,
      ...caps.flatMap((c) => ['--grant', c]),
      ...(allBoards ? ['--all-boards'] : boardId ? ['--board', boardId] : []),
      ...(autoStart ? ['--auto-start'] : []),
      ...(retention ? ['--keep', retention] : []));
    if (!trusted()) return;
    if (!postSanitized(client, data)) { report(why || 'Could not turn on the add-on. Check its required capabilities and refresh.'); return; }
    if (client.addonBus) client.addonBus.ensureConnected({ autoStart: true }).catch(() => {});
    await startNow(id);
  }

  async function startNow(id) {
    const data = await read('start', id);
    if (!current()) return;
    if (client.addonBus) await client.addonBus.connect({ autoStart: false }).catch(() => {});
    await syncBusStatusCache(client);
    if (!postSanitized(client, data)) report(why || 'Could not start the add-on. Ensure it is enabled and installed.');
  }

  // Installs or updates one of the add-ons in the store.
  async function get() {
    const entry = store.storeEntry(id);
    if (!entry) return report('This add-on is not in the list.');
    if (client.trusted !== true) return client.warn('Trust this board before installing an add-on.');
    const at = storeState(client);
    if (at.busy[id]) return;
    const say = (text) => { if (text) at.busy[id] = text; else delete at.busy[id]; postStore(client); };
    let work;
    try {
      say('Downloading…');
      const before = (await read('list'))?.addons?.find((a) => a?.id === id);
      if (before?.linked) return report(`${entry.name} is linked from a folder on this computer. Uninstall it here first.`);
      work = await fs.promises.mkdtemp(path.join(os.tmpdir(), 'entomatica-addon-'));
      const { dir, version } = await store.fetchAddon(entry, work);
      if (!current() || client.trusted !== true) return;
      say('Installing…');
      const data = await read('install', dir);
      if (!data) return report(`${entry.name} could not be installed${why ? `: ${why}` : '.'}`);
      delete at.updates[id];
      const wasOn = before?.enabled === true;
      if (wasOn) await read('stop', id);
      if (data.enabled === true) {
        if (wasOn) await startNow(id);
      } else if (!before || wasOn) {
        say('Waiting for your answer…');
        const offer = store.offers().find((o) => o.id === id), optional = capList(data.optional);
        const caps = [...new Set([...capList(data.requires), ...offer.extras.filter((c) => optional.includes(c))])];
        await turnOn(id, {
          caps, allBoards: caps.includes('board.multi'), autoStart: true, name: `${entry.name} ${version}`,
          about: `From ${offer.from}. The download matches the checksum that GitHub lists.${data.unsigned ? ' It has no publisher’s signature.' : ''}${wasOn ? ' This version asks for other permissions than the last one.' : ''}`,
        });
      }
    } catch (err) {
      report(`${entry.name} could not be installed: ${safeStr(err?.message, 200)}.`);
    } finally {
      if (work) await fs.promises.rm(work, { recursive: true, force: true, maxRetries: 5, retryDelay: 200 }).catch(() => {});
      say('');
    }
  }

  async function checkUpdates() {
    const at = storeState(client), list = (await read('list'))?.addons;
    if (!Array.isArray(list)) return report('Could not read installed add-ons.');
    const mine = list.filter((a) => store.storeEntry(a?.id) && !a.linked);
    at.note = 'Checking…'; postStore(client);
    const wrong = [];
    await Promise.all(mine.map(async (a) => {
      try {
        const { version } = await store.latest(store.storeEntry(a.id));
        if (compareVersions(version, a.version) > 0) at.updates[a.id] = version; else delete at.updates[a.id];
      } catch (err) { wrong.push(`${store.storeEntry(a.id).name}: ${safeStr(err?.message, 200)}.`); }
    }));
    const count = Object.keys(at.updates).length;
    at.note = wrong.length ? '' : !mine.length ? 'No add-on from this list is installed.' : count ? `${count} ${count === 1 ? 'update' : 'updates'} found.` : 'Everything is up to date.';
    postStore(client);
    if (wrong.length) report(`Could not check for updates. ${wrong.join(' ')}`);
  }

  async function perform() {
    if (action === 'get') return get();
    if (action === 'check-updates') return checkUpdates();
    if (action === 'list') {
      postStore(client);
      const data = await read('list');
      if (!current()) return;
      await syncBusStatusCache(client);
      if (!postSanitized(client, data)) return report('Could not read installed add-ons. Check add-on support and refresh.');
      return;
    }

    if (action === 'status' || action === 'grants') {
      const args = id ? [action, id] : [action];
      const data = await read(...args);
      if (!current()) return;
      await syncBusStatusCache(client);
      if (!postSanitized(client, data)) {
        if (action === 'grants' && isPlainObject(data)) {
          client.post({ type: 'addonStatus', status: sanitizeAddon({ ...data, state: data.state || 'installed' }) });
          return;
        }
        return report('The command could not complete this action. Check add-on support and refresh.');
      }
      return;
    }

    if (action === 'install' || action === 'link') {
      const isLink = action === 'link', isFile = !isLink && msg.file === true;
      const [dir] = await vscode.window.showOpenDialog({
        title: isLink ? 'Choose a local add-on development folder to link' : isFile ? 'Choose the add-on’s file' : 'Choose an add-on folder outside your projects',
        canSelectFiles: isFile,
        canSelectFolders: !isFile,
        canSelectMany: false,
        ...(isFile ? { filters: { 'Add-on': ['zip', 'gz', 'tgz'] } } : {}),
        openLabel: isLink ? 'Link add-on' : 'Install add-on',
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
      let data;
      if (isFile) {
        const work = await fs.promises.mkdtemp(path.join(os.tmpdir(), 'entomatica-addon-'));
        try { data = await read('install', await store.unpack(realDir, path.join(work, 'files'))); }
        catch (err) { return report(safeStr(err?.message, 200) || 'The file could not be unpacked.'); }
        finally { await fs.promises.rm(work, { recursive: true, force: true, maxRetries: 5, retryDelay: 200 }).catch(() => {}); }
      } else data = await read(isLink ? 'link' : 'install', realDir);
      if (!current()) return;
      if (!data || !isPlainObject(data)) {
        return report(why || (isLink ? 'Add-on linking failed. Check the folder and manifest.json.' : 'Add-on installation failed. Check the folder and manifest.json.'));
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
        isLink
          ? 'It is linked, and off. Turn it on to review and grant capabilities.'
          : 'It is installed, and off. Turn it on to review and grant capabilities.',
      ].join('\n\n');
      await vscode.window.showInformationMessage(isLink ? 'Add-on linked.' : 'Add-on installed.', { modal: true, detail });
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
      return turnOn(id, {
        caps: requestedCaps, allBoards: msg.allBoards === true, autoStart: msg.autoStart === true,
        retention: RETENTIONS.has(msg.retention) ? msg.retention : undefined, name: store.storeEntry(id)?.name,
      });
    }

    if (action === 'disable') {
      const data = await read('disable', id);
      if (!current()) return;
      if (!postSanitized(client, data)) return report(why || 'Could not turn off the add-on.');
      return;
    }

    if (action === 'start') {
      const trusted = () => current() && client.trusted === true;
      if (!trusted()) return client.warn('Trust this board before starting an add-on.');
      return startNow(id);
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
      if (acked) return;
      return report(why || 'The command could not complete this action. Refresh the add-on list.');
    }

    if (action === 'open-web') {
      const url = sanitizeLocalWebUrl(msg.url || client.addonBus?.getLiveStatus?.(id)?.web_url);
      if (!url) return report('No local browser URL is available for this add-on.');
      const ok = await client.confirmModal(
        `Open ${id} in your browser?`,
        [url, 'Only local loopback URLs announced by the running add-on are opened.'],
        'Open',
        'info',
      );
      if (!ok || !current()) return;
      if (vscode.env?.openExternal && vscode.Uri?.parse) {
        await vscode.env.openExternal(vscode.Uri.parse(url));
      }
      return;
    }

    if (action === 'open-panel') {
      const trusted = () => current() && client.trusted === true;
      if (!trusted()) return client.warn('Trust this board before opening an add-on panel.');
      let info = await read('status', id);
      if (!trusted() || !isPlainObject(info)) return report('Could not load add-on panel details.');
      if (!Array.isArray(info.panels) || (!info.install_dir && !info.dir && !info.root)) {
        const listed = await read('list');
        if (!trusted()) return;
        const found = Array.isArray(listed?.addons) ? listed.addons.find((a) => a?.id === id) : undefined;
        if (found) {
          info = {
            ...found,
            ...info,
            panels: Array.isArray(info.panels) ? info.panels : found.panels,
            install_dir: info.install_dir || info.dir || info.root || found.install_dir || found.dir || found.root,
          };
        }
      }
      const panels = Array.isArray(info.panels) ? info.panels : [];
      const chosen = msg.panelId ? panels.find((p) => p?.id === msg.panelId) : panels[0];
      if (!chosen) return report('This add-on does not declare that panel.');
      // Ensure bus is connected and enabled add-on is running before opening its panel.
      if (client.addonBus && info.enabled === true) {
        const busUp = await client.addonBus.connect({ autoStart: false }).catch(() => false);
        const liveState = client.addonBus.getLiveStatus?.(id)?.state || info.state;
        const isRunning = info.running === true || ['running', 'active', 'connecting', 'starting'].includes(liveState);
        if (!isRunning) {
          if (busUp) {
            await client.addonBus.startAddon(id).catch(() => read('start', id).catch(() => {}));
          } else {
            await read('start', id).catch(() => {});
            await client.addonBus.connect({ autoStart: false }).catch(() => {});
          }
        }
      }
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
      const rawPayload = isPlainObject(msg.payload) ? msg.payload : {};
      if (hasProtoPollutionKey(rawPayload)) return report('Slot event payload rejected.');
      const cleanPayload = sanitizePanelPayload(rawPayload);
      if (!cleanPayload) return report('Slot event payload rejected.');
      let serialized = '{}';
      try { serialized = JSON.stringify(cleanPayload); } catch { return report('Invalid slot event payload.'); }
      if (Buffer.byteLength(serialized, 'utf8') > SLOT_EVENT_MAX_BYTES) return report('Slot event payload rejected.');
      if (typeof client?.onAddonSlotEvent === 'function') {
        client.onAddonSlotEvent({ id, slotId: safeStr(msg.slotId, 64), event: msg.event, payload: cleanPayload });
      }
    }
  }
}

module.exports = {
  manage,
  openPanel,
  pushThemeVarsToPanels,
  validateSlotDescriptor,
  sanitizeSlotUpdates,
  sanitizeAddon,
  sanitizePanelPayload,
  hasProtoPollutionKey,
  renderPanelHtml,
};
