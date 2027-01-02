// Entomatica board page, shared UI pieces: icons, status/agent tags, ages, summaries, tree helpers,
// and shared foundation components (dialogBox, tabBar, chipList, dataTable, syncSummaryList, createAgentFields).
const ICON_MARKUP = {
  alert: '<circle cx="8" cy="8" r="6.2"/><path d="M8 4.6v4M8 10.9v.4"/>',
  eye: '<path d="M1.6 8S4 3.6 8 3.6 14.4 8 14.4 8 12 12.4 8 12.4 1.6 8 1.6 8Z"/><circle cx="8" cy="8" r="2"/>',
  spin: '<path d="M8 1.8a6.2 6.2 0 1 0 6.2 6.2"/>',
  clock: '<circle cx="8" cy="8" r="6.2"/><path d="M8 4.6V8l2.3 1.5"/>',
  done: '<circle cx="8" cy="8" r="6.2"/><path d="m5.2 8.2 2 2 3.6-4.2"/>',
  x: '<path d="m4 4 8 8M12 4l-8 8"/>',
  plus: '<path d="M8 3v10M3 8h10"/>',
  search: '<circle cx="7" cy="7" r="4.3"/><path d="m10.3 10.3 3.3 3.3"/>',
  gear: '<circle cx="8" cy="8" r="2.1"/><path d="M8 1.6v2.1M8 12.3v2.1M1.6 8h2.1M12.3 8h2.1M3.5 3.5 5 5M11 11l1.5 1.5M12.5 3.5 11 5M5 11l-1.5 1.5"/>',
  layout: '<rect x="2" y="2.5" width="12" height="11" rx="1.6"/><path d="M6.5 2.5v11"/>',
  more: '<circle cx="3.5" cy="8" r="1.1" fill="currentColor" stroke="none"/><circle cx="8" cy="8" r="1.1" fill="currentColor" stroke="none"/><circle cx="12.5" cy="8" r="1.1" fill="currentColor" stroke="none"/>',
  down: '<path d="m4 6 4 4 4-4"/>',
  up: '<path d="m4 10 4-4 4 4"/>',
  right: '<path d="m6 4 4 4-4 4"/>',
  cl: '<path d="m10 4-4 4 4 4"/>',
  left: '<path d="M13 8H3.5M7.5 4 3.5 8l4 4"/>',
  stop: '<rect x="4.2" y="4.2" width="7.6" height="7.6" rx="1.2"/>',
  mic: '<rect x="6" y="1.8" width="4" height="7.6" rx="2"/><path d="M3.6 7.6a4.4 4.4 0 0 0 8.8 0M8 12v2.2"/>',
  goal: '<circle cx="8" cy="8" r="6"/><circle cx="8" cy="8" r="2"/>',
  term: '<rect x="1.8" y="3" width="12.4" height="10" rx="1.6"/><path d="m4.6 6.4 2 1.6-2 1.6M8.4 9.8h2.8"/>',
  shield: '<path d="M8 1.7 13 3.8v4.1c0 3-2.1 5.2-5 6.3-2.9-1.1-5-3.3-5-6.3V3.8l5-2.1Z"/><path d="m5.6 5.6 4.8 4.8"/>',
  file: '<path d="M4 1.8h5l3 3v9.4H4V1.8Z"/><path d="M9 1.8v3h3"/>',
  clip: '<path d="M11.6 6.2 6.8 11a2 2 0 0 1-2.8-2.8l5.3-5.3a3.2 3.2 0 0 1 4.5 4.5l-5.6 5.6a4.4 4.4 0 0 1-6.2-6.2l5-5"/>',
  refresh: '<path d="M13 8a5 5 0 1 1-1.6-3.7M13 2.8v2.6h-2.6"/>',
  filter: '<path d="M2.5 4h11M4.5 8h7M6.5 12h3"/>',
  sort: '<path d="M8 3v10M4.5 9.5 8 13l3.5-3.5"/>',
  send: '<path d="M2.5 8 13.5 3l-3 10-2.5-4.2L2.5 8Z"/>',
  pin: '<path d="M5.5 2.5h5l-.8 3.6 2 2v1.2H4.3V8.1l2-2-.8-3.6ZM8 9.3v4.4"/>',
  chat: '<path d="M2.5 3.2h11v7.6h-5l-3.2 2.4v-2.4H2.5V3.2Z"/>',
  bell: '<path d="M8 2.2a3.6 3.6 0 0 0-3.6 3.6v2.5L3 10.6h10l-1.4-2.3V5.8A3.6 3.6 0 0 0 8 2.2Z"/><path d="M6.6 12.2a1.5 1.5 0 0 0 2.8 0"/>',
  branch: '<circle cx="4.5" cy="3.8" r="1.6"/><circle cx="11.5" cy="12" r="1.6"/><path d="M4.5 5.4v3.4c0 1.8 1.4 3.2 3.2 3.2h2.2"/>',
  sparkle: '<path d="M8 1.8 9.4 6.6 14.2 8 9.4 9.4 8 14.2 6.6 9.4 1.8 8 6.6 6.6 8 1.8Z"/>',
};
const ICONS = Object.fromEntries(Object.entries(ICON_MARKUP).map(([name, markup]) => [name,
  [...markup.matchAll(/<(\w+)([^>]*)\/>/g)].map(([, tag, list]) => [tag, Object.fromEntries([...list.matchAll(/([\w-]+)="([^"]*)"/g)].map(([, k, v]) => [k, v]))])]));
const ICON_NS = typeof SVG_NS === "string" ? SVG_NS : "http://www.w3.org/2000/svg";
const ICON_TEMPLATES = Object.create(null);
function icon(name) {
  let tpl = ICON_TEMPLATES[name];
  if (!tpl) {
    tpl = svgEl("svg", { class: name === "spin" ? "ic spin" : "ic", viewBox: "0 0 16 16", "aria-hidden": "true" },
      ...(ICONS[name] || []).map(([tag, a]) => svgEl(tag, a)));
    ICON_TEMPLATES[name] = tpl;
  }
  return tpl.cloneNode(true);
}

const STATUS_ORDER = ["queued", "running", "review", "needs-input", "done"];
const STATUS_INFO = {
  "needs-input": { word: "Needs you", icon: "alert", cls: "s-needs" },
  review: { word: "Review", icon: "eye", cls: "s-review" },
  running: { word: "Running", icon: "spin", cls: "s-running" },
  queued: { word: "Queued", icon: "clock", cls: "s-queued" },
  done: { word: "Done", icon: "done", cls: "s-done" },
};
const STATUS_TIPS = {
  all: "Show cards in every status.",
  "needs-input": "Waiting for your answer or approval before continuing.",
  review: "Session turn ended; ready for you to inspect, resume, or finish.",
  running: "Session is actively running right now.",
  queued: "Waiting in the queue until started or a slot opens.",
  done: "Completed or closed tasks.",
};
const statusIcon = (key) => el("span", { cls: `sti ${STATUS_INFO[key].cls}` }, icon(STATUS_INFO[key].icon));
const statusPill = (key) => el("span", { cls: `pill ${STATUS_INFO[key].cls}`, title: STATUS_TIPS[key] || STATUS_INFO[key].word }, icon(STATUS_INFO[key].icon), STATUS_INFO[key].word);
const runningWhyOf = (t) => (t && typeof renderRunningWhy !== "undefined" ? renderRunningWhy.get(t.id) || null : null);
const runningWhyWords = (why) => {
  if (!why) return "";
  if (why.kind === "agents") return why.count === 1 ? "1 subagent running" : why.count > 1 ? `${why.count} subagents running` : "Subagents running";
  if (why.kind === "subcards") return why.count === 1 ? "1 subtask active" : why.count > 1 ? `${why.count} subtasks active` : "Subtask activity";
  return "Related task active";
};
function computeRunningWhy(tasks, kidsByParent, agentRunningCount = () => 0) {
  const why = new Map();
  if (!Array.isArray(tasks) || !tasks.some((t) => t.status === "review")) return why;
  const kids = kidsByParent instanceof Map ? kidsByParent : new Map();
  if (!(kidsByParent instanceof Map)) for (const t of tasks) if (t.parentId) (kids.get(t.parentId) || kids.set(t.parentId, []).get(t.parentId)).push(t);
  const runState = (t) => t.state === "running" || t.state === "starting";
  const agentCount = new Map(), ownActive = new Set();
  for (const t of tasks) {
    const canHaveAgents = t.state !== "done" && t.state !== "queued" && t.state !== "failed";
    const ac = canHaveAgents ? Math.max(0, Number(agentRunningCount(t.id)) || 0) : 0;
    if (ac > 0) agentCount.set(t.id, ac);
    if ((runState(t) && t.attention !== "idle" && t.attention !== "asked") || ac > 0 || t.runningVia === "agents") ownActive.add(t.id);
  }
  const activeDescCount = new Map(), related = new Set();
  if (kids.size && (ownActive.size || tasks.some((t) => t.runningVia === "subcards"))) {
    // Count active descendants once, from leaves to roots. Each card has at most one parent.
    const pending = new Map(), ready = [];
    for (const t of tasks) {
      const left = kids.get(t.id)?.length;
      if (left) pending.set(t.id, { task: t, left }); else ready.push(t);
    }
    const total = (id) => (activeDescCount.get(id) || 0) + Number(ownActive.has(id));
    while (ready.length) {
      const t = ready.pop(), p = pending.get(t.parentId);
      if (!p) continue;
      const count = total(t.id);
      if (count) activeDescCount.set(t.parentId, (activeDescCount.get(t.parentId) || 0) + count);
      if (--p.left === 0) { pending.delete(t.parentId); ready.push(p.task); }
    }
    // Only parent cycles can remain. Each member sees the whole cycle except itself.
    for (const { task } of pending.values()) {
      const cycle = [];
      let count = 0;
      for (let t = task; t && pending.delete(t.id); t = pending.get(t.parentId)?.task) {
        cycle.push(t.id); count += total(t.id);
      }
      for (const id of cycle) activeDescCount.set(id, count - Number(ownActive.has(id)));
    }
    // Pass the branch context down once. A completed parent stops it reaching siblings.
    for (const t of tasks) {
      if (!kids.has(t.id) || t.status === "done") continue;
      const hasWork = (t.status === "review" || t.status === "running") && activeDescCount.get(t.id);
      if (ownActive.has(t.id) || hasWork || t.runningVia === "subcards") ready.push(t);
    }
    while (ready.length) {
      for (const kid of kids.get(ready.pop().id) || []) {
        if (kid.status === "done" || related.has(kid.id)) continue;
        related.add(kid.id);
        if (kids.has(kid.id)) ready.push(kid);
      }
    }
  }
  for (const t of tasks) {
    if (t.status !== "review") continue;
    const ac = agentCount.get(t.id) || 0, dc = activeDescCount.get(t.id) || 0;
    if (ac > 0 || t.runningVia === "agents") why.set(t.id, { kind: "agents", count: ac });
    else if (dc > 0 || t.runningVia === "subcards") why.set(t.id, { kind: "subcards", count: dc });
    else if (related.has(t.id) || t.runningVia === "parent") why.set(t.id, { kind: "parent" });
  }
  return why;
}
const columnOf = (t) => t.status;
const isEffectivelyRunning = (t) => !!t && columnOf(t) === "running";
const turnEnded = (t) => columnOf(t) === "review" || columnOf(t) === "needs-input";

const AGENT_PROVIDERS = [["claude", "Claude"], ["codex", "Codex"], ["grok", "Grok"], ["antigravity", "Antigravity"]];
const PROVIDER_NAMES = Object.fromEntries(AGENT_PROVIDERS);
const signInValue = (provider, account = "") => (!provider ? "" : account ? `${provider}:${account}` : provider);
const parseSignInValue = (value) => {
  const s = typeof value === "string" ? value : "";
  if (!s) return { provider: "", account: "" };
  const i = s.indexOf(":");
  return i < 0 ? { provider: s, account: "" } : { provider: s.slice(0, i), account: s.slice(i + 1) };
};
const providerLabel = (t) => PROVIDER_NAMES[t.provider] || "Terminal";
const providerKey = (t) => (PROVIDER_NAMES[t.provider] ? t.provider : "none");
const sessionShort = (t) => (t.sessionId || "").replace(/[^a-z0-9]/gi, "").slice(-6).toUpperCase();
const EFFORT_NAMES = { low: "Low", medium: "Medium", high: "High", xhigh: "ExtraHigh", max: "Max" };
let modelsRev = 0;
function modelName(t) {
  const list = t.model && state.models && PROVIDER_NAMES[t.provider] ? state.models[t.provider] : null;
  const c = list && Array.isArray(list.choices) ? list.choices.find((x) => x && (x.value === t.model || x.id === t.model)) : null;
  return c && typeof c.label === "string" && c.label.trim() ? c.label.trim() : t.model;
}
const agentModel = (t) => [modelName(t), t.effort && effortName(t.provider, t.effort), t.ultracode === "on" && "Ultracode"].filter(Boolean).join(" - ");
const agentLegend = () => el("span", { cls: "agent-key", title: "Agent colors", ariaLabel: "Agent colors: Claude, Codex, Grok, Antigravity" },
  AGENT_PROVIDERS.map(([provider, name]) => el("span", { cls: "ak-item", data: { provider } }, el("span", { cls: "ak-dot" }), el("span", { cls: "ak-name", text: name }))));
function agentTag(t, how) {
  const provider = providerLabel(t), key = providerKey(t);
  const badge = el("span", { cls: "pb", title: provider, text: provider[0] });
  if (how === "mini") return el("span", { cls: "agent-tag", data: { provider: key } }, badge, el("span", { cls: "vh", text: provider }));
  const model = agentModel(t), rest = (how === "full" ? [t.account] : []).filter(Boolean);
  const label = el("span", { title: [provider, model, ...rest].filter(Boolean).join(" · ") },
    el("span", { cls: "provider-name", text: provider }),
    model ? [" · ", el("span", { cls: "provider-model", text: model })] : null,
    rest.length ? ` · ${rest.join(" · ")}` : null);
  return el("span", { cls: "agent-tag", data: { provider: key } }, badge, label);
}

function chipEl(textOrProps, kind, title) {
  const props = typeof textOrProps === "string" ? { textContent: textOrProps } : { ...textOrProps };
  const chip = el("span", { ...props, className: kind ? `chip ${kind}` : "chip" });
  chip.title = title || props.title || chip.textContent;
  if (chip.classList.contains("bypass")) chip.prepend(icon("shield"));
  return chip;
}
const keepChip = (chip) => { if (chip) chip.dataset.keep = "1"; return chip; };
function capChips(chips, most) {
  let room = most - chips.filter((c) => c.dataset.keep).length;
  return chips.filter((c) => c.dataset.keep || room-- > 0);
}
const titledChips = (chips) => chips.map((c) => { if (!c.title) c.title = c.textContent; return c; });
const countBadge = (n) => el("span", { cls: "count", text: String(n) });
let uiScaleRaw, uiScaleVal = 1;
function uiScale() {
  const raw = document.body.style.getPropertyValue("--ui-scale");
  if (raw !== uiScaleRaw) { uiScaleRaw = raw; const s = parseFloat(raw); uiScaleVal = Number.isFinite(s) && s > 0 ? s : 1; }
  return uiScaleVal;
}

function shortAge(at) {
  const m = Math.round((Date.now() - parseTs(at)) / 60000);
  return !Number.isFinite(m) ? "" : m < 1 ? "now" : m < 60 ? `${m} min` : m < 1440 ? `${Math.round(m / 60)} h` : `${Math.round(m / 1440)} d`;
}
function ageText(at, form) {
  if (form === "live") return "Active now";
  const age = shortAge(at);
  if (form === "wait" && age) return age === "now" ? "Waiting for you since just now" : `Waiting for you for ${age}`;
  if (form === "review" && age) return age === "now" ? "In review since just now" : `In review for ${age}`;
  if (form === "quiet") return age && age !== "now" ? `Quiet ${age}` : "Quiet";
  return (form === "short" || !age) ? age : age === "now" ? "Updated just now" : `Updated ${age} ago`;
}
const ageSpan = (at, form) => el("span", { cls: "age", text: ageText(Number(at), form), title: at ? stamp(Number(at)) : "", data: { age: String(at || ""), ageForm: form } });
const paintAges = (root) => { for (const s of root.querySelectorAll("[data-age]")) setText(s, ageText(Number(s.dataset.age), s.dataset.ageForm)); };

function dress(b, kind, iconName) { b.classList.add("b", kind); if (iconName) b.prepend(icon(iconName)); return b; }
const iconButton = (label, iconName, onclick) => el("button", { type: "button", cls: "b b-ghost b-ico", ariaLabel: label, title: label, onclick }, icon(iconName));
const actionRow = (main, rest, stop, more) => el("div", { cls: "acts" }, main, rest, el("span", { cls: "sp" }), el("span", { cls: "acts-end" }, stop, more));
const stopInRow = (t) => columnOf(t) === "review";
const leadButton = (main) => main.find((b) => b.classList.contains("b-pri")) || main[0];

function newTaskBtn(kind = "b-pri") {
  const b = dress(button("New task", () => openComposer(), "Open the New task form to create and start (or queue) a task (shortcut: N)."), kind);
  b.classList.add("task-btn"); b.dataset.focusKey = "new";
  return b;
}
function emptyState() {
  const legacyBtn = state.entomaticalTasks > 0
    ? button(`Import from Entomatical (${state.entomaticalTasks} cards)…`, () => send("importEntomatical"), "Convert open and done Entomatical cards with their history into this board. Leaves .entomatical/ untouched.", "b-sec")
    : null;
  return el("div", { cls: "empty" }, el("h3", { text: "No cards yet" }),
    el("p", { text: "Create a task to start it right away, or click Queue task to hold it for later." }),
    el("div", { cls: "acts" }, newTaskBtn(), legacyBtn));
}
function groupHead(key, count, onToggle, open) {
  const { word, cls } = STATUS_INFO[key], parts = [statusIcon(key), word, countBadge(count)];
  return el("h3", { cls: `grp ${cls}` }, !onToggle ? parts : el("button", {
    type: "button", cls: "grp-btn", title: `Expand or collapse the ${word} section.`, onclick: onToggle,
    data: { focusKey: `grp:${key}` }, attr: { "aria-expanded": String(!!open) },
  }, parts, icon(open ? "down" : "right")));
}

function filterChips(model, filter, onPick) {
  const chip = (key, label, n) => el("button", {
    type: "button", cls: `${key === filter ? "fc on" : "fc"}${key === "all" ? "" : ` ${STATUS_INFO[key].cls}`}`,
    title: key === "all" ? STATUS_TIPS.all : `Show only ${label} cards. ${STATUS_TIPS[key] || ""}`.trim(),
    data: { focusKey: `filter:${key}`, filter: key }, attr: { "aria-pressed": String(key === filter) },
    onclick: () => onPick(key),
  }, key === "all" ? null : el("span", { cls: "fc-dot", attr: { "aria-hidden": "true" } }), label, el("b", { text: String(n) }));
  return el("div", { cls: "fchips", ariaLabel: "Filter by status", attr: { role: "group" } },
    chip("all", "All", model.counts.all), STATUS_ORDER.map((k) => chip(k, STATUS_INFO[k].word, model.counts[k])));
}
function syncFilterChips(container, model, filter, onPick) {
  let chips = container._fchips;
  if (!chips || chips.parentNode !== container) {
    chips = filterChips(model, filter, onPick);
    container._fchips = chips;
    container._fcBtns = new Map([...chips.children].filter((b) => b.dataset.filter).map((b) => [b.dataset.filter, [b, b.querySelector("b")]]));
    container.replaceChildren(chips);
    return;
  }
  for (const [key, [b, countEl]] of container._fcBtns) {
    const on = key === filter;
    setCls(b, `${on ? "fc on" : "fc"}${key === "all" ? "" : ` ${STATUS_INFO[key].cls}`}`);
    setAttr(b, "aria-pressed", String(on));
    setText(countEl, String(model.counts[key]));
  }
}

function summaryRoot(tag, className, m, ...kids) {
  const on = boardUi.sel === m.id;
  return el(tag, { cls: `${className} ${STATUS_INFO[m.status].cls}${on ? " on" : ""}`, data: { id: m.id, status: m.status, provider: providerKey(m.t) }, attr: on ? { "aria-current": "true" } : undefined }, kids);
}
const summaryTitle = (m) => el("button", { type: "button", cls: "tt", text: m.title, title: m.title, data: { open: "", focusKey: `tt:${m.id}` } });
function liveAgo(at) {
  const s = Math.max(0, Math.floor((Date.now() - at) / 1000));
  return s < 60 ? `${s} s` : s < 3600 ? `${Math.floor(s / 60)} min ${s % 60} s` : `${Math.floor(s / 3600)} h ${Math.floor((s % 3600) / 60)} min`;
}
const paintLive = (root) => { for (const s of root.querySelectorAll("[data-live-at]")) setText(s, liveAgo(Number(s.dataset.liveAt))); paintBackground(root); };
function statusLineEl(line, _progress, { inRow = false, status = "" } = {}) {
  const { text, kind, title, at, bg } = line;
  const mark = kind === "err" || (kind === "warn" && !(inRow && status === "needs-input")) ? icon("alert") : kind === "live" && !inRow ? statusIcon("running") : null;
  const ago = kind === "live" && at > 0 ? el("span", { cls: "ln-ago", text: liveAgo(at), title: "Since it said this", data: { liveAt: String(at) } }) : null;
  const figures = bg?.background ? backgroundFigures(bg.background) : "";
  const hb = bg?.background ? el("span", { cls: "ln-bg", text: figures ? `· ${figures}` : "", data: backgroundData(bg, "figures") }) : null;
  return el("p", { cls: `ln ${kind}${hb ? " held-bg" : ""}`, ...(title ? { title } : {}) }, mark, ago, el("span", { cls: "ln-text", text }), hb);
}
const saidRepeats = (t, line) => !!t.said && (line.kind === "plain" || line.kind === "warn") && t.said.startsWith(line.text);
const saidEl = (t, cls = "said") => (t.said ? el("p", { cls, text: t.said }) : null);
function summaryLine(m, inRow) {
  if (saidRepeats(m.t, m.line)) return null;
  // Rows may omit the chip. Keep their status even when a full tile already shows it.
  if (!inRow && m.chips.some((c) => c.dataset.part === "card.waitsFor" && c.textContent === m.line.text)) return null;
  return statusLineEl(m.line, null, { inRow, status: m.status });
}

const TREE_TONE_COUNT = 6, TREE_MAX_DEPTH = 4;
function treeGutter(tree) {
  if (!tree || tree.depth <= 0) return null;
  const vis = Math.min(tree.depth, TREE_MAX_DEPTH), parts = [];
  for (let lvl = 0; lvl < vis - 1; lvl++) if (tree.guides[lvl]) parts.push(el("i", { cls: "tg-v", style: { "--lvl": lvl } }));
  if (!tree.isLast) parts.push(el("i", { cls: "tg-v", style: { "--lvl": vis - 1 } }));
  parts.push(el("i", { cls: "tg-b", style: { "--lvl": vis - 1 } }));
  return el("span", { cls: "tree-g", attr: { "aria-hidden": "true" } }, parts);
}
function treeOrigin(tree, always = false) {
  if (!tree?.parentId || (!always && !tree.detached)) return null;
  const chain = tree.ancestors?.length ? tree.ancestors : [{ id: tree.parentId, title: tree.parentTitle || tree.parentId }];
  const shown = chain.length > 2 ? [chain[0], { id: "", title: "…" }, chain[chain.length - 1]] : chain;
  const label = shown.map((a) => a.title).join(" › "), fullPath = chain.map((a) => a.title).join(" › ");
  return el("button", { type: "button", cls: "tree-of", title: `Open parent: ${fullPath}`, ariaLabel: `Open parent: ${fullPath}`, onclick: (e) => { e.stopPropagation(); openCard(tree.parentId); } },
    icon("branch"), el("span", { cls: "tree-of-name", text: label }));
}
function applyTreeAttrs(node, tree) {
  if (!tree) return node;
  if (tree.rootId) { node.dataset.treeRoot = tree.rootId; if (tree.tone >= 0) node.dataset.treeTone = String(tree.tone); }
  if (tree.depth > 0) {
    node.classList.add("kid");
    const vis = Math.min(tree.depth, TREE_MAX_DEPTH);
    node.dataset.treeDepth = String(vis);
    node.style.setProperty("--tree-depth", String(vis));
    if (tree.isLast) node.classList.add("tree-last");
  }
  if (tree.hasLocalKids) node.classList.add("tree-has-kids");
  if (tree.detached) node.classList.add("tree-detached");
  return node;
}

function summaryTile(m, { tree = null } = {}) {
  return applyTreeAttrs(BoardTheme.rows("tile", summaryRoot("article", "tile", m,
    treeGutter(tree),
    el("div", { cls: "t-m" }, agentTag(m.t, "short"), titledChips(m.chips)),
    treeOrigin(tree),
    el("div", { cls: "t-h" }, el("h3", {}, summaryTitle(m)), ageSpan(m.age, "short")),
    summaryLine(m, false), saidEl(m.t), BoardAgents.strip(m.t),
    actionRow(eaCardButtons(m), [], stopInRow(m.t) ? null : m.stop, m.more))), tree);
}
function summaryRow(m, { narrow = false, kid = false, tree = null } = {}) {
  const isKid = kid || (tree?.depth > 0);
  return applyTreeAttrs(BoardTheme.rows("row", summaryRoot("li", isKid ? "srow kid" : "srow", m,
    treeGutter(tree), statusIcon(m.status), el("span", { cls: "vh", text: STATUS_INFO[m.status].word }),
    el("div", { cls: "row-m" }, treeOrigin(tree),
      el("div", { cls: "row-t" }, summaryTitle(m), ageSpan(m.age, "short"), eaPeekButton(m, true)),
      el("div", { cls: "row-s" }, summaryLine(m, true), m.notes || [], isKid ? null : agentTag(m.t, narrow ? "mini" : "short")),
      saidEl(m.t), BoardAgents.strip(m.t)),
    m.stop)), tree);
}
function summaryCells(m, { kid = false, tree = null } = {}) {
  const isKid = kid || (tree?.depth > 0);
  return applyTreeAttrs(BoardTheme.cells(summaryRoot("tr", isKid ? "r kid" : "r", m,
    el("td", { cls: "c-st" }, statusPill(m.status)),
    el("td", { cls: "c-task" }, treeGutter(tree), treeOrigin(tree), el("div", {}, summaryTitle(m), eaPeekButton(m, true), isKid ? null : titledChips(capChips(m.chips, 2))), BoardAgents.strip(m.t)),
    el("td", { cls: "c-agent" }, isKid ? null : agentTag(m.t, "short")),
    el("td", { cls: "c-now" }, summaryLine(m, true)),
    el("td", { cls: "c-age" }, ageSpan(m.age, "short")),
    el("td", { cls: "c-act" }, isKid ? m.stop : actionRow([leadButton(m.main)], [], m.stop, m.more)))), tree);
}

function withToggle(node, set, id) { node.open = set.has(id); node.ontoggle = () => set[node.open ? "add" : "delete"](id); return node; }
function syncEmptyArchive(slots, model, prefix = []) {
  if (!model.empty || model.setup) { syncChildren(slots.body, prefix); return; }
  syncChildren(slots.body, [...prefix, slots.emptyEl || (slots.emptyEl = emptyState())]);
}
function syncDoneToggle(rec, open, btnProp, openProp, chevProp) {
  if (rec[openProp] === open) return;
  rec[openProp] = open;
  rec[btnProp].setAttribute("aria-expanded", String(open));
  const next = icon(open ? "down" : "right");
  rec[chevProp].replaceWith(next); rec[chevProp] = next;
}

// ---- Shared UI foundation helpers --------------------------------------------------------------

function dialogBox(cls, title, bodyKids = [], { onClose, headerExtra, live = false, doc = document } = {}) {
  const titleEl = el("h3", { doc, text: title });
  const closeBtn = doc === document ? iconButton("Close", "x", () => dlg.close())
    : el("button", { doc, type: "button", cls: "b b-ghost b-ico", ariaLabel: "Close", title: "Close", text: "\u00d7", on: { click: () => dlg.close() } });
  const header = el("header", { doc, cls: "row" }, titleEl, el("span", { doc, cls: "sp" }), headerExtra, closeBtn);
  const dlg = el("dialog", { doc, cls: ["vs ea-dialog", cls].filter(Boolean).join(" "), ariaLabel: title }, header, bodyKids);
  if (typeof onClose === "function") dlg.addEventListener("close", onClose);
  return { dlg, header, titleEl, closeBtn, open: (opts) => openDialog(dlg, { live, ...opts }), close: () => { if (dlg.open) dlg.close(); } };
}

function tabBar(tabs, active, onSelect, { cls = "tabs", label = "Sections", doc = document } = {}) {
  let current = active;
  const items = tabs.map((t) => Array.isArray(t) ? { id: t[0], label: t[1], badge: t[2] } : t);
  const btns = [], tabIdOf = (b) => (b.dataset ? b.dataset.tab : b.getAttribute("data-tab"));
  const setActive = (id, { focus = false } = {}) => {
    current = id;
    for (const b of btns) {
      const on = tabIdOf(b) === String(id);
      setAttr(b, "aria-selected", String(on));
      b.tabIndex = on ? 0 : -1;
      if (b.classList) b.classList.toggle("on", on);
      if (focus && on && b.isConnected !== false) b.focus?.();
    }
  };
  const pick = (id, focus) => {
    if (id === current) { if (focus) setActive(id, { focus: true }); return; }
    setActive(id, { focus });
    onSelect?.(id);
    if (focus) { const b = btns.find((x) => tabIdOf(x) === String(id)); if (b && b.isConnected !== false) b.focus?.(); }
  };
  const bar = el("div", {
    doc, cls, ariaLabel: label, attr: { role: "tablist" },
    on: {
      keydown: (e) => {
        const enabled = btns.filter((b) => !b.disabled);
        if (!enabled.length) return;
        const idx = Math.max(0, enabled.findIndex((b) => b.getAttribute("aria-selected") === "true"));
        const next = e.key === "ArrowRight" ? (idx + 1) % enabled.length : e.key === "ArrowLeft" ? (idx - 1 + enabled.length) % enabled.length
          : e.key === "Home" ? 0 : e.key === "End" ? enabled.length - 1 : -1;
        if (next < 0) return;
        e.preventDefault?.();
        pick(tabIdOf(enabled[next]), true);
      },
    },
  }, items.map((item) => {
    const on = item.id === current;
    const kids = item.content != null ? [item.content] : [
      el("span", { doc, text: item.label ?? item.text ?? String(item.id) }),
      item.count != null ? el("span", { doc, cls: "tab-count", text: String(item.count) }) : item.badge || null,
    ];
    const b = el("button", {
      doc, type: "button", cls: ["tab", item.cls, on ? "on" : ""].filter(Boolean).join(" "),
      title: item.title || "", disabled: !!item.disabled, tabIndex: on ? 0 : -1,
      data: { ...(item.data || {}), tab: String(item.id) }, attr: { role: "tab", "aria-selected": String(on) },
      on: { click: () => pick(item.id, false) },
    }, kids);
    btns.push(b);
    return b;
  }));
  bar.setActive = setActive;
  bar.buttons = btns;
  return bar;
}

function chipList(items = [], { onAdd, onRemove, cls = "chip-list", chipCls = "chip", placeholder = "Add item\u2026", emptyText = "None", addLabel = "Add", ariaLabel = placeholder, disabled = false, doc = document } = {}) {
  const listEl = el("div", { doc, cls: "chip-items" });
  let isDisabled = !!disabled, emptyMsg = emptyText;
  const renderItems = (list) => {
    const arr = Array.isArray(list) ? list : [];
    const nodes = arr.length ? arr.map((item, idx) => {
      const text = typeof item === "string" ? item : (item?.label ?? item?.text ?? String(item));
      const val = typeof item === "string" ? item : (item?.value ?? item?.id ?? text);
      const rem = onRemove ? el("button", {
        doc, type: "button", cls: "chip-x", ariaLabel: `Remove ${text}`, title: `Remove ${text}`, text: "\u00d7", disabled: isDisabled,
        on: { click: () => { if (isDisabled) return; const r = onRemove(val, idx); if (Array.isArray(r)) renderItems(r); else if (r && Array.isArray(r.items)) renderItems(r.items); } },
      }) : null;
      return el("span", { doc, cls: chipCls, title: text }, el("span", { doc, cls: "chip-text", text }), rem);
    }) : [el("span", { doc, cls: "chip-empty", text: emptyMsg })];
    replaceKids(listEl, nodes, doc);
  };
  let input = null, addBtn = null, addRow = null;
  if (onAdd) {
    const submit = () => {
      if (isDisabled) return;
      const r = onAdd(input.value);
      if (r === false || r?.ok === false) return;
      input.value = "";
      if (Array.isArray(r)) renderItems(r);
      else if (r && Array.isArray(r.items)) renderItems(r.items);
      input.focus?.();
    };
    input = el("input", { doc, type: "text", cls: "chip-input", placeholder, ariaLabel, disabled: isDisabled,
      on: { keydown: (e) => { if (e.key === "Enter") { e.preventDefault?.(); submit(); } } } });
    addBtn = el("button", { doc, type: "button", cls: "b b-sec chip-add-btn", text: addLabel, disabled: isDisabled, on: { click: submit } });
    addRow = el("div", { doc, cls: "chip-add" }, input, addBtn);
  }
  renderItems(items);
  const root = el("div", { doc, cls }, listEl, addRow);
  root.listEl = listEl; root.input = input;
  root.setDisabled = (off) => {
    isDisabled = !!off;
    if (input) input.disabled = isDisabled;
    if (addBtn) addBtn.disabled = isDisabled;
    for (const b of listEl.querySelectorAll?.("button.chip-x") || []) b.disabled = isDisabled;
  };
  root.update = (nextItems, opts = {}) => {
    if (opts.emptyText !== undefined) emptyMsg = opts.emptyText;
    if (opts.disabled !== undefined) root.setDisabled(opts.disabled);
    renderItems(nextItems);
  };
  return root;
}

function dataTable(headers, rows, cls = "", { doc = document, emptyText = "" } = {}) {
  const th = (h) => typeof h === "string" ? el("th", { doc, text: h }) : el("th", { doc, cls: h.cls, title: h.title, attr: h.attr, text: h.text }, h.kids);
  const td = (c) => c != null && typeof c === "object" && !Array.isArray(c) && ("text" in c || "kids" in c || "node" in c || "cls" in c)
    ? el("td", { doc, cls: c.cls, title: c.title, attr: c.attr, data: c.data, text: c.text }, c.node, c.kids)
    : el("td", { doc }, typeof c === "number" ? String(c) : c);
  const tr = (r) => Array.isArray(r) ? el("tr", { doc }, r.map(td)) : el("tr", { doc, cls: r.cls, data: r.data, attr: r.attr, on: r.on }, (r.cells || []).map(td));
  const bodyRows = rows?.length ? rows.map(tr) : emptyText ? [el("tr", { doc, cls: "empty-row" }, el("td", { doc, attr: { colSpan: String(headers.length || 1) }, text: emptyText }))] : [];
  return el("table", { doc, cls }, el("thead", { doc }, el("tr", { doc }, headers.map(th))), el("tbody", { doc }, bodyRows));
}

function syncSummaryList(container, model, cards, { narrow = false, sigExtra = null, render = null, after = null, end = null } = {}) {
  const trees = localTreeLayout(cards, model?.treeIndex);
  reconcileKeyed(container, cards, (t) => t.id,
    (t) => { const tr = trees.get(t.id), base = summarySig(t, { narrow, kid: (tr?.depth || 0) > 0, tree: tr }); return sigExtra ? `${base}|${typeof sigExtra === "function" ? sigExtra(t, tr) : sigExtra}` : base; },
    (t) => { const tr = trees.get(t.id), kid = (tr?.depth || 0) > 0; return render ? render(t, tr, { narrow, kid }) : summaryRow(summaryOf(t), { narrow, kid, tree: tr }); },
    after, end);
  return trees;
}

const PLACE_TIP = "Panel opens the agent’s conversation. Terminal keeps running after you close VS Code. Closing a VS Code terminal ends its session.";
function placeOptions(provider, keepPanel = false) {
  const panel = keepPanel || (typeof panelAvailable === "function" && panelAvailable(provider));
  return [...(panel ? [["panel", "Panel"]] : []), ["held", "Terminal"], ["terminal", "VS Code terminal"]];
}

function createAgentFields(opts = {}) {
  const providers = opts.providers || (opts.allowEmpty ? [["", "No agent · a terminal"], ...AGENT_PROVIDERS] : AGENT_PROVIDERS);
  const init = opts.initial || {}, keep = opts.keep || {};
  const liveSet = opts.live !== false && typeof liveModelMenus !== "undefined" ? liveModelMenus : null;
  let disposed = false;

  if (opts.lastUsed) {
    const LAST = "\u0001last", provider = choose("Agent", providers, opts.providerTip || "Whose starting settings to set.");
    provider.value = init.provider && providers.some(([v]) => v === init.provider) ? init.provider : providers[0][0];
    const boxes = {
      model: choose("Model", [], "The model a new task starts on."), effort: choose("Effort", [], "The effort a new task starts on."),
      ultracode: choose("Ultracode", [], typeof ULTRACODE_TIP === "string" ? ULTRACODE_TIP : "Ultracode"),
      permission: choose("Permissions", [], "The permission a new task starts on. Until this agent has run a task, Last used is its most permissive one."),
      place: choose("Opens in", [], PLACE_TIP), account: choose("Account", [], "The account a new task runs on."),
    };
    const ultracodeField = field("Ultracode", boxes.ultracode), accountField = field("Account", boxes.account), effortTip = boxes.effort.title;
    let sig = "";
    const sync = () => {
      const p = provider.value, set = opts.getSet ? opts.getSet(p) : {}, row = typeof agentRow === "function" ? agentRow(p) : null;
      ultracodeField.hidden = !row?.ultracode;
      const list = typeof listedModels === "function" ? listedModels(p)?.choices || [] : [];
      const choices = list.length ? list : (typeof FALLBACK_MODEL_CHOICES !== "undefined" ? FALLBACK_MODEL_CHOICES[p] : null) || [];
      const chosen = choices.find((c) => c.value === set.model), all = row?.efforts;
      const isOrch = p === "antigravity" && typeof isAgyOrchestrator === "function" && isAgyOrchestrator(set.model);
      const efforts = isOrch ? [] : chosen && choices.some((c) => c.efforts?.length) ? chosen.efforts || [] : all?.length ? all : Object.keys(EFFORT_NAMES);
      const items = {
        model: choices.map((c) => [c.value, c.label]),
        effort: efforts.map((e) => [e, typeof effortName === "function" ? effortName(p, e) : EFFORT_NAMES[e] || e]),
        ultracode: [["on", "On"], ["off", "Off"]],
        permission: typeof permissionItems === "function" ? permissionItems(p) : [],
        place: placeOptions(p),
        account: typeof usageOn === "function" && usageOn() ? signInChoices(p) : [["", "This computer’s sign-in"], ...(state.accounts || []).filter((a) => a.provider === p).map((a) => [a.name, a.name])],
      };
      const now = JSON.stringify([p, set, items, isOrch]);
      if (now === sig) return;
      sig = now;
      for (const [k, box] of Object.entries(boxes)) {
        if (k === "effort" && isOrch) {
          fillSelect(box, [[LAST, "Configured in New task"]]);
          box.value = LAST; box.disabled = true;
          if (typeof AGY_ORCH_EFFORT_TIP === "string") box.title = AGY_ORCH_EFFORT_TIP;
          continue;
        }
        box.disabled = false;
        if (k === "effort") box.title = effortTip;
        const has = k in set, known = !has || items[k].some(([v]) => v === set[k]);
        fillSelect(box, [[LAST, "Last used"], ...items[k], ...(known ? [] : [[set[k], set[k]]])]);
        box.value = has ? set[k] : LAST;
      }
    };
    for (const [k, box] of Object.entries(boxes)) box.addEventListener("change", () => {
      const v = box.value === LAST ? undefined : box.value;
      opts.onSet?.(provider.value, k, v); sync(); opts.onChange?.(k, v ?? "");
    });
    provider.addEventListener("change", () => { send("modelsWanted", { provider: provider.value }); opts.onProviderChange?.(provider.value); sync(); });
    const handle = { sync };
    liveSet?.add(handle);
    const dispose = () => { if (!disposed) { disposed = true; liveSet?.delete(handle); } };
    opts.dialog?.addEventListener("close", dispose, { once: true });
    sync();
    const fields = [field("Agent", provider), field("Model", boxes.model), field("Effort", boxes.effort), ultracodeField, field("Permissions", boxes.permission), field("Opens in", boxes.place), accountField];
    return { provider, ...boxes, modelPick: boxes.model, modelLine: null, modelList: null, permissionNote: null, accountRoom: null, accountNote: null, accountField,
      menu: handle, allowed: null, fields, sync, dispose, inCodexPanel: () => false,
      values: () => Object.fromEntries([["provider", provider.value], ...Object.entries(boxes).map(([k, b]) => [k, b.value === LAST ? "" : b.value])]) };
  }

  const inc = { model: true, effort: true, permission: true, place: true, account: true, ...(opts.include || {}) };
  const provider = choose(inc.account ? "Agent and account" : "Agent", providers, opts.providerTip || "Choose which AI agent and signed-in account run this task.");
  const initProvider = init.provider && providers.some(([v]) => v === init.provider) ? init.provider : (providers[0]?.[0] ?? "");
  const initAccount = initProvider && inc.account && typeof init.account === "string" ? init.account : "";
  const providerOf = () => parseSignInValue(provider.value).provider;
  const accountOf = () => (inc.account ? parseSignInValue(provider.value).account : "");
  const setChoice = (p, a = "") => {
    const cleanP = p && providers.some(([v]) => v === p) ? p : (providers.some(([v]) => v === "") ? "" : (providers[0]?.[0] ?? ""));
    const want = inc.account ? signInValue(cleanP, cleanP ? a : "") : cleanP;
    if ([...provider.options].some((o) => o.value === want)) provider.value = want;
    else if ([...provider.options].some((o) => o.value === cleanP)) provider.value = cleanP;
    else provider.value = provider.options[0]?.value ?? "";
  };
  const [accountRoom, accountNote] = inc.account && opts.accountHints !== false && typeof signInHintEls === "function" ? signInHintEls() : [null, null];
  const agentField = field(opts.providerLabel ?? "Agent", provider, accountRoom, accountNote);
  const fillProviderChoices = (keepP = initProvider, keepA = initAccount) => {
    if (!inc.account) return;
    if (typeof fillAgentSignInSelect === "function") {
      fillAgentSignInSelect(provider, providers, { keepProvider: keepP || keep.provider || "", keepAccount: keepA || keep.account || "" });
    } else {
      const nodes = [];
      for (const [p, label] of providers) {
        if (!p) { nodes.push(el("option", { value: "", textContent: label })); continue; }
        const extras = (state.accounts || []).filter((a) => a.provider === p).map((a) => [signInValue(p, a.name), `${label} · ${a.name}`]);
        const items = [[p, `${label} · This computer’s sign-in`], ...extras];
        if (keepA && p === keepP && !items.some(([v]) => v === signInValue(p, keepA))) items.push([signInValue(p, keepA), `${label} · ${keepA}`]);
        nodes.push(el("optgroup", { label }, optList(items)));
      }
      provider.replaceChildren(...nodes);
    }
  };
  fillProviderChoices(initProvider, initAccount);
  setChoice(initProvider, initAccount);
  const model = inc.model ? el("input", { type: "text", cls: "cmp-model", placeholder: opts.modelPlaceholder || "Model ID", ariaLabel: "Model", title: opts.modelTip || "Type a model ID the agent understands.", value: init.model || "", attr: opts.datalistId ? { list: opts.datalistId } : undefined }) : null;
  const modelList = opts.datalistId ? el("datalist", { id: opts.datalistId }) : null;
  const effort = inc.effort ? choose("Effort", [...(opts.unset?.effort ? [["", ""]] : []), ...Object.entries(EFFORT_NAMES)], opts.effortTip || "How hard the model thinks before answering.") : null;
  if (effort && init.effort && typeof setSelect === "function") setSelect(effort, init.effort);
  const permission = inc.permission ? choose("Permissions", [...(opts.unset?.permission ? [["", ""]] : []), ...(typeof ANY_PERMISSIONS !== "undefined" ? ANY_PERMISSIONS : [])], opts.permissionTip || "What the agent may do without asking, in that agent’s own words.") : null;
  if (permission && init.permission && typeof setSelect === "function") setSelect(permission, init.permission);
  const place = inc.place ? choose("Opens in", [["terminal", "VS Code terminal"]], PLACE_TIP) : null;
  const menu = model && effort && typeof modelMenu === "function" ? modelMenu(providerOf, model, effort, keep.effort || "", { keepFor: keep.provider || "", shown: opts.shown, ownDefault: opts.ownDefault, unset: opts.unset }) : null;
  const allowed = permission && typeof permissionMenu === "function" ? permissionMenu(providerOf, () => (place ? place.value : "terminal"), permission, { keep: keep.permission || "", keepFor: keep.provider || "", unset: !!opts.unset?.permission }) : null;
  if (menu) liveSet?.add(menu);
  if (allowed) liveSet?.add(allowed);

  const inCodexPanel = () => !!place && providerOf() === "codex" && place.value === "panel" && typeof codexPanels === "function" && codexPanels();
  const hideInCodex = opts.hideAccountInCodexPanel !== false;
  let codexClearedNote = "";
  const syncPlaceVis = () => {
    if (inc.account && hideInCodex && inCodexPanel()) {
      const prev = accountOf();
      if (prev) {
        codexClearedNote = `Codex’s panel uses this window’s sign-in; cleared account “${prev}”.`;
        setChoice("codex", "");
      }
    } else if (!inCodexPanel()) {
      codexClearedNote = "";
    }
  };
  const fillPlaces = () => {
    if (!place) return;
    const p = providerOf(), was = place.value || init.place || "terminal";
    fillSelect(place, placeOptions(p, keep.place === "panel" && p === keep.provider));
    place.value = [...place.options].some((o) => o.value === was) ? was : "terminal";
  };
  const fillAccounts = (refill = true) => {
    const p = providerOf(), a = accountOf();
    if (inc.account && refill) {
      fillProviderChoices(p, a);
      setChoice(p, a);
    }
    const curP = providerOf(), curA = accountOf();
    if (curP) agentField.dataset.provider = curP; else delete agentField.dataset.provider;
    if (inc.account && accountRoom && accountNote && typeof paintSignInHints === "function") paintSignInHints(curP, curA, accountRoom, accountNote, codexClearedNote);
  };
  // A task with no agent has no model, effort or permission to set.
  let agentOnly = [];
  const showAgentOnly = () => { for (const f of agentOnly) f.hidden = !providerOf(); };
  const sync = () => { menu?.sync(); allowed?.sync(); fillPlaces(); syncPlaceVis(); fillAccounts(true); showAgentOnly(); };
  const agentPicked = (own = {}) => {
    const p = providerOf(), chosenAccount = own.account != null ? own.account : accountOf();
    menu?.agentPicked(own);
    if (permission && typeof setSelect === "function") setSelect(permission, own.permission);
    fillAccounts(true);
    if (inc.account) setChoice(p, chosenAccount);
    fillPlaces();
    if (place && own.place && [...place.options].some((o) => o.value === own.place)) place.value = own.place;
    if (hideInCodex && p === "codex" && accountOf() && place?.value === "panel") place.value = "terminal";
    syncPlaceVis(); fillAccounts(false); allowed?.agentPicked(); showAgentOnly();
  };
  if (init.place && place) { fillPlaces(); if ([...place.options].some((o) => o.value === init.place)) place.value = init.place; }
  sync();
  if (opts.autoWire !== false) {
    let lastP = providerOf();
    provider.addEventListener("change", () => {
      const p = providerOf(), a = accountOf();
      if (p !== lastP) {
        lastP = p;
        if (opts.onProviderChange) opts.onProviderChange(p);
        else agentPicked({ account: a });
      } else {
        if (hideInCodex && p === "codex" && a && place?.value === "panel") { place.value = "terminal"; allowed?.sync(); }
        fillAccounts(false);
      }
      opts.onChange?.("provider", p);
      if (inc.account) opts.onChange?.("account", accountOf());
    });
    place?.addEventListener("change", () => { syncPlaceVis(); fillAccounts(false); allowed?.sync(); opts.onChange?.("place", place.value); });
    model?.addEventListener("input", () => opts.onChange?.("model", model.value));
    effort?.addEventListener("change", () => opts.onChange?.("effort", effort.value));
    permission?.addEventListener("change", () => opts.onChange?.("permission", permission.value));
  }
  const dispose = () => { if (disposed) return; disposed = true; if (menu) liveSet?.delete(menu); if (allowed) liveSet?.delete(allowed); };
  opts.dialog?.addEventListener("close", dispose, { once: true });
  const modelField = model ? field("Model", menu?.pick, model, modelList) : null;
  const effortField = effort ? field("Effort", effort) : null;
  const permissionField = permission ? field("Permissions", permission, allowed?.note) : null;
  const placeField = place ? field("Opens in", place) : null;
  agentOnly = [modelField, effortField, permissionField].filter(Boolean); showAgentOnly();
  const fields = [agentField, modelField, effortField, permissionField, placeField].filter(Boolean);
  return {
    provider, providerOf, accountOf, setChoice, agentField, modelField, effortField, permissionField, placeField,
    model, modelPick: menu?.pick || null, modelLine: menu?.line || null, modelList,
    effort, permission, permissionNote: allowed?.note || null, place, account: null, accountRoom, accountNote, accountField: agentField,
    menu, allowed, fields, sync, agentPicked, fillPlaces, fillAccounts, inCodexPanel, dispose,
    values: () => {
      const p = providerOf(), a = accountOf();
      return {
        provider: p, model: p && model ? model.value.trim() : "", effort: p && effort && !effort.disabled ? effort.value : "",
        permission: p && permission ? permission.value : "", place: place ? place.value : "",
        account: inc.account && p && !(hideInCodex && inCodexPanel()) ? a : "",
      };
    },
    setValues: (v = {}) => {
      const p = v.provider != null ? v.provider : providerOf(), a = v.account != null ? v.account : accountOf();
      fillProviderChoices(p, a); setChoice(p, a);
      if (model && v.model != null) model.value = v.model;
      if (effort && v.effort != null && typeof setSelect === "function") setSelect(effort, v.effort);
      if (permission && v.permission != null && typeof setSelect === "function") setSelect(permission, v.permission);
      fillPlaces(); if (place && v.place != null && [...place.options].some((o) => o.value === v.place)) place.value = v.place;
      sync();
    },
  };
}

function colorPairInput({ id, label, value = "", placeholder = "Default", maxLength = 9, title = label, onInput, onChange } = {}) {
  const input = el("input", { id, type: "text", maxLength, spellcheck: false, placeholder, value, title });
  const swatch = el("input", { type: "color", ariaLabel: label, title, value: (value || "").slice(0, 7) || "#000000" });
  if (onInput) input.oninput = onInput;
  if (onChange) input.onchange = onChange;
  swatch.oninput = () => { input.value = swatch.value + (input.value.slice(7) || ""); onInput?.(); };
  if (onChange) swatch.onchange = () => { input.value = swatch.value + (input.value.slice(7) || ""); onChange(); };
  return { input, swatch, el: el("span", { cls: "theme-color" }, swatch, input) };
}

globalThis.EntomaticaUi = {
  ICON_MARKUP, ICONS, ICON_NS, icon, STATUS_ORDER, STATUS_INFO, STATUS_TIPS, statusIcon, statusPill, runningWhyOf, runningWhyWords, computeRunningWhy, columnOf, isEffectivelyRunning, turnEnded,
  AGENT_PROVIDERS, PROVIDER_NAMES, signInValue, parseSignInValue, providerLabel, providerKey, sessionShort, EFFORT_NAMES, modelName, agentModel, agentLegend, agentTag,
  chipEl, keepChip, capChips, titledChips, countBadge, uiScale, shortAge, ageText, ageSpan, paintAges,
  dress, iconButton, actionRow, stopInRow, leadButton, newTaskBtn, emptyState, groupHead, filterChips, syncFilterChips,
  summaryRoot, summaryTitle, liveAgo, paintLive, statusLineEl, saidRepeats, saidEl, summaryLine,
  TREE_TONE_COUNT, TREE_MAX_DEPTH, treeGutter, treeOrigin, applyTreeAttrs,
  summaryTile, summaryRow, summaryCells, withToggle, syncEmptyArchive, syncDoneToggle,
  dialogBox, tabBar, chipList, dataTable, syncSummaryList, createAgentFields, colorPairInput,
};
if (typeof EntomaticaCore === "object" && EntomaticaCore) {
  Object.assign(EntomaticaCore, { icon, iconButton, dialogBox, tabBar, chipList, dataTable, syncSummaryList, createAgentFields, colorPairInput, signInValue, parseSignInValue });
}
