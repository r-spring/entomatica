// Entomatica board page, core: editor bridge, page state, DOM/SVG/RPC helpers and snapshot adaptation.
const vscode = acquireVsCodeApi();
const savedDrafts = vscode.getState?.() || {};
let state = {
  mode: "loading", folder: "", error: "", here: [], tasks: [], live: [], accounts: [], limit: 0, occupied: 0,
  trusted: true, look: {}, prefs: {}, screens: {}, pushed: false, command: "", details: {}, changes: {},
  prompts: null, models: null, modelAsks: [], modelFails: {},
  usage: null, limits: null, usageBusy: false,
  daily: null, dailyError: "", scheduleHeld: {}, readsItself: false,
  delegationLogs: {}, finishLogs: {}, finishing: {}, pendingFinishes: {}, conflicts: null,
  addon: null, addonStore: null, addonSlots: [], addonSlotsSig: "", addonSlotsRev: 0,
};
let snapshotReady = false, boardTasksRev = 0;
const bumpBoardTasksRev = () => { boardTasksRev += 1; };

let cmdVerStr = null, cmdVerCache = new Map();
function commandAtLeast(least) {
  const cur = state.command || "";
  if (cur !== cmdVerStr) { cmdVerStr = cur; cmdVerCache.clear(); }
  const hit = cmdVerCache.get(least);
  if (hit !== undefined) return hit;
  const parts = (t) => { const m = /^(\d+)\.(\d+)\.(\d+)/.exec(String(t || "").trim()); return m ? m.slice(1).map(Number) : null; };
  const have = parts(cur), want = parts(least);
  let res = false;
  if (have && want) {
    res = true;
    for (let i = 0; i < 3; i++) if (have[i] !== want[i]) { res = have[i] > want[i]; break; }
  }
  cmdVerCache.set(least, res);
  return res;
}
const verAt = (v) => () => commandAtLeast(v);
const finishing = verAt("0.4.0"), handing = verAt("0.5.0"), delivering = verAt("0.9.0"), scheduling = verAt("0.16.0"), delegating = verAt("0.17.0");
const detailRevs = new Map(), changesRevs = new Map();
const detailOf = (t) => state.details?.[t.id]?.data || null;
const changesOf = (t) => state.changes?.[t.id] || null;

const SVG_NS = "http://www.w3.org/2000/svg";
const attrs = (e, a) => { for (const [k, v] of Object.entries(a)) if (v != null && v !== false) e.setAttribute(k, v); return e; };
const toKebab = (s) => s.replace(/[A-Z]/g, (m) => "-" + m.toLowerCase());
function appendKids(e, kids, doc = document) {
  const flat = kids.flat(Infinity).filter((k) => k != null && k !== false);
  if (!flat.length) return;
  if (typeof e.append === "function") { e.append(...flat); return; }
  for (const c of flat) e.appendChild(typeof c === "object" ? c : doc.createTextNode ? doc.createTextNode(String(c)) : { textContent: String(c) });
}
function replaceKids(e, kids, doc = document) {
  const flat = kids.flat(Infinity).filter((k) => k != null && k !== false);
  if (typeof e.replaceChildren === "function") { e.replaceChildren(...flat); return; }
  if (Array.isArray(e.children)) e.children.length = 0;
  appendKids(e, flat, doc);
}
function el(tag, props, ...kids) {
  const { doc = document, data, attr, style, on, cls, text, ...rest } = props || {};
  const e = doc.createElement(tag);
  if (cls != null) rest.className = cls;
  if (text != null) rest.textContent = text;
  for (const [k, v] of Object.entries(rest)) {
    if (k === "__proto__" || k === "constructor" || k === "prototype") continue;
    e[k] = v;
  }
  if (rest.ariaLabel != null && typeof e.setAttribute === "function") e.setAttribute("aria-label", String(rest.ariaLabel));
  if (data) for (const [k, v] of Object.entries(data)) if (v != null) {
    if (e.dataset) e.dataset[k] = v;
    else if (typeof e.setAttribute === "function") e.setAttribute("data-" + toKebab(k), String(v));
  }
  if (attr) attrs(e, attr);
  if (style && e.style) for (const [k, v] of Object.entries(style)) if (v != null && v !== false) {
    if (k.startsWith("--") && typeof e.style.setProperty === "function") e.style.setProperty(k, String(v));
    else e.style[k] = v;
  }
  if (on && typeof e.addEventListener === "function") for (const [ev, fn] of Object.entries(on)) if (typeof fn === "function") e.addEventListener(ev, fn);
  appendKids(e, kids, doc);
  return e;
}
function svgEl(tag, a, ...kids) {
  const { doc = document, text, ...rest } = a || {};
  const e = doc.createElementNS(SVG_NS, tag);
  attrs(e, rest);
  if (text != null) e.textContent = text;
  appendKids(e, kids, doc);
  return e;
}
const setText = (e, t) => { if (e && e.textContent !== t) e.textContent = t; };
const setAttr = (e, k, v) => { if (e && e.getAttribute(k) !== v) e.setAttribute(k, v); };
const setCls = (e, c) => { if (e && e.className !== c) e.className = c; };
const optList = (items) => items.map(([value, textContent, disabled, title]) => el("option", { value, textContent, ...(disabled ? { disabled: true } : {}), ...(title ? { title } : {}) }));
const fillSelect = (box, items) => { box.replaceChildren(...optList(items)); return box; };
const choose = (label, items, tip) => fillSelect(el("select", { ariaLabel: label, title: tip || label }), items);
const field = (label, ...controls) => el("div", { className: "fld" }, label ? el("label", { textContent: label }) : null, ...controls);
const isHighContrast = () => document.body.matches(".vscode-high-contrast, .vscode-high-contrast-light");
const cssEsc = (s) => (typeof CSS !== "undefined" && CSS.escape ? CSS.escape(String(s)) : String(s));

// Click outside closes dialog until trusted user input arrives; `live` dialogs apply immediately.
function openDialog(dlg, { live = false } = {}) {
  if (!dlg.isConnected) document.body.append(dlg);
  if (dlg.open) return;
  dlg.setAttribute("closedby", "any");
  if (!live) dlg.oninput = dlg.onchange = (e) => { if (e.isTrusted) holdDialog(dlg); };
  dlg.showModal();
}
const holdDialog = (dlg) => dlg.setAttribute("closedby", "closerequest");
const send = (type, extra = {}) => vscode.postMessage({ type, ...extra });
function button(label, onclick, title, kind, iconName) {
  const b = el("button", { type: "button", textContent: label, onclick, title: title || "" });
  if (kind) b.classList.add("b", kind);
  if (iconName) b.prepend(icon(iconName));
  return b;
}

let rpcSeq = 0;
function rpcGate(sendFn = send) {
  let cur = null;
  return {
    get busy() { return !!cur; },
    get reqId() { return cur ? cur.requestId : ""; },
    get action() { return cur ? cur.action : ""; },
    start(action, type, payload = {}) {
      if (cur) return null;
      const requestId = `r${Date.now().toString(36)}${(++rpcSeq).toString(36)}`;
      cur = { action, requestId };
      sendFn(type, { ...payload, requestId });
      return requestId;
    },
    match(msg) {
      if (!cur || !msg || (msg.requestId && msg.requestId !== cur.requestId)) return null;
      const hit = cur; cur = null;
      return hit;
    },
    reset() { cur = null; },
  };
}

function clampPopup(pop, anchor, frame, { gap = 4, align = "right", scale = typeof uiScale === "function" ? uiScale() : 1, margin = 8 } = {}) {
  const fr = frame ? (typeof frame.getBoundingClientRect === "function" ? frame.getBoundingClientRect() : frame)
    : { left: 0, top: 0, width: window.innerWidth, height: window.innerHeight };
  const s = scale || 1, fw = fr.width / s, fh = fr.height / s;
  const ar = typeof anchor?.getBoundingClientRect === "function" ? anchor.getBoundingClientRect()
    : anchor && anchor.x != null && anchor.y != null && anchor.bottom == null ? { left: anchor.x, right: anchor.x, top: anchor.y, bottom: anchor.y }
    : anchor || { left: fr.left, right: fr.left, top: fr.top, bottom: fr.top };
  const aL = (ar.left - fr.left) / s, aR = (ar.right - fr.left) / s, aT = (ar.top - fr.top) / s, aB = (ar.bottom - fr.top) / s;
  const pw = pop.offsetWidth || 240, ph = pop.offsetHeight || 200;
  const rawX = align === "left" ? aL : align === "center" ? (aL + aR - pw) / 2 : aR - pw;
  const left = Math.round(Math.max(margin, Math.min(rawX, Math.max(margin, fw - pw - margin))));
  const flipped = aB + gap + ph > fh - margin && aT - gap - ph >= margin;
  const rawY = flipped ? aT - ph - gap : aB + gap;
  const top = Math.round(Math.max(margin, Math.min(rawY, Math.max(margin, fh - ph - margin))));
  pop.style.left = `${left}px`; pop.style.top = `${top}px`; pop.style.right = ""; pop.style.bottom = "";
  return { left, top, flipped };
}

function parseTs(at) { return !at ? NaN : typeof at === "number" ? at : Date.parse(at); }
function sameRefs(a, b) {
  if (!a || !b || a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) if (a[i] !== b[i]) return false;
  return true;
}
const stateHash = (value) => JSON.stringify(value ?? null);
const swarmSig = (sw) => !sw ? "" : `sw:${sw.state}:${sw.workers}/${sw.working}/${sw.waiting}/${sw.done}/${sw.killed}/${sw.attention}:${sw.headSeq}:${sw.posts}${sw.remote ? ":r" : ""}`;
const taskSig = (t) => {
  if (!t) return "";
  const base = t._sig || "";
  if (t.swarm && !base.includes("|sw:") && !base.startsWith("sw:")) return base ? `${base}|${swarmSig(t.swarm)}` : swarmSig(t.swarm);
  return base;
};
const taskRawSig = (t) => (t && (t._rawSig || t._sig)) || "";
const FMT_STAMP = new Intl.DateTimeFormat(undefined, { year: "numeric", month: "numeric", day: "numeric", hour: "numeric", minute: "2-digit", second: "2-digit" });
const FMT_CLOCK = new Intl.DateTimeFormat(undefined, { hour: "2-digit", minute: "2-digit" });
const FMT_TIME = new Intl.DateTimeFormat(undefined, { hour: "numeric", minute: "2-digit", second: "2-digit" });
const FMT_DATE = new Intl.DateTimeFormat(undefined);
const FMT_KEY_CAP = 64;
const fmtByRef = new WeakMap(), fmtByKey = new Map();
function formatHostDate(at, _clock, method = "toLocaleString", options) {
  const ms = parseTs(at);
  if (!Number.isFinite(ms)) return "";
  if (!options || (typeof options === "object" && !Object.keys(options).length)) {
    const f = method === "toLocaleTimeString" ? FMT_TIME : method === "toLocaleDateString" ? FMT_DATE : FMT_STAMP;
    return f.format(ms);
  }
  let f = typeof options === "object" ? fmtByRef.get(options) : undefined;
  if (!f) {
    const key = method + "|" + JSON.stringify(options);
    f = fmtByKey.get(key);
    if (!f) {
      f = new Intl.DateTimeFormat(undefined, options);
      if (fmtByKey.size >= FMT_KEY_CAP) fmtByKey.delete(fmtByKey.keys().next().value);
      fmtByKey.set(key, f);
    }
    if (typeof options === "object") fmtByRef.set(options, f);
  }
  return f.format(ms);
}
const clock = (at) => { const ms = parseTs(at); return Number.isFinite(ms) ? FMT_CLOCK.format(ms) : ""; };
const stamp = (at) => { const ms = parseTs(at); return Number.isFinite(ms) ? FMT_STAMP.format(ms) : ""; };
const pad2 = (n) => String(n).padStart(2, "0");
function commandTime(ms, now = Date.now()) {
  const d = new Date(ms);
  if (!Number.isFinite(d.getTime())) return "";
  const hm = `${pad2(d.getHours())}:${pad2(d.getMinutes())}`;
  return d.toDateString() === new Date(now).toDateString() ? hm : `${d.getFullYear()}-${pad2(d.getMonth() + 1)}-${pad2(d.getDate())} ${hm}`;
}

// Every part has a row in Settings (parts.js, settings.js).
const withFeatureSettings = (_feature, node) => node;

const STATE_WORDS = { queued: "Queued", starting: "Starting", running: "Running", review: "Ready for review", failed: "Failed", done: "Done", interrupted: "Checking status" };
const HOOK_WORDS = { UserPromptSubmit: "Prompt sent", SessionStart: "Session started", SessionEnd: "Session ended", Stop: "Turn ended", StopFailure: "Stopped on an error",
  Interrupt: "Interrupted", Notification: "Asked you something", SubagentStop: "A sub-agent finished", PreCompact: "Compacting its context" };
const STATIC_EVENTS = { added: "Added", stop: "Stopped by you", prompt: "Prompt changed", merge: "Merged into the project", discard: "Worktree removed", deleted: "Deleted" };
const ATTN_WORDS = { asked: "Asked you something", idle: "Turn ended", working: "Working", background: "Its turn left work running" };
const CORE_SCRIPT = typeof document !== "undefined" ? document.currentScript : null;
const LAZY_NONCE = CORE_SCRIPT?.nonce || "";
const LAZY_LOADED = new Set(), LAZY_PENDING = new Map();
let lazyMapCache = null;
function lazyMap() {
  if (lazyMapCache) return lazyMapCache;
  if (globalThis.BOARD_LAZY && typeof globalThis.BOARD_LAZY === "object") return (lazyMapCache = globalThis.BOARD_LAZY);
  if (typeof document !== "undefined") {
    for (const raw of [document.getElementById?.("board-lazy")?.textContent, document.documentElement?.dataset?.lazy]) {
      if (!raw) continue;
      try { const p = JSON.parse(raw); if (p && typeof p === "object") return (lazyMapCache = p); } catch { /* ignore */ }
    }
  }
  return {};
}
function mediaBaseOf() {
  return (typeof document !== "undefined" && document.documentElement?.dataset?.mediaBase) || (CORE_SCRIPT?.src || "").replace(/board\/core\.js(?:[?#].*)?$/, "");
}
const hasLazyGroup = (name) => Object.hasOwn(lazyMap(), name);
function loadAsset(kind, url, rel) {
  if (LAZY_LOADED.has(rel)) return Promise.resolve(true);
  const sel = kind === "style" ? `link[data-lazy-asset="${rel}"],link[href$="/${rel}"]` : `script[data-lazy-asset="${rel}"],script[src$="/${rel}"]`;
  if (document.querySelector?.(sel)) { LAZY_LOADED.add(rel); return Promise.resolve(true); }
  const prev = LAZY_PENDING.get(rel); if (prev) return prev;
  const p = new Promise((res, rej) => {
    const n = kind === "style"
      ? Object.assign(document.createElement("link"), { rel: "stylesheet", href: url })
      : Object.assign(document.createElement("script"), { src: url, async: false });
    if (kind === "script" && LAZY_NONCE) n.nonce = LAZY_NONCE;
    n.dataset.lazyAsset = rel;
    n.onload = () => { LAZY_LOADED.add(rel); LAZY_PENDING.delete(rel); res(true); };
    n.onerror = () => { n.remove(); LAZY_PENDING.delete(rel); rej(new Error(`Could not load ${rel}`)); };
    (document.head || document.documentElement).append(n);
  });
  LAZY_PENDING.set(rel, p);
  return p;
}
function loadAssets(groupOrFiles, opts = {}) {
  if (opts.ready?.()) return Promise.resolve(true);
  const base = mediaBaseOf();
  if (!base || typeof document === "undefined") return Promise.resolve(false);
  let styles = [], scripts = [];
  if (typeof groupOrFiles === "string") {
    const g = lazyMap()[groupOrFiles];
    if (g && typeof g === "object") { styles = g.styles || []; scripts = g.scripts || []; }
    else if (groupOrFiles.endsWith(".css")) styles = [groupOrFiles];
    else if (groupOrFiles.endsWith(".js")) scripts = [groupOrFiles];
    else return Promise.resolve(false);
  } else if (Array.isArray(groupOrFiles)) {
    for (const f of groupOrFiles) if (f.endsWith(".css")) styles.push(f); else if (f.endsWith(".js")) scripts.push(f);
  } else if (groupOrFiles && typeof groupOrFiles === "object") {
    styles = groupOrFiles.styles || []; scripts = groupOrFiles.scripts || [];
  }
  const key = typeof groupOrFiles === "string" ? `g:${groupOrFiles}` : `f:${styles.join(",")}|${scripts.join(",")}`;
  if (LAZY_LOADED.has(key)) return Promise.resolve(true);
  const pending = LAZY_PENDING.get(key); if (pending) return pending;
  const p = (async () => {
    try {
      await Promise.all(styles.map((n) => loadAsset("style", base + n, n)));
      for (const n of scripts) await loadAsset("script", base + n, n);
      LAZY_LOADED.add(key);
      return true;
    } finally {
      LAZY_PENDING.delete(key);
    }
  })();
  LAZY_PENDING.set(key, p);
  return p;
}

function parseObj(data) {
  if (data && typeof data === "object") return data;
  if (typeof data !== "string") return null;
  try { const o = JSON.parse(data); return o && typeof o === "object" ? o : null; } catch { return null; }
}
function parseEventData(e) {
  if (!e || typeof e !== "object") return null;
  if (Object.hasOwn(e, "_data")) return e._data;
  const parsed = parseObj(e.data);
  if (Object.isExtensible(e)) e._data = parsed;
  return parsed;
}
function fenceOf(data) {
  const f = parseObj(data);
  return f && typeof f.refused === "string" && f.refused.trim() ? { refused: f.refused.trim(), why: typeof f.why === "string" ? f.why.trim() : "" } : null;
}
function delegationEventOf(data) {
  const d = parseObj(data);
  if (!d || typeof d.text !== "string" || !d.text.trim()) return null;
  return { by: Number.isInteger(d.by) && d.by > 0 ? d.by : null, task: Number.isInteger(d.task) && d.task > 0 ? d.task : null, text: d.text.trim() };
}
const delegationWho = (by) => (by ? `#${by}’s session` : "you");
function eventTip(e) {
  if (e.kind === "fence") return fenceOf(parseEventData(e))?.why || "";
  if (e.kind === "delegation") { const d = delegationEventOf(parseEventData(e)); return d ? `By ${delegationWho(d.by)}` : ""; }
  return "";
}
const HOLD_TO_REVIEW = /^(its next Stop left nothing running|its background commands? wrote nothing|60 minutes have passed|its sub-agents? (stopped|said nothing))/;
const HOLD_TO_WORK = /^(a new turn began|the session went on working)/;
function backgroundEventWord(data) {
  const m = /^(held|ended):\s*(.+)$/s.exec(data.trim());
  if (!m) return "";
  const said = m[2].trim().slice(0, 300);
  if (m[1] === "held") return `Kept in Running: ${said}`;
  return HOLD_TO_REVIEW.test(said) ? `To Review: ${said}` : HOLD_TO_WORK.test(said) ? `Working again: ${said}` : `No longer kept in Running: ${said}`;
}
function eventWord(e) {
  if (e.kind in STATIC_EVENTS) return STATIC_EVENTS[e.kind];
  const data = typeof e.data === "string" ? e.data : "";
  switch (e.kind) {
    case "state": return STATE_WORDS[data] || data;
    case "exit": { const c = /^(?:exit )?(-?\d+)$/.exec(data); if (c) return "Ended with exit code " + c[1]; if (data === "no exit code") return "Ended without an exit code"; const k = /^killed by (.+)$/i.exec(data); return k ? "Killed by " + k[1] : data ? "Ended: " + data : "Ended"; }
    case "attention": return ATTN_WORDS[data] || "";
    case "background": return backgroundEventWord(data);
    case "note": return data;
    case "checks": return data === "passed" ? "Checks passed" : data || "A check failed";
    case "finish": return data.startsWith("stopped while") ? "Finish " + data : data ? "Finished: " + data : "Finished";
    case "grade": return data === "pass" ? "You graded it Pass" : data === "fail" ? "You graded it Miss" : "";
    case "delivery": return data || "Synced worktree to main folder";
    case "fence": { const f = fenceOf(parseEventData(e)); return f ? "Refused: " + (f.refused.length > 80 ? f.refused.slice(0, 80) + "…" : f.refused) : ""; }
    case "delegation": return delegationEventOf(parseEventData(e))?.text || "";
    case "hook": {
      const h = parseEventData(e);
      if (!h || typeof h.event !== "string") return "";
      if (h.event === "PostToolUse") return h.tool ? "Used " + h.tool : "";
      if (h.event === "PostToolUseFailure") return h.tool ? h.tool + " failed" : "";
      if (h.event === "PreToolUse" || h.event === "PermissionRequest") return h.tool ? "Wants to use " + h.tool : "Waiting for your permission";
      return HOOK_WORDS[h.event] || "";
    }
    default: return "";
  }
}
const MOST_ACTIVITY = 80;
const timelines = new Map(), delegationSeen = new Map();
function takeEvents(events) {
  const touched = new Set();
  for (const e of Array.isArray(events) ? events : []) {
    if (!e || !Number.isFinite(e.id)) continue;
    const id = String(e.task);
    if (e.kind === "delegation" && e.id > (delegationSeen.get(id) || 0)) { delegationSeen.set(id, e.id); touched.add(id); }
    const text = eventWord(e), tip = eventTip(e);
    if (!text) continue;
    const t = Number(e.at) * 1000;
    let list = timelines.get(id);
    if (!list) timelines.set(id, list = []);
    const last = list[list.length - 1];
    if (last && last.id >= e.id) continue;
    touched.add(id);
    if (last && last.text === text && t - last.t < 60_000) { last.id = e.id; last.t = t; if (e.kind === last.kind) last.n = (last.n || 1) + 1; if (tip) last.tip = tip; continue; }
    list.push({ id: e.id, t, text, kind: e.kind, ...(tip ? { tip } : {}) });
    if (list.length > MOST_ACTIVITY) list.splice(0, list.length - MOST_ACTIVITY);
  }
  return touched;
}

// The command's own lanes. An older command sends only `state`.
const LANE_OF_STATE = { interrupted: "needs-input", failed: "needs-input", review: "review", starting: "running", running: "running", queued: "queued", done: "done" };
const LANES = ["needs-input", "review", "running", "queued", "done"];
const adapted = new Map();
const posInt = (v) => (Number.isInteger(v) && v > 0 ? v : 0);
const nonNegInt = (v) => (Number.isInteger(v) && v >= 0 ? v : 0);
const toMs = (s) => (Number.isFinite(s) && s > 0 ? s * 1000 : 0);
const trimStr = (v) => (typeof v === "string" ? v.trim() : "");

function rawHash(v) {
  let h1 = 0x811c9dc5, h2 = 0x9e3779b9;
  const mix = (n) => { h1 = Math.imul(h1 ^ n, 0x01000193); h2 = Math.imul(h2 ^ (n + 0x9e3779b9), 0x85ebca6b); };
  const str = (s) => { mix(s.length); for (let i = 0; i < s.length; i++) mix(s.charCodeAt(i)); };
  const walk = (x) => {
    if (x === null) { mix(1); return; }
    const t = typeof x;
    if (t === "string") { mix(2); str(x); return; }
    if (t === "number") { mix(3); str(String(x)); return; }
    if (t === "boolean") { mix(x ? 4 : 5); return; }
    if (t !== "object") { mix(6); return; }
    if (Array.isArray(x)) { mix(7); mix(x.length); for (let i = 0; i < x.length; i++) walk(x[i]); mix(8); return; }
    const ks = Object.keys(x);
    mix(9); mix(ks.length);
    for (let i = 0; i < ks.length; i++) { const k = ks[i]; if (x[k] === undefined) continue; str(k); walk(x[k]); }
    mix(10);
  };
  walk(v);
  return (h1 >>> 0).toString(36) + ":" + (h2 >>> 0).toString(36);
}

const deliveryOf = (d) => d && typeof d === "object" && trimStr(d.text) ? { text: d.text.trim(), ok: d.ok !== false, at: toMs(d.at) } : null;
const scheduleOf = (s) => s && typeof s === "object" && toMs(s.at) ? { at: toMs(s.at), how: trimStr(s.how), called: trimStr(s.called), window: trimStr(s.window), why: trimStr(s.why), due: s.due === true } : null;
function taskUsageOf(u) {
  if (!u || typeof u !== "object" || !posInt(u.runs)) return null;
  const windows = (Array.isArray(u.windows) ? u.windows : []).filter((w) => w && typeof w === "object" && typeof w.window === "string")
    .map((w) => ({ window: w.window, points: typeof w.points === "number" && Number.isFinite(w.points) ? w.points : null, reset: posInt(w.reset), unknown: posInt(w.unknown), measured: posInt(w.measured) }));
  return { runs: u.runs, unknown: Math.min(posInt(u.unknown), u.runs), open: u.open === true, windows };
}
function delegationOf(d) {
  if (!d || typeof d !== "object") return null;
  const u = d.used && typeof d.used === "object" ? d.used : {};
  return { open: nonNegInt(d.open), total: nonNegInt(d.total), depth: nonNegInt(d.depth), running: nonNegInt(d.running), since: toMs(d.since),
    used: { open: nonNegInt(u.open), total: nonNegInt(u.total), depth: nonNegInt(u.depth), running: nonNegInt(u.running) } };
}
function backgroundOf(b) {
  const since = b && typeof b === "object" ? toMs(b.since) : 0;
  if (!since) return null;
  const started = nonNegInt(b.agents_started);
  return { since, until: toMs(b.until) || null, commands: nonNegInt(b.commands), output: toMs(b.output) || null,
    agentsOpen: nonNegInt(b.agents_open), agentsStarted: started, agentsStopped: Math.min(nonNegInt(b.agents_stopped), started),
    agentsHeard: toMs(b.agents_heard) || null, waits: trimStr(b.waits).slice(0, 300) };
}
function swarmOf(s) {
  if (!s || typeof s !== "object" || Array.isArray(s)) return null;
  const st = trimStr(s.state);
  const rawLatest = s.latest && typeof s.latest === "object" && !Array.isArray(s.latest) ? s.latest : null;
  const latest = rawLatest && trimStr(rawLatest.text) ? {
    seq: nonNegInt(rawLatest.seq), agent: trimStr(rawLatest.agent), text: rawLatest.text.trim(),
    tag: trimStr(rawLatest.tag), time: trimStr(rawLatest.time),
  } : null;
  return {
    title: trimStr(s.title), goal: trimStr(s.goal),
    state: st === "active" || st === "waiting" || st === "needs_user" || st === "done" ? st : "waiting",
    remote: s.remote === true,
    workers: nonNegInt(s.workers), working: nonNegInt(s.working), waiting: nonNegInt(s.waiting),
    done: nonNegInt(s.done), killed: nonNegInt(s.killed), attention: nonNegInt(s.attention),
    posts: nonNegInt(s.posts), headSeq: nonNegInt(s.head_seq), latest,
  };
}
const heldForWork = (t) => (t.state === "running" || t.state === "starting") && t.attention === "background";

function adaptTask(raw) {
  const id = String(raw.id), list = timelines.get(id) || [], tail = list[list.length - 1];
  const evSig = `${list.length}:${tail ? tail.id : 0}`;
  const prev = adapted.get(id);
  if (prev && prev._raw === raw) {
    if (prev._evSig === evSig) return prev;
    const sw = swarmSig(prev.swarm);
    const updated = { ...prev, timeline: list, lastEventAt: tail ? tail.t : 0, _evSig: evSig, _sig: `${prev._rawSig}|${evSig}${sw ? `|${sw}` : ""}` };
    adapted.set(id, updated);
    return updated;
  }
  const swarm = swarmOf(raw.swarm), sw = swarmSig(swarm);
  const rSig = rawHash(raw), sig = `${rSig}|${evSig}${sw ? `|${sw}` : ""}`;
  if (prev && prev._sig === sig) { prev._raw = raw; return prev; }
  const running = raw.state === "running" || raw.state === "starting";
  // Older commands grouped a finished turn under Running when a relative was active.
  const status = running && raw.attention === "asked" ? "needs-input"
    : raw.state === "review" || (running && raw.attention === "idle") ? "review"
    : LANES.includes(raw.group) ? raw.group : LANE_OF_STATE[raw.state] || "queued";
  const line = typeof raw.line === "string" ? raw.line : "", updated = toMs(raw.updated), turned = toMs(raw.turned), said = trimStr(raw.said);
  const t = {
    id, n: raw.id, title: raw.title || "Task " + id, status, state: raw.state, attention: raw.attention || "",
    provider: raw.provider || "", model: raw.model || "", effort: raw.effort || "", account: raw.account || "", permission: raw.permission || "",
    // Claude's Ultracode as set on the task: "on", "off", or "" where Claude's own settings decide.
    ultracode: raw.ultracode === "on" || raw.ultracode === "off" ? raw.ultracode : "",
    place: raw.place || "terminal", held: !!raw.held, ticket: !!raw.ticket, isolated: !!raw.isolated,
    parentId: raw.parent ? String(raw.parent) : "", prompt: raw.prompt || "", sessionId: raw.session || "", line,
    attempt: raw.attempt || 1, pid: raw.pid || 0, exitCode: raw.exit_code ?? null, exitSignal: typeof raw.exit_signal === "string" && raw.exit_signal ? raw.exit_signal : null, stopped: !!raw.stopped, unread: raw.unread || 0,
    updatedAt: updated, statusAt: status === "needs-input" && running && raw.attention === "asked" && turned ? turned : updated,
    createdAt: toMs(raw.created) || updated, turnedAt: turned, beganAt: toMs(raw.began),
    flag: typeof raw.flag === "string" ? raw.flag : "", needs: Array.isArray(raw.needs) ? raw.needs.filter((n) => posInt(n)) : [],
    ready: raw.ready !== false, checks: raw.checks === "passed" || raw.checks === "failed" ? raw.checks : "", hasChecks: raw.has_checks === true,
    openTodos: posInt(raw.open_todos), runs: Number.isInteger(raw.attempt) ? raw.attempt : 0,
    branch: raw.isolated ? "entomatica/" + id : "", worktree: raw.isolated ? ".entomatica/worktrees/" + id : "",
    deliver: posInt(raw.deliver), deliveryDue: raw.delivery_due === true, delivery: deliveryOf(raw.delivery), deliveryWaits: trimStr(raw.delivery_waits),
    schedule: scheduleOf(raw.schedule), usage: taskUsageOf(raw.usage),
    delegation: delegationOf(raw.delegation), openedBy: posInt(raw.opened_by) ? String(raw.opened_by) : "", delegatedUnder: posInt(raw.delegated_under) ? String(raw.delegated_under) : "",
    background: running && raw.attention === "background" ? backgroundOf(raw.background) : null,
    said, grade: raw.grade === "pass" || raw.grade === "fail" ? raw.grade : "", goalMode: raw.goal_mode === true, swarmMode: raw.swarm_mode === true, swarm,
    runningVia: typeof raw.running_via === "string" ? raw.running_via : "",
    agyOrchestrator: raw.agy_orchestrator && typeof raw.agy_orchestrator === "object" && !Array.isArray(raw.agy_orchestrator) ? raw.agy_orchestrator : null,
    reply: status === "review" || status === "done" ? said || line : "",
    doing: running && raw.attention !== "idle" && line ? { text: line, at: updated } : null,
    timeline: list, lastEventAt: tail ? tail.t : 0, _raw: raw, _rawSig: rSig, _evSig: evSig, _sig: sig,
  };
  adapted.set(id, t);
  return t;
}
// A patch never changes membership, ordering, trust, limits or delivery settings.
// Keep task objects and cached timelines for every unchanged row.
function takeBoardPatch(rows) {
  const changes = new Map(rows.map(r => [String(r?.id), r]));
  if (changes.size !== rows.length || rows.some(r => !posInt(r?.id) || !adapted.has(String(r.id)))) return false;
  const tasks = state.tasks.map(t => changes.has(t.id) ? adaptTask(changes.get(t.id)) : t);
  if (!sameRefs(tasks, state.tasks)) {
    const live = tasks.filter(t => t.state === "running" || t.state === "starting").map(t => t.id);
    state = { ...state, tasks, live: sameRefs(live, state.live) ? state.live : live };
    boardTasksRev += 1;
  }
  return true;
}
function takeBoard(board) {
  const rawTasks = Array.isArray(board?.tasks) ? board.tasks.map(adaptTask) : [];
  const tasks = sameRefs(rawTasks, state.tasks) ? state.tasks : rawTasks;
  if (tasks !== state.tasks) boardTasksRev += 1;
  const ids = new Set(tasks.map((t) => t.id));
  for (const id of [...adapted.keys()]) if (!ids.has(id)) { adapted.delete(id); timelines.delete(id); }
  if (typeof pruneDeletedTasks === "function") pruneDeletedTasks(ids);
  const rawLive = tasks.filter((t) => t.state === "running" || t.state === "starting").map((t) => t.id);
  const live = sameRefs(rawLive, state.live) ? state.live : rawLive;
  state = {
    ...state, tasks, live, limit: board?.limit || 0, occupied: board?.occupied || 0,
    deliver: Number.isInteger(board?.deliver) && board.deliver >= 0 ? board.deliver : null,
    deliverTarget: ["local", "remote", "both"].includes(board?.deliver_target) ? board.deliver_target : "local",
  };
  snapshotReady = true;
}
const rawOf = (t) => t?._raw || null;
function refreshTasks(touched) {
  if (touched && !touched.size) return false;
  let changed = false;
  const tasks = state.tasks.map((t) => {
    if (touched && !touched.has(t.id)) return t;
    const u = t._raw ? adaptTask(t._raw) : t;
    if (u !== t) { changed = true; if (typeof renderTasksById !== "undefined") renderTasksById.set(u.id, u); }
    return u;
  });
  if (changed) state = { ...state, tasks };
  return changed;
}

function saveLook(patch) {
  const look = { ...(state.look || {}) };
  for (const [k, v] of Object.entries(patch || {})) { if (v === undefined) delete look[k]; else look[k] = v; }
  state = { ...state, look };
  send("look", { look });
  if (typeof render === "function") render();
}
function boardPref(key, fallback) {
  const text = state.prefs?.["ui." + key];
  if (typeof text !== "string") return fallback;
  try { return JSON.parse(text); } catch { return typeof fallback === "string" ? text : fallback; }
}
function saveBoardPref(key, value) {
  const text = JSON.stringify(value);
  state = { ...state, prefs: { ...(state.prefs || {}), ["ui." + key]: text } };
  send("pref", { key: "ui." + key, value: text });
}

globalThis.EntomaticaCore = {
  get state() { return state; },
  get snapshotReady() { return snapshotReady; },
  get boardTasksRev() { return boardTasksRev; },
  bumpBoardTasksRev,
  SVG_NS, attrs, appendKids, replaceKids, el, svgEl, setText, setAttr, setCls, optList, fillSelect, choose, field,
  isHighContrast, cssEsc, openDialog, holdDialog, send, button, rpcGate, clampPopup,
  parseTs, sameRefs, stateHash, rawHash, taskSig, taskRawSig, formatHostDate, clock, stamp, pad2, commandTime,
  commandAtLeast, finishing, handing, delivering, scheduling, delegating, detailOf, changesOf,
  withFeatureSettings, heldForWork,
  takeEvents, adaptTask, takeBoard, refreshTasks, rawOf, saveLook, boardPref, saveBoardPref,
  loadAssets, hasLazyGroup, parseEventData,
};
