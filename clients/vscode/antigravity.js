'use strict';
// Antigravity's own panel (F131, F220): starts, sends to, stops, lists, archives, and displays a
// task's conversation in Google's Antigravity extension (`google.google-antigravity`) in a task tab.
// Adapted from r-spring/entomatical (development/entomatica at 1a7e7f0, 2575def, cb49f6f, GPL-3.0):
// src/providerPanel.ts, src/acp.ts, src/models.ts, src/extension.ts.
// Changed: plain JS, split begin/send, dedicated tab only, shared compareVersions/reason from
// ./host-util, unified parent/root trajectory walk, and in-flight/TTL-capable configs().

const crypto = require('crypto');
const path = require('path');
const { compareVersions, isObj, isUncPath, reason, safeNonce } = require('./host-util');

const EXTENSION = 'google.google-antigravity', VIEW_TYPE = 'entomatica.antigravityTab';
const STORAGE_KEY = 'entomatica.antigravity.tabStorage', SERVICE = 'exa.language_server_pb.LanguageServerService';
const TIMEOUT_MS = 5000, DEFAULT_EFFORT = 'high';
const MAX_STORAGE_KEYS = 200, MAX_STORAGE_KEY_LEN = 256, MAX_STORAGE_VAL_LEN = 64 * 1024, MAX_STORAGE_BYTES = 1024 * 1024;
const MAX_PROJECT_CACHE = 100, MAX_STOPS_CACHE = 200;
const PROTO_KEYS = new Set(['__proto__', 'constructor', 'prototype']);
const EFFORT_RE = /-(low|medium|high|xhigh|max)$/, EFFORTS = ['low', 'medium', 'high', 'xhigh', 'max'];
const EFFORT_RANK = { low: 0, medium: 1, xhigh: 2, max: 3, high: 4 };
const FAMILIES = ['neon', 'opus', 'argon', 'carbon'];
const ALIASES = /^(default|auto|latest|best|recommended)$|(^|-)(latest|preview)$/i, BUSY_STATUS = /RUNNING|BUSY|CANCELING/;
const ORCHESTRATOR_PLANNERS = ['gemini-4-neon', 'gemini-4-carbon', 'claude-opus-5-5'];
const ORCHESTRATOR_EXECUTORS = ['gemini-helium', 'gemini-4-hydrogen', 'gemini-4-neon', 'claude-sonnet-5-5'];
const LINK_SCHEMES = new Set(['http:', 'https:', 'mailto:']);
const NOT_INSTALLED = 'The Antigravity panel is not available in this window: its extension is off or not installed.';
const NO_SERVER = 'The Antigravity extension named no local server to ask (it may still be starting).';
const NO_TOKEN = "Antigravity's server gave no sign-in token for this task's tab, so its conversation cannot be shown here.";
const FOCUS_BOX = {
  type: 'postmessage-rpc', channel: 'agy-ext-antigravity-api', source: 'antigravity-extension', requestId: 'focus',
  rpcPath: '/gemini_coder.agent_ui_toolkit.iframe.AntigravityApi/SendCommand', payload: { commandId: 'focusInput' },
};

const tryOr = (fn, fb) => { try { return fn(); } catch { return fb; } };
const nums = (s, sep = '.') => (s ? s.split(sep).map(Number) : []);
const lineIn = (h) => { const m = /^#?L?(\d+)/i.exec(h); return m ? Number(m[1]) : undefined; };
const isOrchestrator = (m) => Boolean(m && /^gemini-pro-orchestrator(?:-[a-z0-9-]+)?$/i.test(String(m).trim()));

function normalFolder(folder, platform = process.platform) {
  let s = String(folder).trim();
  if (/^file:\/\//i.test(s)) {
    let rest = tryOr(() => decodeURIComponent(s.slice(7)), s.slice(7));
    if (/^localhost\//i.test(rest)) rest = rest.slice(9);
    else if (rest && !rest.startsWith('/')) rest = `//${rest}`;
    s = rest;
  }
  if (platform === 'win32' || /^[A-Za-z]:\\/.test(s)) s = s.replace(/\\/g, '/');
  s = s.replace(/^\/([A-Za-z]:)/, '$1');
  if (s.length > 1) s = s.replace(/\/+$/, '') || '/';
  return platform === 'win32' ? s.toLowerCase() : s;
}

const summaryWaiting = (s) => s.killed !== true && Array.isArray(s.waitingSteps) && s.waitingSteps.length > 0;
const summaryRunning = (s) => s.killed !== true && (
  (typeof s.status === 'string' && BUSY_STATUS.test(s.status)) || s.notFullyIdle === true
  || s.hasActiveChildren === true || s.hasRunningSubagents === true
  || (typeof s.backgroundTaskCount === 'number' && s.backgroundTaskCount > 0) || summaryWaiting(s)
);

function addExtraLinks(parents, extraLinks) {
  if (!extraLinks) return;
  const entries = extraLinks instanceof Map ? extraLinks.entries() : isObj(extraLinks) ? Object.entries(extraLinks) : [];
  for (const [child, parent] of entries) {
    if (typeof child === 'string' && typeof parent === 'string' && child && parent && child !== parent && !parents.has(child)) {
      parents.set(child, parent);
    }
  }
}

function buildParentMap(summaries, extraLinks) {
  const parents = new Map(), roots = new Map();
  for (const [id, s] of Object.entries(summaries)) {
    const m = isObj(s) && isObj(s.trajectoryMetadata) ? s.trajectoryMetadata : null;
    if (!m) continue;
    if (typeof m.parentConversationId === 'string' && m.parentConversationId && m.parentConversationId !== id) parents.set(id, m.parentConversationId);
    if (typeof m.rootConversationId === 'string' && m.rootConversationId && m.rootConversationId !== id) roots.set(id, m.rootConversationId);
  }
  addExtraLinks(parents, extraLinks);
  return { parents, roots };
}

function walkAncestors(id, parents, roots, visit) {
  const root = roots.get(id);
  if (root && visit(root)) return true;
  const seen = new Set([id]);
  for (let cur = parents.get(id); cur && !seen.has(cur); cur = parents.get(cur)) { seen.add(cur); if (visit(cur)) return true; }
  return false;
}

function conversationsFrom(answer, platform = process.platform, extraLinks, killedIds) {
  const out = new Map(), all = isObj(answer) && isObj(answer.trajectorySummaries) ? answer.trajectorySummaries : null;
  if (!all) return out;
  const time = (v) => { const t = typeof v === 'string' ? Date.parse(v) : NaN; return Number.isFinite(t) ? t : undefined; };
  const isKilledId = (id, killed) => Boolean(killed || (killedIds instanceof Set && killedIds.has(id)));
  const { parents, roots } = buildParentMap(all, extraLinks), activeChildren = [], waitingChildren = [];
  for (const [id, s] of Object.entries(all)) {
    if (!isObj(s)) continue;
    const meta = isObj(s.trajectoryMetadata) ? s.trajectoryMetadata : {};
    const listed = [...(Array.isArray(s.workspaces) ? s.workspaces.map((w) => w?.workspaceFolderAbsoluteUri) : []), ...(Array.isArray(meta.workspaceUris) ? meta.workspaceUris : [])];
    const term = typeof s.latestExecutorTerminationReason === 'string' ? s.latestExecutorTerminationReason : '';
    const cancelled = term.endsWith('_USER_CANCELED'), failed = term.endsWith('_ERROR');
    const waiting = summaryWaiting(s), running = summaryRunning(s), parent = parents.get(id), root = roots.get(id);
    if (!isKilledId(id, s.killed === true) && !cancelled && !failed && (parent || root)) { if (running) activeChildren.push(id); if (waiting) waitingChildren.push(id); }
    const title = [s.annotations?.title, s.summary].map((v) => (typeof v === 'string' ? v.replace(/\s+/g, ' ').trim() : '')).find(Boolean);
    const source = typeof s.source === 'string' ? s.source : (typeof meta.source === 'string' ? meta.source : '');
    const appDataDir = typeof s.appDataDir === 'string' ? s.appDataDir : (typeof meta.appDataDir === 'string' ? meta.appDataDir : '');
    const nonTopLevel = s.nonTopLevel === true || meta.nonTopLevel === true;
    const isCli = source.toUpperCase() === 'CORTEX_TRAJECTORY_SOURCE_CLI' || appDataDir.toLowerCase() === 'antigravity-cli';
    out.set(id, {
      running, waiting, killed: s.killed === true, cancelled, failed,
      folders: [...new Set(listed.filter((u) => typeof u === 'string' && u).map((u) => normalFolder(u, platform)))],
      project: typeof meta.projectId === 'string' ? meta.projectId : undefined,
      created: time(s.createdTime), lastInput: time(s.lastUserInputTime),
      ...(parent ? { parent } : {}), ...(root ? { root } : {}), ...(title ? { title } : {}),
      ...(isCli ? { isCli: true } : {}), ...(nonTopLevel ? { nonTopLevel: true } : {}),
      ...(s.annotations?.archived === true ? { archived: true } : {}),
    });
  }
  const prop = (ids, fn) => { for (const cid of ids) walkAncestors(cid, parents, roots, (aid) => { const e = out.get(aid); if (e && !isKilledId(aid, e.killed)) fn(e); return false; }); };
  prop(activeChildren, (e) => { e.running = true; });
  prop(waitingChildren, (e) => { e.waiting = true; e.running = true; });
  return out;
}

function propagateParentLinks(convs, extraLinks, killedIds) {
  if (!(convs instanceof Map) || (!extraLinks && !(killedIds instanceof Set && killedIds.size))) return convs;
  const isKilledId = (id, c) => Boolean(c?.killed || (killedIds instanceof Set && killedIds.has(id)));
  const parents = new Map(), roots = new Map();
  for (const [id, c] of convs.entries()) {
    if (!c) continue;
    if (typeof c.parent === 'string' && c.parent && c.parent !== id) parents.set(id, c.parent);
    if (typeof c.root === 'string' && c.root && c.root !== id) roots.set(id, c.root);
  }
  addExtraLinks(parents, extraLinks);
  const out = new Map(convs);
  const clone = (id) => {
    const cur = out.get(id);
    if (!cur) return undefined;
    if (cur === convs.get(id)) { const copy = { ...cur }; out.set(id, copy); return copy; }
    return cur;
  };
  const activeChildren = [], waitingChildren = [];
  for (const [id, c] of convs.entries()) {
    if (!c) continue;
    const parent = parents.get(id), root = roots.get(id);
    if (parent && !c.parent) clone(id).parent = parent;
    if (!isKilledId(id, c) && !c.cancelled && !c.failed && (parent || root)) {
      if (c.running) activeChildren.push(id);
      if (c.waiting) waitingChildren.push(id);
    }
  }
  const prop = (ids, fn) => { for (const cid of ids) walkAncestors(cid, parents, roots, (aid) => { const e = out.get(aid); if (e && !isKilledId(aid, e)) fn(clone(aid)); return false; }); };
  prop(activeChildren, (e) => { e.running = true; });
  prop(waitingChildren, (e) => { e.waiting = true; e.running = true; });
  return out;
}

function parseModel(name) {
  const base = String(name).trim().toLowerCase().replace(EFFORT_RE, '');
  let m;
  if ((m = /^claude-(opus|sonnet|haiku|fable)-(\d+(?:-\d+)*)$/.exec(base))) return { family: m[1], version: nums(m[2], '-') };
  if ((m = /^gemini-(\d+(?:\.\d+)*)-([a-z]+)$/.exec(base))) return { family: m[2], version: nums(m[1]) };
  if ((m = /^gpt-oss-(\d+)b$/.exec(base))) return { family: 'gpt-oss', version: [Number(m[1])] };
  return /^(?:[a-z]+|gpt-oss)$/.test(base) ? { family: base, version: [] } : undefined;
}
const isExact = (id) => { const s = id && id.trim(); if (!s || ALIASES.test(s)) return false; const p = parseModel(s); return p ? p.version.length > 0 : /[-\d]/.test(s); };
const effortRank = (id) => { const m = EFFORT_RE.exec(id); return m ? EFFORT_RANK[m[1]] : 5; };

function newestOf(family, offered) {
  let best;
  for (const id of offered) {
    const p = parseModel(id);
    if (!p || p.family !== family || !p.version.length || !isExact(id)) continue;
    const d = best ? compareVersions(p.version, best.version) : 1;
    if (d > 0 || (d === 0 && effortRank(id) > effortRank(best.id))) best = { id, version: p.version };
  }
  return best && best.id;
}

function grouped(ids) {
  const byId = new Map();
  for (const raw of ids) {
    const effort = (EFFORT_RE.exec(raw) || [])[1], id = effort ? raw.replace(EFFORT_RE, '') : raw;
    const entry = byId.get(id) || byId.set(id, { id, efforts: [] }).get(id);
    if (effort && !entry.efforts.includes(effort)) entry.efforts.push(effort);
  }
  for (const e of byId.values()) e.efforts.sort((a, b) => EFFORTS.indexOf(a) - EFFORTS.indexOf(b));
  return [...byId.values()];
}

function effortsFor(model, ids) {
  if (!model || EFFORT_RE.test(model)) return [];
  const groups = grouped(ids), family = parseModel(model)?.family || '';
  if (groups.length) return groups.find((g) => g.id === model)?.efforts || (family && groups.find((g) => parseModel(g.id)?.family === family)?.efforts) || [];
  return !FAMILIES.includes(family) ? [] : family === 'neon' ? ['low', 'medium', 'high', 'xhigh'] : ['low', 'medium', 'high'];
}

function orchestratorVariants(model, raw, ids) {
  if (!isObj(raw)) return undefined;
  const norm = {};
  for (const k of ['planner', 'plannerEffort', 'executor', 'executorEffort']) if (typeof raw[k] === 'string' && raw[k].trim()) norm[k] = raw[k].trim();
  if (!Object.keys(norm).length) return undefined;
  if (!isOrchestrator(model)) throw new Error('Orchestrator planner/executor settings apply only to Antigravity Orchestrator models.');
  const groups = grouped(ids), argon = groups.some((g) => g.id === 'gemini-4-argon' && g.efforts.length > 0);
  const pick = (list) => (groups.length
    ? list.map((id) => groups.find((g) => g.id === id && g.efforts.length > 0)).filter(Boolean)
    : list.map((id) => ({ id, efforts: id === 'gemini-4-neon' || id === 'gemini-helium' || id === 'gemini-4-hydrogen' ? ['low', 'medium', 'high', 'xhigh'] : ['low', 'medium', 'high'] })));
  const planners = pick([...ORCHESTRATOR_PLANNERS, ...(argon ? ['gemini-4-argon'] : [])]), executors = pick(ORCHESTRATOR_EXECUTORS);
  const defaultPlanner = { 'gemini-pro-orchestrator-neon': 'gemini-4-neon', 'gemini-pro-orchestrator': 'gemini-4-carbon', ...(argon ? { 'gemini-pro-orchestrator-argon': 'gemini-4-argon' } : {}) }[String(model).trim().toLowerCase()];
  const defaultExecutor = (executors.find((e) => e.id === 'gemini-helium') || executors.find((e) => e.id === 'gemini-4-hydrogen') || executors[0] || { id: 'gemini-helium' }).id;
  const role = (name, base, effort, list) => {
    const entry = list.find((e) => e.id === base);
    if (!entry) throw new Error(`Unknown Orchestrator ${name} ${base}. Valid ${name}s: ${list.map((e) => e.id).join(', ') || 'none'}.`);
    const eff = effort || (entry.efforts.includes(DEFAULT_EFFORT) ? DEFAULT_EFFORT : entry.efforts[0]);
    if (!eff || !entry.efforts.includes(eff)) throw new Error(`Unknown ${name} effort ${effort} for ${base}. Valid levels: ${entry.efforts.join(', ')}.`);
    return `${base}-${eff}`;
  };
  let planner;
  if (norm.planner || norm.plannerEffort || (defaultPlanner && planners.some((p) => p.id === defaultPlanner))) {
    const base = norm.planner || defaultPlanner;
    if (!base) throw new Error(`Choose a Planner model for ${model} before setting Planner effort.`);
    planner = role('planner', base, norm.plannerEffort, planners);
  }
  return { planner, executor: role('executor', norm.executor || defaultExecutor, norm.executorEffort, executors) };
}

function tabUrl(port, conversation, opts = {}) {
  const url = new URL(`http://127.0.0.1:${port}/c/${encodeURIComponent(conversation)}`);
  for (const [k, v] of Object.entries({
    extensionView: 'true', extensionVariant: 'vs-code', useWebSocket: 'true',
    hostTheme: opts.theme === 'light' ? 'light' : 'dark', enableMicrophone: 'false',
    platform: opts.platform === 'web' ? 'web' : 'electron', ...(opts.workspaceUri ? { workspaceUri: opts.workspaceUri } : {}),
  })) url.searchParams.set(k, v);
  if (opts.bootstrapToken) url.hash = new URLSearchParams({ t: opts.bootstrapToken }).toString();
  return url.toString();
}

function tabHtml(iframeUrl, origin, state) {
  const safeOrigin = new URL(origin).origin;
  const nonce = safeNonce();
  const escapedUrl = iframeUrl.replace(/&/g, '&amp;').replace(/"/g, '&quot;').replace(/</g, '&lt;').replace(/>/g, '&gt;');
  const safeJson = (v) => JSON.stringify(v).replace(/</g, '\\u003c').replace(/\u2028/g, '\\u2028').replace(/\u2029/g, '\\u2029');
  return [
    '<!DOCTYPE html><html><head><meta charset="utf-8">',
    `<meta http-equiv="Content-Security-Policy" content="default-src 'none'; frame-src ${safeOrigin} ${safeOrigin}/; style-src 'nonce-${nonce}'; script-src 'nonce-${nonce}';">`,
    `<style nonce="${nonce}">html,body{margin:0;padding:0;width:100%;height:100%;overflow:hidden;background:var(--vscode-editor-background,#1e1e1e);}iframe{position:fixed;inset:0;width:100%;height:100%;border:0;}</style>`,
    `</head><body><iframe id="agy-frame" src="${escapedUrl}" allow="clipboard-read; clipboard-write" sandbox="allow-scripts allow-same-origin allow-popups allow-forms allow-popups-to-escape-sandbox allow-downloads"></iframe>`,
    `<script nonce="${nonce}">(function(){var api=null,allowOrigin=${safeJson(safeOrigin)},ready=false,wanted=false;`,
    `try{if(typeof acquireVsCodeApi==='function'){api=acquireVsCodeApi();api.setState(${safeJson(state)});}}catch(e){}`,
    `function toBox(el){el.focus();el.contentWindow.postMessage(${safeJson(FOCUS_BOX)},allowOrigin);}`,
    'function focusBox(el){toBox(el);setTimeout(function(){toBox(el);},50);}',
    "window.addEventListener('message',function(ev){",
    "  var el=document.getElementById('agy-frame'),frame=el&&el.contentWindow;if(!frame)return;",
    "  if(ev.data&&ev.data.type==='agyStorageReply'&&ev.origin===window.origin&&ev.source!==frame){frame.postMessage(ev.data.response,allowOrigin);return;}",
    "  if(ev.data&&ev.data.type==='agyFocus'&&ev.origin===window.origin&&ev.source!==frame){if(ready)focusBox(el);else{wanted=true;el.focus();}return;}",
    '  if(ev.origin!==allowOrigin||ev.source!==frame)return;',
    "  var d=ev.data;if(!d||typeof d!=='object'||d.type!=='postmessage-rpc'||d.source!=='antigravity-iframe'||d.channel!=='agy-ext-extension-api'||d.error||typeof d.rpcPath!=='string')return;",
    "  var p=d.payload&&typeof d.payload==='object'?d.payload:{};",
    "  if(d.rpcPath.endsWith('/OnAntigravityReady')){ready=true;if(wanted&&document.hasFocus())focusBox(el);wanted=false;}",
    '  if(api){',
    "    if(d.rpcPath.endsWith('/StorageGetItems')||d.rpcPath.endsWith('/StorageUpdateItems')){api.postMessage({type:'agyStorage',requestId:d.requestId,rpcPath:d.rpcPath,payload:p});return;}",
    "    if(d.rpcPath.endsWith('/OpenUrl'))api.postMessage({type:'openUrl',url:p.url});",
    "    else if(d.rpcPath.endsWith('/OpenFile'))api.postMessage({type:'openFile',fileUri:p.fileUri,line:p.line});",
    "    else if(d.rpcPath.endsWith('/OpenArtifact'))api.postMessage({type:'openArtifact',fileUri:p.fileUri});",
    '  }',
    "  try{if(ev.source&&typeof ev.source.postMessage==='function')ev.source.postMessage({type:'postmessage-rpc',channel:d.channel,requestId:d.requestId,rpcPath:d.rpcPath,source:'antigravity-extension',error:false,payload:{}},allowOrigin);}catch(e){}",
    '});})();</script></body></html>',
  ].join('\n');
}

const savedState = (raw) => (isObj(raw) && typeof raw.conversation === 'string' && raw.conversation
  ? { conversation: raw.conversation, ...(typeof raw.folder === 'string' && raw.folder ? { folder: raw.folder } : {}) } : undefined);

const storageStates = new WeakMap();
function getStorageState(storage) {
  let st = storageStates.get(storage);
  if (!st) { st = { loaded: false, map: new Map(), flushing: null, dirty: false, rev: 0, waiters: [] }; storageStates.set(storage, st); }
  return st;
}
function ensureStorageLoaded(storage, st) {
  if (st.loaded || st.dirty || st.flushing) return;
  const raw = storage.get(STORAGE_KEY, {});
  const entries = isObj(raw) ? Object.entries(raw).filter(([k, v]) => typeof k === 'string' && !PROTO_KEYS.has(k) && typeof v === 'string') : [];
  st.map = new Map(entries.slice(0, MAX_STORAGE_KEYS));
  st.loaded = true;
}
function flushStorage(storage, st) {
  if (st.flushing) return st.flushing;
  st.flushing = Promise.resolve().then(async () => {
    try {
      while (st.dirty) {
        st.dirty = false;
        const flushRev = st.rev;
        const batch = st.waiters.splice(0);
        const snapshot = Object.fromEntries(st.map);
        try {
          await storage.update(STORAGE_KEY, snapshot);
          for (const w of batch) w.resolve();
        } catch (err) {
          if (st.rev === flushRev && !st.dirty) st.loaded = false;
          for (const w of batch) w.reject(err);
        }
      }
    } finally {
      st.flushing = null;
      if (st.dirty) flushStorage(storage, st);
    }
  });
  return st.flushing;
}
async function handleStorage(msg, storage) {
  if (!isObj(msg) || msg.type !== 'agyStorage' || !storage || typeof msg.rpcPath !== 'string' || !/\/Storage(Get|Update)Items$/.test(msg.rpcPath)) return undefined;
  const response = { type: 'postmessage-rpc', channel: 'agy-ext-extension-api', source: 'antigravity-extension', requestId: msg.requestId, rpcPath: msg.rpcPath, error: false, payload: {} };
  const st = getStorageState(storage);
  const p = isObj(msg.payload) ? msg.payload : {};
  try {
    ensureStorageLoaded(storage, st);
    if (msg.rpcPath.endsWith('/StorageGetItems')) {
      const keys = Array.isArray(p.keys) ? p.keys.filter((k) => typeof k === 'string' && !PROTO_KEYS.has(k)) : [];
      response.payload = { items: Object.fromEntries(keys.length ? keys.filter((k) => st.map.has(k)).map((k) => [k, st.map.get(k)]) : [...st.map.entries()]) };
    } else {
      const next = new Map(st.map);
      let changed = false;
      if (isObj(p.items)) {
        for (const [k, v] of Object.entries(p.items)) {
          if (typeof v !== 'string') continue;
          if (!k || k.length > MAX_STORAGE_KEY_LEN || PROTO_KEYS.has(k) || v.length > MAX_STORAGE_VAL_LEN) throw new Error('Storage entry exceeds limits');
          if (next.get(k) !== v) { next.set(k, v); changed = true; }
        }
      }
      if (Array.isArray(p.keysToDelete)) {
        for (const k of p.keysToDelete) if (typeof k === 'string' && !PROTO_KEYS.has(k) && next.delete(k)) changed = true;
      }
      if (changed) {
        if (next.size > MAX_STORAGE_KEYS || Buffer.byteLength(JSON.stringify(Object.fromEntries(next)), 'utf8') > MAX_STORAGE_BYTES) {
          throw new Error('Storage quota exceeded');
        }
        st.map = next;
        st.rev += 1;
        await new Promise((resolve, reject) => {
          st.dirty = true;
          st.waiters.push({ resolve, reject });
          flushStorage(storage, st);
        });
      }
    }
  } catch { response.error = true; }
  return { type: 'agyStorageReply', response };
}

function isUncFileTarget(raw, parsed) {
  if (isUncPath(raw)) return true;
  if (parsed?.protocol !== 'file:') return false;
  const host = (parsed.hostname || '').toLowerCase();
  const dec = tryOr(() => decodeURIComponent(parsed.pathname || ''), parsed.pathname || '');
  return (host && host !== 'localhost') || dec.startsWith('//') || /^\/[\\/]{2}/.test(dec);
}

function bridge(msg, platform = process.platform) {
  if (!isObj(msg)) return undefined;
  const paths = platform === 'win32' ? path.win32 : path.posix;
  const fileRes = (raw, line, parsed) => {
    if (isUncFileTarget(raw, parsed)) return undefined;
    let file = raw, ln = line;
    if (parsed?.hash) { if (!ln) ln = lineIn(parsed.hash); parsed.hash = ''; file = parsed.toString(); }
    return { open: 'file', file, ...(ln ? { line: ln } : {}) };
  };
  if (msg.type === 'openUrl' && typeof msg.url === 'string' && msg.url.trim()) {
    const raw = msg.url.trim(), parsed = tryOr(() => new URL(raw), undefined);
    if (!parsed) return undefined;
    return parsed.protocol === 'file:' ? fileRes(raw, undefined, parsed) : LINK_SCHEMES.has(parsed.protocol) ? { open: 'external', url: raw } : undefined;
  }
  if ((msg.type === 'openFile' || msg.type === 'openArtifact') && typeof msg.fileUri === 'string' && msg.fileUri.trim()) {
    const raw = msg.fileUri.trim();
    if (isUncPath(raw)) return undefined;
    const abs = paths.isAbsolute(raw), parsed = abs ? undefined : tryOr(() => new URL(raw), undefined);
    if (!abs && (!parsed || parsed.protocol !== 'file:')) return undefined;
    return fileRes(raw, typeof msg.line === 'number' && Number.isInteger(msg.line) && msg.line > 0 ? msg.line : undefined, parsed);
  }
  return undefined;
}

function create(host) {
  if (!host || typeof host.post !== 'function' || typeof host.activate !== 'function' || typeof host.fileUri !== 'function') {
    throw new Error('The Antigravity panel needs a host with activate, post and fileUri.');
  }
  const platform = host.platform || process.platform, sleep = host.sleep || ((ms) => new Promise((r) => setTimeout(r, ms)));
  const named = (a) => Boolean(a && typeof a.port === 'number' && a.port && typeof a.csrfToken === 'string');
  const isInstalled = () => typeof host.installed !== 'function' || host.installed(EXTENSION);
  const readApi = (passive = false) => (passive && typeof host.exportsIfActive === 'function' ? host.exportsIfActive(EXTENSION) : host.activate(EXTENSION));
  const waitForApi = async (passive = false) => { let api = await readApi(passive); for (let i = 0; !named(api) && i < 20; i++) { await sleep(500); api = await readApi(passive); } return api; };
  const transient = (e) => ['ECONNREFUSED', 'ECONNRESET', 'ETIMEDOUT'].includes(e?.code) || /did not answer/i.test(reason(e)) || (e?.status >= 502 && e?.status <= 504);
  const call = async (method, body, patient = false, passive = false) => {
    let target = await (patient ? waitForApi(passive) : readApi(passive)), r;
    if (!named(target)) throw new Error(NO_SERVER);
    const maxAttempts = patient ? 3 : 2;
    for (let attempt = 1; ; attempt++) {
      try {
        r = await host.post(`http://127.0.0.1:${target.port}/${SERVICE}/${method}`, { 'Content-Type': 'application/json', 'Connect-Protocol-Version': '1', 'x-codeium-csrf-token': target.csrfToken }, JSON.stringify(body), TIMEOUT_MS);
        if (r.status === 200 || attempt >= (patient ? maxAttempts : 1) || r.status < 502 || r.status > 504) break;
      } catch (e) { if (attempt >= maxAttempts || (e?.code !== 'ECONNREFUSED' && (!patient || !transient(e)))) throw e; }
      await sleep(500 * attempt);
      const next = await readApi(passive);
      if (named(next)) target = next;
    }
    if (r.status !== 200) throw Object.assign(new Error(`Antigravity's server answered ${r.status} to ${method}.`), { status: r.status });
    try { return JSON.parse(r.body || '{}'); } catch { throw new Error(`Antigravity's server answered ${method} with text that is not JSON.`); }
  };

  const list = async (passive = false, extraLinks) => conversationsFrom(await call('GetAllCascadeTrajectories', {}, false, passive), platform, extraLinks);
  let pendingConfigs = null, configCache = null, projectCacheApi = '';
  const projectCache = new Map();
  const configs = async () => {
    const ttl = typeof host.configCacheMs === 'number' && host.configCacheMs > 0 ? host.configCacheMs : 0;
    if (ttl && configCache && Date.now() - configCache.at < ttl) {
      const api = await readApi(false);
      if (named(api) && `${api.port}:${api.csrfToken}` === configCache.key) return configCache.all;
    }
    if (pendingConfigs) return pendingConfigs;
    pendingConfigs = (async () => {
      try {
        const read = (a) => (Array.isArray(a?.clientModelConfigs) ? a.clientModelConfigs : []);
        let all = read(await call('GetCascadeModelConfigData', {}, true));
        for (let i = 0; !all.length && i < 20; i++) { await sleep(500); all = read(await call('GetCascadeModelConfigData', {})); }
        if (ttl && all.length) { const api = await readApi(false); if (named(api)) configCache = { key: `${api.port}:${api.csrfToken}`, at: Date.now(), all }; }
        return all;
      } catch (e) { configCache = null; throw e; }
    })().finally(() => { pendingConfigs = null; });
    return pendingConfigs;
  };

  const resolveFrom = (all, model, effort, ids = all.map((c) => c?.modelId).filter(Boolean)) => {
    const strip = (s) => s.replace(EFFORT_RE, '');
    const pickVariant = (base) => { const want = `${base}-${effort || DEFAULT_EFFORT}`; return ids.includes(want) || effort ? want : ids.find((c) => strip(c) === base) || want; };
    let id = model;
    if (FAMILIES.includes(model)) { const newest = newestOf(model, ids); if (newest) id = pickVariant(strip(newest)); }
    else if (effort && !EFFORT_RE.test(model) && ids.includes(`${model}-${effort}`)) id = `${model}-${effort}`;
    else if (effort && ids.includes(model) && !EFFORT_RE.test(model)) throw new Error(`The Antigravity panel does not offer ${model} at ${effort} effort.`);
    else if (!ids.includes(model) && (effort || effortsFor(model, ids).length > 0 || ids.some((c) => strip(c) === model))) id = pickVariant(model);
    const selected = all.find((c) => c?.modelId === id)?.modelOrAlias?.model;
    if (!selected) throw new Error(`The Antigravity panel does not offer ${model}${effort ? ` at ${effort} effort` : ''}.`);
    return selected;
  };

  const selection = async (model, effort, orchestrator) => {
    const all = await configs(), ids = all.map((c) => c?.modelId).filter(Boolean);
    if (model) {
      const orch = isOrchestrator(model);
      const variants = orchestratorVariants(model, orchestrator, ids);
      if (!variants) { const m = resolveFrom(all, model, orch ? undefined : effort, ids); return { requested: m, plan: m }; }
      const plan = resolveFrom(all, variants.planner || model, undefined, ids);
      const own = all.some((c) => c?.modelId === model && c.modelOrAlias?.model);
      return { requested: own ? resolveFrom(all, model, undefined, ids) : plan, plan, execution: variants.executor ? resolveFrom(all, variants.executor, undefined, ids) : undefined };
    }
    try { const m = resolveFrom(all, FAMILIES[0], effort, ids); return { requested: m, plan: m }; } catch {}
    const first = all.find((c) => c?.modelOrAlias?.model);
    if (!first) throw new Error('The Antigravity panel offers no model to run this task on.');
    return { requested: first.modelOrAlias.model, plan: first.modelOrAlias.model };
  };

  const projectFor = async (repository) => {
    const uri = host.fileUri(repository), folder = normalFolder(uri, platform);
    const api = await readApi(false);
    const apiKey = named(api) ? `${api.port}:${api.csrfToken}` : '';
    if (apiKey && projectCacheApi && projectCacheApi !== apiKey) projectCache.clear();
    if (apiKey) projectCacheApi = apiKey;
    const cacheKey = apiKey ? `${apiKey}|${folder}` : '';
    if (cacheKey && projectCache.has(cacheKey)) return projectCache.get(cacheKey);
    const remember = (id) => {
      if (cacheKey && id) {
        projectCache.delete(cacheKey);
        projectCache.set(cacheKey, id);
        while (projectCache.size > MAX_PROJECT_CACHE) projectCache.delete(projectCache.keys().next().value);
      }
      return id;
    };
    const find = async () => {
      const { projectIds } = await call('ListProjects', {}, true);
      if (!Array.isArray(projectIds) || !projectIds.length) return undefined;
      const { projects, failedIds } = await call('ReadProjects', { ids: projectIds });
      if (!Array.isArray(projects) || (Array.isArray(failedIds) && failedIds.length)) throw new Error('Antigravity could not read its projects.');
      const matches = projects.filter((p) => p && !p.archived && Array.isArray(p.projectResources?.resources)
        && p.projectResources.resources.some((r) => r && normalFolder(r.folderUri || r.gitFolder?.folderUri || '', platform) === folder));
      const explicit = matches.filter((p) => !p.isWorkspaceOnly), candidates = explicit.length ? explicit : matches;
      if (candidates.length > 1) throw new Error(`Several Antigravity projects include ${repository}. The board cannot choose between them.`);
      return candidates[0]?.id;
    };
    try {
      const found = await find();
      if (found) return remember(found);
      const make = async (name) => { const id = crypto.randomUUID(); await call('CreateProject', { project: { id, name, isWorkspaceOnly: true, projectResources: { resources: [{ folderUri: uri }] } } }); return id; };
      const base = (platform === 'win32' ? path.win32 : path.posix).basename(repository);
      try { return remember(await make(base)); } catch (e) {
        if (e?.status !== 409) throw e;
        return remember((await find()) || (await make(`${base} ${crypto.createHash('sha256').update(folder).digest('hex').slice(0, 8)}`)));
      }
    } catch (e) { if (cacheKey) projectCache.delete(cacheKey); throw e; }
  };

  const stops = new Map();
  return {
    async available() {
      if (!isInstalled()) return { ok: false, error: NOT_INSTALLED };
      try { const api = await waitForApi(false); return named(api) ? { ok: true, origin: `http://127.0.0.1:${api.port}` } : { ok: false, error: NO_SERVER }; }
      catch (e) { return { ok: false, error: reason(e) }; }
    },
    models: async () => (await configs()).filter((c) => typeof c?.modelId === 'string' && c.modelOrAlias?.model).map((c) => ({ id: c.modelId, model: c.modelOrAlias.model })),
    resolve: async (model, effort) => resolveFrom(await configs(), model, effort || undefined),
    async begin({ folder, repository, model, effort, orchestrator } = {}) {
      if (!folder || !repository) throw new Error("The Antigravity panel needs the task's folder and its repository to start.");
      const chosen = await selection(model || undefined, effort || undefined, orchestrator), project = await projectFor(repository), uri = host.fileUri(folder);
      let cascadeId;
      try { ({ cascadeId } = await call('StartCascade', { source: 'CORTEX_TRAJECTORY_SOURCE_VSCODE', requestedModel: chosen.requested, projectEnvConfig: { projectId: project }, workspaceUris: [uri], overrideWorkspaceUris: [uri] })); }
      catch (e) { configCache = null; projectCache.clear(); throw e; }
      if (!cascadeId) throw new Error('Antigravity did not return a conversation ID.');
      const c = (await list()).get(cascadeId);
      if (!c || c.project !== project || !c.folders.includes(normalFolder(uri, platform))) throw new Error('Antigravity did not open the conversation in the selected project and task worktree.');
      if (chosen.execution) await call('UpdateConversationAnnotations', { cascadeId, annotations: { planExecute: true }, mergeAnnotations: true }).catch(() => undefined);
      return { conversation: cascadeId, model: chosen.requested, project };
    },
    async send(conversation, text, { model, effort, orchestrator } = {}) {
      const before = stops.get(conversation), chosen = await selection(model || undefined, effort || undefined, orchestrator);
      if (stops.get(conversation) !== before) throw new Error('The conversation was stopped before its message was sent.');
      await call('SendUserCascadeMessage', { cascadeId: conversation, items: [{ text }], cascadeConfig: { plannerConfig: { planModel: chosen.plan, ...(chosen.execution ? { planExecuteConfig: { executionModel: chosen.execution } } : {}) } } });
    },
    async stop(conversation, extraLinks) {
      const nextStop = (stops.get(conversation) || 0) + 1;
      stops.delete(conversation);
      stops.set(conversation, nextStop);
      while (stops.size > MAX_STOPS_CACHE) stops.delete(stops.keys().next().value);
      try {
        const summaries = (await call('GetAllCascadeTrajectories', {}))?.trajectorySummaries;
        if (isObj(summaries)) {
          const { parents, roots } = buildParentMap(summaries, extraLinks);
          const descendants = [];
          for (const [id, s] of Object.entries(summaries)) {
            if (id !== conversation && isObj(s) && summaryRunning(s) && walkAncestors(id, parents, roots, (aid) => aid === conversation)) {
              descendants.push(id);
            }
          }
          if (descendants.length) {
            await Promise.allSettled(descendants.map((id) => call('CancelCascadeInvocation', { cascadeId: id }).catch(() => undefined)));
          }
        }
      } catch {}
      await call('CancelCascadeInvocation', { cascadeId: conversation });
    },
    conversations: (passive = true, extraLinks) => list(passive, extraLinks),
    archive: async (conversation) => { if (isInstalled()) await call('UpdateConversationAnnotations', { cascadeId: conversation, annotations: { archived: true }, mergeAnnotations: true }); },
    unarchive: async (conversation) => { if (isInstalled()) await call('UpdateConversationAnnotations', { cascadeId: conversation, annotations: { archived: false }, mergeAnnotations: true }); },
    async tab(conversation, { folder, dark = true } = {}) {
      if (!conversation) throw new Error('The Antigravity panel needs a conversation to show.');
      const api = await waitForApi(false);
      if (!named(api)) throw new Error(NO_SERVER);
      const origin = `http://127.0.0.1:${api.port}`;
      let token;
      try {
        const r = await host.post(`${origin}/auth/mint`, { 'Content-Type': 'application/json', 'x-codeium-csrf-token': api.csrfToken }, JSON.stringify({ allowedOrigin: origin }), TIMEOUT_MS);
        const parsed = r?.status === 200 ? JSON.parse(r.body || '{}') : undefined;
        if (typeof parsed?.bootstrapToken === 'string' && parsed.bootstrapToken) token = parsed.bootstrapToken;
      } catch {}
      if (!token) throw new Error(NO_TOKEN);
      const url = tabUrl(api.port, conversation, { bootstrapToken: token, workspaceUri: folder ? host.fileUri(folder) : undefined, theme: dark ? 'dark' : 'light', platform: typeof host.uiPlatform === 'function' && host.uiPlatform() === 'web' ? 'web' : 'electron' });
      const state = { conversation, ...(folder ? { folder } : {}) };
      return { viewType: VIEW_TYPE, title: 'Antigravity', options: { enableScripts: true, retainContextWhenHidden: true, localResourceRoots: [] }, url, origin, html: tabHtml(url, origin, state), state };
    },
    bridge: (msg) => bridge(msg, platform),
  };
}

module.exports = {
  EXTENSION, VIEW_TYPE, STORAGE_KEY, NOT_INSTALLED, NO_SERVER, NO_TOKEN,
  create, buildParentMap, conversationsFrom, propagateParentLinks, normalFolder, tabUrl, tabHtml, savedState, bridge, handleStorage, isOrchestrator,
};
