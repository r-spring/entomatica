// Entomatica board page, shell: what this view remembers, the board model the looks draw from,
// layers, search and filters, the notice, the provider strip and the keepers of scroll and focus.
//
// Adapted from Robert's own Entomatical board (the reference snapshot in this repository, imported
// from r-spring/entomatical's development/entomatica at 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee, GNU GPL version 3 by its LICENSE file):
//   media/board/shell.js   (ui state, model, tree layout, reconcilers, layers, search)
//   media/board/accounts.js (the provider strip's markup, the provider under an
//                                                  account's name, and its settings gear)
// Changed: the model is built from the standalone command's lanes, so a task's column is the one the
// command gave it. Dragged sizes, the setup chooser and the typing and terminal-focus guards are not
// here; a frozen review round is kept in this view's page state, not as a board pref. The order you set in a lane is kept as a board pref (order.js, arrange.js),
// and a newer sidebar installed beside this one is said in a line of its own (newerBar). Snoozing a
// Review task is written again, smaller: see takeSnoozes. The strip
// counts sessions by provider and shows the board's slots. With a 0.6.0 command each provider's pill
// also carries the meters of its sign-in with the most room, and Accounts lists every sign-in with
// what its program said (accounts.js); with an older one Accounts lists the names the command keeps.
// A click on a provider's pill opens Accounts on that provider, with the tasks running on each
// sign-in; it does not filter the board. What is open in front of the cards is one list (openLayers):
// Escape and a click elsewhere on the board (click-away.js) both close the topmost. A redraw moves
// the focus only while the board has the keyboard (keepFocus).
const LOOK_NAMES = ["control", "lanes", "inbox", "focus", "table"];
let NARROW_BELOW = 720, lookOverride = null, modeOverride = null;
const LOOK_IMPLS = {};
const boardUi = {
  sel: null, compose: false, accounts: false, accountsProvider: "", tab: "", filter: "all", query: "", idx: 0, doneOpen: false, dismissed: "",
  pinned: [], folded: [], provider: "", account: "", stateFilter: "", filtersOpen: false, reviewRound: null, snoozed: [], notifOpen: false,
  snoozes: {},
  // The board's own choices, kept by the command as prefs as pins are (board.js, takePrefs): the order
  // you set in each lane (order.js), how much a card in Lanes shows, and which parts an open card shows.
  order: {}, cardSize: "", cardParts: {},
};
const BOARD_KEPT = new Set(["pinned", "snoozed", "snoozes", "order", "cardSize", "cardParts"]);
for (const [key, value] of Object.entries(savedDrafts.boardUi || {})) {
  if (!(key in boardUi) || BOARD_KEPT.has(key)) continue;
  if (key === "sel") { if (typeof value === "string") boardUi.sel = value; }
  // A frozen review round is this view's own, kept while the editor keeps the page's state.
  else if (key === "reviewRound") { if (value && Array.isArray(value.ids)) boardUi.reviewRound = { ids: value.ids.filter((x) => typeof x === "string") }; }
  else if (key === "folded") { if (Array.isArray(value)) boardUi.folded = value.filter((x) => typeof x === "string"); }
  else if (typeof value === typeof boardUi[key]) boardUi[key] = value;
}
boardUi.accounts = false; boardUi.filtersOpen = false;
let lastMode = "wide", lastWidth = 0, composerOpener = null, scrollDirty = false, mounted = null, drawnKey = "", lastSyncedHostState = null;
let renderTasksById = new Map(), renderLiveSet = new Set(), renderOwnSet = new Set(), renderClosingSet = new Set();
const isShown = (node) => node.getClientRects().length > 0;
const firstShown = (selector) => [...document.querySelectorAll(selector)].find(isShown);
const liveAnnouncer = el("div", { className: "vh", role: "status", attr: { "aria-live": "polite", "aria-atomic": "true" } });
document.body.append(liveAnnouncer);
function announce(text) { if (!text) return; liveAnnouncer.textContent = ""; queueMicrotask(() => { liveAnnouncer.textContent = text; }); }

// Pins belong to the board, so every client of it shows the same ones.
const isPinned = (id) => boardUi.pinned.includes(id);
function togglePin(id) {
  const t = renderTasksById.get(id), was = isPinned(id);
  boardUi.pinned = was ? boardUi.pinned.filter((x) => x !== id) : [id, ...boardUi.pinned];
  if (t) announce(was ? `Unpinned ${t.title}` : `Pinned ${t.title}`);
  saveBoardPref("pins", boardUi.pinned.map(Number));
  render();
}
// A Review task can be snoozed (the idea of F228 in the original app's list; written here for this
// board). Snoozes belong to the board, as pins do, under ui.snooze: task id -> { until, updated },
// both in milliseconds. A snoozed task leaves the Review list until its time passes or the task
// changes. Its state on the board, its session and its work are left alone.
function takeSnoozes(value) {
  const out = {};
  for (const [id, s] of Object.entries(value && typeof value === "object" && !Array.isArray(value) ? value : {})) {
    if (/^\d+$/.test(id) && s && Number.isFinite(s.until) && Number.isFinite(s.updated)) out[id] = { until: s.until, updated: s.updated };
  }
  return out;
}
const snoozeOf = (t) => { const s = boardUi.snoozes[t.id]; return s && columnOf(t) === "review" && s.until > Date.now() && s.updated === t.updatedAt ? s : null; };
const isSnoozed = (t) => !!snoozeOf(t);
// Those still in effect, with `change` applied, are kept. The rest are let go.
function keepSnoozes(change) {
  const next = {};
  for (const [id, s] of Object.entries(boardUi.snoozes)) { const t = renderTasksById.get(id); if (t && snoozeOf(t)) next[id] = s; }
  change(next);
  boardUi.snoozes = next;
  saveBoardPref("snooze", next);
  render();
}
function snoozeTask(t, until) {
  keepSnoozes((next) => { next[t.id] = { until, updated: t.updatedAt }; });
  announce(`Snoozed ${t.title} until ${stamp(until)}`);
}
function wakeTasks(ids) {
  keepSnoozes((next) => { for (const id of ids) delete next[id]; });
  announce(ids.length === 1 ? "It is back in Review" : `${ids.length} tasks are back in Review`);
}
const tomorrowMorning = () => { const d = new Date(); d.setDate(d.getDate() + 1); d.setHours(9, 0, 0, 0); return d.getTime(); };
const STALE_WAIT_MS = 60 * 60_000;
const sinceMs = (t) => parseTs(t.statusAt || t.updatedAt || t.createdAt) || 0;
function isStaleCard(t) {
  if (!t || t.status === "done") return false;
  const col = columnOf(t);
  return (col === "review" || col === "needs-input") && Date.now() - sinceMs(t) >= STALE_WAIT_MS;
}
const activeExtraFilterCount = () => (boardUi.provider ? 1 : 0) + (boardUi.account ? 1 : 0) + (boardUi.stateFilter ? 1 : 0);

function savedBoardUi() {
  const { sel, compose, tab, filter, query, idx, doneOpen, folded, provider, account, stateFilter } = boardUi;
  return { sel, compose, tab, filter, query, idx, doneOpen, folded, provider, account, stateFilter, edition: typeof eaPreferences === "function" ? eaPreferences() : savedDrafts.boardUi?.edition };
}
let boardUiSaveQueued = false;
function flushSaveBoardUi() { boardUiSaveQueued = false; vscode.setState({ ...(vscode.getState?.() || {}), boardUi: savedBoardUi() }); }
function saveBoardUi() { if (!boardUiSaveQueued) { boardUiSaveQueued = true; queueMicrotask(flushSaveBoardUi); } }
const setUi = (patch) => { Object.assign(boardUi, patch); saveBoardUi(); render(); };

function openCard(id, { toggle } = {}) {
  const t = renderTasksById.get(id);
  if (!t) return false;
  if (toggle && boardUi.sel === id) { closeCard(); return true; }
  // From one of its agents' cards back to its own (agents.js).
  BoardAgents.leave();
  eaVisit(t);
  setUi({ sel: id, compose: false, accounts: false, filtersOpen: false });
  announce(`Opened ${t.title}`);
  return true;
}
// Where the keyboard goes when a layer closes: back to what opened it. After a click elsewhere
// (`away`) it stays where that click put it, and goes back only from nowhere, without scrolling.
function focusBack(target, away) {
  if (!away) target?.focus();
  else if (!document.activeElement || document.activeElement === document.body) target?.focus({ preventScroll: true });
}
function closeCard({ away = false } = {}) {
  const id = boardUi.sel;
  setUi({ sel: null }); announce("Closed card");
  if (id) focusBack(firstShown(`[data-focus-key="tt:${cssEsc(id)}"]`), away);
}
function openComposer() {
  const active = document.activeElement;
  if (active && active !== document.body && !composerBox.contains(active)) composerOpener = active;
  setUi({ compose: true, accounts: false, filtersOpen: false, ...(currentMode() === "wide" && currentLook() !== "lanes" ? {} : { sel: null }) });
  promptBox.focus();
}
function closeComposer({ away = false } = {}) {
  // Sent or closed while you dictate into it: the recording is cancelled (card.js).
  dropDictation("prompt");
  const opener = composerOpener; composerOpener = null;
  setUi({ compose: false });
  focusBack(opener && isShown(opener) ? opener : firstShown('[data-focus-key="new"]'), away);
}
// Accounts opens on every sign-in, or on one provider's when its pill asks. A second click on the
// same pill closes it, and a closed list forgets the provider. The original app's toggleAccounts
// (media/board/shell.js, r-spring/entomatical development/entomatica at
// 1a7e7f0, GNU GPL v3). Changed: focus is left where it is, a list opened with no provider named
// starts on All, and "none" stands for the tasks with no agent.
function toggleAccounts(open = !boardUi.accounts, provider = undefined) {
  if (provider !== undefined) open = !(boardUi.accounts && boardUi.accountsProvider === provider && open !== true);
  const next = !open ? "" : provider !== undefined ? provider : boardUi.accounts ? boardUi.accountsProvider : "";
  setUi({ accounts: !!open, accountsProvider: next, ...(open ? { filtersOpen: false } : {}) });
}

const CLASSIC_LOOKS = ["control", "lanes", "inbox", "focus", "table"];
const classicMode = () => state.look?.classic !== false;
const knownLook = (name) => (LOOK_NAMES.includes(name) && LOOK_IMPLS[name] ? name : null);
const activeLook = (name) => (knownLook(name) && (!classicMode() || !LOOK_IMPLS[name].workspace) ? name : null);
const visibleLooks = () => (classicMode() ? CLASSIC_LOOKS.filter((x) => LOOK_IMPLS[x]) : LOOK_NAMES);
const sharedLook = () => activeLook(state.look?.layout) || "control";
const currentLook = () => activeLook(lookOverride) ?? sharedLook();
function currentMode() {
  if (modeOverride != null) return modeOverride;
  if (!lastWidth && boardRoot.clientWidth) { lastWidth = boardRoot.clientWidth; lastMode = lastWidth < NARROW_BELOW ? "narrow" : "wide"; }
  return lastMode;
}
const setLookOverride = (look) => { lookOverride = look; render(); };
const registerLook = (name, impl) => { LOOK_IMPLS[name] = impl; };

const cardSearchText = new WeakMap();
function matchesQuery(t, words) {
  let text = cardSearchText.get(t);
  if (text === undefined) {
    text = [t.title, "#" + t.id, sessionShort(t), t.account, agentModel(t), STATUS_INFO[columnOf(t)].word, providerLabel(t), t.line].filter(Boolean).join("\n").toLowerCase();
    cardSearchText.set(t, text);
  }
  for (const word of words) if (!text.includes(word)) return false;
  return true;
}

function treeToneOf(rootId) {
  let h = 2166136261;
  for (let i = 0; i < rootId.length; i++) { h ^= rootId.charCodeAt(i); h = Math.imul(h, 16777619); }
  return (h >>> 0) % TREE_TONE_COUNT;
}
function buildTreeIndex(tasks) {
  const byId = new Map(tasks.map((t) => [t.id, t]));
  const rootOf = new Map(), ancestorsOf = new Map(), familyCount = new Map(), descListOf = new Map();
  for (const t of tasks) {
    const chain = [], seen = new Set([t.id]);
    let cur = t, cycle = null;
    while (cur.parentId && byId.has(cur.parentId)) {
      if (seen.has(cur.parentId)) { cycle = [...seen]; break; }
      const p = byId.get(cur.parentId);
      seen.add(p.id); chain.push(p); cur = p;
    }
    const rootId = cycle ? cycle.slice().sort()[0] : cur.id;
    rootOf.set(t.id, rootId);
    const ancestors = chain.reverse().map((a) => ({ id: a.id, title: a.title }));
    ancestorsOf.set(t.id, ancestors);
    familyCount.set(rootId, (familyCount.get(rootId) || 0) + 1);
    for (const a of ancestors) {
      let list = descListOf.get(a.id);
      if (!list) descListOf.set(a.id, list = []);
      list.push(t);
    }
  }
  const index = new Map();
  for (const t of tasks) {
    const rootId = rootOf.get(t.id), inTree = (familyCount.get(rootId) || 0) > 1;
    const ancestors = ancestorsOf.get(t.id) || [], parent = ancestors.at(-1) || null, desc = descListOf.get(t.id) || [];
    const kidSummary = desc.length ? desc.slice(0, 6).map((d) => d.title).join(", ") + (desc.length > 6 ? `, +${desc.length - 6}` : "") : "";
    index.set(t.id, {
      rootId: inTree ? rootId : "", rootTitle: inTree ? (byId.get(rootId)?.title || "") : "", tone: inTree ? treeToneOf(rootId) : -1,
      parentId: parent ? parent.id : "", parentTitle: parent ? parent.title : "", ancestors, totalKids: desc.length, kidSummary,
    });
  }
  return index;
}
function localTreeLayout(cards, treeIndex) {
  const info = new Map();
  if (!cards?.length) return info;
  const stack = [], attachedChildren = new Map(), nodes = [];
  for (const t of cards) {
    while (stack.length && stack[stack.length - 1].id !== t.parentId) stack.pop();
    const parentEntry = stack.length ? stack[stack.length - 1] : null;
    const depth = parentEntry ? parentEntry.node.depth + 1 : 0;
    const g = treeIndex?.get(t.id);
    const rootId = g?.rootId || (parentEntry ? (parentEntry.node.rootId || parentEntry.id) : "");
    const node = {
      id: t.id, depth, localParentId: parentEntry ? parentEntry.id : "", isLast: true, hasLocalKids: false, guides: [],
      rootId, rootTitle: g?.rootTitle || "", tone: g ? g.tone : (rootId ? treeToneOf(rootId) : -1),
      parentId: g?.parentId || (parentEntry ? parentEntry.id : ""), parentTitle: g?.parentTitle || "",
      ancestors: g?.ancestors || [], totalKids: g?.totalKids || 0, kidSummary: g?.kidSummary || "",
      detached: !!(g?.parentId && depth === 0),
    };
    if (parentEntry) {
      parentEntry.node.hasLocalKids = true;
      let list = attachedChildren.get(parentEntry.id);
      if (!list) attachedChildren.set(parentEntry.id, list = []);
      list.push(node);
    }
    stack.push({ id: t.id, node });
    info.set(t.id, node);
    nodes.push(node);
  }
  for (const list of attachedChildren.values()) for (let i = 0; i < list.length; i++) list[i].isLast = i === list.length - 1;
  for (const node of nodes) {
    if (node.depth > 1) { const p = info.get(node.localParentId); node.guides = p ? [...p.guides, !p.isLast] : []; }
  }
  return info;
}
const taskTreeInfo = (t) => (t && cachedBoardModel?.treeIndex?.get(t.id)) || null;
const treeSig = (tr) => !tr ? "" : `${tr.depth}:${tr.isLast ? 1 : 0}${tr.hasLocalKids ? 1 : 0}${tr.detached ? 1 : 0}:${tr.guides.map((g) => (g ? 1 : 0)).join("")}:${tr.rootId}:${tr.tone}:${tr.totalKids}:${tr.kidSummary}:${tr.ancestors.map((a) => `${a.id}:${a.title}`).join("\0")}`;

// A frozen review round (F209 in the original app's list): the Needs you and Review tasks there were
// when you froze it stay; a task that arrives in either after that waits, counted in the round bar,
// until Next round or Unfreeze. Carried over from media/board/shell.js
// (applyReviewRound, currentReviewRoundIds, toggleReviewRound, advanceReviewRound; r-spring/entomatical
// development/entomatica at 1a7e7f0, GNU GPL v3). Changed: every task in those lanes counts, as this
// board folds no subtasks away, and the counts at the top of the board (model.counts) still count the
// tasks that wait; a lane's own badge counts the round.
function applyReviewRound(needsCards, reviewCards, roundIds) {
  if (!Array.isArray(roundIds)) return { needs: needsCards, review: reviewCards, heldNeeds: [], heldReview: [], heldTotal: 0 };
  const kept = new Set(roundIds);
  const split = (list) => { const inRound = [], held = []; for (const t of list) (kept.has(t.id) ? inRound : held).push(t); return { inRound, held }; };
  const n = split(needsCards), r = split(reviewCards);
  return { needs: n.inRound, review: r.inRound, heldNeeds: n.held, heldReview: r.held, heldTotal: n.held.length + r.held.length };
}
function currentReviewRoundIds() {
  const ids = [];
  for (const t of state.tasks || []) if (["needs-input", "review"].includes(columnOf(t))) ids.push(t.id);
  return ids;
}
function toggleReviewRound() {
  setUi({ reviewRound: boardUi.reviewRound ? null : { ids: currentReviewRoundIds() } });
  announce(boardUi.reviewRound ? "Review round frozen" : "Review round unfrozen");
}
function advanceReviewRound() { setUi({ reviewRound: { ids: currentReviewRoundIds() } }); announce("Started next review round"); }

// Within a lane: pinned first, then the lane's own order, with each task's subtasks under it. A card
// you placed by dragging or with Move up and Move down keeps its place (order.js).
function orderedCards(key, cards) {
  const newest = (a, b) => b.updatedAt - a.updatedAt || b.n - a.n, oldest = (a, b) => a.n - b.n;
  const oldestLead = key === "queued" || key === "running", hand = boardUi.order[key];
  const sorted = BoardOrder.arrange([...cards].sort(oldestLead ? oldest : newest), hand, oldestLead);
  const pinned = sorted.filter((t) => isPinned(t.id)), rest = sorted.filter((t) => !isPinned(t.id));
  const inLane = new Set(cards.map((t) => t.id)), kidsOf = new Map(), out = [];
  for (const t of [...pinned, ...rest]) {
    if (t.parentId && inLane.has(t.parentId)) { const list = kidsOf.get(t.parentId); if (list) list.push(t); else kidsOf.set(t.parentId, [t]); }
  }
  const place = (t, seen) => {
    if (seen.has(t.id)) return;
    seen.add(t.id); out.push(t);
    for (const kid of BoardOrder.arrange((kidsOf.get(t.id) || []).sort(oldest), hand, true)) place(kid, seen);
  };
  const seen = new Set();
  for (const t of [...pinned, ...rest]) if (!(t.parentId && inLane.has(t.parentId))) place(t, seen);
  for (const t of sorted) place(t, seen);
  return out;
}

let cachedBoardModel = null, cachedBoardModelDeps = null;
function boardModel(look, mode) {
  const tasks = state.tasks || [];
  const deps = [look, mode, tasks, snapshotReady, boardUi.query, boardUi.provider, boardUi.account, boardUi.stateFilter, boardUi.pinned, boardUi.snoozes, boardUi.order, boardUi.reviewRound, Math.floor(Date.now() / 60_000)];
  if (cachedBoardModel && sameRefs(deps, cachedBoardModelDeps)) {
    const open = renderTasksById.get(boardUi.sel) || null;
    return cachedBoardModel.open === open ? cachedBoardModel : (cachedBoardModel = { ...cachedBoardModel, open });
  }
  const words = boardUi.query ? String(boardUi.query).toLowerCase().split(/\s+/).filter(Boolean) : [];
  const treeIndex = buildTreeIndex(tasks), buckets = Object.create(null);
  for (const key of STATUS_ORDER) buckets[key] = { cards: [], total: 0 };
  let staleCount = 0;
  const snoozed = [];
  for (const t of tasks) {
    const b = buckets[columnOf(t)];
    if (!b) continue;
    if (isSnoozed(t)) { snoozed.push(t); continue; }
    b.total++;
    if ((boardUi.provider && providerKey(t) !== boardUi.provider) || (boardUi.account && t.account !== boardUi.account)) continue;
    if (words.length && !matchesQuery(t, words)) continue;
    const stale = isStaleCard(t);
    if (stale) staleCount++;
    // "quiet": a running session marked Stale on its card, quiet for 20 minutes (card.js, staleFor; F171).
    if ((boardUi.stateFilter === "stale" && !stale) || (boardUi.stateFilter === "quiet" && !staleFor(t)) || (boardUi.stateFilter === "waiting" && columnOf(t) !== "needs-input") || (boardUi.stateFilter === "pinned" && !isPinned(t.id))) continue;
    b.cards.push(t);
  }
  const byKey = Object.create(null);
  const groups = STATUS_ORDER.map((key) => (byKey[key] = { key, word: STATUS_INFO[key].word, cards: orderedCards(key, buckets[key].cards), total: buckets[key].total }));
  const counts = { all: 0, stale: staleCount };
  for (const g of groups) { counts[g.key] = g.cards.length; counts.all += g.cards.length; }
  // A frozen round holds back what arrived since, where a look shows the round, and only while no
  // search or filter is on (a search finds every task).
  let roundHeld = null;
  if (LOOK_IMPLS[look]?.reviewRound && boardUi.reviewRound && !words.length && !boardUi.provider && !boardUi.account && !boardUi.stateFilter) {
    const rr = applyReviewRound(byKey["needs-input"].cards, byKey.review.cards, boardUi.reviewRound.ids);
    byKey["needs-input"].cards = rr.needs; byKey.review.cards = rr.review;
    roundHeld = { active: true, needs: rr.heldNeeds.length, review: rr.heldReview.length, total: rr.heldTotal };
  }
  cachedBoardModel = {
    look, mode, tasks, groups, byKey, kidOf: new Set(), treeIndex, counts, roundHeld, queue: [...byKey["needs-input"].cards, ...byKey.review.cards], snoozed,
    open: renderTasksById.get(boardUi.sel) || null, empty: snapshotReady && tasks.length === 0, none: tasks.length > 0 && counts.all === 0, setup: false,
  };
  cachedBoardModelDeps = deps;
  return cachedBoardModel;
}
const groupsFor = (model, filter) => filter === "all" ? model.groups : [model.byKey[filter]].filter(Boolean);

// A drawn summary is kept until something it shows changes.
function summarySig(t, { kid = false, narrow = false, tree = null } = {}) {
  const id = t.id, free = state.occupied < state.limit;
  // The command's version decides which buttons a summary has, so a newer one draws it again.
  let sig = `${taskSig(t)}|${boardUi.sel === id ? 1 : 0}${kid ? 1 : 0}${narrow ? 1 : 0}${isPinned(id) ? 1 : 0}${renderOwnSet.has(id) ? 1 : 0}${free ? 1 : 0}${state.trusted ? 1 : 0}|${state.command || ""}`;
  if (eaChanged(t)) sig += "|changed";
  if (state.cardClick === "card") sig += "|click";
  // The model's listed name, its agent's names for its effort and permission, and whether it has
  // gone stale, change with no new snapshot.
  if (t.model || t.effort || t.permission) sig += `|m${modelsRev}`;
  if (staleFor(t)) sig += "|stale";
  if (tree) sig += `|tr${treeSig(tree)}`;
  // What a queued task waits for depends on the other tasks, which its own snapshot does not show.
  if (t.state === "queued" && !t.ready) sig += `|w${waitsFor(t).join(",")}`;
  // A scheduled start (0.16.0): whether its time has come, the day it is shown with, and why it
  // waits for Start, none of which its snapshot shows.
  if (t.schedule) sig += `|sch${scheduleDue(t) ? 1 : 0}${commandTime(t.schedule.at)}|${scheduleHeldWhy(t)}`;
  // Delegation (0.17.0): whether the tasks a line names are on the board, so their numbers open
  // them, and the record of who did what an open card last read.
  if (t.openedBy || t.delegatedUnder) sig += `|dg${renderTasksById.has(t.openedBy) ? 1 : 0}${renderTasksById.has(t.delegatedUnder) ? 1 : 0}`;
  if (delegating()) sig += `|dl${delegationRevs.get(id) || 0}:${delegationSeen.get(id) || 0}`;
  const finStage = state.finishing?.[id];
  if (finStage) sig += `|fin:${finStage}`;
  const finLog = state.finishLogs?.[id];
  if (finLog && finLog.ok === false) sig += `|finerr:${finLog.at || 1}`;
  return sig;
}
const openPrompts = new Set(), showAll = new Set(), detailOpen = new Set(), briefOpen = new Set(), turnsAll = new Set();
function openCardSig(t, { brief = false, nohead = false, pagerSig = "" } = {}) {
  const id = t.id, tree = taskTreeInfo(t), agent = BoardAgents.sig(id);
  if (agent) return agent;
  const kids = (state.tasks || []).filter((k) => k.parentId === id).map((k) => `${k.id}:${taskSig(k)}`).join(",");
  // An open card also shows what the command sent about it, and what it changed.
  // Which controls the shared look shows, whether it is snoozed, and how many sign-ins its provider
  // has (Switch sign-in…), change its actions.
  const more = `|v${state.command || ""}|d${detailRevs.get(id) || 0}|c${changesRevs.get(id) || 0}|z${isSnoozed(t) ? 1 : 0}|s${t.provider ? signInCount(t.provider) : 0}|${controlsSig()}|r${state.readsItself ? 1 : 0}|g${JSON.stringify(state.goals?.[id] || null)}|ag${BoardAgents.has(id) ? 1 : 0}`;
  return `${summarySig(t)}|${brief ? 1 : 0}${nohead ? 1 : 0}|${pagerSig}|${tree ? treeSig({ depth: 0, guides: [], ...tree }) : ""}|k${kids}|ui:${openPrompts.has(id) ? 1 : 0}${showAll.has(id) ? 1 : 0}${detailOpen.has(id) ? 1 : 0}${briefOpen.has(id) ? 1 : 0}${turnsAll.has(id) ? 1 : 0}${more}`;
}

function reconcileChildren(container, nodes, afterNode = null, endNode = null) {
  const kept = new Set(nodes);
  let removed = 0, cur = afterNode ? afterNode.nextSibling : container.firstChild;
  while (cur && cur !== endNode) { const next = cur.nextSibling; if (!kept.has(cur)) { cur.remove(); removed++; } cur = next; }
  if (removed > 1) scrollDirty = true;
  cur = afterNode ? afterNode.nextSibling : container.firstChild;
  for (const want of nodes) { if (cur === want) cur = cur.nextSibling; else container.insertBefore(want, cur || endNode); }
}
function reconcileKeyed(container, items, keyFn, sigFn, renderFn, afterNode = null, endNode = null) {
  const cache = container._rk || (container._rk = new Map()), nextCache = new Map(), nodes = new Array(items.length);
  let allHit = items.length === cache.size;
  for (let i = 0; i < items.length; i++) {
    const item = items[i], key = keyFn(item), sig = sigFn(item), prev = cache.get(key);
    const node = prev && prev.sig === sig && prev.node.parentNode === container ? prev.node : (allHit = false, renderFn(item));
    nodes[i] = node; nextCache.set(key, { node, sig });
  }
  if (allHit) {
    let cur = afterNode ? afterNode.nextSibling : container.firstChild, inOrder = true;
    for (const n of nodes) { if (cur !== n) { inOrder = false; break; } cur = cur.nextSibling; }
    if (inOrder && cur === endNode) { container._rk = nextCache; return; }
  }
  reconcileChildren(container, nodes, afterNode, endNode);
  container._rk = nextCache;
}
function memoCard(container, t, opts = {}, fallbackFn = null, fallbackKey = "") {
  if (!t) {
    container._mc = null;
    if (container._mFallback !== fallbackKey || (container._mFallbackLen > 0 && container.childNodes.length === 0)) {
      const nodes = fallbackFn ? fallbackFn() : [];
      container.replaceChildren(...nodes); container._mFallback = fallbackKey; container._mFallbackLen = nodes.length; scrollDirty = true;
    }
    return;
  }
  const sig = openCardSig(t, opts), prev = container._mc;
  if (prev && prev.id === t.id && prev.sig === sig && prev.node.parentNode === container) { noteVisibleCard(t); return; }
  const cardNode = card(t, opts), node = opts.wrap ? opts.wrap(cardNode) : cardNode;
  container.replaceChildren(node);
  container._mc = { id: t.id, sig, node }; container._mFallback = null; container._mFallbackLen = 0; scrollDirty = true;
}
function syncChildren(parent, desired) {
  const kids = parent.childNodes;
  if (kids.length === desired.length && desired.every((n, i) => kids[i] === n)) return;
  scrollDirty = true;
  reconcileChildren(parent, desired);
}

function trackScrollRegions(regions) {
  for (const node of regions) {
    if (node._scrollTracked) continue;
    node._scrollTracked = true; node._scrollTop = 0;
    node.addEventListener("scroll", () => { node._scrollTop = node.scrollTop; }, { passive: true });
  }
}
function keepScroll(fn) {
  const regions = mounted?.scrollRegions || boardRoot.querySelectorAll("[data-scroll]"), kept = [];
  for (const node of regions) {
    if (node.hidden || node.closest?.("[hidden]")) { node._scrollTop = 0; continue; }
    const top = node._scrollTracked ? (node._scrollTop || 0) : node.scrollTop;
    if (top > 0) kept.push([node, node.dataset.scroll, top]);
  }
  scrollDirty = false; fn();
  if (!scrollDirty || !kept.length) return;
  for (const [orig, key, top] of kept) {
    const node = orig.isConnected ? orig : boardRoot.querySelector(`[data-scroll="${cssEsc(key)}"]`);
    if (!node || node.hidden || node.closest?.("[hidden]")) continue;
    if (node.scrollTop !== top) { node.scrollTop = top; node._scrollTop = top; }
  }
}
function keepFocus(fn) {
  const active = document.activeElement;
  // Without the keyboard, the board last had it on what brought up the panel or terminal the person
  // now types in, and focusing that again, redrawn, would take the keyboard from there.
  if (!active || active === document.body || !document.hasFocus()) { fn(); return; }
  const key = active.dataset?.focusKey;
  const selection = typeof active.selectionStart === "number" ? [active.selectionStart, active.selectionEnd, active.selectionDirection] : null;
  fn();
  if (document.activeElement === active) return;
  const target = active.isConnected ? active : key && firstShown(`[data-focus-key="${cssEsc(key)}"]`);
  if (!target) return;
  target.focus({ preventScroll: true });
  if (selection && typeof target.selectionStart === "number") { try { target.setSelectionRange(...selection); } catch { /* not a text field */ } }
}

const showLayer = (node, on) => { node.hidden = !on; };
const layerPopover = (label, scrollKey) => el("div", { className: "pop", role: "dialog", ariaLabel: label, hidden: true, data: { scroll: scrollKey } });
const layerModal = (label, scrollKey) => ({
  shade: el("div", { className: "shade", hidden: true }),
  box: el("div", { className: "pop modal", role: "dialog", ariaLabel: label, hidden: true, data: { scroll: scrollKey }, attr: { "aria-modal": "true" } }),
});
function layerDrawer(label, scrollKey, narrow, onClose) {
  const close = button(narrow ? "Board" : "Close", () => onClose(), "Close this card and return to the board (Escape).", "b-ghost", narrow ? "left" : "x");
  close.dataset.focusKey = "close";
  const body = el("div", { className: "dr-body", data: { scroll: scrollKey } });
  return { el: el("aside", { className: "drawer", role: "dialog", ariaLabel: label, hidden: true }, el("div", { className: "dr-bar" }, close), body), body };
}
const pageBar = (onBack) => {
  const back = button("Board", () => onBack(), "Return to the board list (Escape).", "b-ghost", "left");
  back.dataset.focusKey = "back";
  return el("div", { className: "page-bar" }, back);
};
// The reference board's panes could be dragged wider. These looks keep their set sizes; a card's
// size in Lanes is one choice in Controls (arrange.js).
const edgeGrip = () => document.createComment("");
const sizeDrawer = () => {}, sizeComposer = () => {};

const boardRoot = el("div", { className: "vs", id: "board" });
document.body.append(boardRoot);

// One line above every page of this window when a newer copy of this sidebar is installed beside
// the one it runs. Adapted from the original app's reload notice (F203 in its list:
// media/board/shell.js syncNotice, r-spring/entomatical development/entomatica
// at 1a7e7f0, GNU GPL v3). Changed: its own line outside the board, so a look, a workspace and a page
// with no board all show it; the button restarts this window's extensions, after the editor asks,
// in place of reloading the window, which would end its task terminals.
const newerText = el("span", {});
let newerDismissed = "";
const newerBar = el("div", { className: "vs newer-bar", role: "status", hidden: true },
  el("div", { className: "note info" }, icon("refresh"), el("div", { className: "note-body" }, newerText),
    button("Restart extensions…", () => send("restartExtensions"), "Restart every extension in this window, so it runs the newer sidebar. The editor says what that does and asks first. Terminals keep running.", "b-sec"),
    iconButton("Dismiss", "x", () => { newerDismissed = state.newer; syncNewer(); })));
boardRoot.before(newerBar);
function syncNewer() {
  const newer = typeof state.newer === "string" ? state.newer : "", running = typeof state.sidebar === "string" ? state.sidebar : "";
  setText(newerText, newer ? `Sidebar ${newer} is installed. This window still runs ${running || "an older one"}.` : "");
  newerBar.hidden = !newer || newer === newerDismissed;
}

const themeButton = (iconOnly) => {
  const tip = "Customize board colors, fonts, density, and saved appearance themes.";
  if (iconOnly) { const b = iconButton("Appearance", "layout", () => BoardTheme.openEditor()); b.title = tip; return b; }
  return button("Appearance", () => BoardTheme.openEditor(), tip, "b-ghost", "layout");
};
const settingsButton = (iconOnly) => {
  const tip = "Open VS Code settings for Entomatica, dictation, terminals, and usage tracking.";
  if (iconOnly) { const b = iconButton("Settings", "gear", () => send("openSettingsMenu")); b.title = tip; return b; }
  return button("Settings", () => send("openSettingsMenu"), tip, "b-ghost", "gear");
};

const searchInput = el("input", { id: "board-search", type: "search", placeholder: "Search cards", title: "Filter cards by title, prompt text, or task number. Press Escape to clear.", value: boardUi.query });
let searchInputRaf;
searchInput.addEventListener("input", () => {
  boardUi.query = searchInput.value; saveBoardUi();
  if (searchInputRaf === undefined) searchInputRaf = requestAnimationFrame(() => { searchInputRaf = undefined; render(); });
});
searchInput.addEventListener("keydown", (e) => { if (e.key === "Escape" && searchInput.value) { e.preventDefault(); searchInput.value = ""; setUi({ query: "" }); } });
const filterProviderBox = choose("Filter by provider", [["", "All providers"], ...AGENT_PROVIDERS, ["none", "Terminal only"]], "Show only cards assigned to one AI provider, or plain Terminal tasks.");
const filterAccountBox = choose("Filter by account", [["", "All accounts"]], "Show only cards assigned to one logged-in account.");
const filterStateBox = choose("Filter by state", [["", "All states"], ["waiting", "Needs you"], ["stale", "Waiting over an hour"], ["quiet", "Stale · running, quiet 20 min"], ["pinned", "Pinned only"]], "Show only cards matching a special condition such as waiting on you, stale, or pinned.");
// The words a state filter is shown by, where a look says what it is filtered to (bar.js).
const stateFilterWord = (key) => [...filterStateBox.options].find((o) => o.value === key)?.textContent || key;
filterProviderBox.onchange = () => setUi({ provider: filterProviderBox.value });
filterAccountBox.onchange = () => setUi({ account: filterAccountBox.value });
filterStateBox.onchange = () => setUi({ stateFilter: filterStateBox.value });
const clearFiltersBtn = button("Clear filters", () => { searchInput.value = ""; setUi({ provider: "", account: "", stateFilter: "", query: "", filter: "all" }); }, "Clear search text and reset all active filters.", "b-ghost");
const filterPop = el("div", { className: "pop flt-pop", role: "dialog", ariaLabel: "Filters", hidden: true, data: { scroll: "filters" } },
  el("div", { className: "flt-head" }, el("strong", { textContent: "Filters" }), clearFiltersBtn, iconButton("Close", "x", () => setUi({ filtersOpen: false }))),
  el("div", { className: "flt-grid" }, filterProviderBox, filterAccountBox, filterStateBox),
  el("p", { className: "muted flt-hint", textContent: "Shortcuts: J / K move between cards, Enter opens, P peeks, Esc closes" }));
const filterToggleCount = el("span", { className: "flt-n", hidden: true });
const filterToggle = el("button", { type: "button", className: "flt-btn", ariaLabel: "Filters", title: "Show or hide extra filters for provider, account, stale cards, and pinned cards.", data: { focusKey: "filters-toggle" }, attr: { "aria-expanded": "false" },
  onclick: (e) => { e.stopPropagation(); setUi({ filtersOpen: !boardUi.filtersOpen, accounts: false }); } }, icon("filter"), filterToggleCount);
const searchBox = el("div", { className: "find" }, el("label", { className: "vh", htmlFor: "board-search", textContent: "Search cards" }), icon("search"), searchInput, filterToggle);
function syncFiltersUi() {
  const names = [...new Set([...(state.accounts || []).map((a) => a.name), ...(state.tasks || []).map((t) => t.account)].filter(Boolean))];
  const key = JSON.stringify(names);
  if (filterAccountBox.dataset.list !== key) { fillSelect(filterAccountBox, [["", "All accounts"], ...names.map((a) => [a, a])]); filterAccountBox.dataset.list = key; }
  if (snapshotReady && boardUi.account && !names.includes(boardUi.account)) boardUi.account = "";
  filterProviderBox.value = boardUi.provider || ""; filterAccountBox.value = boardUi.account || ""; filterStateBox.value = boardUi.stateFilter || "";
  if (searchInput.value !== boardUi.query && document.activeElement !== searchInput) searchInput.value = boardUi.query;
  const activeCount = activeExtraFilterCount();
  filterToggleCount.textContent = String(activeCount); filterToggleCount.hidden = activeCount === 0;
  filterToggle.classList.toggle("on", activeCount > 0 || boardUi.filtersOpen);
  filterToggle.setAttribute("aria-expanded", String(boardUi.filtersOpen));
  clearFiltersBtn.disabled = activeCount === 0 && !boardUi.query && boardUi.filter === "all";
}
function placeFilters() {
  const shown = boardUi.filtersOpen;
  showLayer(filterPop, shown);
  if (!shown) return;
  const frame = boardRoot.getBoundingClientRect(), s = uiScale();
  let top = 8, left = Math.max(8, Math.round((frame.width / s - 280) / 2));
  if (isShown(searchBox)) {
    const r = searchBox.getBoundingClientRect();
    top = Math.max(8, Math.round((r.bottom - frame.top) / s) + 4);
    left = Math.max(8, Math.min(Math.round((r.left - frame.left) / s), Math.max(8, frame.width / s - 288)));
  }
  filterPop.style.top = `${top}px`; filterPop.style.left = `${left}px`;
}
// Lanes has no search box of its own: asking for search there opens the filters with the box in it.
const popSearchSlot = el("div", { className: "flt-find" });
filterPop.querySelector(".flt-head").after(popSearchSlot);
function openSearch() {
  if (!isShown(searchBox)) { popSearchSlot.append(searchBox); setUi({ filtersOpen: true, accounts: false, compose: false }); }
  searchInput.focus(); searchInput.select();
}

// One line above the cards for what the person should know before acting.
const noticeText = el("span", {});
const noticeBox = el("div", { className: "note err", role: "status", hidden: true }, icon("alert"), el("div", { className: "note-body" }, noticeText),
  iconButton("Dismiss", "x", () => setUi({ dismissed: noticeText.textContent })));
function syncNotice() {
  const text = state.error ? state.error
    : state.trusted === false ? "This board came from somewhere else, so nothing starts from it yet. If it is yours, run  entomatica trust  in a terminal in this folder."
    : state.pushed === false && state.mode === "board" ? "This command is older than the board page, so the board is read every two seconds. Install the current command for live updates." : "";
  setText(noticeText, text);
  noticeBox.classList.toggle("err", !!state.error); noticeBox.classList.toggle("info", !state.error);
  noticeBox.hidden = !text || text === boardUi.dismissed;
}

// The strip above the cards: the board's slots, then one pill for each provider in use.
const slotsPill = el("button", { type: "button", className: "up-pill slots-pill", data: { provider: "none", focusKey: "slots" }, onclick: () => send("limit") },
  el("span", { className: "up-name" }), el("span", { className: "up-bars", data: { count: "1" } }, el("span", { className: "up-bar" }, el("i", {}))));
const usageButton = el("button", { type: "button", className: "usage-btn up-all", ariaLabel: "Accounts", title: "Every sign-in tasks can run on, how much of each is used and what is running on it", data: { focusKey: "accounts" },
  attr: { "aria-expanded": "false" }, onclick: () => toggleAccounts(!(boardUi.accounts && !boardUi.accountsProvider), "") }, icon("down"));
const taskPill = el("button", { type: "button", className: "up-pill task-pill task-btn", title: "Open the New task form to create and start (or queue) a task (shortcut: N).", ariaLabel: "New task", data: { focusKey: "new" }, onclick: () => openComposer() },
  icon("plus"), el("span", { textContent: "Task" }));
const providerPills = el("span", { className: "up-providers" });
const usageStrip = el("div", { className: "usage-strip", ariaLabel: "Slots and providers", attr: { role: "group" } }, taskPill, slotsPill, providerPills, usageButton);
const usageRail = el("div", { className: "ib-usage" }, el("h3", { textContent: "Running" }));
const accountsList = el("div", { className: "accts-list" });
const accountsHead = el("div", { className: "flt-head" }, el("strong", { textContent: "Accounts" }), el("span", { className: "sp" }), iconButton("Close", "x", () => toggleAccounts(false)));
// With a 0.6.0 command it holds the list of sign-ins (signInsBox, accounts.js) in place of the names.
const accountsPop = el("div", { className: "pop accts", role: "dialog", ariaLabel: "Accounts", hidden: true, data: { scroll: "accounts" } }, accountsHead, accountsList);
let lastUsageStripSig = "";
// A provider's pill. With a 0.6.0 command it carries the meters of its sign-in with the most room,
// or "capped" when every sign-in is at a limit (stripEntry in accounts.js), and says so on hover.
// A click opens Accounts on that provider: each of its sign-ins with how much is used and the tasks
// running on it (the original app's providerPillEl, media/board/accounts.js,
// r-spring/entomatical development/entomatica at 1a7e7f0, GNU GPL v3; changed: the running tasks are
// listed there too). It no longer filters the board: Show only is on the pill's menu (arrange.js),
// and a pill the board is filtered to has a dashed edge.
function providerPill(key, name, running, total, rail, entry) {
  const open = boardUi.accounts && boardUi.accountsProvider === key, only = boardUi.provider === key, capped = !!entry?.count && entry.capped;
  const opens = key === "none" ? "Click for the tasks running with no agent." : "Click for its sign-ins, how much of each is used and the tasks running on each.";
  return el("button", { type: "button", className: `up-pill${rail ? " rail-pill" : ""}${running ? "" : " idle"}${open ? " selected" : ""}${only ? " only" : ""}${capped ? " blocked" : ""}`, data: { provider: key, focusKey: `provider:${key}` },
    title: `${name}: ${running} running of ${total}.${entry ? ` ${entry.tip}` : ""} ${opens}${only ? ` The board shows only ${name} now: right-click to show every provider.` : ""}`, attr: { "aria-expanded": String(open) },
    onclick: () => toggleAccounts(undefined, key) },
    el("span", { className: "up-dot" }), el("span", { className: "up-name", textContent: name }), stripMeters(entry),
    running ? el("span", { className: "up-count", textContent: String(running) }) : el("span", { className: "up-idle" }));
}
// A gear that opens the account's settings on the provider's site (F27 in the original app's list,
// media/board/accounts.js at 1a7e7f0, GNU GPL v3; changed: its title does not
// name the address). Grok and Antigravity have no such page there.
const SETTINGS_SITES = { claude: "claude.ai", codex: "chatgpt.com" };
function accountSettingsButton(a) {
  const site = SETTINGS_SITES[a.provider];
  if (!site) return null;
  const b = iconButton(`Account settings on ${site}`, "gear", (e) => { e.stopPropagation(); send("accountSettings", { provider: a.provider }); });
  b.title = `Open settings on ${site}. Your browser shows the account it is signed into.`;
  b.classList.add("acct-gear");
  return b;
}
function paintUsage() {
  const reading = usageOn(), now = Date.now(), entries = {};
  if (reading) for (const [key] of AGENT_PROVIDERS) entries[key] = stripEntry(key, now);
  const tasks = state.tasks || [], rows = [...AGENT_PROVIDERS, ["none", "Terminal"]].map(([key, name]) => {
    const mine = tasks.filter((t) => providerKey(t) === key);
    return [key, name, mine.filter((t) => renderLiveSet.has(t.id)).length, mine.length, (state.accounts || []).some((a) => a.provider === key) || !!entries[key]?.count];
  }).filter(([, , , total, named]) => total || named);
  // The list of sign-ins is drawn on its own, when it changes (paintSignIns).
  if (reading) { if (accountsPop.firstElementChild !== signInsBox) accountsPop.replaceChildren(signInsBox); paintSignIns(); }
  else if (accountsPop.firstElementChild !== accountsHead) accountsPop.replaceChildren(accountsHead, accountsList);
  const sig = JSON.stringify([rows, state.limit, state.occupied, boardUi.provider, boardUi.accounts, boardUi.accountsProvider, state.accounts, currentLook(), reading ? entries : null]);
  if (sig === lastUsageStripSig) return;
  lastUsageStripSig = sig;
  taskPill.hidden = currentLook() !== "lanes";
  const full = state.limit > 0 && state.occupied >= state.limit;
  setText(slotsPill.querySelector(".up-name"), `${state.occupied} of ${state.limit} slots`);
  slotsPill.title = `${state.occupied} of ${state.limit} tasks are running. Click to change how many may run at once.`;
  slotsPill.classList.toggle("blocked", full);
  const fill = slotsPill.querySelector(".up-bar > i");
  fill.style.width = `${state.limit ? Math.min(100, (100 * state.occupied) / state.limit) : 0}%`;
  fill.style.setProperty("--c", full ? "var(--meter-hot)" : "var(--meter-ok)");
  providerPills.replaceChildren(...rows.map(([key, name, running, total]) => providerPill(key, name, running, total, false, entries[key])));
  usageRail.replaceChildren(el("h3", { textContent: `${state.occupied} of ${state.limit} slots` }), ...rows.map(([key, name, running, total]) => providerPill(key, name, running, total, true, entries[key])),
    el("button", { type: "button", className: "lnk", textContent: "Accounts", title: "View all provider accounts, usage limits, and running tasks.", onclick: () => toggleAccounts(true, "") }));
  usageButton.setAttribute("aria-expanded", String(boardUi.accounts));
  const accounts = state.accounts || [];
  accountsList.replaceChildren(...(accounts.length ? accounts.map((a) => el("div", { className: "acct-row", data: { provider: PROVIDER_NAMES[a.provider] ? a.provider : "none" } },
    el("span", { className: "up-dot" }),
    // Its provider's name sits under its own, in the provider's colour (F25 in the original app's list).
    el("span", { className: "acct-names" }, el("strong", { textContent: a.name }), el("span", { className: "acct-prov", textContent: PROVIDER_NAMES[a.provider] || a.provider })),
    el("span", { className: "muted acct-dir", textContent: a.dir || "The provider's own folder", title: a.dir || "" }), accountSettingsButton(a)))
    : [el("p", { className: "muted", textContent: "No sign-ins are named yet. Every task runs on its provider's own sign-in." })]),
    el("p", { className: "muted flt-hint", textContent: "Name one with  entomatica account add NAME --provider claude --dir FOLDER . The command keeps the name only, never a password or token." }));
}
let accountsPos = null;
function applyAccountsPos() {
  if (!accountsPos) {
    accountsPop.style.left = ""; accountsPop.style.top = ""; accountsPop.style.right = ""; accountsPop.style.bottom = ""; accountsPop.style.maxHeight = "";
    return;
  }
  const frame = boardRoot.getBoundingClientRect(), s = uiScale();
  const fw = frame.width / s, fh = frame.height / s;
  const pw = accountsPop.offsetWidth || 340, ph = accountsPop.offsetHeight || 200;
  const x = Math.max(4, Math.min(accountsPos.x, Math.max(4, fw - pw - 4)));
  const y = Math.max(4, Math.min(accountsPos.y, Math.max(4, fh - Math.min(ph, fh - 8) - 4)));
  accountsPos = { x, y };
  accountsPop.style.left = `${x}px`; accountsPop.style.top = `${y}px`;
  accountsPop.style.right = "auto"; accountsPop.style.bottom = "auto";
  accountsPop.style.maxHeight = `${Math.max(160, fh - y - 8)}px`;
}
function placeAccounts() {
  showLayer(accountsPop, boardUi.accounts);
  if (!boardUi.accounts) return;
  if (accountsPos) { applyAccountsPos(); return; }
  applyAccountsPos();
  const anchor = [usageStrip, usageRail, boardRoot.querySelector(".cd-fleet")].find((n) => n && isShown(n));
  if (!anchor) { accountsPop.style.setProperty("--accts-top", ""); return; }
  const opener = anchor.getBoundingClientRect(), frame = boardRoot.getBoundingClientRect(), s = uiScale(), top = opener.height ? Math.round((opener.bottom - frame.top) / s) + 4 : 0;
  accountsPop.style.setProperty("--accts-top", top > 36 && top < frame.height / s / 2 ? `${top}px` : "");
}
// Drag the Accounts card by its header (double-click header to snap back to default position).
accountsPop.addEventListener("pointerdown", (e) => {
  if (e.button !== 0 || !e.target?.closest?.(".accounts header, .flt-head") || e.target.closest("button, input, select, a, summary")) return;
  const frame = boardRoot.getBoundingClientRect(), rect = accountsPop.getBoundingClientRect(), s = uiScale();
  const startX = e.clientX, startY = e.clientY, origX = (rect.left - frame.left) / s, origY = (rect.top - frame.top) / s;
  const handle = e.target.closest(".accounts header, .flt-head");
  let moved = false;
  accountsPop.classList.add("dragging");
  try { handle.setPointerCapture?.(e.pointerId); } catch { /* unsupported */ }
  const onMove = (ev) => {
    const dx = (ev.clientX - startX) / s, dy = (ev.clientY - startY) / s;
    if (!moved && Math.hypot(dx, dy) < 3) return;
    moved = true;
    accountsPos = { x: origX + dx, y: origY + dy };
    applyAccountsPos();
  };
  const onUp = () => {
    accountsPop.classList.remove("dragging");
    document.removeEventListener("pointermove", onMove);
    document.removeEventListener("pointerup", onUp);
    document.removeEventListener("pointercancel", onUp);
  };
  document.addEventListener("pointermove", onMove);
  document.addEventListener("pointerup", onUp);
  document.addEventListener("pointercancel", onUp);
});
accountsPop.addEventListener("dblclick", (e) => {
  if (!e.target?.closest?.(".accounts header, .flt-head") || e.target.closest("button, input, select, a, summary")) return;
  accountsPos = null;
  placeAccounts();
});

const anyModalDialogOpen = () => !!document.querySelector("dialog[open]:not(.theme-editor)");
// What is open in front of the cards, topmost first. Escape closes the first of them, and so does a
// click elsewhere on the board (click-away.js), which leaves New task or a card's box open while you
// dictate into it, since closing it would lose the words.
const openLayers = () => [
  BoardTheme.layer(), chatBoardPopup(), notifBoardPopup(),
  boardUi.filtersOpen && { el: filterPop, close: () => setUi({ filtersOpen: false }) },
  boardUi.accounts && { el: accountsPop, id: boardUi.accountsProvider, close: () => toggleAccounts(false) },
  boardUi.compose && { el: composerBox.closest(".pop, .dock"), close: closeComposer, busy: dictating?.target === "prompt" },
  boardUi.sel && LOOK_IMPLS[currentLook()]?.cardOverlay?.(currentMode())
    && { el: boardRoot.querySelector(".drawer"), id: boardUi.sel, close: closeCard, busy: dictating?.target === `type:${boardUi.sel}` },
].filter(Boolean);
function closeTopLayer() {
  const top = openLayers()[0];
  top?.close();
  return !!top;
}
