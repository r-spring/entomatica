'use strict';
// Antigravity's own panel (F131, F220): the part of the window that starts, sends to, stops, lists
// and shows a task's conversation in Google's Antigravity extension (google.google-antigravity).
//
// Only code inside the editor window can reach that extension's local server: its port and token
// are in the extension's exports. So everything this file needs from the editor and the network is
// handed to it in `host`, and it requires nothing but Node's own modules. It never types into the
// panel's box, never runs one of the extension's unlisted commands, never accepts a change and never
// sends a permission: the conversation's mode and approvals stay the panel's own, in front of the
// person, in a tab of the task's own.
//
// Adapted from Robert's own Entomatical (the reference snapshot in this repository, imported from
// Entomatical's repository r-spring/entomatical, branch development/entomatica, at
// 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee, GNU GPL version 3 by its LICENSE file):
//   src/providerPanel.ts  (antigravityTabUrl, antigravityTabHtml,
//                                                handleAntigravityTabMessage, normalFolder,
//                                                antigravityConversations, and from antigravityPanel:
//                                                the server call and its retries, the model list and
//                                                its wait, the model and effort choice, the project
//                                                choice and its 409 path, start, the sent message,
//                                                stop, archive and the token mint)
//   src/acp.ts            (the four model families, which models take an
//                                                effort, the Orchestrator planners and executors)
//   src/models.ts         (parseModel, newestOf and what they need, for
//                                                Antigravity's ids only)
//   src/extension.ts      (the tab's title, options and saved state, and how a
//                                                file from the tab is opened)
// and checked against the build that runs every day, Entomatical 0.15.7 as installed
// (out/providerPanel.js, out/acp.js, out/models.js, out/extension.js), plus Entomatical's
// dedicated-tab storage persistence fixes in r-spring/entomatical (src/providerPanel.ts and
// src/extension.ts at revisions 2575def4ff5a15e4434886ea722b88412808b05c and
// cb49f6f9bf67007bd45667f0c36ecef06f9dfe48, GNU GPL version 3). What is sent to Antigravity's
// server and how its answers are read are the same in both.
// Changed: plain JavaScript with no dependency. A task's own tab is the only way to show a
// conversation: the shared panel, its four unlisted commands, typing into its box, acceptAll and
// the stale-tab recovery are left out, and a failed token mint is an error, not a fall-back.
// Dedicated-tab StorageGetItems/StorageUpdateItems RPCs persist under Entomatica's own
// globalState key (`entomatica.antigravity.tabStorage`) via serialized handleStorage(). start
// is split in two: begin makes the conversation and sends nothing, send sends its first prompt, so
// that the board can record the conversation's id before any turn runs. Which models take an effort,
// and at which levels, is read from the panel's own model list rather than from `agy models`, and
// with no model named the panel's Neon is tried first, then the first model it offers. The tab's
// page, the bridge and the saved state are answered as plain values for the caller to act on, the
// view type is Entomatica's own, and the saved state names the folder `folder`. A conversation's
// parent, root, kill and own title are kept in its entry; the tab is titled with that title, never
// the task's, and its saved state holds none. The tab's page can be asked for the keyboard, and passes
// it on to Antigravity's message box, whose draft stays as it is.

const crypto = require('crypto');
const path = require('path');

const EXTENSION = 'google.google-antigravity';
const VIEW_TYPE = 'entomatica.antigravityTab';
const STORAGE_KEY = 'entomatica.antigravity.tabStorage';
const SERVICE = 'exa.language_server_pb.LanguageServerService';
const TIMEOUT_MS = 5000;
const EFFORT_RE = /-(low|medium|high|xhigh|max)$/;
const EFFORTS = ['low', 'medium', 'high', 'xhigh', 'max'];
const DEFAULT_EFFORT = 'high';
const FAMILIES = ['neon', 'opus', 'argon', 'carbon'];

const NOT_INSTALLED = 'The Antigravity panel is not available in this window: its extension is off or not installed.';
const NO_SERVER = 'The Antigravity extension named no local server to ask (it may still be starting).';
const NO_TOKEN = "Antigravity's server gave no sign-in token for this task's tab, so its conversation cannot be shown here.";

const tryOr = (fn, fallback) => { try { return fn(); } catch { return fallback; } };
const message = (e) => (e && typeof e.message === 'string' ? e.message : String(e));

// A folder URI or path in one form, so the extension's two spellings and a path compare equal.
function normalFolder(folder, platform = process.platform) {
  let s = String(folder).trim();
  if (/^file:\/\//i.test(s)) {
    let rest = tryOr(() => decodeURIComponent(s.replace(/^file:\/\//i, '')), s.replace(/^file:\/\//i, ''));
    if (/^localhost\//i.test(rest)) rest = rest.slice('localhost'.length);
    else if (rest && !rest.startsWith('/')) rest = `//${rest}`;
    s = rest;
  }
  s = s.replace(/\\/g, '/').replace(/^\/([A-Za-z]:)/, '$1').replace(/\/+$/, '');
  return platform === 'win32' ? s.toLowerCase() : s;
}

// --- The server's list of conversations -------------------------------------------------------

const BUSY_STATUS = /RUNNING|BUSY|CANCELING/;
const summaryWaiting = (s) => s.killed !== true && Array.isArray(s.waitingSteps) && s.waitingSteps.length > 0;
const summaryRunning = (s) =>
  s.killed !== true && ((typeof s.status === 'string' && BUSY_STATUS.test(s.status)) || s.notFullyIdle === true || s.hasActiveChildren === true ||
    s.hasRunningSubagents === true || (typeof s.backgroundTaskCount === 'number' && s.backgroundTaskCount > 0) || summaryWaiting(s));

// GetAllCascadeTrajectories' answer as a Map from conversation id to its entry. A busy or waiting
// child counts for its parents and its root, as the panel shows them.
function conversationsFrom(answer, platform = process.platform) {
  const out = new Map();
  const all = answer && typeof answer === 'object' ? answer.trajectorySummaries : undefined;
  if (!all || typeof all !== 'object') return out;
  const time = (v) => { const t = typeof v === 'string' ? Date.parse(v) : NaN; return Number.isFinite(t) ? t : undefined; };
  const parents = new Map(), roots = new Map(), activeChildren = [], waitingChildren = [];
  for (const [id, s] of Object.entries(all)) {
    if (!s || typeof s !== 'object') continue;
    const meta = s.trajectoryMetadata && typeof s.trajectoryMetadata === 'object' ? s.trajectoryMetadata : {};
    const listed = [...(Array.isArray(s.workspaces) ? s.workspaces.map((w) => w && w.workspaceFolderAbsoluteUri) : []),
      ...(Array.isArray(meta.workspaceUris) ? meta.workspaceUris : [])];
    const reason = typeof s.latestExecutorTerminationReason === 'string' ? s.latestExecutorTerminationReason : '';
    const cancelled = reason.endsWith('_USER_CANCELED'), failed = reason.endsWith('_ERROR');
    const waiting = summaryWaiting(s), running = summaryRunning(s);
    const parent = typeof meta.parentConversationId === 'string' && meta.parentConversationId && meta.parentConversationId !== id ? meta.parentConversationId : undefined;
    const root = typeof meta.rootConversationId === 'string' && meta.rootConversationId && meta.rootConversationId !== id ? meta.rootConversationId : undefined;
    if (parent) parents.set(id, parent);
    if (root) roots.set(id, root);
    if (running && !cancelled && !failed && (parent || root)) activeChildren.push(id);
    if (waiting && !cancelled && !failed && (parent || root)) waitingChildren.push(id);
    const entry = {
      running, waiting,
      killed: s.killed === true, cancelled, failed,
      folders: [...new Set(listed.filter((u) => typeof u === 'string' && !!u).map((u) => normalFolder(u, platform)))],
      project: typeof meta.projectId === 'string' ? meta.projectId : undefined,
      created: time(s.createdTime), lastInput: time(s.lastUserInputTime),
    };
    if (parent) entry.parent = parent;
    if (root) entry.root = root;
    // The title Antigravity shows for it: the one the person gave it there, else the one it made.
    const title = [s.annotations && s.annotations.title, s.summary].map((v) => (typeof v === 'string' ? v.replace(/\s+/g, ' ').trim() : '')).find(Boolean);
    if (title) entry.title = title;
    out.set(id, entry);
  }
  const propagate = (ids, apply) => {
    for (const childId of ids) {
      const rootEntry = roots.get(childId) ? out.get(roots.get(childId)) : undefined;
      if (rootEntry) apply(rootEntry);
      const seen = new Set([childId]);
      for (let cur = parents.get(childId); cur && !seen.has(cur); cur = parents.get(cur)) { seen.add(cur); const e = out.get(cur); if (e) apply(e); }
    }
  };
  propagate(activeChildren, (e) => { e.running = true; });
  propagate(waitingChildren, (e) => { e.waiting = true; e.running = true; });
  return out;
}

// --- Model ids ----------------------------------------------------------------------------------

const ALIASES = /^(default|auto|latest|best|recommended)$|(^|-)(latest|preview)$/i;
const nums = (text, sep = '.') => (text ? text.split(sep).map(Number) : []);
// An Antigravity model id's family and version: gemini-4-neon-high is neon, version 4.
function parseModel(name) {
  const base = String(name).trim().toLowerCase().replace(EFFORT_RE, '');
  let m;
  if ((m = /^claude-(opus|sonnet|haiku|fable)-(\d+(?:-\d+)*)$/.exec(base))) return { family: m[1], version: nums(m[2], '-') };
  if ((m = /^gemini-(\d+(?:\.\d+)*)-([a-z]+)$/.exec(base))) return { family: m[2], version: nums(m[1]) };
  if ((m = /^gpt-oss-(\d+)b$/.exec(base))) return { family: 'gpt-oss', version: [Number(m[1])] };
  return /^(?:[a-z]+|gpt-oss)$/.test(base) ? { family: base, version: [] } : undefined;
}
const isExact = (id) => { const s = id && id.trim(); if (!s || ALIASES.test(s)) return false; const p = parseModel(s); return p ? p.version.length > 0 : /[-\d]/.test(s); };
function compareVersions(a, b) {
  for (let i = 0; i < Math.max(a.length, b.length); i++) { const d = (a[i] ?? -1) - (b[i] ?? -1); if (d) return d; }
  return 0;
}
const EFFORT_RANK = { low: 0, medium: 1, xhigh: 2, max: 3, high: 4 };
const effortRank = (id) => { const m = EFFORT_RE.exec(id); return m ? EFFORT_RANK[m[1]] : 5; };
// The newest offered id of a family; at one version, the high effort before the others.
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
// The offered ids grouped by the id without its effort, each with the efforts it is offered at.
function grouped(ids) {
  const byId = new Map();
  for (const raw of ids) {
    const effort = (EFFORT_RE.exec(raw) || [])[1], id = effort ? raw.replace(EFFORT_RE, '') : raw;
    const entry = byId.get(id) || byId.set(id, { id, efforts: [] }).get(id);
    if (effort && !entry.efforts.includes(effort)) entry.efforts.push(effort);
  }
  for (const entry of byId.values()) entry.efforts.sort((a, b) => EFFORTS.indexOf(a) - EFFORTS.indexOf(b));
  return [...byId.values()];
}
function effortsFor(model, ids) {
  if (!model || EFFORT_RE.test(model)) return [];
  const groups = grouped(ids), family = (parseModel(model) || {}).family || '';
  if (groups.length) {
    const own = groups.find((g) => g.id === model);
    if (own) return own.efforts;
    const kin = family && groups.find((g) => (parseModel(g.id) || {}).family === family);
    return (kin && kin.efforts) || [];
  }
  return !FAMILIES.includes(family) ? [] : family === 'neon' ? ['low', 'medium', 'high', 'xhigh'] : ['low', 'medium', 'high'];
}

// The Orchestrator: a planner model and an executor model under one conversation.
const ORCHESTRATOR_PLANNERS = ['gemini-4-neon', 'gemini-4-carbon', 'claude-opus-5-5'];
const ORCHESTRATOR_EXECUTORS = ['gemini-helium', 'gemini-4-hydrogen', 'gemini-4-neon', 'claude-sonnet-5-5'];
const isOrchestrator = (model) => !!model && /^gemini-pro-orchestrator(?:-[a-z0-9-]+)?$/i.test(String(model).trim());
function normalOrchestrator(raw) {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return undefined;
  const out = {};
  for (const k of ['planner', 'plannerEffort', 'executor', 'executorEffort']) if (typeof raw[k] === 'string' && raw[k].trim()) out[k] = raw[k].trim();
  return Object.keys(out).length ? out : undefined;
}
// The planner and executor ids to send for an Orchestrator model, filling in the defaults the
// original fills in when it starts or sends. Nothing when no planner or executor was set.
function orchestratorVariants(model, raw, ids) {
  const norm = normalOrchestrator(raw);
  if (!norm) return undefined;
  if (!isOrchestrator(model)) throw new Error('Orchestrator planner/executor settings apply only to Antigravity Orchestrator models.');
  const groups = grouped(ids);
  const pick = (list) => (groups.length
    ? list.map((id) => groups.find((g) => g.id === id && g.efforts.length > 0)).filter(Boolean)
    : list.map((id) => ({ id, efforts: id === 'gemini-4-neon' || id === 'gemini-helium' || id === 'gemini-4-hydrogen' ? ['low', 'medium', 'high', 'xhigh'] : ['low', 'medium', 'high'] })));
  const argon = groups.some((g) => g.id === 'gemini-4-argon' && g.efforts.length > 0);
  const planners = pick([...ORCHESTRATOR_PLANNERS, ...(argon ? ['gemini-4-argon'] : [])]), executors = pick(ORCHESTRATOR_EXECUTORS);
  const m = String(model).trim().toLowerCase();
  const defaultPlanner = m === 'gemini-pro-orchestrator-neon' ? 'gemini-4-neon' : m === 'gemini-pro-orchestrator' ? 'gemini-4-carbon'
    : m === 'gemini-pro-orchestrator-argon' && argon ? 'gemini-4-argon' : undefined;
  const defaultExecutor = (executors.find((e) => e.id === 'gemini-helium') || executors.find((e) => e.id === 'gemini-4-hydrogen') || executors[0] || { id: 'gemini-helium' }).id;
  const role = (name, base, effort, list) => {
    const entry = list.find((e) => e.id === base);
    if (!entry) throw new Error(`Unknown Orchestrator ${name} ${base}. Valid ${name}s: ${list.map((e) => e.id).join(', ') || 'none'}.`);
    const eff = effort || (entry.efforts.includes(DEFAULT_EFFORT) ? DEFAULT_EFFORT : entry.efforts[0]);
    if (!eff || !entry.efforts.includes(eff)) throw new Error(`Unknown ${name} effort ${effort} for ${base}. Valid levels: ${entry.efforts.join(', ')}.`);
    return `${base}-${eff}`;
  };
  let planner, executor;
  if (norm.planner || norm.plannerEffort || (defaultPlanner && planners.some((p) => p.id === defaultPlanner))) {
    const base = norm.planner || defaultPlanner;
    if (!base) throw new Error(`Choose a Planner model for ${model} before setting Planner effort.`);
    planner = role('planner', base, norm.plannerEffort, planners);
  }
  executor = role('executor', norm.executor || defaultExecutor, norm.executorEffort, executors);
  return { planner, executor };
}

// --- The task's own tab -------------------------------------------------------------------------

// The address of one conversation in Antigravity's server, as its own panel loads it, with a
// freshly minted token in the fragment so that it never reaches a server log.
function tabUrl(port, conversation, opts = {}) {
  const url = new URL(`http://127.0.0.1:${port}/c/${encodeURIComponent(conversation)}`);
  url.searchParams.set('extensionView', 'true');
  url.searchParams.set('extensionVariant', 'vs-code');
  url.searchParams.set('useWebSocket', 'true');
  url.searchParams.set('hostTheme', opts.theme === 'light' ? 'light' : 'dark');
  url.searchParams.set('enableMicrophone', 'false');
  url.searchParams.set('platform', opts.platform === 'web' ? 'web' : 'electron');
  if (opts.workspaceUri) url.searchParams.set('workspaceUri', opts.workspaceUri);
  if (opts.bootstrapToken) url.hash = new URLSearchParams({ t: opts.bootstrapToken }).toString();
  return url.toString();
}

// What Google's own extension asks of the frame to put the keyboard in its message box.
const FOCUS_BOX = {
  type: 'postmessage-rpc', channel: 'agy-ext-antigravity-api', source: 'antigravity-extension', requestId: 'focus',
  rpcPath: '/gemini_coder.agent_ui_toolkit.iframe.AntigravityApi/SendCommand', payload: { commandId: 'focusInput' },
};

// The webview's page: one full-size frame of that address, allowed from that origin only, and a
// script that passes the frame's link and file requests to the editor and answers each one, and the
// keyboard to the frame when the editor asks.
function tabHtml(iframeUrl, origin, state) {
  const safeOrigin = new URL(origin).origin;
  const escapedUrl = iframeUrl.replace(/&/g, '&amp;').replace(/"/g, '&quot;').replace(/</g, '&lt;').replace(/>/g, '&gt;');
  const safeJson = (v) => JSON.stringify(v).replace(/</g, '\\u003c').replace(/\u2028/g, '\\u2028').replace(/\u2029/g, '\\u2029');
  return [
    '<!DOCTYPE html>',
    '<html>',
    '<head>',
    '<meta charset="utf-8">',
    `<meta http-equiv="Content-Security-Policy" content="default-src 'none'; frame-src ${safeOrigin} ${safeOrigin}/; style-src 'unsafe-inline'; script-src 'unsafe-inline';">`,
    '<style>html,body{margin:0;padding:0;width:100%;height:100%;overflow:hidden;background:var(--vscode-editor-background,#1e1e1e);}iframe{position:fixed;inset:0;width:100%;height:100%;border:0;}</style>',
    '</head>',
    '<body>',
    `<iframe id="agy-frame" src="${escapedUrl}" allow="clipboard-read; clipboard-write" sandbox="allow-scripts allow-same-origin allow-popups allow-forms allow-popups-to-escape-sandbox allow-downloads"></iframe>`,
    '<script>(function(){',
    'var api=null;',
    `try{if(typeof acquireVsCodeApi==='function'){api=acquireVsCodeApi();api.setState(${safeJson(state)});}}catch(e){}`,
    `var allowOrigin=${safeJson(safeOrigin)};`,
    'var ready=false,wanted=false;',
    `function toBox(el){el.focus();el.contentWindow.postMessage(${safeJson(FOCUS_BOX)},allowOrigin);}`,
    // Twice, as Google's extension does: the editor may still be moving the focus itself.
    'function focusBox(el){toBox(el);setTimeout(function(){toBox(el);},50);}',
    "window.addEventListener('message',function(ev){",
    "  var el=document.getElementById('agy-frame'),frame=el&&el.contentWindow;",
    '  if(!frame)return;',
    // VS Code forwards host messages from its same-origin outer webview frame.
    // acquireVsCodeApi can hide window.parent, so check origin, not parent identity.
    "  if(ev.data&&ev.data.type==='agyStorageReply'&&ev.origin===window.origin&&ev.source!==frame){",
    '    frame.postMessage(ev.data.response,allowOrigin);',
    '    return;',
    '  }',
    "  if(ev.data&&ev.data.type==='agyFocus'&&ev.origin===window.origin&&ev.source!==frame){",
    '    if(ready)focusBox(el);else{wanted=true;el.focus();}',
    '    return;',
    '  }',
    "  if(ev.origin!==allowOrigin||ev.source!==frame)return;",
    '  var d=ev.data;',
    "  if(!d||typeof d!=='object'||d.type!=='postmessage-rpc'||d.source!=='antigravity-iframe'||d.channel!=='agy-ext-extension-api'||d.error||typeof d.rpcPath!=='string')return;",
    "  var p=d.payload&&typeof d.payload==='object'?d.payload:{};",
    // The frame has its message box from here on. In a new tab that takes a while, and the person may
    // have gone elsewhere by then.
    "  if(d.rpcPath.endsWith('/OnAntigravityReady')){",
    '    ready=true;',
    '    if(wanted&&document.hasFocus())focusBox(el);',
    '    wanted=false;',
    '  }',
    '  if(api){',
    "    if(d.rpcPath.endsWith('/StorageGetItems')||d.rpcPath.endsWith('/StorageUpdateItems')){",
    "      api.postMessage({type:'agyStorage',requestId:d.requestId,rpcPath:d.rpcPath,payload:p});",
    '      return;',
    '    }',
    "    if(d.rpcPath.endsWith('/OpenUrl'))api.postMessage({type:'openUrl',url:p.url});",
    "    else if(d.rpcPath.endsWith('/OpenFile'))api.postMessage({type:'openFile',fileUri:p.fileUri,line:p.line});",
    "    else if(d.rpcPath.endsWith('/OpenArtifact'))api.postMessage({type:'openArtifact',fileUri:p.fileUri});",
    '  }',
    "  try{if(ev.source&&typeof ev.source.postMessage==='function')ev.source.postMessage({type:'postmessage-rpc',channel:d.channel,requestId:d.requestId,rpcPath:d.rpcPath,source:'antigravity-extension',error:false,payload:{}},allowOrigin);}catch(e){}",
    '});',
    '})();</script>',
    '</body>',
    '</html>',
  ].join('\n');
}

// A tab's saved state, read back after a reload: { conversation, folder? }, or nothing.
function savedState(raw) {
  if (!raw || typeof raw !== 'object') return undefined;
  const conversation = typeof raw.conversation === 'string' && raw.conversation ? raw.conversation : undefined;
  if (!conversation) return undefined;
  return {
    conversation,
    ...(typeof raw.folder === 'string' && raw.folder ? { folder: raw.folder } : {}),
  };
}

const LINK_SCHEMES = new Set(['http:', 'https:', 'mailto:', 'vscode:', 'vscode-insiders:', 'vscodium:']);
const lineIn = (hash) => { const m = /^#?L?(\d+)/i.exec(hash); return m ? Number(m[1]) : undefined; };

// One private namespace shared by all dedicated Antigravity tabs (never use iframe keys as Memento
// keys). Writes are serialized per storage instance so concurrent tab updates never clobber each
// other.
const storageQueues = new WeakMap();
async function storageRpc(storage, rpcPath, payload) {
  const p = payload && typeof payload === 'object' ? payload : {};
  const raw = storage.get(STORAGE_KEY, {});
  const saved = new Map(Object.entries(raw && typeof raw === 'object' && !Array.isArray(raw) ? raw : {}));
  if (rpcPath.endsWith('/StorageGetItems')) {
    const keys = Array.isArray(p.keys) ? p.keys.filter((k) => typeof k === 'string') : [];
    const selected = keys.length ? keys.filter((k) => saved.has(k)).map((k) => [k, saved.get(k)]) : [...saved.entries()];
    return { items: Object.fromEntries(selected) };
  }
  if (p.items && typeof p.items === 'object' && !Array.isArray(p.items)) {
    for (const [key, value] of Object.entries(p.items)) {
      if (typeof value === 'string') saved.set(key, value);
    }
  }
  if (Array.isArray(p.keysToDelete)) {
    for (const key of p.keysToDelete) if (typeof key === 'string') saved.delete(key);
  }
  await storage.update(STORAGE_KEY, Object.fromEntries(saved));
  return {};
}

async function handleStorage(msg, storage) {
  if (!msg || typeof msg !== 'object' || msg.type !== 'agyStorage' || !storage || typeof msg.rpcPath !== 'string') return undefined;
  if (!/\/Storage(Get|Update)Items$/.test(msg.rpcPath)) return undefined;
  const response = {
    type: 'postmessage-rpc', channel: 'agy-ext-extension-api', source: 'antigravity-extension',
    requestId: msg.requestId, rpcPath: msg.rpcPath, error: false, payload: {},
  };
  const run = async () => {
    try { response.payload = await storageRpc(storage, msg.rpcPath, msg.payload); }
    catch { response.error = true; }
    return { type: 'agyStorageReply', response };
  };
  const prev = storageQueues.get(storage) || Promise.resolve();
  const next = prev.then(run, run);
  storageQueues.set(storage, next.catch(() => undefined));
  return next;
}

// What a message from the tab asks the editor to open, as a plain description, or nothing:
//   { open: 'external', url }         a web, mail or editor link, for openExternal
//   { open: 'file', file, line? }     a file: URI (file:...) or an absolute path, at a line from 1
// Any other scheme (javascript:, command:, data: ...) and any relative path is refused.
function bridge(msg, platform = process.platform) {
  if (!msg || typeof msg !== 'object') return undefined;
  const paths = platform === 'win32' ? path.win32 : path.posix;
  if (msg.type === 'openUrl' && typeof msg.url === 'string' && msg.url.trim()) {
    const raw = msg.url.trim(), parsed = tryOr(() => new URL(raw), undefined);
    if (!parsed) return undefined;
    if (parsed.protocol === 'file:') {
      const line = lineIn(parsed.hash);
      parsed.hash = '';
      return { open: 'file', file: parsed.toString(), ...(line ? { line } : {}) };
    }
    return LINK_SCHEMES.has(parsed.protocol) ? { open: 'external', url: raw } : undefined;
  }
  if ((msg.type === 'openFile' || msg.type === 'openArtifact') && typeof msg.fileUri === 'string' && msg.fileUri.trim()) {
    const raw = msg.fileUri.trim(), absolute = paths.isAbsolute(raw);
    // A Windows drive letter is a path component, not a URI scheme.
    const parsed = absolute ? undefined : tryOr(() => new URL(raw), undefined);
    if (!absolute && (!parsed || parsed.protocol !== 'file:')) return undefined;
    let file = raw;
    let line = typeof msg.line === 'number' && Number.isInteger(msg.line) && msg.line > 0 ? msg.line : undefined;
    if (parsed && parsed.hash) {
      if (!line) line = lineIn(parsed.hash);
      parsed.hash = '';
      file = parsed.toString();
    }
    return { open: 'file', file, ...(line ? { line } : {}) };
  }
  return undefined;
}

// --- The panel ----------------------------------------------------------------------------------

// host, given by the window (a test gives fakes):
//   activate(id)          the extension's exports { port, csrfToken }, activating it if need be
//   exportsIfActive(id)   optional: its exports only if it is already active, else undefined; the
//                         passive list of conversations uses it so that a poll never activates it
//   installed(id)         optional: whether the extension is installed in this window
//   post(url, headers, body, timeoutMs)  answers { status, body } with body as text, or throws an
//                         Error whose code is the system's (ECONNREFUSED, ECONNRESET, ETIMEDOUT)
//   fileUri(path)         the path as the editor's file URI (vscode.Uri.file(p).toString())
//   platform              optional: process.platform's value for the window's machine
//   sleep(ms)             optional: a promise that settles after ms
//   uiPlatform()          optional: 'web' in a browser editor, else 'electron'
function create(host) {
  if (!host || typeof host.post !== 'function' || typeof host.activate !== 'function' || typeof host.fileUri !== 'function') {
    throw new Error('The Antigravity panel needs a host with activate, post and fileUri.');
  }
  const platform = host.platform || process.platform;
  const sleep = host.sleep || ((ms) => new Promise((resolve) => setTimeout(resolve, ms)));
  const named = (a) => !!a && typeof a.port === 'number' && !!a.port && typeof a.csrfToken === 'string';
  // Exports as they are now: activating the extension, or, for a passive read, only if it is active.
  const readApi = async (passive = false) => {
    if (passive && typeof host.exportsIfActive === 'function') return host.exportsIfActive(EXTENSION);
    return host.activate(EXTENSION);
  };
  // Up to 20 more reads, 500 ms apart: the extension names its server a while after it starts.
  const waitForApi = async (passive = false) => {
    let api = await readApi(passive);
    for (let i = 0; !named(api) && i < 20; i++) { await sleep(500); api = await readApi(passive); }
    return api;
  };
  const transient = (e) => {
    const c = e && e.code, st = e && e.status;
    return c === 'ECONNREFUSED' || c === 'ECONNRESET' || c === 'ETIMEDOUT' || /did not answer/i.test(message(e)) || (typeof st === 'number' && st >= 502 && st <= 504);
  };

  // One call to the server. A refused connection is tried once more; a patient call is tried up
  // to three times on a refused or reset connection, a timeout or a 502 to 504, reading the exports
  // again between tries in case the server moved.
  const call = async (method, body, patient = false, passive = false) => {
    let api = patient ? await waitForApi(passive) : await readApi(passive);
    if (!named(api)) throw new Error(NO_SERVER);
    let target = api;
    const maxAttempts = patient ? 3 : 2;
    let r;
    for (let attempt = 1; ; attempt++) {
      try {
        r = await host.post(`http://127.0.0.1:${target.port}/${SERVICE}/${method}`,
          { 'Content-Type': 'application/json', 'Connect-Protocol-Version': '1', 'x-codeium-csrf-token': target.csrfToken },
          JSON.stringify(body), TIMEOUT_MS);
        if (r.status === 200 || attempt >= (patient ? maxAttempts : 1) || r.status < 502 || r.status > 504) break;
      } catch (e) {
        if (attempt >= maxAttempts || ((e && e.code) !== 'ECONNREFUSED' && (!patient || !transient(e)))) throw e;
      }
      await sleep(500 * attempt);
      const next = await readApi(passive);
      if (named(next)) target = next;
    }
    if (r.status !== 200) throw Object.assign(new Error(`Antigravity's server answered ${r.status} to ${method}.`), { status: r.status });
    try { return JSON.parse(r.body || '{}'); } catch { throw new Error(`Antigravity's server answered ${method} with text that is not JSON.`); }
  };

  const list = async (passive = false) => conversationsFrom(await call('GetAllCascadeTrajectories', {}, false, passive), platform);

  // The panel's model menu. An empty list is asked for again, 500 ms apart, about 10 s in all.
  const configs = async () => {
    const read = (answer) => (answer && Array.isArray(answer.clientModelConfigs) ? answer.clientModelConfigs : []);
    let all = read(await call('GetCascadeModelConfigData', {}, true));
    for (let i = 0; !all.length && i < 20; i++) { await sleep(500); all = read(await call('GetCascadeModelConfigData', {})); }
    return all;
  };

  // The value to send for a model and effort: the modelOrAlias.model of the matching menu entry.
  const resolveFrom = (all, model, effort) => {
    const ids = all.map((c) => c && c.modelId).filter(Boolean), strip = (s) => s.replace(EFFORT_RE, '');
    const pickVariant = (base) => { const want = `${base}-${effort || DEFAULT_EFFORT}`; return ids.includes(want) || effort ? want : ids.find((c) => strip(c) === base) || want; };
    let id = model;
    if (FAMILIES.includes(model)) { const newest = newestOf(model, ids); if (newest) id = pickVariant(strip(newest)); }
    else if (effort && !EFFORT_RE.test(model) && ids.includes(`${model}-${effort}`)) id = `${model}-${effort}`;
    else if (effort && ids.includes(model) && !EFFORT_RE.test(model)) throw new Error(`The Antigravity panel does not offer ${model} at ${effort} effort.`);
    else if (!ids.includes(model) && (effort || effortsFor(model, ids).length > 0 || ids.some((c) => strip(c) === model))) id = pickVariant(model);
    const entry = all.find((c) => c && c.modelId === id);
    const selected = entry && entry.modelOrAlias && entry.modelOrAlias.model;
    if (!selected) throw new Error(`The Antigravity panel does not offer ${model}${effort ? ` at ${effort} effort` : ''}.`);
    return selected;
  };

  // What to send for a task's model: the model to start with, the planner's and, for an
  // Orchestrator with settings, the executor's.
  const selection = async (model, effort, orchestrator) => {
    const all = await configs(), ids = all.map((c) => c && c.modelId).filter(Boolean);
    if (model) {
      const orch = isOrchestrator(model);
      const variants = orch ? orchestratorVariants(model, orchestrator, ids) : undefined;
      if (!variants) { const m = resolveFrom(all, model, orch ? undefined : effort); return { requested: m, plan: m }; }
      const plan = resolveFrom(all, variants.planner || model);
      const ownEntry = all.some((c) => c && c.modelId === model && c.modelOrAlias && c.modelOrAlias.model);
      return { requested: ownEntry ? resolveFrom(all, model) : plan, plan, execution: variants.executor ? resolveFrom(all, variants.executor) : undefined };
    }
    // No model named: the panel's Neon at the effort asked for, else the first model it offers.
    try { const m = resolveFrom(all, FAMILIES[0], effort); return { requested: m, plan: m }; } catch { /* the first offered below */ }
    const first = all.find((c) => c && c.modelOrAlias && c.modelOrAlias.model);
    if (!first) throw new Error('The Antigravity panel offers no model to run this task on.');
    return { requested: first.modelOrAlias.model, plan: first.modelOrAlias.model };
  };

  // The project for the repository's folder: one that names it and is not archived, preferring one
  // the person made over a workspace-only one; else a new workspace-only project named for the
  // folder. A 409 means another folder's project has that name: look again, then add 8 hex
  // characters of the folder's SHA-256 to the name.
  const projectFor = async (repository) => {
    const uri = host.fileUri(repository), folder = normalFolder(uri, platform);
    const find = async () => {
      const { projectIds } = await call('ListProjects', {}, true);
      if (!Array.isArray(projectIds) || !projectIds.length) return undefined;
      const { projects, failedIds } = await call('ReadProjects', { ids: projectIds });
      if (!Array.isArray(projects) || (Array.isArray(failedIds) && failedIds.length)) throw new Error('Antigravity could not read its projects.');
      const matches = projects.filter((p) => p && !p.archived && p.projectResources && Array.isArray(p.projectResources.resources) &&
        p.projectResources.resources.some((r) => r && normalFolder(r.folderUri || (r.gitFolder && r.gitFolder.folderUri) || '', platform) === folder));
      const explicit = matches.filter((p) => !p.isWorkspaceOnly), candidates = explicit.length ? explicit : matches;
      if (candidates.length > 1) throw new Error(`Several Antigravity projects include ${repository}. The board cannot choose between them.`);
      return candidates[0] && candidates[0].id;
    };
    const found = await find();
    if (found) return found;
    const make = async (name) => {
      const id = crypto.randomUUID();
      await call('CreateProject', { project: { id, name, isWorkspaceOnly: true, projectResources: { resources: [{ folderUri: uri }] } } });
      return id;
    };
    const base = (platform === 'win32' ? path.win32 : path.posix).basename(repository);
    try { return await make(base); } catch (e) {
      if (!e || e.status !== 409) throw e;
      return (await find()) || make(`${base} ${crypto.createHash('sha256').update(folder).digest('hex').slice(0, 8)}`);
    }
  };

  const stops = new Map(); // conversation -> how many times this window stopped it
  const sendMessage = (conversation, text, plan, execution) =>
    call('SendUserCascadeMessage', { cascadeId: conversation, items: [{ text }], cascadeConfig: { plannerConfig: { planModel: plan, ...(execution ? { planExecuteConfig: { executionModel: execution } } : {}) } } });

  return {
    // Whether this window's Antigravity extension is there and names its server, after up to 10 s.
    async available() {
      if (typeof host.installed === 'function' && !host.installed(EXTENSION)) return { ok: false, error: NOT_INSTALLED };
      let api;
      try { api = await waitForApi(false); } catch (e) { return { ok: false, error: message(e) }; }
      return named(api) ? { ok: true, origin: `http://127.0.0.1:${api.port}` } : { ok: false, error: NO_SERVER };
    },

    // The panel's model menu as [{ id, model }]: id is the menu's model id (gemini-4-neon-high),
    // model is what is sent for it.
    async models() {
      return (await configs()).filter((c) => c && typeof c.modelId === 'string' && c.modelOrAlias && c.modelOrAlias.model)
        .map((c) => ({ id: c.modelId, model: c.modelOrAlias.model }));
    },

    // The value sent for a task's model and effort.
    async resolve(model, effort) {
      return resolveFrom(await configs(), model, effort || undefined);
    },

    // Makes the task's conversation and sends nothing.
    async begin({ folder, repository, model, effort, orchestrator } = {}) {
      if (!folder || !repository) throw new Error('The Antigravity panel needs the task\'s folder and its repository to start.');
      const chosen = await selection(model || undefined, effort || undefined, orchestrator);
      const project = await projectFor(repository), uri = host.fileUri(folder);
      const { cascadeId } = await call('StartCascade', {
        source: 'CORTEX_TRAJECTORY_SOURCE_VSCODE', requestedModel: chosen.requested, projectEnvConfig: { projectId: project },
        workspaceUris: [uri], overrideWorkspaceUris: [uri],
      });
      if (!cascadeId) throw new Error('Antigravity did not return a conversation ID.');
      const c = (await list()).get(cascadeId);
      if (!c || c.project !== project || !c.folders.includes(normalFolder(uri, platform))) {
        throw new Error('Antigravity did not open the conversation in the selected project and task worktree.');
      }
      if (chosen.execution) await call('UpdateConversationAnnotations', { cascadeId, annotations: { planExecute: true }, mergeAnnotations: true }).catch(() => undefined);
      return { conversation: cascadeId, model: chosen.requested, project };
    },

    // Sends one message as the person's turn, with the planner (and executor) for the task's model.
    // One still waiting for the model list when its conversation is stopped is not sent.
    async send(conversation, text, { model, effort, orchestrator } = {}) {
      const before = stops.get(conversation);
      const chosen = await selection(model || undefined, effort || undefined, orchestrator);
      if (stops.get(conversation) !== before) throw new Error('The conversation was stopped before its message was sent.');
      await sendMessage(conversation, text, chosen.plan, chosen.execution);
    },

    // Cancels every running descendant, then the conversation itself.
    async stop(conversation) {
      stops.set(conversation, (stops.get(conversation) || 0) + 1);
      try {
        const answer = await call('GetAllCascadeTrajectories', {});
        const summaries = answer && answer.trajectorySummaries;
        if (summaries && typeof summaries === 'object') {
          const parents = new Map();
          for (const [id, s] of Object.entries(summaries)) {
            const p = s && s.trajectoryMetadata && s.trajectoryMetadata.parentConversationId;
            if (typeof p === 'string' && p && p !== id) parents.set(id, p);
          }
          const isDescendant = (id, root) => {
            if (root === conversation) return true;
            const seen = new Set([id]);
            for (let cur = parents.get(id); cur && !seen.has(cur); cur = parents.get(cur)) { if (cur === conversation) return true; seen.add(cur); }
            return false;
          };
          for (const [id, s] of Object.entries(summaries)) {
            if (id !== conversation && s && typeof s === 'object' && summaryRunning(s) && isDescendant(id, s.trajectoryMetadata && s.trajectoryMetadata.rootConversationId)) {
              await call('CancelCascadeInvocation', { cascadeId: id }).catch(() => undefined);
            }
          }
        }
      } catch { /* best effort; the conversation itself is still cancelled below */ }
      await call('CancelCascadeInvocation', { cascadeId: conversation });
    },

    // What the server lists, read without activating the extension.
    conversations() { return list(true); },

    // Marks the conversation archived in the panel's list.
    async archive(conversation) {
      if (typeof host.installed === 'function' && !host.installed(EXTENSION)) return;
      await call('UpdateConversationAnnotations', { cascadeId: conversation, annotations: { archived: true }, mergeAnnotations: true });
    },

    // Everything a webview needs to show the conversation in a tab of its own, with a token minted
    // for this one open. Throws NO_TOKEN when the server gives none. The title is what Antigravity
    // calls its own panel: the window puts the conversation's own title there once it has one.
    async tab(conversation, { folder, dark = true } = {}) {
      if (!conversation) throw new Error('The Antigravity panel needs a conversation to show.');
      const api = await waitForApi(false);
      if (!named(api)) throw new Error(NO_SERVER);
      const origin = `http://127.0.0.1:${api.port}`;
      let token;
      try {
        const r = await host.post(`${origin}/auth/mint`, { 'Content-Type': 'application/json', 'x-codeium-csrf-token': api.csrfToken },
          JSON.stringify({ allowedOrigin: origin }), TIMEOUT_MS);
        const parsed = r && r.status === 200 ? JSON.parse(r.body || '{}') : undefined;
        token = parsed && typeof parsed.bootstrapToken === 'string' && parsed.bootstrapToken ? parsed.bootstrapToken : undefined;
      } catch { token = undefined; }
      if (!token) throw new Error(NO_TOKEN);
      const web = typeof host.uiPlatform === 'function' && host.uiPlatform() === 'web';
      const url = tabUrl(api.port, conversation, {
        bootstrapToken: token, workspaceUri: folder ? host.fileUri(folder) : undefined,
        theme: dark ? 'dark' : 'light', platform: web ? 'web' : 'electron',
      });
      const state = { conversation, ...(folder ? { folder } : {}) };
      return {
        viewType: VIEW_TYPE, title: 'Antigravity',
        options: { enableScripts: true, retainContextWhenHidden: true },
        url, origin, html: tabHtml(url, origin, state), state,
      };
    },

    bridge(msg) { return bridge(msg, platform); },
  };
}

module.exports = {
  EXTENSION, VIEW_TYPE, STORAGE_KEY, NOT_INSTALLED, NO_SERVER, NO_TOKEN,
  create, conversationsFrom, normalFolder, tabUrl, tabHtml, savedState, bridge, handleStorage, isOrchestrator,
};
