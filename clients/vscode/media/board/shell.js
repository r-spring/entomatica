// Entomatica board page, shell: UI state, board model, tree layout, reconcilers, layers, filters & strip.
// Adapted from r-spring/entomatical (development/entomatica at 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee,
// GNU GPL version 3): media/board/shell.js & media/board/accounts.js.
const LOOK_NAMES = ["control", "lanes", "inbox", "focus", "table", "starter", "operator"], LONG_WAIT_MS = 3_600_000, LOOK_IMPLS = {};
const WS_TIME_IDS = new Set(["tracks", "rundown", "rails", "timesheet"]);
const WS_IDS = new Set(["orbit", "edition", "deck", ...WS_TIME_IDS]);
const LOOK_GROUPS = { lanes: "look-lanes", inbox: "look-inbox", focus: "look-focus", table: "look-table", starter: "look-roles", operator: "look-roles" };
const isKnownLayout = (name) => LOOK_NAMES.includes(name) || WS_IDS.has(name);
const Entomatica = (() => {
  const stored = savedDrafts.boardUi?.edition?.workspaces || {};
  const themes = new Map(), profiles = new Map(Object.entries(stored.profiles || {})), views = new Map(Object.entries(stored.views || {})), listsSeen = new Map();
  let rawProfiles = {}, rawLists = {}, inspected = stored.inspected || "";
  const logo = () => svgEl("svg", { class: "ws-emblem", width: "18", height: "18", viewBox: "0 0 36 36", "aria-hidden": "true" },
    ["#55e0df", "#a887ff", "#ff856c", "#ffd36e"].map((fill, i) => svgEl("path", { d: "M16.5 16.5C6 16.5 2 13 2 2c10.4 0 14.5 4.3 14.5 14.5Z", fill, transform: `rotate(${i * 90} 18 18)` })));
  const loadProfiles = (recs) => {
    rawProfiles = recs && typeof recs === "object" ? recs : {};
    if (typeof WorkspaceEditor === "object" && themes.size) {
      profiles.clear();
      for (const [id, r] of Object.entries(rawProfiles)) if (themes.has(id)) try { profiles.set(id, WorkspaceEditor.validate(themes.get(id), structuredClone(r))); } catch { /* ignore */ }
    }
  };
  const seeList = (id, k, ids) => { const key = `${id}.${k}`, was = listsSeen.get(key), now = JSON.stringify(ids); listsSeen.set(key, now); return was !== undefined && was !== now; };
  const loadLists = (saved) => {
    rawLists = saved && typeof saved === "object" ? saved : {};
    for (const [id, lists] of Object.entries(rawLists)) if (lists && typeof lists === "object") {
      const v = views.get(id) || {}; views.set(id, v);
      for (const [k, ids] of Object.entries(lists)) if (Array.isArray(ids) && ids.every((x) => typeof x === "string") && (seeList(id, k, ids) || !Object.hasOwn(v, k))) v[k] = [...new Set(ids)];
    }
  };
  const preferences = () => ({ profiles: Object.fromEntries(profiles), views: Object.fromEntries(views), inspected });
  return {
    themes, logo, loadProfiles, loadLists, seeList, preferences, nameOf: (id) => (themes.has(id) ? profiles.get(id)?.name || themes.get(id).name : ""),
    capture: () => undefined, restore: () => {}, updateProfile: () => {}, register: () => {},
    _state: { themes, profiles, views, listsSeen, get rawProfiles() { return rawProfiles; }, get rawLists() { return rawLists; }, get inspected() { return inspected; }, set inspected(v) { inspected = v; } },
  };
})();
window.Entomatica = Entomatica;
let pendingEditorSettings = null, pendingPlanPresets = null;
const lookLoading = new Map();
function ensureLook(id) {
  if (!id || LOOK_IMPLS[id]) return Promise.resolve(true);
  if (lookLoading.has(id)) return lookLoading.get(id);
  const ready = () => !!LOOK_IMPLS[id];
  const p = (LOOK_GROUPS[id] ? loadAssets(LOOK_GROUPS[id], { ready })
    : WS_IDS.has(id) ? loadAssets("ws-kit", { ready: () => typeof Entomatica._wsKitReady === "boolean" }).then(() => (WS_TIME_IDS.has(id) ? loadAssets("ws-time", { ready: () => typeof BoardTime === "object" }) : true)).then(() => loadAssets(`ws-${id}`, { ready }))
    : Promise.resolve(false)).catch(() => false).finally(() => { lookLoading.delete(id); });
  lookLoading.set(id, p);
  return p;
}
const lazyRun = (group, ready, run) => (ready() ? (run?.(), Promise.resolve(true))
  : loadAssets(group, run ? undefined : { ready }).then((ok) => { if (ok && ready()) run?.(); return ok; }));
const ensureSettings = (at = "") => lazyRun("settings", () => typeof openSettings === "function", () => {
  if (pendingEditorSettings && typeof takeEditorSettings === "function") { takeEditorSettings(pendingEditorSettings); pendingEditorSettings = null; }
  openSettings(at);
});
const ensureProfileEditor = (opts) => lazyRun("profile-editor", () => typeof openProfileEditor === "function", () => openProfileEditor(opts));
const ensurePlanSetup = (msg) => lazyRun("plan-setup", () => typeof BoardPlanSetup === "object" && !!BoardPlanSetup.open, () => {
  if (pendingPlanPresets && BoardPlanSetup.setPresets) { BoardPlanSetup.setPresets(pendingPlanPresets); pendingPlanPresets = null; }
  BoardPlanSetup.open?.(msg);
});
const ensurePr = (fn) => lazyRun("pr", () => typeof BoardPr === "object" && !!BoardPr.openList, () => { if (typeof replayPendingPr === "function") replayPendingPr(); fn(BoardPr); });
const ensureThemes = () => lazyRun("theme-menu", () => typeof openThemes === "function", () => openThemes());
const ensureRefine = () => lazyRun("refine", () => typeof syncRefine === "function");
const ensureHorizon = () => lazyRun("horizon", () => typeof paintHorizon === "function");
const ensureSpeechSetup = (m) => lazyRun("speech-setup", () => typeof BoardSpeechSetup === "object", () => BoardSpeechSetup.receive(m));
const narrowBelow = () => partValue("layout.narrowBelow") || 720;
const boardUi = { sel: null, compose: false, accounts: false, accountsProvider: "", tab: "", filter: "all", query: "", idx: 0, doneOpen: false, dismissed: "", folded: [], provider: "", account: "", stateFilter: "", filtersOpen: false, notifOpen: false, chatOpen: false, chatSeenId: "", order: {}, subtasks: {}, drawerRect: null };
const BOARD_KEPT = new Set(["order", "subtasks"]), STATE_FILTERS = [["", "All states"], ["waiting", "Needs you"], ["waited", "Waiting over an hour"], ["quiet", "Quiet"]];
for (const [k, v] of Object.entries(savedDrafts.boardUi || {})) {
  if (!(k in boardUi) || BOARD_KEPT.has(k)) continue;
  if (k === "sel") { if (typeof v === "string") boardUi.sel = v; }
  else if (k === "drawerRect") { if (v && typeof v === "object" && ["x", "y", "w", "h"].every((f) => typeof v[f] === "number" && Number.isFinite(v[f])) && v.w > 0 && v.h > 0) boardUi.drawerRect = { x: v.x, y: v.y, w: v.w, h: v.h }; }
  else if (k === "stateFilter") { if (STATE_FILTERS.some(([x]) => x === v)) boardUi.stateFilter = v; }
  else if (k === "folded") { if (Array.isArray(v)) boardUi.folded = v.filter((x) => typeof x === "string"); }
  else if (typeof v === typeof boardUi[k]) boardUi[k] = v;
}
boardUi.accounts = boardUi.filtersOpen = boardUi.notifOpen = boardUi.chatOpen = false;
const overlayResetPatch = (except = "") => ({
  ...(except === "accounts" ? {} : { accounts: false, accountsProvider: "" }),
  ...(except === "filters" ? {} : { filtersOpen: false }),
  ...(except === "notif" ? {} : { notifOpen: false }),
  ...(except === "chat" ? {} : { chatOpen: false }),
});
const closeAllOverlays = (except = "") => { Object.assign(boardUi, overlayResetPatch(except)); };
let lastMode = "wide", lastWidth = 0, composerOpener = null, scrollDirty = false, mounted = null, drawnKey = "", boardUiSaveQueued = false;
let renderTasksById = new Map(), renderKidsByParent = new Map(), renderLiveSet = new Set(), renderOwnSet = new Set(), renderClosingSet = new Set(), renderRunningWhy = new Map();
const isShown = (n) => n.getClientRects().length > 0, firstShown = (sel) => [...document.querySelectorAll(sel)].find(isShown);
const liveAnnouncer = el("div", { cls: "vh", role: "status", attr: { "aria-live": "polite", "aria-atomic": "true" } });
document.body.append(liveAnnouncer);
const announce = (text) => { if (text) { liveAnnouncer.textContent = ""; queueMicrotask(() => { liveAnnouncer.textContent = text; }); } };
const sinceMs = (t) => parseTs(t.statusAt || t.updatedAt || t.createdAt) || 0;
const waitedLong = (t) => !!t && t.status !== "done" && (columnOf(t) === "review" || columnOf(t) === "needs-input") && Date.now() - sinceMs(t) >= LONG_WAIT_MS;
const activeExtraFilterCount = () => (boardUi.provider ? 1 : 0) + (boardUi.account ? 1 : 0) + (boardUi.stateFilter ? 1 : 0);
const savedBoardUi = () => { const { sel, compose, tab, filter, query, idx, doneOpen, folded, provider, account, stateFilter, chatSeenId, drawerRect } = boardUi; return { sel, compose, tab, filter, query, idx, doneOpen, folded, provider, account, stateFilter, chatSeenId, drawerRect, edition: typeof eaPreferences === "function" ? eaPreferences() : savedDrafts.boardUi?.edition }; };
const saveBoardUi = () => { if (!boardUiSaveQueued) { boardUiSaveQueued = true; queueMicrotask(() => { boardUiSaveQueued = false; vscode.setState({ ...(vscode.getState?.() || {}), boardUi: savedBoardUi() }); }); } };
const setUi = (patch) => { Object.assign(boardUi, patch); saveBoardUi(); render(); };
// Which tasks have their subtasks open (1) or closed (0), for every layout and view of this board.
// A task that is not named shows the ones at work.
const SUBTASKS_KEPT = 500;
const takeSubtasks = (v) => Object.fromEntries(Object.entries(v && typeof v === "object" && !Array.isArray(v) ? v : {}).filter(([id, on]) => /^\d+$/.test(id) && (on === 0 || on === 1)));
function setSubtasksOpen(id, open) {
  const kept = Object.entries(boardUi.subtasks).filter(([k]) => k !== id && (!snapshotReady || renderTasksById.has(k))).slice(1 - SUBTASKS_KEPT);
  boardUi.subtasks = open == null ? Object.fromEntries(kept) : { ...Object.fromEntries(kept), [id]: open ? 1 : 0 };
  if (typeof clearAllLaneAnchors === "function") clearAllLaneAnchors();
  saveBoardPref("subtasks", boardUi.subtasks); render();
}
// Subtasks whose parent, in the same list, is closed. One that needs the user or is open always stays.
function withoutClosed(cards, shut, keep) {
  const byId = new Map(cards.map((t) => [t.id, t]));
  return cards.filter((t) => {
    if (keep(t)) return true;
    const seen = new Set([t.id]);
    for (let p = byId.get(t.parentId); p && !seen.has(p.id); p = byId.get(p.parentId)) { if (shut[p.id] === 0) return false; seen.add(p.id); }
    return true;
  });
}

function openCard(id, { toggle } = {}) {
  const t = renderTasksById.get(id); if (!t) return false;
  if (toggle && boardUi.sel === id) { closeCard(); return true; }
  BoardAgents.leave(); eaVisit(t); setUi({ ...overlayResetPatch(), sel: id, compose: false }); announce(`Opened ${t.title}`); return true;
}
function focusBack(target, away) {
  if (!away) target?.focus();
  else if (!document.activeElement || document.activeElement === document.body) target?.focus({ preventScroll: true });
}
function closeCard({ away = false } = {}) {
  const id = boardUi.sel; setUi({ sel: null }); announce("Closed card");
  if (id) focusBack(firstShown(`[data-focus-key="tt:${cssEsc(id)}"]`), away);
}
function openComposer() {
  const active = document.activeElement;
  if (active && active !== document.body && !composerBox.contains(active)) composerOpener = active;
  setUi({ ...overlayResetPatch(), compose: true, ...(currentMode() === "wide" && currentLook() !== "lanes" ? {} : { sel: null }) });
  if (commandAtLeast("0.12.0") && typeof syncRefine !== "function") ensureRefine().then(() => { if (typeof syncRefine === "function" && boardUi.compose) syncRefine(); });
  promptBox.focus();
}
function closeComposer({ away = false } = {}) {
  if (typeof flushDraft === "function") flushDraft();
  if (typeof peerSync !== "undefined") peerSync?.clearNotice();
  dropDictation("prompt"); const opener = composerOpener; composerOpener = null; setUi({ compose: false });
  focusBack(opener && isShown(opener) ? opener : firstShown('[data-focus-key="new"]'), away);
}
function toggleAccounts(open = !boardUi.accounts, provider = undefined) {
  if (provider !== undefined) open = !(boardUi.accounts && boardUi.accountsProvider === provider && open !== true);
  setUi({ ...(open ? overlayResetPatch("accounts") : {}), accounts: !!open, accountsProvider: !open ? "" : provider !== undefined ? provider : boardUi.accounts ? boardUi.accountsProvider : "" });
}

const knownLook = (name) => (LOOK_NAMES.includes(name) && LOOK_IMPLS[name] ? name : null);
const sharedLook = () => knownLook(state.look?.layout) || "control";
const inTab = document.body.dataset.view === "editor";
const tabLook = () => knownLook(state.look?.parts?.["layout.tab"]);
let boardPreview = null;
const wantedLook = () => {
  const tab = inTab ? state.look?.parts?.["layout.tab"] : "";
  const raw = boardPreview?.layout || (isKnownLayout(tab) ? tab : "") || state.look?.layout || "control";
  return isKnownLayout(raw) ? raw : "control";
};
const currentLook = () => boardPreview?.layout && LOOK_IMPLS[boardPreview.layout] ? boardPreview.layout : (inTab && tabLook()) || sharedLook();
const currentMode = () => { if (!lastWidth && boardRoot.clientWidth) { lastWidth = boardRoot.clientWidth; lastMode = lastWidth < narrowBelow() ? "narrow" : "wide"; } return lastMode; };
const registerLook = (name, impl) => { LOOK_IMPLS[name] = impl; };

let cardSearchText = new WeakMap(), searchTextRev = -1;
function matchesQuery(t, words) {
  if (searchTextRev !== modelsRev) { searchTextRev = modelsRev; cardSearchText = new WeakMap(); }
  let text = cardSearchText.get(t);
  if (text === undefined) cardSearchText.set(t, text = [t.title, "#" + t.id, t.account, agentModel(t), STATUS_INFO[columnOf(t)].word, providerLabel(t), t.line, t.prompt].filter(Boolean).join("\n").toLowerCase());
  // Six characters of a session's id, as an open card shows them, or more. Fewer would match nearly every id.
  const session = (t.sessionId || "").toLowerCase(), plain = session.replace(/[^a-z0-9]/g, "");
  return words.every((w) => text.includes(w) || (w.length >= 6 && (session.includes(w) || plain.includes(w))));
}
const treeToneOf = (id) => { let h = 2166136261; for (let i = 0; i < id.length; i++) h = Math.imul(h ^ id.charCodeAt(i), 16777619); return (h >>> 0) % TREE_TONE_COUNT; };
const pushMap = (m, k, v) => (m.get(k) || m.set(k, []).get(k)).push(v);

function buildTreeIndex(tasks) {
  const byId = new Map(tasks.map((t) => [t.id, t])), rootOf = new Map(), ancOf = new Map(), fam = new Map(), descOf = new Map(), index = new Map();
  for (const t of tasks) {
    const chain = [], seen = new Set([t.id]); let cur = t, cycle = null;
    while (cur.parentId && byId.has(cur.parentId)) { if (seen.has(cur.parentId)) { cycle = [...seen]; break; } cur = byId.get(cur.parentId); seen.add(cur.id); chain.push(cur); }
    const rootId = cycle ? cycle.slice().sort()[0] : cur.id, ancestors = chain.reverse().map((a) => ({ id: a.id, title: a.title }));
    rootOf.set(t.id, rootId); ancOf.set(t.id, ancestors); fam.set(rootId, (fam.get(rootId) || 0) + 1);
    for (const a of ancestors) pushMap(descOf, a.id, t);
  }
  for (const t of tasks) {
    const rootId = rootOf.get(t.id), inTree = (fam.get(rootId) || 0) > 1, ancestors = ancOf.get(t.id) || [], parent = ancestors.at(-1), desc = descOf.get(t.id) || [];
    index.set(t.id, { rootId: inTree ? rootId : "", rootTitle: inTree ? (byId.get(rootId)?.title || "") : "", tone: inTree ? treeToneOf(rootId) : -1, parentId: parent?.id || "", parentTitle: parent?.title || "", ancestors, totalKids: desc.length, kidSummary: desc.length ? desc.slice(0, 6).map((d) => d.title).join(", ") + (desc.length > 6 ? `, +${desc.length - 6}` : "") : "" });
  }
  return index;
}
function localTreeLayout(cards, treeIndex) {
  const info = new Map(); if (!cards?.length) return info;
  const stack = [], attached = new Map(), nodes = [];
  for (const t of cards) {
    while (stack.length && stack[stack.length - 1].id !== t.parentId) stack.pop();
    const pe = stack[stack.length - 1] || null, depth = pe ? pe.node.depth + 1 : 0, g = treeIndex?.get(t.id), rootId = g?.rootId || (pe ? (pe.node.rootId || pe.id) : "");
    const node = { id: t.id, depth, localParentId: pe?.id || "", isLast: true, hasLocalKids: false, guides: [], rootId, rootTitle: g?.rootTitle || "", tone: g ? g.tone : (rootId ? treeToneOf(rootId) : -1), parentId: g?.parentId || pe?.id || "", parentTitle: g?.parentTitle || "", ancestors: g?.ancestors || [], totalKids: g?.totalKids || 0, kidSummary: g?.kidSummary || "", detached: !!(g?.parentId && depth === 0) };
    if (pe) { pe.node.hasLocalKids = true; pushMap(attached, pe.id, node); }
    stack.push({ id: t.id, node }); info.set(t.id, node); nodes.push(node);
  }
  for (const list of attached.values()) for (let i = 0; i < list.length; i++) list[i].isLast = i === list.length - 1;
  for (const n of nodes) if (n.depth > 1) { const p = info.get(n.localParentId); n.guides = p ? [...p.guides, !p.isLast] : []; }
  return info;
}
const taskTreeInfo = (t) => (t && cachedBoardModel?.treeIndex?.get(t.id)) || null;
const treeSig = (tr) => !tr ? "" : `${tr.depth}:${tr.isLast ? 1 : 0}${tr.hasLocalKids ? 1 : 0}${tr.detached ? 1 : 0}:${tr.guides.map((g) => (g ? 1 : 0)).join("")}:${tr.rootId}:${tr.tone}:${tr.totalKids}:${tr.kidSummary}:${tr.ancestors.map((a) => `${a.id}:${a.title}`).join("\0")}`;

function orderedCards(key, cards) {
  const newest = (a, b) => b.updatedAt - a.updatedAt || b.n - a.n, oldest = (a, b) => a.n - b.n, oldestLead = key === "queued" || key === "running", hand = boardUi.order[key];
  const sorted = BoardOrder.arrange([...cards].sort(oldestLead ? oldest : newest), hand, oldestLead), inLane = new Set(cards.map((t) => t.id)), kidsOf = new Map(), out = [], seen = new Set();
  for (const t of sorted) if (t.parentId && inLane.has(t.parentId)) pushMap(kidsOf, t.parentId, t);
  const place = (t) => { if (seen.has(t.id)) return; seen.add(t.id); out.push(t); for (const k of BoardOrder.arrange((kidsOf.get(t.id) || []).sort(oldest), hand, true)) place(k); };
  for (const t of sorted) if (!(t.parentId && inLane.has(t.parentId))) place(t);
  for (const t of sorted) place(t);
  return out;
}

let cachedBoardModel = null, cachedBoardModelDeps = null;
function boardModel(look, mode) {
  const tasks = state.tasks || [], agRunRev = typeof BoardAgents === "object" ? BoardAgents.runningRev || 0 : 0;
  const deps = [look, mode, boardTasksRev, agRunRev, snapshotReady, boardUi.query, boardUi.provider, boardUi.account, boardUi.stateFilter, boardUi.order, boardUi.subtasks, Object.values(boardUi.subtasks).includes(0) ? boardUi.sel : null, Math.floor(Date.now() / 60_000), modelsRev];
  if (cachedBoardModel && sameRefs(deps, cachedBoardModelDeps)) { const open = renderTasksById.get(boardUi.sel) || null; return cachedBoardModel.open === open && cachedBoardModel.tasks === tasks ? cachedBoardModel : (cachedBoardModel = { ...cachedBoardModel, tasks, open }); }
  const words = boardUi.query ? String(boardUi.query).toLowerCase().split(/\s+/).filter(Boolean) : [], treeIndex = buildTreeIndex(tasks), buckets = Object.create(null);
  for (const k of STATUS_ORDER) buckets[k] = { cards: [], total: 0 };
  for (const t of tasks) {
    const b = buckets[columnOf(t)]; if (!b) continue; b.total++;
    if ((boardUi.provider && providerKey(t) !== boardUi.provider) || (boardUi.account && t.account !== boardUi.account) || (words.length && !matchesQuery(t, words))
      || (boardUi.stateFilter === "waited" && !waitedLong(t)) || (boardUi.stateFilter === "quiet" && !quietSince(t)) || (boardUi.stateFilter === "waiting" && columnOf(t) !== "needs-input")) continue;
    b.cards.push(t);
  }
  const byKey = Object.create(null), counts = { all: 0 };
  const sought = !!(words.length || activeExtraFilterCount()), keep = (t) => sought || t.id === boardUi.sel || columnOf(t) === "needs-input";
  // `all` is every card of the group, which is what is counted; `cards` leaves out closed subtasks.
  const groups = STATUS_ORDER.map((k) => { const all = orderedCards(k, buckets[k].cards), g = (byKey[k] = { key: k, word: STATUS_INFO[k].word, all, cards: withoutClosed(all, boardUi.subtasks, keep), total: buckets[k].total }); counts[k] = all.length; counts.all += all.length; return g; });
  cachedBoardModelDeps = deps;
  return (cachedBoardModel = { look, mode, tasks, groups, byKey, kidOf: new Set(), treeIndex, counts, queue: [...byKey["needs-input"].all, ...byKey.review.all], open: renderTasksById.get(boardUi.sel) || null, empty: snapshotReady && !tasks.length, none: tasks.length > 0 && !counts.all, setup: false });
}
const groupsFor = (m, f) => (f === "all" ? m.groups : [m.byKey[f]].filter(Boolean));

function summarySig(t, { kid = false, narrow = false, tree = null } = {}) {
  const id = t.id, col = columnOf(t), rw = runningWhyOf(t), agRun = typeof BoardAgents === "object" && BoardAgents.runningCount ? BoardAgents.runningCount(id) : 0;
  const cf = typeof conflictOf === "function" ? conflictOf(t) : null, pf = state.pendingFinishes?.[id], stopped = typeof finishStopped === "function" ? finishStopped(t) : null;
  return [
    taskRawSig(t), `col:${col}`, rw && `rw:${rw.kind}:${rw.count || 0}`, agRun > 0 && `ar:${agRun}`,
    `${boardUi.sel === id ? 1 : 0}${kid ? 1 : 0}${narrow ? 1 : 0}${renderOwnSet.has(id) ? 1 : 0}${state.occupied < state.limit ? 1 : `f${state.limit}`}${state.trusted ? 1 : 0}`, state.command || "",
    detailRevs.has(id) && `dt${detailRevs.get(id)}`,
    state.cardClick === "card" && "click", `p${partsSig()}`, BoardTheme.cardsKey() && `d${BoardTheme.cardsKey()}`, (t.model || t.effort || t.permission) && `m${modelsRev}`, quietSince(t) && "quiet", tree && `tr${treeSig(tree)}`,
    t.state === "queued" && !t.ready && `w${waitsFor(t).join(",")}`, t.schedule && `sch${scheduleDue(t) ? 1 : 0}${commandTime(t.schedule.at)}|${scheduleHeldWhy(t)}`,
    (t.openedBy || t.delegatedUnder) && `dg${renderTasksById.has(t.openedBy) ? 1 : 0}${renderTasksById.has(t.delegatedUnder) ? 1 : 0}`,
    delegating() && `dl${delegationRevs.get(id) || 0}:${delegationSeen.get(id) || 0}`,
    t.isolated && (columnOf(t) === "review" || columnOf(t) === "needs-input") && `fp${finishPush()}${pruneWorktreeOnFinish() ? 1 : 0}`,
    typeof BoardPr === "object" && BoardPr.rev(id) && `pr${BoardPr.rev(id)}`,
    t.state === "done" && grading() && "grade",
    renderClosingSet.has(id) && "closing",
    state.finishing?.[id] && `fin:${state.finishing[id]}`,
    !!pf && `pfin:${pf.onto || ""}:${(pf.files || []).join(",")}:${pf.attempt || 0}`,
    stopped && `finerr:${stopped.at || 1}`,
    state.addonSlotsRev && `as${state.addonSlotsRev}`,
    cf && `cf:${(cf.conflicts_with_main || []).join(",")}|cp:${(cf.conflicts_with || []).map((p) => `${p.id}:${(p.files || []).join(",")}`).join(";")}`,
  ].filter((x) => x !== false && x !== undefined && x !== "").join("|");
}
const openPrompts = new Set(), showAll = new Set(), detailOpen = new Set(), briefOpen = new Set(), turnsAll = new Set();
function openCardSig(t, { brief = false, nohead = false, pagerSig = "", sSig = undefined } = {}) {
  const id = t.id, tree = taskTreeInfo(t), agent = BoardAgents.sig(id);
  if (agent) return agent;
  const actEv = partValue("open.activity") === "hidden" ? "" : (t._evSig || "");
  return `${sSig ?? summarySig(t)}|ev${actEv}|${brief ? 1 : 0}${nohead ? 1 : 0}|${pagerSig}|${tree ? treeSig({ depth: 0, guides: [], ...tree }) : ""}|ui:${openPrompts.has(id) ? 1 : 0}${showAll.has(id) ? 1 : 0}${detailOpen.has(id) ? 1 : 0}${briefOpen.has(id) ? 1 : 0}${turnsAll.has(id) ? 1 : 0}|v${state.command || ""}|d${detailRevs.get(id) || 0}|c${changesRevs.get(id) || 0}|r${state.readsItself ? 1 : 0}|g${rawHash(state.goals?.[id] || null)}|ag${BoardAgents.has(id) ? 1 : 0}:${BoardAgents.runningCount?.(id) || 0}|sw${BoardAgents.swarmSig?.(id, t.swarm) || ""}|pl${state.codexPanel || ""}:${state.grokPanel || ""}|ct${rawHash(cardTermSettings())}`;
}

function reconcileChildren(c, nodes, after = null, end = null) {
  const kept = new Set(nodes); let removed = 0, cur = after ? after.nextSibling : c.firstChild;
  while (cur && cur !== end) { const next = cur.nextSibling; if (!kept.has(cur)) { cur.remove(); removed++; } cur = next; }
  if (removed > 1) scrollDirty = true;
  cur = after ? after.nextSibling : c.firstChild;
  for (const w of nodes) { if (cur === w) cur = cur.nextSibling; else c.insertBefore(w, cur || end); }
}
function reconcileKeyed(c, items, keyFn, sigFn, renderFn, after = null, end = null) {
  const cache = c._rk || (c._rk = new Map()), next = new Map(), nodes = new Array(items.length); let allHit = items.length === cache.size;
  for (let i = 0; i < items.length; i++) { const it = items[i], k = keyFn(it), s = sigFn(it), prev = cache.get(k); nodes[i] = prev && prev.sig === s && prev.node.parentNode === c ? prev.node : (allHit = false, renderFn(it)); next.set(k, { node: nodes[i], sig: s }); }
  if (allHit) { let cur = after ? after.nextSibling : c.firstChild, ok = true; for (const n of nodes) { if (cur !== n) { ok = false; break; } cur = cur.nextSibling; } if (ok && cur === end) { c._rk = next; return; } }
  reconcileChildren(c, nodes, after, end); c._rk = next;
}
function memoCard(c, t, opts = {}, fallbackFn = null, fallbackKey = "") {
  if (!t) {
    c._mc = null;
    if (c._mFallback !== fallbackKey || (c._mFallbackLen > 0 && !c.childNodes.length)) { const ns = fallbackFn ? fallbackFn() : []; c.replaceChildren(...ns); c._mFallback = fallbackKey; c._mFallbackLen = ns.length; scrollDirty = true; }
    return;
  }
  const agent = !!BoardAgents.sig(t.id), sSig = agent ? "" : summarySig(t), sig = openCardSig(t, { ...opts, sSig }), prev = c._mc;
  if (prev && prev.id === t.id && prev.sig === sig && prev.node.parentNode === c) { noteVisibleCard(t); return; }
  if (prev && prev.id === t.id && !prev.agent && !agent && !opts.wrap && prev.node.parentNode === c && typeof patchOpenCard === "function" && patchOpenCard(prev.node, t, { ...opts, sSig })) {
    prev.sig = sig; c._mFallback = null; c._mFallbackLen = 0; return;
  }
  const node = opts.wrap ? opts.wrap(card(t, { ...opts, sSig })) : card(t, { ...opts, sSig });
  c.replaceChildren(node); c._mc = { id: t.id, sig, node, agent }; c._mFallback = null; c._mFallbackLen = 0; scrollDirty = true;
}
const syncChildren = (p, d) => { if (p.childNodes.length === d.length && d.every((n, i) => p.childNodes[i] === n)) return; scrollDirty = true; reconcileChildren(p, d); };
const trackScrollRegions = (rs) => { for (const n of rs) if (!n._scrollTracked) { n._scrollTracked = true; n._scrollTop = 0; n.addEventListener("scroll", () => { n._scrollTop = n.scrollTop; }, { passive: true }); } };
function keepScroll(fn) {
  const kept = [];
  for (const n of mounted?.scrollRegions || boardRoot.querySelectorAll("[data-scroll]")) { if (n.hidden || n.closest?.("[hidden]")) { n._scrollTop = 0; continue; } const top = n._scrollTracked ? (n._scrollTop || 0) : n.scrollTop; if (top > 0) kept.push([n, n.dataset.scroll, top]); }
  scrollDirty = false; fn(); if (!scrollDirty || !kept.length) return;
  for (const [orig, key, top] of kept) { const n = orig.isConnected ? orig : boardRoot.querySelector(`[data-scroll="${cssEsc(key)}"]`); if (n && !n.hidden && !n.closest?.("[hidden]") && n.scrollTop !== top) n.scrollTop = n._scrollTop = top; }
}
// A control with no key of its own is found again by what it is called, in the same card or place.
const focusAlike = (n) => {
  const home = (e) => { const c = e.closest("[data-task], [data-id]"); return c ? c.dataset.task || c.dataset.id : ""; }, name = (e) => e.getAttribute("aria-label") || e.textContent.trim().slice(0, 80);
  const own = [n.tagName, name(n), home(n)], all = () => (own[1] ? [...boardRoot.querySelectorAll(n.tagName)].filter((e) => !e.dataset.focusKey && name(e) === own[1] && home(e) === own[2] && !e.closest("[hidden]")) : []);
  const at = all().indexOf(n);
  return () => (at < 0 ? null : all()[at] || null);
};
function keepFocus(fn) {
  const active = document.activeElement;
  if (!active || active === document.body || !document.hasFocus()) { fn(); return; }
  const key = active.dataset?.focusKey, sel = typeof active.selectionStart === "number" ? [active.selectionStart, active.selectionEnd, active.selectionDirection] : null;
  const alike = !key && /^(BUTTON|SUMMARY|SELECT)$/.test(active.tagName) && boardRoot.contains(active) ? focusAlike(active) : null;
  fn();
  if (document.activeElement === active) return;
  const target = active.isConnected ? active : key ? firstShown(`[data-focus-key="${cssEsc(key)}"]`) : alike?.();
  if (!target) return;
  target.focus({ preventScroll: true });
  if (sel && typeof target.selectionStart === "number") { try { target.setSelectionRange(...sel); } catch {} }
}

const showLayer = (n, on) => { n.hidden = !on; };
const layerPopover = (ariaLabel, scroll) => el("div", { cls: "pop", role: "dialog", ariaLabel, hidden: true, data: { scroll } });
const layerModal = (ariaLabel, scroll) => ({ shade: el("div", { cls: "shade", hidden: true }), box: el("div", { cls: "pop modal", role: "dialog", ariaLabel, hidden: true, data: { scroll }, attr: { "aria-modal": "true" } }) });
const DRAWER_EDGES = ["n", "s", "e", "w", "ne", "nw", "se", "sw"];
function clampDrawerRect(rect, hostW, hostH) {
  const minW = Math.min(260, hostW), minH = Math.min(180, hostH);
  const w = Math.max(minW, Math.min(Math.round(rect.w), hostW));
  const h = Math.max(minH, Math.min(Math.round(rect.h), hostH));
  const x = Math.max(0, Math.min(Math.round(rect.x), Math.max(0, hostW - w)));
  const y = Math.max(0, Math.min(Math.round(rect.y), Math.max(0, hostH - h)));
  return { x, y, w, h };
}
function drawerHostSize() {
  const fr = boardRoot.getBoundingClientRect(), s = uiScale() || 1;
  return { fr, s, hostW: Math.max(0, Math.floor(fr.width / s)), hostH: Math.max(0, Math.floor(fr.height / s)) };
}
function drawerCurrentRect(drawerEl, fr, s) {
  const r = drawerEl.getBoundingClientRect();
  return { x: (r.left - fr.left) / s, y: (r.top - fr.top) / s, w: r.width / s, h: r.height / s };
}
function placeDrawer(drawerEl = boardRoot.querySelector(".drawer")) {
  if (!drawerEl || drawerEl.hidden) return;
  const { hostW, hostH } = drawerHostSize();
  if (!hostW || !hostH) return;
  const resetBtn = drawerEl.querySelector(".dr-reset");
  if (!boardUi.drawerRect) {
    drawerEl.classList.remove("dr-float", "dr-sized");
    drawerEl.style.left = drawerEl.style.top = drawerEl.style.right = drawerEl.style.bottom = drawerEl.style.width = drawerEl.style.height = drawerEl.style.maxWidth = drawerEl.style.maxHeight = "";
    if (resetBtn) resetBtn.hidden = true;
    return;
  }
  const c = clampDrawerRect(boardUi.drawerRect, hostW, hostH);
  drawerEl.classList.add("dr-float", "dr-sized");
  drawerEl.style.left = `${c.x}px`; drawerEl.style.top = `${c.y}px`;
  drawerEl.style.right = "auto"; drawerEl.style.bottom = "auto";
  drawerEl.style.width = `${c.w}px`; drawerEl.style.height = `${c.h}px`;
  drawerEl.style.maxWidth = `${hostW}px`; drawerEl.style.maxHeight = `${hostH}px`;
  if (resetBtn) resetBtn.hidden = false;
}
function layerDrawer(ariaLabel, scroll, narrow, onClose) {
  const close = button(narrow ? "Board" : "Close", onClose, "Close this card and return to the board (Escape).", "b-ghost", narrow ? "left" : "x"); close.dataset.focusKey = "close";
  const move = el("button", { type: "button", cls: "b b-ghost dr-move", ariaLabel: "Move card. Drag or use arrow keys to move. Press Home or 0 to reset.", title: "Drag to move card, or use arrow keys. Double-click bar to reset." }, el("span", { attr: { "aria-hidden": "true" }, text: "⋮⋮" }));
  const reset = button("Reset", () => { boardUi.drawerRect = null; saveBoardUi(); placeDrawer(drawerEl); announce("Card reset to fit tab"); }, "Reset card size and position to fit the tab", "b-ghost");
  reset.classList.add("dr-reset"); reset.hidden = true;
  const bar = el("div", { cls: "dr-bar" }, close, move, reset);
  const body = el("div", { cls: "dr-body", data: { scroll } });
  const edges = DRAWER_EDGES.map((edge) => el("div", { cls: "dr-edge", data: { edge }, attr: { "aria-hidden": "true" } }));
  const drawerEl = el("aside", { cls: "drawer", role: "dialog", ariaLabel, hidden: true }, bar, body, ...edges);
  const isBarHandle = (t) => !t?.closest?.("button:not(.dr-move), input, select, a, summary");
  const resetDrawer = () => { if (!boardUi.drawerRect) return; boardUi.drawerRect = null; saveBoardUi(); placeDrawer(drawerEl); announce("Card reset to fit tab"); };
  move.addEventListener("keydown", (e) => {
    if (e.key === "Home" || e.key === "0") { e.preventDefault(); resetDrawer(); return; }
    const dirs = { ArrowLeft: [-1, 0, "left"], ArrowRight: [1, 0, "right"], ArrowUp: [0, -1, "up"], ArrowDown: [0, 1, "down"] };
    const d = dirs[e.key]; if (!d) return;
    e.preventDefault();
    const { fr, s, hostW, hostH } = drawerHostSize(); if (!hostW || !hostH) return;
    const step = e.shiftKey ? 48 : 15, cur = boardUi.drawerRect || drawerCurrentRect(drawerEl, fr, s);
    boardUi.drawerRect = clampDrawerRect({ ...cur, x: cur.x + d[0] * step, y: cur.y + d[1] * step }, hostW, hostH);
    saveBoardUi(); placeDrawer(drawerEl); announce(`Card moved ${d[2]}`);
  });
  bar.addEventListener("dblclick", (e) => { if (isBarHandle(e.target)) resetDrawer(); });
  bar.addEventListener("pointerdown", (e) => {
    if (e.button !== 0 || !isBarHandle(e.target)) return;
    const { fr, s, hostW, hostH } = drawerHostSize(); if (!hostW || !hostH) return;
    const start = drawerCurrentRect(drawerEl, fr, s), sx = e.clientX, sy = e.clientY;
    let moved = false;
    const onMove = (ev) => {
      const dx = (ev.clientX - sx) / s, dy = (ev.clientY - sy) / s;
      if (!moved && Math.hypot(dx, dy) < 3) return;
      if (!moved) { moved = true; boardRoot.dataset.gesture = "move"; try { bar.setPointerCapture?.(e.pointerId); } catch {} }
      boardUi.drawerRect = clampDrawerRect({ ...start, x: start.x + dx, y: start.y + dy }, hostW, hostH);
      placeDrawer(drawerEl);
    };
    const onEnd = () => {
      bar.removeEventListener("pointermove", onMove);
      bar.removeEventListener("pointerup", onEnd);
      bar.removeEventListener("pointercancel", onEnd);
      bar.removeEventListener("lostpointercapture", onEnd);
      document.removeEventListener("pointermove", onMove);
      document.removeEventListener("pointerup", onEnd);
      document.removeEventListener("pointercancel", onEnd);
      if (moved) { delete boardRoot.dataset.gesture; saveBoardUi(); announce("Card moved"); }
    };
    bar.addEventListener("pointermove", onMove);
    bar.addEventListener("pointerup", onEnd);
    bar.addEventListener("pointercancel", onEnd);
    bar.addEventListener("lostpointercapture", onEnd);
    document.addEventListener("pointermove", onMove);
    document.addEventListener("pointerup", onEnd);
    document.addEventListener("pointercancel", onEnd);
  });
  for (const edgeEl of edges) {
    const edge = edgeEl.dataset.edge;
    edgeEl.addEventListener("pointerdown", (e) => {
      if (e.button !== 0) return;
      e.preventDefault(); e.stopPropagation();
      const { fr, s, hostW, hostH } = drawerHostSize(); if (!hostW || !hostH) return;
      const start = drawerCurrentRect(drawerEl, fr, s), sx = e.clientX, sy = e.clientY;
      const minW = Math.min(260, hostW), minH = Math.min(180, hostH);
      const right = start.x + start.w, bottom = start.y + start.h;
      boardRoot.dataset.gesture = "resize";
      boardRoot.style.setProperty("--gesture-cursor", getComputedStyle(edgeEl).cursor || "nwse-resize");
      try { edgeEl.setPointerCapture?.(e.pointerId); } catch {}
      let resized = false;
      const onMove = (ev) => {
        const dx = (ev.clientX - sx) / s, dy = (ev.clientY - sy) / s;
        let { x, y, w, h } = start;
        if (edge.includes("e")) w = Math.max(minW, Math.min(start.w + dx, hostW - start.x));
        if (edge.includes("w")) { x = Math.max(0, Math.min(start.x + dx, right - minW)); w = right - x; }
        if (edge.includes("s")) h = Math.max(minH, Math.min(start.h + dy, hostH - start.y));
        if (edge.includes("n")) { y = Math.max(0, Math.min(start.y + dy, bottom - minH)); h = bottom - y; }
        resized = true;
        boardUi.drawerRect = clampDrawerRect({ x, y, w, h }, hostW, hostH);
        placeDrawer(drawerEl);
      };
      const onEnd = () => {
        edgeEl.removeEventListener("pointermove", onMove);
        edgeEl.removeEventListener("pointerup", onEnd);
        edgeEl.removeEventListener("pointercancel", onEnd);
        edgeEl.removeEventListener("lostpointercapture", onEnd);
        document.removeEventListener("pointermove", onMove);
        document.removeEventListener("pointerup", onEnd);
        document.removeEventListener("pointercancel", onEnd);
        delete boardRoot.dataset.gesture;
        boardRoot.style.removeProperty("--gesture-cursor");
        if (resized) { saveBoardUi(); announce("Card resized"); }
      };
      edgeEl.addEventListener("pointermove", onMove);
      edgeEl.addEventListener("pointerup", onEnd);
      edgeEl.addEventListener("pointercancel", onEnd);
      edgeEl.addEventListener("lostpointercapture", onEnd);
      document.addEventListener("pointermove", onMove);
      document.addEventListener("pointerup", onEnd);
      document.addEventListener("pointercancel", onEnd);
    });
  }
  return { el: drawerEl, body };
}
const pageBar = (onBack) => { const b = button("Board", onBack, "Return to the board list (Escape).", "b-ghost", "left"); b.dataset.focusKey = "back"; return el("div", { cls: "page-bar" }, b); };
function mountLookLayers(mode, { composer = "popover", label = "Card", onClose = () => closeCard() } = {}) {
  const drawer = layerDrawer(label, "drawer", mode !== "wide", onClose);
  const body = el("div", { cls: "pop-body", data: { scroll: "cmp" } }, composerBox);
  if (composer === "modal") {
    const modal = layerModal("New task", "cmp");
    modal.box.removeAttribute("data-scroll"); modal.box.append(body);
    return { drawer, modal, layers: [modal.shade, modal.box] };
  }
  const pop = layerPopover("New task", "cmp");
  pop.classList.add("cmp-pop"); pop.removeAttribute("data-scroll"); pop.append(body);
  return { drawer, composer: pop };
}
function syncLookLayers(slots, model) {
  const openId = model.open?.id ?? null, cardChanged = openId !== slots.lastOpenId, composeOpened = !!boardUi.compose && !slots.wasComposeOpen;
  slots.lastOpenId = openId; slots.wasComposeOpen = !!boardUi.compose;
  memoCard(slots.drawer.body, model.open, {}, null, "closed");
  showLayer(slots.drawer.el, !!model.open);
  if (model.open) placeDrawer(slots.drawer.el);
  if (cardChanged) resetScroll(slots.drawer.body);
  showLayer(slots.composer, boardUi.compose);
  if (composeOpened) resetScroll(slots.composer.querySelector(".pop-body"));
}

const boardRoot = el("div", { cls: "vs", id: "board" }); document.body.classList.add("has-vs"); document.body.append(boardRoot);
const newerText = el("span", {}); let newerDismissed = "";
const newerBar = el("div", { cls: "vs newer-bar", role: "status", hidden: true }, el("div", { cls: "note info" }, icon("refresh"), el("div", { cls: "note-body" }, newerText),
  button("Restart extensions…", () => send("restartExtensions"), "Restart every extension in this window, so it runs the newer sidebar. The editor says what that does and asks first. Terminals keep running.", "b-sec"),
  iconButton("Dismiss", "x", () => { newerDismissed = state.newer; syncNewer(); })));
boardRoot.before(newerBar);
const syncNewer = () => { const n = typeof state.newer === "string" ? state.newer : "", r = typeof state.sidebar === "string" ? state.sidebar : ""; setText(newerText, n ? `Sidebar ${n} is installed. This window still runs ${r || "an older one"}.` : ""); newerBar.hidden = !n || n === newerDismissed; };

let searchInputRaf;
const searchInput = el("input", { id: "board-search", type: "search", placeholder: "Search cards", title: "Filter cards by title, prompt text, or task number. Press Escape to clear.", value: boardUi.query,
  on: { input: () => { boardUi.query = searchInput.value; saveBoardUi(); if (searchInputRaf === undefined) searchInputRaf = requestAnimationFrame(() => { searchInputRaf = undefined; render(); }); },
    keydown: (e) => { if (e.key === "Escape" && searchInput.value) { e.preventDefault(); searchInput.value = ""; setUi({ query: "" }); } } } });
const filterProviderBox = choose("Filter by provider", [["", "All providers"], ...AGENT_PROVIDERS, ["none", "Terminal only"]], "Show only cards assigned to one AI provider, or plain Terminal tasks.");
const filterAccountBox = choose("Filter by account", [["", "All accounts"]], "Show only cards assigned to one logged-in account.");
const filterStateBox = choose("Filter by state", STATE_FILTERS, "Show only cards that need you, have waited for you over an hour, or whose session has gone quiet.");
const stateFilterWord = (k) => [...filterStateBox.options].find((o) => o.value === k)?.textContent || k;
filterProviderBox.onchange = () => setUi({ provider: filterProviderBox.value }); filterAccountBox.onchange = () => setUi({ account: filterAccountBox.value }); filterStateBox.onchange = () => setUi({ stateFilter: filterStateBox.value });
for (const [id, box] of [["filter.agent", filterProviderBox], ["filter.account", filterAccountBox], ["filter.state", filterStateBox]]) asPart(id, box);
const wsFiltered = () => (Entomatica.capture()?.filter ?? "all") !== "all";
const clearFiltersBtn = button("Clear filters", () => { searchInput.value = ""; Entomatica.restore({ ...Entomatica.capture(), filter: "all" }); setUi({ provider: "", account: "", stateFilter: "", query: "", filter: "all" }); }, "Clear search text and reset all active filters.", "b-ghost");
const popSearchSlot = el("div", { cls: "flt-find" }), filterToggleCount = el("span", { cls: "flt-n", hidden: true });
const filterPop = el("div", { cls: "pop flt-pop", role: "dialog", ariaLabel: "Filters", hidden: true, data: { scroll: "filters" } },
  el("div", { cls: "flt-head" }, el("strong", { text: "Filters" }), clearFiltersBtn, iconButton("Close", "x", () => setUi({ filtersOpen: false }))),
  popSearchSlot, el("div", { cls: "flt-grid" }, filterProviderBox, filterAccountBox, filterStateBox),
  el("p", { cls: "muted flt-hint", text: "Shortcuts: J / K move between cards, Enter opens, P peeks, Esc closes" }));
const filterToggle = el("button", { type: "button", cls: "flt-btn", ariaLabel: "Filters", title: "Show or hide extra filters for provider, account and state.", data: { focusKey: "filters-toggle" }, attr: { "aria-expanded": "false" }, onclick: (e) => { e.stopPropagation(); const open = !boardUi.filtersOpen; setUi({ ...(open ? overlayResetPatch("filters") : {}), filtersOpen: open }); } }, icon("filter"), filterToggleCount);
const searchBox = el("div", { cls: "find" }, el("label", { cls: "vh", htmlFor: "board-search", text: "Search cards" }), icon("search"), searchInput, filterToggle);
let lastFilterAccs, lastFilterTasks, lastFilterReady = false, lastFilterUi = "";
function syncFiltersUi() {
  if (lastFilterAccs !== state.accounts || lastFilterTasks !== state.tasks || lastFilterReady !== snapshotReady) {
    lastFilterAccs = state.accounts; lastFilterTasks = state.tasks; lastFilterReady = snapshotReady;
    const names = [...new Set([...(state.accounts || []).map((a) => a.name), ...(state.tasks || []).map((t) => t.account)].filter(Boolean))], key = JSON.stringify(names);
    if (filterAccountBox.dataset.list !== key) { fillSelect(filterAccountBox, [["", "All accounts"], ...names.map((a) => [a, a])]); filterAccountBox.dataset.list = key; lastFilterUi = ""; }
    if (snapshotReady && boardUi.account && !names.includes(boardUi.account)) boardUi.account = "";
  }
  const uiKey = `${boardUi.provider}|${boardUi.account}|${boardUi.stateFilter}|${boardUi.query}|${boardUi.filter}|${boardUi.filtersOpen ? 1 : 0}${wsFiltered() ? 1 : 0}`;
  if (uiKey === lastFilterUi) return;
  lastFilterUi = uiKey;
  filterProviderBox.value = boardUi.provider || ""; filterAccountBox.value = boardUi.account || ""; filterStateBox.value = boardUi.stateFilter || "";
  if (searchInput.value !== boardUi.query && document.activeElement !== searchInput) searchInput.value = boardUi.query;
  const n = activeExtraFilterCount();
  filterToggleCount.textContent = String(n); filterToggleCount.hidden = !n; filterToggle.classList.toggle("on", n > 0 || boardUi.filtersOpen);
  filterToggle.setAttribute("aria-expanded", String(boardUi.filtersOpen)); clearFiltersBtn.disabled = !n && !boardUi.query && boardUi.filter === "all" && !wsFiltered();
}
// The popover borrows the search box where the look shows none, and gives it back when it closes.
const searchHome = document.createComment("search");
function borrowSearch() {
  if (searchBox.parentNode === popSearchSlot) return;
  if (searchBox.parentNode) searchBox.replaceWith(searchHome);
  popSearchSlot.append(searchBox);
}
function placeFilters(force = false) {
  showLayer(filterPop, boardUi.filtersOpen);
  if (!boardUi.filtersOpen) { filterPop._placeKey = ""; if (searchHome.isConnected && searchBox.parentNode === popSearchSlot) searchHome.replaceWith(searchBox); return; }
  const pk = `${currentLook()}|${currentMode()}|${lastWidth}|${uiScale()}|${searchBox.parentNode === popSearchSlot ? 1 : 0}`;
  if (!force && filterPop._placeKey === pk) return;
  filterPop._placeKey = pk;
  if (searchBox.parentNode !== popSearchSlot && isShown(searchBox)) { clampPopup(filterPop, searchBox, boardRoot, { gap: 4, align: "left", margin: 8 }); return; }
  filterPop.style.top = "8px"; filterPop.style.left = `${Math.max(8, Math.round((boardRoot.getBoundingClientRect().width / uiScale() - 280) / 2))}px`; filterPop.style.right = filterPop.style.bottom = "";
}
const openSearch = () => { if (!isShown(searchBox)) { borrowSearch(); setUi({ ...overlayResetPatch("filters"), filtersOpen: true, compose: false }); } searchInput.focus(); searchInput.select(); };

const noticeText = el("span", {});
const noticeBox = el("div", { cls: "note err", role: "status", hidden: true }, icon("alert"), el("div", { cls: "note-body" }, noticeText), iconButton("Dismiss", "x", () => setUi({ dismissed: noticeText.textContent })));
function syncNotice() {
  const text = state.error || (state.trusted === false ? "This board came from somewhere else, so nothing starts from it yet. If it is yours, run  entomatica trust  in a terminal in this folder."
    : state.pushed === false && state.mode === "board" ? "This command is older than the board page, so the board is read every two seconds. Install the current command for live updates." : "");
  setText(noticeText, text); noticeBox.classList.toggle("err", !!state.error); noticeBox.classList.toggle("info", !state.error); noticeBox.hidden = !text || text === boardUi.dismissed;
}

const slotsPill = el("button", { type: "button", cls: "up-pill slots-pill", data: { provider: "none", focusKey: "slots" }, onclick: () => send("limit") }, el("span", { cls: "up-name" }), el("span", { cls: "up-bars", data: { count: "1" } }, el("span", { cls: "up-bar" }, el("i", {}))));
const usageButton = el("button", { type: "button", cls: "usage-btn up-all", ariaLabel: "Accounts", title: "Every sign-in tasks can run on, how much of each is used and what is running on it", data: { focusKey: "accounts" }, attr: { "aria-expanded": "false" }, onclick: () => toggleAccounts(!(boardUi.accounts && !boardUi.accountsProvider), "") }, icon("down"));
asPart("strip.slots", slotsPill); asPart("strip.accounts", usageButton);
const taskPill = el("button", { type: "button", cls: "up-pill task-pill task-btn", title: "Open the New task form to create and start (or queue) a task (shortcut: N).", ariaLabel: "New task", data: { focusKey: "new" }, onclick: () => openComposer() }, icon("plus"), el("span", { text: "Task" }));
const providerPills = el("span", { cls: "up-providers" }), usageStrip = el("div", { cls: "usage-strip", ariaLabel: "Slots and providers", attr: { role: "group" } }, taskPill, slotsPill, providerPills, usageButton);
const usageRail = el("div", { cls: "ib-usage" }, el("h3", { text: "Running" })), accountsList = el("div", { cls: "accts-list" });
const accountsHead = el("div", { cls: "flt-head" }, el("strong", { text: "Accounts" }), el("span", { cls: "sp" }), iconButton("Close", "x", () => toggleAccounts(false)));
const accountsPop = el("div", { cls: "pop accts", role: "dialog", ariaLabel: "Accounts", hidden: true, data: { scroll: "accounts" } }, accountsHead, accountsList);
let lastUsageStripSig = "", lastUsageDeps = null, accountsPos = null;

function providerPill(key, name, running, total, rail, entry) {
  const open = boardUi.accounts && boardUi.accountsProvider === key, only = boardUi.provider === key, capped = !!entry?.count && entry.capped;
  const opens = key === "none" ? "Click for the tasks running with no agent." : "Click for its sign-ins, how much of each is used and the tasks running on each.";
  return el("button", { type: "button", cls: `up-pill${rail ? " rail-pill" : ""}${running ? "" : " idle"}${open ? " selected" : ""}${only ? " only" : ""}${capped ? " blocked" : ""}`, data: { provider: key, focusKey: `provider:${key}` },
    title: `${name}: ${running} running of ${total}.${entry ? ` ${entry.tip}` : ""} ${opens}${only ? ` The board shows only ${name} now: right-click to show every provider.` : ""}`, attr: { "aria-expanded": String(open) }, onclick: () => toggleAccounts(undefined, key) },
    el("span", { cls: "up-dot" }), el("span", { cls: "up-name", text: name }), stripMeters(entry), running ? el("span", { cls: "up-count", text: String(running) }) : el("span", { cls: "up-idle" }));
}
const SETTINGS_SITES = { claude: "claude.ai", codex: "chatgpt.com" };
function accountSettingsButton(a) {
  const site = SETTINGS_SITES[a.provider]; if (!site) return null;
  const b = iconButton(`Account settings on ${site}`, "gear", (e) => { e.stopPropagation(); send("accountSettings", { provider: a.provider }); });
  b.title = `Open settings on ${site}. Your browser shows the account it is signed into.`; b.classList.add("acct-gear"); return b;
}
function paintUsage() {
  const reading = usageOn(), now = Date.now(), minBucket = reading ? Math.floor(now / 60_000) : 0;
  if (reading) { if (accountsPop.firstElementChild !== signInsBox) accountsPop.replaceChildren(signInsBox); paintSignIns(); }
  else if (accountsPop.firstElementChild !== accountsHead) accountsPop.replaceChildren(accountsHead, accountsList);
  if (mounted) LOOK_IMPLS[mounted.look]?.paintUsage?.(mounted.slots);
  const deps = [reading, state.usage, state.limits, boardTasksRev, typeof BoardAgents === "object" ? BoardAgents.runningRev || 0 : 0, state.live, state.accounts, state.limit, state.occupied, boardUi.provider, boardUi.accounts, boardUi.accountsProvider, currentLook(), state.look?.meters, partsSig(), minBucket];
  if (sameRefs(deps, lastUsageDeps)) return;
  lastUsageDeps = deps;
  const entries = {}, counts = Object.create(null);
  if (reading) for (const [k] of AGENT_PROVIDERS) entries[k] = stripEntry(k, now);
  for (const t of state.tasks || []) { const k = providerKey(t), c = counts[k] || (counts[k] = { total: 0, running: 0 }); c.total++; if (isEffectivelyRunning(t)) c.running++; }
  const acctProvs = new Set((state.accounts || []).map((a) => a.provider));
  const rows = [...AGENT_PROVIDERS, ["none", "Terminal"]].map(([k, n]) => { const c = counts[k] || { total: 0, running: 0 }; return [k, n, c.running, c.total, acctProvs.has(k) || !!entries[k]?.count]; }).filter(([, , , tot, named]) => tot || named);
  const sig = JSON.stringify([rows, state.limit, state.occupied, boardUi.provider, boardUi.accounts, boardUi.accountsProvider, state.accounts, currentLook(), reading ? entries : null, partsSig()]);
  if (sig === lastUsageStripSig) return;
  lastUsageStripSig = sig; taskPill.hidden = currentLook() !== "lanes";
  const full = state.limit > 0 && state.occupied >= state.limit, fill = slotsPill.querySelector(".up-bar > i"), pills = (rail) => rows.map(([k, n, r, tot]) => providerPill(k, n, r, tot, rail, entries[k]));
  setText(slotsPill.querySelector(".up-name"), `${state.occupied} of ${state.limit} slots`);
  slotsPill.title = `${state.occupied} of ${state.limit} tasks are running. Click to change how many may run at once.`; slotsPill.classList.toggle("blocked", full);
  fill.style.width = `${state.limit ? Math.min(100, (100 * state.occupied) / state.limit) : 0}%`; fill.style.setProperty("--c", full ? "var(--meter-hot)" : "var(--meter-ok)");
  providerPills.replaceChildren(...pills(false));
  usageRail.replaceChildren(asPart("strip.slots", el("h3", { text: `${state.occupied} of ${state.limit} slots` })), ...pills(true), asPart("strip.accounts", el("button", { type: "button", cls: "lnk", text: "Accounts", title: "View all provider accounts, usage limits, and running tasks.", onclick: () => toggleAccounts(true, "") })));
  usageButton.setAttribute("aria-expanded", String(boardUi.accounts));
  const accounts = state.accounts || [];
  accountsList.replaceChildren(...(accounts.length ? accounts.map((a) => el("div", { cls: "acct-row", data: { provider: PROVIDER_NAMES[a.provider] ? a.provider : "none" } },
    el("span", { cls: "up-dot" }), el("span", { cls: "acct-names" }, el("strong", { text: a.name }), el("span", { cls: "acct-prov", text: PROVIDER_NAMES[a.provider] || a.provider })),
    el("span", { cls: "muted acct-dir", text: a.dir || "The provider's own folder", title: a.dir || "" }), accountSettingsButton(a)))
    : [el("p", { cls: "muted", text: "No sign-ins are named yet. Every task runs on its provider's own sign-in." })]),
    el("p", { cls: "muted flt-hint", text: "Name one with  entomatica account add NAME --provider claude --dir FOLDER . The command keeps the name only, never a password or token." }));
}
function applyAccountsPos() {
  if (!accountsPos) { accountsPop.style.left = accountsPop.style.top = accountsPop.style.right = accountsPop.style.bottom = accountsPop.style.maxHeight = ""; return; }
  const fr = boardRoot.getBoundingClientRect(), s = uiScale(), ax = fr.left + accountsPos.x * s, ay = fr.top + accountsPos.y * s;
  const pos = clampPopup(accountsPop, { left: ax, right: ax, top: ay, bottom: ay }, fr, { gap: 0, align: "left", scale: s, margin: 4 });
  accountsPos = { x: pos.left, y: pos.top }; accountsPop.style.right = accountsPop.style.bottom = "auto"; accountsPop.style.maxHeight = `${Math.max(160, fr.height / s - pos.top - 8)}px`;
}
function placeAccounts(force = false) {
  showLayer(accountsPop, boardUi.accounts);
  if (!boardUi.accounts) { accountsPop._placeKey = ""; return; }
  const pk = `${currentLook()}|${currentMode()}|${lastWidth}|${uiScale()}|${accountsPos ? `${accountsPos.x},${accountsPos.y}` : ""}`;
  if (!force && accountsPop._placeKey === pk) return;
  accountsPop._placeKey = pk;
  applyAccountsPos(); if (accountsPos) return;
  const anchor = [usageStrip, usageRail, boardRoot.querySelector(".cd-fleet")].find((n) => n && isShown(n));
  if (!anchor) { accountsPop.style.setProperty("--accts-top", ""); return; }
  const r = anchor.getBoundingClientRect(), fr = boardRoot.getBoundingClientRect(), s = uiScale(), top = r.height ? Math.round((r.bottom - fr.top) / s) + 4 : 0;
  accountsPop.style.setProperty("--accts-top", top > 36 && top < fr.height / s / 2 ? `${top}px` : "");
}
const acctDragHandle = (e) => (!e.target?.closest?.("button, input, select, a, summary") ? e.target?.closest?.(".accounts header, .flt-head") : null);
accountsPop.addEventListener("pointerdown", (e) => {
  const handle = e.button === 0 && acctDragHandle(e); if (!handle) return;
  const fr = boardRoot.getBoundingClientRect(), r = accountsPop.getBoundingClientRect(), s = uiScale(), sx = e.clientX, sy = e.clientY, ox = (r.left - fr.left) / s, oy = (r.top - fr.top) / s;
  let moved = false; accountsPop.classList.add("dragging"); try { handle.setPointerCapture?.(e.pointerId); } catch {}
  const onMove = (ev) => { const dx = (ev.clientX - sx) / s, dy = (ev.clientY - sy) / s; if (moved || Math.hypot(dx, dy) >= 3) { moved = true; accountsPos = { x: ox + dx, y: oy + dy }; applyAccountsPos(); } };
  const onUp = () => { accountsPop.classList.remove("dragging"); document.removeEventListener("pointermove", onMove); document.removeEventListener("pointerup", onUp); document.removeEventListener("pointercancel", onUp); };
  document.addEventListener("pointermove", onMove); document.addEventListener("pointerup", onUp); document.addEventListener("pointercancel", onUp);
});
accountsPop.addEventListener("dblclick", (e) => { if (acctDragHandle(e)) { accountsPos = null; placeAccounts(true); } });

const anyModalDialogOpen = () => !!document.querySelector("dialog[open]:not(.theme-editor)");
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
