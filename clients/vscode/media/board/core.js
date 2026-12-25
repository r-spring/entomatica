// Entomatica board page, core: the editor bridge, the page's state, DOM helpers and the step that
// turns the command's snapshot into the task shape the looks draw.
//
// The helpers (el, attrs, setText, setAttr, setCls, fillSelect, button, parseTs, sameRefs) are adapted
// from Robert's own Entomatical board (the reference snapshot in this repository, imported from
// r-spring/entomatical's development/entomatica at 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee, GNU GPL version 3 by its LICENSE file):
//   media/board/core.js
// Changed: the state and the task shape are the standalone command's; el() also takes nested lists
// and skips empty data values; card terminals and drafts for plans are not here. Copy on select is
// in board/copy-select.js. A click outside a dialog closes it while it holds nothing unsaved.
const vscode = acquireVsCodeApi();
const savedDrafts = vscode.getState?.() || {};
let state = {
  mode: "loading", folder: "", error: "", here: [], tasks: [], live: [], accounts: [], limit: 0, occupied: 0,
  trusted: true, look: {}, prefs: {}, screens: {}, pushed: false, command: "", details: {}, changes: {},
  // With a 0.5.0 command: the saved prompts, and each provider's models (provider -> { at, choices }).
  // `modelAsks` are the providers being asked for theirs now, `modelFails` why one did not answer.
  prompts: null, models: null, modelAsks: [], modelFails: {},
  // With a 0.6.0 command: every sign-in and what its program last said, the sign-ins seen at a
  // limit, and whether their programs are being asked now. Null from an older one.
  usage: null, limits: null, usageBusy: false,
  // With a 0.16.0 command: the days Daily usage last read, or why it could not, why a scheduled start
  // waits for Start (by task number), and whether sign-ins are asked by themselves.
  daily: null, dailyError: "", scheduleHeld: {}, readsItself: false,
  // With a 0.17.0 command: each open card's record of who did what under delegation, by task
  // number ({ log, error }), as `show ID --json` last gave it.
  delegationLogs: {},
  // Latest failed Finish output and active in-progress Finish stages captured by this window.
  finishLogs: {},
  finishing: {},
};
let snapshotReady = false;
// The command this page's editor follows: is it at least this version? One that cannot be read is older.
function commandAtLeast(least) {
  const parts = (text) => { const m = /^(\d+)\.(\d+)\.(\d+)/.exec(String(text || "").trim()); return m ? m.slice(1).map(Number) : null; };
  const have = parts(state.command), want = parts(least);
  if (!have || !want) return false;
  for (let i = 0; i < 3; i++) if (have[i] !== want[i]) return have[i] > want[i];
  return true;
}
// Finish, checks, the order of tasks and the details of an open card came with this version. Their
// controls are shown only while the editor follows it or a later one.
const finishing = () => commandAtLeast("0.4.0");
// Handoff docs, Continue, the record of a done task, open to-dos and the timeline came with this one.
const handing = () => commandAtLeast("0.5.0");
// A worktree task's work brought into the project folder while it goes on came with this one.
const delivering = () => commandAtLeast("0.9.0");
// A start scheduled after a reset or at a time, what a task's sessions moved, the days and when a
// window runs out came with this one.
const scheduling = () => commandAtLeast("0.16.0");
// A task let delegate by the person, and the record of who did what under it, came with this one.
const delegating = () => commandAtLeast("0.17.0");
// What the command last sent about an open card, and a count that moves each time it changes.
const detailRevs = new Map(), changesRevs = new Map();
const detailOf = (t) => state.details?.[t.id]?.data || null;
const changesOf = (t) => state.changes?.[t.id] || null;

const attrs = (e, a) => { for (const [k, v] of Object.entries(a)) if (v != null && v !== false) e.setAttribute(k, v); return e; };
function el(tag, props = {}, ...kids) {
  const { data, attr, ...rest } = props || {};
  const e = Object.assign(document.createElement(tag), rest);
  if (data) for (const [k, v] of Object.entries(data)) if (v != null) e.dataset[k] = v;
  if (attr) attrs(e, attr);
  const flat = kids.flat(Infinity).filter((k) => k != null && k !== false);
  if (flat.length) e.append(...flat);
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
// A click outside a dialog closes it, as its Close does, until something is typed or picked in it:
// then only its own buttons and Escape do, so a stray click loses nothing. `live` is for a dialog
// whose choices apply at once, with nothing to lose. An editor too old to know closedby ignores it.
function openDialog(dlg, { live = false } = {}) {
  if (!dlg.isConnected) document.body.append(dlg);
  if (dlg.open) return;
  dlg.setAttribute("closedby", "any");
  if (!live) dlg.oninput = dlg.onchange = (e) => { if (e.isTrusted) holdDialog(dlg); };
  dlg.showModal();
}
// It holds work that a click outside it must not drop.
const holdDialog = (dlg) => dlg.setAttribute("closedby", "closerequest");
const send = (type, extra = {}) => vscode.postMessage({ type, ...extra });
function button(label, onclick, title, kind, iconName) {
  const b = el("button", { type: "button", textContent: label, onclick, title: title || "" });
  if (kind) b.classList.add("b", kind);
  if (iconName) b.prepend(icon(iconName));
  return b;
}

// Times arrive from the command in seconds. The page keeps milliseconds.
function parseTs(at) {
  if (!at) return NaN;
  if (typeof at === "number") return at;
  return Date.parse(at);
}
function sameRefs(a, b) {
  if (!a || !b || a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) if (a[i] !== b[i]) return false;
  return true;
}
const stateHash = (value) => JSON.stringify(value ?? null);
const taskSig = (t) => (t && t._sig) || "";
const formatHostDate = (at, _clock, method = "toLocaleString", options = {}) => {
  const d = new Date(parseTs(at));
  return Number.isFinite(d.getTime()) ? d[method](undefined, options) : "";
};
const clock = (at) => formatHostDate(at, null, "toLocaleTimeString", { hour: "2-digit", minute: "2-digit" });
const stamp = (at) => formatHostDate(at, null, "toLocaleString");
// A time as the command prints it (0.16.0): HH:MM today, YYYY-MM-DD HH:MM on another day, in this
// computer's time, so that the board and the command's own lines never disagree.
const pad2 = (n) => String(n).padStart(2, "0");
function commandTime(ms, now = Date.now()) {
  const d = new Date(ms);
  if (!Number.isFinite(d.getTime())) return "";
  const hm = `${pad2(d.getHours())}:${pad2(d.getMinutes())}`;
  return d.toDateString() === new Date(now).toDateString() ? hm : `${d.getFullYear()}-${pad2(d.getMonth() + 1)}-${pad2(d.getDate())} ${hm}`;
}

// The reference board hid and revealed controls by name. Here a name is off when this project has
// nothing behind it, and otherwise on unless the shared look hides it.
// cardUsage (what a task moved) and scheduleReset (a scheduled start) are built with a 0.16.0 command.
const NOT_BUILT = new Set(["planFirst", "contextLinks", "metaLord"]);
// Everyday hides the specialist controls and Full shows every one built (the idea of F223 in the
// original app's list; written here for this board). The shared look keeps the choice as `preset`;
// with none it is Full. A control the shared look names on or off keeps that under either.
const EVERYDAY_HIDES = new Set(["loadHandoff", "previousTask", "promptManage", "timeline"]);
const boardPreset = () => (state.look?.preset === "everyday" ? "everyday" : "full");
function boardControlVisible(feature) {
  if (NOT_BUILT.has(feature)) return false;
  const set = state.look?.visibility?.[feature];
  if (set === true || set === false) return set;
  return !(boardPreset() === "everyday" && EVERYDAY_HIDES.has(feature));
}
// What decides which controls show, for the drawn cards that depend on it: the shared look, and the
// parts of an open card this board shows (arrange.js).
const controlsSig = () => boardPreset() + JSON.stringify(state.look?.visibility ?? null) + JSON.stringify(boardUi.cardParts);
const withFeatureSettings = (_feature, node) => node;
const boardControl = (feature, node) => { if (node) { node.dataset.boardControl = feature; node.hidden = !boardControlVisible(feature); } return node; };
const shows = () => true;

// What a recorded event says in a task's activity.
const STATE_WORDS = { queued: "Queued", starting: "Starting", running: "Running", review: "Ready for review", failed: "Failed", done: "Done", interrupted: "Its terminal went away" };
const HOOK_WORDS = { UserPromptSubmit: "Prompt sent", SessionStart: "Session started", SessionEnd: "Session ended", Stop: "Turn ended", StopFailure: "Stopped on an error",
  Interrupt: "Interrupted", Notification: "Asked you something", SubagentStop: "A sub-agent finished", PreCompact: "Compacting its context" };
// A git command the board refused its session in the project's own folder: { refused, why }.
function fenceOf(data) {
  let f; try { f = JSON.parse(data); } catch { return null; }
  return f && typeof f.refused === "string" && f.refused.trim() ? { refused: f.refused.trim(), why: typeof f.why === "string" ? f.why.trim() : "" } : null;
}
// What a recorded event says when the pointer rests on it, when it has more to say than its line.
function eventTip(e) {
  if (e.kind === "fence") return fenceOf(typeof e.data === "string" ? e.data : "")?.why || "";
  if (e.kind === "delegation") { const d = delegationEventOf(e.data); return d ? `By ${delegationWho(d.by)}` : ""; }
  return "";
}
// Something done under a grant of delegation, or by the person to one (0.17.0): { by, task, text },
// where `by` is the task whose session did it, or null for the person. Only shown: no message,
// sound or notification comes of it.
function delegationEventOf(data) {
  let d; try { d = typeof data === "string" ? JSON.parse(data) : data; } catch { return null; }
  if (!d || typeof d !== "object" || typeof d.text !== "string" || !d.text.trim()) return null;
  return { by: Number.isInteger(d.by) && d.by > 0 ? d.by : null, task: Number.isInteger(d.task) && d.task > 0 ? d.task : null, text: d.text.trim() };
}
const delegationWho = (by) => (by ? `#${by}’s session` : "you");
// How a hold on a turn that left work running ended (0.18.0), in the command's own words after
// "ended: ". These go to Review; a new turn or more work from the session goes back to working.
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
  const data = typeof e.data === "string" ? e.data : "";
  switch (e.kind) {
    case "added": return "Added";
    case "state": return STATE_WORDS[data] || data;
    // The command writes "exit 1", "no exit code", or why its session ended in words.
    case "exit": { const code = /^(?:exit )?(-?\d+)$/.exec(data);
      return code ? "Ended with exit code " + code[1] : data === "no exit code" ? "Ended without an exit code" : data ? "Ended: " + data : "Ended"; }
    case "stop": return "Stopped by you";
    case "attention": return data === "asked" ? "Asked you something" : data === "idle" ? "Turn ended" : data === "working" ? "Working"
      : data === "background" ? "Its turn left work running" : "";
    case "background": return backgroundEventWord(data);
    case "prompt": return "Prompt changed";
    case "note": return data;
    case "merge": return "Merged into the project";
    case "discard": return "Worktree removed";
    case "deleted": return "Deleted";
    case "checks": return data === "passed" ? "Checks passed" : data || "A check failed";
    case "finish": return data.startsWith("stopped while") ? "Finish " + data : data ? "Finished: " + data : "Finished";
    case "delivery": return data || "Synced worktree to main folder";
    case "fence": { const f = fenceOf(data); return f ? "Refused: " + (f.refused.length > 80 ? f.refused.slice(0, 80) + "…" : f.refused) : ""; }
    case "delegation": return delegationEventOf(e.data)?.text || "";
    case "hook": {
      let hook; try { hook = JSON.parse(data); } catch { return ""; }
      if (!hook || typeof hook.event !== "string") return "";
      if (hook.event === "PostToolUse") return hook.tool ? "Used " + hook.tool : "";
      if (hook.event === "PostToolUseFailure") return hook.tool ? hook.tool + " failed" : "";
      if (hook.event === "PreToolUse" || hook.event === "PermissionRequest") return hook.tool ? "Wants to use " + hook.tool : "Waiting for your permission";
      return HOOK_WORDS[hook.event] || "";
    }
    default: return "";
  }
}
const MOST_ACTIVITY = 80;
const timelines = new Map();
// The newest delegation event the feed showed for each task (0.17.0): an open card reads its record
// of who did what again when this moves.
const delegationSeen = new Map();
function takeEvents(events) {
  for (const e of Array.isArray(events) ? events : []) {
    if (!e || !Number.isFinite(e.id)) continue;
    if (e.kind === "delegation" && e.id > (delegationSeen.get(String(e.task)) || 0)) delegationSeen.set(String(e.task), e.id);
    const text = eventWord(e), tip = eventTip(e);
    if (!text) continue;
    const id = String(e.task), t = Number(e.at) * 1000;
    let list = timelines.get(id);
    if (!list) timelines.set(id, list = []);
    const last = list[list.length - 1];
    if (last && last.id >= e.id) continue;
    // The same step many times in a row is one line that moves forward.
    // The board and the session's own hook may both tell of one step ("Turn ended"): that is one, not two.
    if (last && last.text === text && t - last.t < 60_000) { last.id = e.id; last.t = t; if (e.kind === last.kind) last.n = (last.n || 1) + 1; if (tip) last.tip = tip; continue; }
    list.push({ id: e.id, t, text, kind: e.kind, ...(tip ? { tip } : {}) });
    if (list.length > MOST_ACTIVITY) list.splice(0, list.length - MOST_ACTIVITY);
  }
}

// The command's own lanes. An older command sends only `state`.
const LANE_OF_STATE = { interrupted: "needs-input", failed: "needs-input", review: "review", starting: "running", running: "running", queued: "queued", done: "done" };
const LANES = ["needs-input", "review", "running", "queued", "done"];
const adapted = new Map();
// The last delivery the command kept for a task: its words, whether it went, and when.
function deliveryOf(d) {
  if (!d || typeof d !== "object" || typeof d.text !== "string" || !d.text.trim()) return null;
  return { text: d.text.trim(), ok: d.ok !== false, at: Number.isFinite(d.at) && d.at > 0 ? d.at * 1000 : 0 };
}
// A queued task's scheduled start, as the command keeps it (0.16.0): when, and the reset it waits for.
function scheduleOf(s) {
  if (!s || typeof s !== "object" || !Number.isFinite(s.at) || s.at <= 0) return null;
  const text = (v) => (typeof v === "string" ? v.trim() : "");
  return { at: s.at * 1000, how: text(s.how), called: text(s.called), window: text(s.window), why: text(s.why), due: s.due === true };
}
// What a task's sessions moved on its sign-in's windows (0.16.0): runs, those unknown, one still open,
// and each window's points, resets and unknown runs.
function taskUsageOf(u) {
  if (!u || typeof u !== "object" || !Number.isInteger(u.runs) || u.runs < 1) return null;
  const count = (v) => (Number.isInteger(v) && v > 0 ? v : 0);
  const windows = (Array.isArray(u.windows) ? u.windows : []).filter((w) => w && typeof w === "object" && typeof w.window === "string")
    .map((w) => ({ window: w.window, points: typeof w.points === "number" && Number.isFinite(w.points) ? w.points : null, reset: count(w.reset), unknown: count(w.unknown), measured: count(w.measured) }));
  return { runs: u.runs, unknown: Math.min(count(u.unknown), u.runs), open: u.open === true, windows };
}
// A grant of delegation the person gave a task (0.17.0): its four limits, when it was given, and
// how much of each is used now.
function delegationOf(d) {
  if (!d || typeof d !== "object") return null;
  const whole = (v) => (Number.isInteger(v) && v >= 0 ? v : 0), used = d.used && typeof d.used === "object" ? d.used : {};
  return { open: whole(d.open), total: whole(d.total), depth: whole(d.depth), running: whole(d.running), since: Number.isFinite(d.since) && d.since > 0 ? d.since * 1000 : 0,
    used: { open: whole(used.open), total: whole(used.total), depth: whole(used.depth), running: whole(used.running) } };
}
// What keeps a task in Running after its turn ended (0.18.0): background commands its turn left
// running, or sub-agents still heard from. Times in milliseconds; `until` is null while a sub-agent
// holds it, `output` when no output file was found, `agentsHeard` when none was heard from.
function backgroundOf(b) {
  if (!b || typeof b !== "object") return null;
  const at = (v) => (Number.isFinite(v) && v > 0 ? v * 1000 : null), whole = (v) => (Number.isInteger(v) && v >= 0 ? v : 0);
  const since = at(b.since);
  if (!since) return null;
  const started = whole(b.agents_started);
  return { since, until: at(b.until), commands: whole(b.commands), output: at(b.output), agentsOpen: whole(b.agents_open), agentsStarted: started,
    agentsStopped: Math.min(whole(b.agents_stopped), started), agentsHeard: at(b.agents_heard), waits: typeof b.waits === "string" ? b.waits.trim().slice(0, 300) : "" };
}
// A running task kept in Running because its turn left work running: it is working, never "Turn
// ended" or "Waiting for your answer", and only `group` moves it to Review.
const heldForWork = (t) => (t.state === "running" || t.state === "starting") && t.attention === "background";
function adaptTask(raw) {
  const id = String(raw.id), list = timelines.get(id) || [], tail = list[list.length - 1];
  const sig = JSON.stringify(raw) + "|" + list.length + ":" + (tail ? tail.id : 0);
  const prev = adapted.get(id);
  if (prev && prev._sig === sig) return prev;
  const ms = (s) => (Number.isFinite(s) && s > 0 ? s * 1000 : 0);
  const running = raw.state === "running" || raw.state === "starting";
  const status = LANES.includes(raw.group) ? raw.group : LANE_OF_STATE[raw.state] || "queued";
  const line = typeof raw.line === "string" ? raw.line : "", updated = ms(raw.updated), turned = ms(raw.turned);
  // A session waiting for an answer has waited since its attention last changed.
  const since = status === "needs-input" && running && raw.attention === "asked" && turned ? turned : updated;
  const t = {
    id, n: raw.id, title: raw.title || "Task " + id, status, state: raw.state, attention: raw.attention || "",
    provider: raw.provider || "", model: raw.model || "", effort: raw.effort || "", account: raw.account || "", permission: raw.permission || "",
    place: raw.place || "terminal", held: !!raw.held, ticket: !!raw.ticket, isolated: !!raw.isolated,
    parentId: raw.parent ? String(raw.parent) : "", prompt: raw.prompt || "", sessionId: raw.session || "", line,
    attempt: raw.attempt || 1, pid: raw.pid || 0, exitCode: raw.exit_code ?? null, stopped: !!raw.stopped, unread: raw.unread || 0,
    updatedAt: updated, statusAt: since, createdAt: ms(raw.created) || updated, turnedAt: turned, beganAt: ms(raw.began),
    // An older command sends none of these: no flag, nothing to wait for, no checks run.
    flag: typeof raw.flag === "string" ? raw.flag : "", needs: Array.isArray(raw.needs) ? raw.needs.filter((n) => Number.isInteger(n) && n > 0) : [],
    ready: raw.ready !== false, checks: raw.checks === "passed" || raw.checks === "failed" ? raw.checks : "", hasChecks: raw.has_checks === true,
    // 0.5.0: the to-dos its agent left open when its turn ended, and how often it has really run.
    openTodos: Number.isInteger(raw.open_todos) && raw.open_todos > 0 ? raw.open_todos : 0, runs: Number.isInteger(raw.attempt) ? raw.attempt : 0,
    branch: raw.isolated ? "entomatica/" + id : "", worktree: raw.isolated ? ".entomatica/worktrees/" + id : "",
    // 0.9.0: every how many turns its work is brought into the project folder (0: not by itself),
    // whether one is due, how the last one went, and why one waits when the command says.
    deliver: Number.isInteger(raw.deliver) && raw.deliver > 0 ? raw.deliver : 0, deliveryDue: raw.delivery_due === true,
    delivery: deliveryOf(raw.delivery), deliveryWaits: typeof raw.delivery_waits === "string" ? raw.delivery_waits.trim() : "",
    // 0.16.0: the start the person scheduled for a queued task, and what its sessions moved.
    schedule: scheduleOf(raw.schedule), usage: taskUsageOf(raw.usage),
    // 0.17.0: the grant of delegation it holds, and, for a task a session opened under one, which
    // task's session opened it and which task holds the grant.
    delegation: delegationOf(raw.delegation), openedBy: Number.isInteger(raw.opened_by) && raw.opened_by > 0 ? String(raw.opened_by) : "",
    delegatedUnder: Number.isInteger(raw.delegated_under) && raw.delegated_under > 0 ? String(raw.delegated_under) : "",
    // 0.18.0: what keeps it in Running after its turn ended. Only on a running task the command holds.
    background: running && raw.attention === "background" ? backgroundOf(raw.background) : null,
    // The whole of what it last said, for a card in Needs you or Review; an older command sends none.
    said: typeof raw.said === "string" ? raw.said.trim() : "",
    goalMode: raw.goal_mode === true,
    swarmMode: raw.swarm_mode === true,
    agyOrchestrator: raw.agy_orchestrator && typeof raw.agy_orchestrator === "object" && !Array.isArray(raw.agy_orchestrator) ? raw.agy_orchestrator : null,
    reply: (running ? raw.attention === "idle" : status === "review" || status === "done") ? (typeof raw.said === "string" && raw.said.trim()) || line : "",
    doing: running && raw.attention !== "idle" && line ? { text: line, at: updated } : null,
    timeline: list, lastEventAt: tail ? tail.t : 0, _sig: sig,
  };
  adapted.set(id, t);
  return t;
}
function takeBoard(board) {
  const tasks = Array.isArray(board?.tasks) ? board.tasks.map(adaptTask) : [];
  const ids = new Set(tasks.map((t) => t.id));
  for (const id of [...adapted.keys()]) if (!ids.has(id)) { adapted.delete(id); timelines.delete(id); }
  const live = tasks.filter((t) => t.state === "running" || t.state === "starting").map((t) => t.id);
  // The board's delivery setting for worktree tasks added from now on (0.9.0): null with an older command.
  state = { ...state, tasks, live, limit: board?.limit || 0, occupied: board?.occupied || 0, deliver: Number.isInteger(board?.deliver) && board.deliver >= 0 ? board.deliver : null };
  snapshotReady = true;
}
const refreshTasks = () => { state = { ...state, tasks: state.tasks.map((t) => adaptTask(rawOf(t))) }; };
// The snapshot a task was made from is its signature up to the activity count.
const rawOf = (t) => JSON.parse(t._sig.slice(0, t._sig.lastIndexOf("|")));

// A value the shared look or this board keeps. The command stores both and never reads inside them.
function saveLook(patch) {
  const look = { ...(state.look || {}) };
  for (const [key, value] of Object.entries(patch || {})) { if (value === undefined) delete look[key]; else look[key] = value; }
  state = { ...state, look };
  send("look", { look });
  if (typeof render === "function") render();
}
function boardPref(key, fallback) {
  const text = state.prefs?.["ui." + key];
  if (typeof text !== "string") return fallback;
  try { return JSON.parse(text); } catch { return fallback; }
}
function saveBoardPref(key, value) {
  const text = JSON.stringify(value);
  state = { ...state, prefs: { ...(state.prefs || {}), ["ui." + key]: text } };
  send("pref", { key: "ui." + key, value: text });
}
