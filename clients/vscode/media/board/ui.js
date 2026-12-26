// Entomatica board page, shared pieces: icons, status words, agent tags, ages, chips and the three
// summaries of a task (tile, row and table cells).
//
// Adapted from Robert's own Entomatical board (r-spring/entomatical, the reference snapshot in this
// repository, imported from development/entomatica at 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee,
// GNU GPL version 3 by its LICENSE file):
//   media/board/ui.js
// Changed: the icons, status table, summaries, tree gutter, filter chips and group heads are kept as
// they were. Goals, usage meters, the appearance setter (now theme.js), archived runs and the
// "native sub-agent" rows are taken out, and a task with no agent is tagged as a terminal. An empty
// board says "No tasks yet".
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
const ICON_NS = "http://www.w3.org/2000/svg";
const ICON_TEMPLATES = Object.create(null);
function icon(name) {
  let tpl = ICON_TEMPLATES[name];
  if (!tpl) {
    tpl = document.createElementNS(ICON_NS, "svg");
    attrs(tpl, { class: name === "spin" ? "ic spin" : "ic", viewBox: "0 0 16 16", "aria-hidden": "true" });
    for (const [tag, attributes] of ICONS[name] || []) tpl.append(attrs(document.createElementNS(ICON_NS, tag), attributes));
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
const statusIcon = (key) => el("span", { className: `sti ${STATUS_INFO[key].cls}` }, icon(STATUS_INFO[key].icon));
const statusPill = (key) => el("span", { className: `pill ${STATUS_INFO[key].cls}`, title: STATUS_TIPS[key] || STATUS_INFO[key].word }, icon(STATUS_INFO[key].icon), STATUS_INFO[key].word);
const columnOf = (t) => t.status;
const turnEnded = (t) => columnOf(t) === "review" || columnOf(t) === "needs-input";

const AGENT_PROVIDERS = [["claude", "Claude"], ["codex", "Codex"], ["grok", "Grok"], ["antigravity", "Antigravity"]];
const PROVIDER_NAMES = Object.fromEntries(AGENT_PROVIDERS);
const providerLabel = (t) => PROVIDER_NAMES[t.provider] || "Terminal";
// A task with no agent runs whatever program the person picks. It takes no provider's colour.
const providerKey = (t) => (PROVIDER_NAMES[t.provider] ? t.provider : "none");
const sessionShort = (t) => (t.sessionId || "").replace(/[^a-z0-9]/gi, "").slice(-6).toUpperCase();
const EFFORT_NAMES = { low: "Low", medium: "Medium", high: "High", xhigh: "ExtraHigh", max: "Max" };
// A task's model by the name its provider's program listed for it (opus: "Opus 5.5"), as the
// original app's card named it, else as it was typed. `modelsRev` counts the lists received, so a
// summary drawn before them is drawn again (shell.js, summarySig).
let modelsRev = 0;
function modelName(t) {
  const list = t.model && state.models && PROVIDER_NAMES[t.provider] ? state.models[t.provider] : null;
  const c = list && Array.isArray(list.choices) ? list.choices.find((x) => x && (x.value === t.model || x.id === t.model)) : null;
  return c && typeof c.label === "string" && c.label.trim() ? c.label.trim() : t.model;
}
const agentModel = (t) => [modelName(t), t.effort && effortName(t.provider, t.effort), t.ultracode === "on" && "Ultracode"].filter(Boolean).join(" - ");
function agentLegend() {
  return el("span", { className: "agent-key", title: "Agent colors", ariaLabel: "Agent colors: Claude, Codex, Grok, Antigravity" },
    ...AGENT_PROVIDERS.map(([provider, name]) => el("span", { className: "ak-item", data: { provider } },
      el("span", { className: "ak-dot" }), el("span", { className: "ak-name", textContent: name }))));
}
function agentTag(t, how) {
  const provider = providerLabel(t), key = providerKey(t);
  const badge = el("span", { className: "pb", title: provider, textContent: provider[0] });
  if (how === "mini") return el("span", { className: "agent-tag", data: { provider: key } }, badge, el("span", { className: "vh", textContent: provider }));
  const model = agentModel(t), rest = (how === "full" ? [t.account] : []).filter(Boolean);
  const label = el("span", { title: [provider, model, ...rest].filter(Boolean).join(" · ") }, el("span", { className: "provider-name", textContent: provider }),
    ...(model ? [" · ", el("span", { className: "provider-model", textContent: model })] : []), ...(rest.length ? [` · ${rest.join(" · ")}`] : []));
  return el("span", { className: "agent-tag", data: { provider: key } }, badge, label);
}

function chipEl(textOrProps, kind, title) {
  const props = typeof textOrProps === "string" ? { textContent: textOrProps } : { ...textOrProps };
  const chip = el("span", { ...props, className: kind ? `chip ${kind}` : "chip" });
  chip.title = title || props.title || chip.textContent;
  if (chip.textContent === "Bypass") { chip.classList.add("bypass"); chip.prepend(icon("shield")); }
  return chip;
}
// At most so many marks, but always those that must be seen: Bypass, a usage limit, a Finish that
// stopped, and who opened it.
const keepChip = (chip) => { if (chip) chip.dataset.keep = "1"; return chip; };
function capChips(chips, most) {
  let room = most - chips.filter((c) => c.dataset.keep).length;
  return chips.filter((c) => c.dataset.keep || room-- > 0);
}
const titledChips = (chips) => chips.map((c) => { if (!c.title) c.title = c.textContent; return c; });
const countBadge = (n) => el("span", { className: "count", textContent: String(n) });
function uiScale() {
  const s = parseFloat(document.body.style.getPropertyValue("--ui-scale"));
  return Number.isFinite(s) && s > 0 ? s : 1;
}

function shortAge(at) {
  const m = Math.round((Date.now() - parseTs(at)) / 60000);
  if (!Number.isFinite(m)) return "";
  return m < 1 ? "now" : m < 60 ? `${m} min` : m < 1440 ? `${Math.round(m / 60)} h` : `${Math.round(m / 1440)} d`;
}
function ageText(at, form) {
  if (form === "live") return "Active now";
  const age = shortAge(at);
  // How long a session has waited for an answer, and how long work has waited for review.
  if (form === "wait" && age) return age === "now" ? "Waiting for you since just now" : `Waiting for you for ${age}`;
  if (form === "review" && age) return age === "now" ? "In review since just now" : `In review for ${age}`;
  // A running session that has reported nothing for a while (card.js, quietSince).
  if (form === "quiet") return age && age !== "now" ? `Quiet ${age}` : "Quiet";
  return (form === "short" || !age) ? age : age === "now" ? "Updated just now" : `Updated ${age} ago`;
}
const ageSpan = (at, form) => el("span", { className: "age", textContent: ageText(Number(at), form), title: at ? stamp(Number(at)) : "", data: { age: String(at || ""), ageForm: form } });
const paintAges = (root) => { for (const span of root.querySelectorAll("[data-age]")) setText(span, ageText(Number(span.dataset.age), span.dataset.ageForm)); };

function dress(b, kind, iconName) {
  b.classList.add("b", kind);
  if (iconName) b.prepend(icon(iconName));
  return b;
}
const iconButton = (label, iconName, onclick) => el("button", { type: "button", className: "b b-ghost b-ico", ariaLabel: label, title: label, onclick }, icon(iconName));
const actionRow = (main, rest, stop, more) => el("div", { className: "acts" }, ...main, ...rest, el("span", { className: "sp" }), el("span", { className: "acts-end" }, stop, more));
// Where a row of buttons has Stop. In Review it comes right after Finish, so that a card there reads
// Peek, Open panel, Resume, Finish, Stop, all in one row (Robert, 2026-12-25). Elsewhere it is at the
// row's end, away from the others.
const stopInRow = (t) => columnOf(t) === "review";
// The one button a table row or a folded subtask has room for: the highlighted one.
const leadButton = (main) => main.find((b) => b.classList.contains("b-pri")) || main[0];

function newTaskBtn(kind = "b-pri") {
  const b = dress(button("New task", () => openComposer(), "Open the New task form to create and start (or queue) a task (shortcut: N)."), kind);
  b.classList.add("task-btn");
  b.dataset.focusKey = "new";
  return b;
}
function emptyState() {
  const legacyBtn = state.entomaticalTasks > 0
    ? button(`Import from Entomatical (${state.entomaticalTasks} cards)…`, () => send("importEntomatical"), "Convert open and done Entomatical cards with their history into this board. Leaves .entomatical/ untouched.", "b-sec")
    : null;
  return el("div", { className: "empty" }, el("h3", { textContent: "No cards yet" }),
    el("p", { textContent: "Create a task to start it right away, or click Queue task to hold it for later." }),
    el("div", { className: "acts" }, newTaskBtn(), legacyBtn));
}
function groupHead(key, count, onToggle, open) {
  const { word, cls } = STATUS_INFO[key], parts = [statusIcon(key), word, countBadge(count)];
  if (!onToggle) return el("h3", { className: `grp ${cls}` }, ...parts);
  return el("h3", { className: `grp ${cls}` },
    el("button", { type: "button", className: "grp-btn", title: `Expand or collapse the ${word} section.`, onclick: onToggle, data: { focusKey: `grp:${key}` }, attr: { "aria-expanded": String(!!open) } }, ...parts, icon(open ? "down" : "right")));
}

function filterChips(model, filter, onPick) {
  const chip = (key, label, n) => el("button", {
    type: "button", className: `${key === filter ? "fc on" : "fc"}${key === "all" ? "" : ` ${STATUS_INFO[key].cls}`}`,
    title: key === "all" ? STATUS_TIPS.all : `Show only ${label} cards. ${STATUS_TIPS[key] || ""}`.trim(),
    data: { focusKey: `filter:${key}`, filter: key }, attr: { "aria-pressed": String(key === filter) },
    onclick: () => onPick(key),
  }, key === "all" ? null : el("span", { className: "fc-dot", attr: { "aria-hidden": "true" } }), label, el("b", { textContent: String(n) }));
  return el("div", { className: "fchips", ariaLabel: "Filter by status", attr: { role: "group" } },
    chip("all", "All", model.counts.all), ...STATUS_ORDER.map((key) => chip(key, STATUS_INFO[key].word, model.counts[key])));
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
  return el(tag, {
    className: `${className} ${STATUS_INFO[m.status].cls}${on ? " on" : ""}`,
    data: { id: m.id, status: m.status, provider: providerKey(m.t) },
    attr: on ? { "aria-current": "true" } : undefined,
  }, ...kids);
}
const summaryTitle = (m) => el("button", { type: "button", className: "tt", textContent: m.title, title: m.title, data: { open: "", focusKey: `tt:${m.id}` } });
// How long ago a live line was said, by the second, as the original app's live line counted
// (media/board/card.js, its data-live-line spans ticked each second;
// r-spring/entomatical development/entomatica at 1a7e7f0, GNU GPL v3). board.js ticks them.
// Changed: the count comes before the words, so a long line never cuts it off.
function liveAgo(at) {
  const s = Math.max(0, Math.floor((Date.now() - at) / 1000));
  if (s < 60) return `${s} s`;
  if (s < 3600) return `${Math.floor(s / 60)} min ${s % 60} s`;
  return `${Math.floor(s / 3600)} h ${Math.floor((s % 3600) / 60)} min`;
}
// A task kept in Running by work its turn left running (0.18.0) repaints its figures here too (card.js).
const paintLive = (root) => { for (const span of root.querySelectorAll("[data-live-at]")) setText(span, liveAgo(Number(span.dataset.liveAt))); paintBackground(root); };
function statusLineEl(line, _progress, { inRow = false, status = "" } = {}) {
  const { text, kind, title, at, bg } = line;
  const mark = kind === "err" || (kind === "warn" && !(inRow && status === "needs-input")) ? icon("alert") : kind === "live" && !inRow ? statusIcon("running") : null;
  const ago = kind === "live" && at > 0 ? el("span", { className: "ln-ago", textContent: liveAgo(at), title: "Since it said this", data: { liveAt: String(at) } }) : null;
  // The figures after the words: "cmd 4m12s · output 3s ago · 2/3 subagents", repainted each second.
  const figures = bg?.background ? backgroundFigures(bg.background) : "";
  const hb = bg?.background ? el("span", { className: "ln-bg", textContent: figures ? `· ${figures}` : "", data: backgroundData(bg, "figures") }) : null;
  return el("p", { className: `ln ${kind}${hb ? " held-bg" : ""}`, ...(title ? { title } : {}) }, mark, ago, el("span", { textContent: text }), hb);
}
// The whole of what the session last said, on a card that waits for the person. Its status line is
// left out when it is only the start of the same words.
const saidRepeats = (t, line) => !!t.said && ["plain", "warn"].includes(line.kind) && t.said.startsWith(line.text);
const saidEl = (t, cls = "said") => (t.said ? el("p", { className: cls, textContent: t.said }) : null);
const summaryLine = (m, inRow) => (saidRepeats(m.t, m.line) ? null : statusLineEl(m.line, null, { inRow, status: m.status }));

const TREE_TONE_COUNT = 6, TREE_MAX_DEPTH = 4;
function treeGutter(tree) {
  if (!tree || tree.depth <= 0) return null;
  const vis = Math.min(tree.depth, TREE_MAX_DEPTH), parts = [];
  for (let lvl = 0; lvl < vis - 1; lvl++) {
    if (tree.guides[lvl]) parts.push(el("i", { className: "tg-v", attr: { style: `--lvl:${lvl}` } }));
  }
  if (!tree.isLast) parts.push(el("i", { className: "tg-v", attr: { style: `--lvl:${vis - 1}` } }));
  parts.push(el("i", { className: "tg-b", attr: { style: `--lvl:${vis - 1}` } }));
  return el("span", { className: "tree-g", attr: { "aria-hidden": "true" } }, ...parts);
}
function treeOrigin(tree, always = false) {
  if (!tree?.parentId || (!always && !tree.detached)) return null;
  const chain = tree.ancestors?.length ? tree.ancestors : [{ id: tree.parentId, title: tree.parentTitle || tree.parentId }];
  const shown = chain.length > 2 ? [chain[0], { id: "", title: "…" }, chain[chain.length - 1]] : chain;
  const label = shown.map((a) => a.title).join(" › "), fullPath = chain.map((a) => a.title).join(" › ");
  return el("button", {
    type: "button", className: "tree-of", title: `Open parent: ${fullPath}`, ariaLabel: `Open parent: ${fullPath}`,
    onclick: (e) => { e.stopPropagation(); openCard(tree.parentId); },
  }, icon("branch"), el("span", { className: "tree-of-name", textContent: label }));
}
function treeRootBadge(tree) {
  if (!tree || !tree.totalKids) return null;
  const n = tree.totalKids, text = n === 1 ? "1 subtask" : `${n} subtasks`;
  return el("span", { className: "tree-tag", title: tree.kidSummary ? `Subtasks in this tree: ${tree.kidSummary}` : text },
    icon("branch"), el("span", { textContent: text }));
}
function applyTreeAttrs(node, tree) {
  if (!tree) return node;
  if (tree.rootId) {
    node.dataset.treeRoot = tree.rootId;
    if (tree.tone >= 0) node.dataset.treeTone = String(tree.tone);
  }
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
  const tile = summaryRoot("article", "tile", m,
    treeGutter(tree), treeOrigin(tree),
    el("div", { className: "t-h" }, el("h3", {}, summaryTitle(m)), ageSpan(m.age, "short")),
    summaryLine(m, false), saidEl(m.t), BoardAgents.strip(m.t),
    // A delivery to the project folder that was refused says so on the tile (card.js).
    deliveryWarning(m.t),
    el("div", { className: "t-m" }, treeRootBadge(tree), agentTag(m.t, "short"), ...titledChips(m.chips)),
    actionRow(eaCardButtons(m), [], stopInRow(m.t) ? null : m.stop, m.more));
  return applyTreeAttrs(tile, tree);
}
function summaryRow(m, { narrow = false, kid = false, tree = null } = {}) {
  const isKid = kid || (tree?.depth > 0);
  const row = summaryRoot("li", isKid ? "srow kid" : "srow", m,
    treeGutter(tree), statusIcon(m.status), el("span", { className: "vh", textContent: STATUS_INFO[m.status].word }),
    el("div", { className: "row-m" }, treeOrigin(tree),
      el("div", { className: "row-t" }, summaryTitle(m), ageSpan(m.age, "short"), eaPeekButton(m, true)),
      el("div", { className: "row-s" }, summaryLine(m, true), ...(m.notes || []), treeRootBadge(tree), isKid ? null : agentTag(m.t, narrow ? "mini" : "short")),
      saidEl(m.t),
      BoardAgents.strip(m.t)),
    m.stop);
  return applyTreeAttrs(row, tree);
}
function summaryCells(m, { kid = false, tree = null } = {}) {
  const isKid = kid || (tree?.depth > 0);
  const tr = summaryRoot("tr", isKid ? "r kid" : "r", m,
    el("td", { className: "c-st" }, statusPill(m.status)),
    el("td", { className: "c-task" }, treeGutter(tree), treeOrigin(tree), el("div", {}, summaryTitle(m), eaPeekButton(m, true), treeRootBadge(tree), ...(isKid ? [] : titledChips(capChips(m.chips, 2)))), BoardAgents.strip(m.t)),
    el("td", { className: "c-agent" }, isKid ? null : agentTag(m.t, "short")),
    el("td", { className: "c-now" }, summaryLine(m, true)),
    el("td", { className: "c-age" }, ageSpan(m.age, "short")),
    el("td", { className: "c-act" }, isKid ? m.stop : actionRow([leadButton(m.main)], [], m.stop, m.more)));
  return applyTreeAttrs(tr, tree);
}

function withToggle(node, set, id) {
  node.open = set.has(id);
  node.ontoggle = () => set[node.open ? "add" : "delete"](id);
  return node;
}
// This project keeps no archive of finished runs yet, so the looks' places for one stay empty.
const renderArchivedSig = "";
const cachedArchivedRuns = () => null;
const archivedRuns = () => null;
// Subtasks are drawn under their parent in a lane, never folded into it.
const foldedKids = () => [];
function syncEmptyArchive(slots, model, prefix = []) {
  if (!model.empty || model.setup) { syncChildren(slots.body, prefix); return; }
  const emptyEl = slots.emptyEl || (slots.emptyEl = emptyState());
  syncChildren(slots.body, [...prefix, emptyEl]);
}
function syncDoneToggle(rec, open, btnProp, openProp, chevProp) {
  if (rec[openProp] === open) return;
  rec[openProp] = open;
  rec[btnProp].setAttribute("aria-expanded", String(open));
  const next = icon(open ? "down" : "right");
  rec[chevProp].replaceWith(next);
  rec[chevProp] = next;
}
