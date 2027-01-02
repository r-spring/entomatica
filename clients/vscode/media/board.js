// Entomatica board page, drawing: render(), mounting a look, host message dispatch and tick scheduler.
let indexedBoardRev = -1, indexedAgentsRunRev = -1, indexedHere, indexedClosing, hostFrame, blankFor = "", workspaceSig = "", lastLook = "", renderHeld = false, tickCount = 0;
const directDirty = { screens: false, chat: false, notif: false };

function syncRenderIndexes() {
  const agRunRev = typeof BoardAgents === "object" ? BoardAgents.runningRev || 0 : 0;
  if (indexedBoardRev !== boardTasksRev || indexedAgentsRunRev !== agRunRev) {
    indexedBoardRev = boardTasksRev; indexedAgentsRunRev = agRunRev; renderTasksById = new Map(); renderKidsByParent = new Map(); renderLiveSet = new Set(state.live || []);
    for (const t of state.tasks || []) { renderTasksById.set(t.id, t); if (t.parentId) pushMap(renderKidsByParent, t.parentId, t); }
    renderRunningWhy = computeRunningWhy(state.tasks || [], renderKidsByParent, (id) => (typeof BoardAgents === "object" && BoardAgents.runningCount ? BoardAgents.runningCount(id) : 0));
  }
  if (indexedHere !== state.here) { indexedHere = state.here; renderOwnSet = new Set((state.here || []).map(String)); drawnKey = ""; }
  if (indexedClosing !== state.closing) { indexedClosing = state.closing; renderClosingSet = new Set((state.closing || []).map(String)); drawnKey = ""; }
}
const unmountLook = () => { if (mounted) { LOOK_IMPLS[mounted.look]?.unmount?.(mounted.slots); mounted = null; } };
function mountLook() {
  const wanted = wantedLook();
  if (wanted !== "control" && !LOOK_IMPLS[wanted] && hasLazyGroup(LOOK_GROUPS[wanted] || "ws-" + wanted)) {
    ensureLook(wanted).then((ok) => { if (ok) queueRender(); });
    return null;
  }
  const look = currentLook(), mode = currentMode(), impl = LOOK_IMPLS[look], place = BoardTheme.pageKey(look);
  if (!impl) return null;
  if (!boardPreview) {
    if (lastLook && lastLook !== look) eaNewLook();
    lastLook = look;
  }
  if (mounted?.look !== look || mounted.mode !== mode || mounted.place !== place) {
    keepFocus(() => {
      unmountLook(); document.body.classList.toggle("ws-active", !!impl.workspace);
      boardRoot.replaceChildren(); boardRoot.dataset.look = look; boardRoot.dataset.mode = mode;
      const slots = impl.mount(boardRoot, mode); BoardTheme.page(boardRoot);
      const scrollRegions = [...boardRoot.querySelectorAll("[data-scroll]")];
      trackScrollRegions(scrollRegions); mounted = { look, mode, place, slots, scrollRegions };
      boardRoot.append(accountsPop, filterPop);
      if (typeof mountChatBoardOverlays === "function") mountChatBoardOverlays(boardRoot);
      if (typeof mountNotifOverlays === "function") mountNotifOverlays(boardRoot);
    });
    blankFor = "";
  }
  return mounted;
}

function drawBlank() {
  const h = (text) => el("h3", { text }), p = (text) => el("p", { text });
  const act = (label, type, kind = "b-sec", extra) => { const b = button(label, () => send(type, extra), "", kind); b.dataset.focusKey = type; return b; };
  const byMode = {
    nofolder: () => [h("Open a folder first"), p("Entomatica keeps one board for each project folder.")],
    off: () => [h("Entomatica is off in this folder"), p("Your tasks are kept. Anything already running keeps running."), el("div", { cls: "acts" }, act("Turn on", "on", "b-pri"))],
    nocli: () => [h("The entomatica command was not found"), p("Build and install it from the Entomatica project folder:"), el("code", { text: "cargo install --path . --locked" }), el("div", { cls: "acts" }, act("Check again", "refresh", "b-pri"), act("Set its location", "settings"))],
    empty: () => {
      const count = el("input", { type: "number", min: "1", max: "64", value: "4", required: true, ariaLabel: "Tasks that may run at once" });
      const create = button("Create board", () => {
        if (count.reportValidity()) send("create", { limit: count.valueAsNumber });
      }, "Create a local board. No agent starts.", state.entomaticalTasks > 0 ? "b-sec" : "b-pri");
      const legacy = state.entomaticalTasks > 0 ? button(`Import from Entomatical (${state.entomaticalTasks} cards)…`, () => send("importEntomatical"), "Create this board and convert all open and done Entomatical cards with their history. Leaves .entomatical/ untouched.", "b-pri") : null;
      return [h(`No board in ${state.folder || "this folder"} yet`),
        p("A board keeps your tasks and their history in this project’s .entomatica folder. Creating it starts no agents."),
        el("label", { cls: "blank-field" }, "Tasks that may run at once", count),
        p("Choose 1 to work on one task at a time. You can change this limit later."),
        el("div", { cls: "acts" }, legacy, create),
        p("Next, choose New task to write a request. Queue task saves it for later.")];
    },
    error: () => [h("The board could not be read"), p(state.error || ""), el("div", { cls: "acts" }, act("Try again", "refresh", "b-pri"), act("Turn off in this folder", "off", "b-ghost"))],
  };
  boardRoot.replaceChildren(el("div", { cls: "scroll blank", data: { scroll: "main" } }, el("div", { cls: "empty" }, Entomatica.logo(), (byMode[state.mode] || (() => [h("Reading the board…")]))())));
}

function render() {
  if (hostFrame !== undefined) { cancelAnimationFrame(hostFrame); hostFrame = undefined; }
  BoardTheme.apply(boardPreview ? { ...state.look, palette: boardPreview.palette } : state.look); applyParts();
  if (lastWidth) lastMode = lastWidth < narrowBelow() ? "narrow" : "wide";
  syncRenderIndexes(); syncNewer(); if (typeof paintHorizon === "function") paintHorizon();
  if (state.mode !== "board") {
    const notice = [state.mode, state.error, state.folder, state.entomaticalTasks || 0].join("\n");
    if (notice !== blankFor) { unmountLook(); document.body.classList.remove("ws-active"); boardRoot.dataset.look = "blank"; boardRoot.dataset.mode = currentMode(); drawBlank(); blankFor = notice; }
    eaSyncHeader(); dropLostDictation(); return;
  }
  const m = mountLook(); if (!m) return;
  const impl = LOOK_IMPLS[m.look];
  if (boardUi.sel && snapshotReady && !renderTasksById.has(boardUi.sel)) boardUi.sel = null;
  syncFiltersUi();
  if (!boardUi.compose && typeof refineWith !== "undefined" && refineWith && !refineWith.hidden) openRefineWith(false);
  if (boardUi.compose) syncComposer();
  else if (typeof liveModelMenus !== "undefined" && liveModelMenus.size) for (const menu of liveModelMenus) menu.sync();
  syncNotice(); paintUsage(); activeVisibleCards = new Set(); detailCards = new Set();
  const model = boardModel(m.look, m.mode);
  keepFocus(() => keepScroll(() => { impl.update(model, m.mode, m.slots); impl.sync?.(m.mode, m.slots); }));
  placeFilters(); placeAccounts(); placeDrawer(); eaSyncHeader(); eaSyncBody();
  if (typeof syncChatBoard === "function") syncChatBoard();
  if (typeof syncNotifications === "function") syncNotifications();
  if (typeof BoardPr === "object" && BoardPr.sync) BoardPr.sync();
  paintScreens(); syncWatch(); syncDetail(); BoardAgents.paint(); dropLostDictation();
}
function queueRender() { if (selectHold.holding()) { renderHeld = true; return; } if (hostFrame === undefined) hostFrame = requestAnimationFrame(() => { hostFrame = undefined; render(); }); }
function flushDirectDirty() {
  if (directDirty.screens) { directDirty.screens = false; paintScreens(); }
  if (directDirty.chat) { directDirty.chat = false; if (typeof syncChatBoard === "function") syncChatBoard(); }
  if (directDirty.notif) { directDirty.notif = false; if (typeof syncNotifications === "function") syncNotifications(); }
  BoardAgents.flushDeferred?.();
}
selectHold.onRelease(() => { if (renderHeld) { renderHeld = false; queueRender(); } flushDirectDirty(); });

function takePrefs(prefs) {
  state = { ...state, prefs: prefs && typeof prefs === "object" ? prefs : {} };
  const order = BoardOrder.take(boardPref("order", {})); if (JSON.stringify(order) !== JSON.stringify(boardUi.order)) boardUi.order = order;
  const subtasks = takeSubtasks(boardPref("subtasks", {})); if (JSON.stringify(subtasks) !== JSON.stringify(boardUi.subtasks)) boardUi.subtasks = subtasks;
  takeBoardParts();
  const lists = {}; for (const k of Object.keys(state.prefs)) if (k.startsWith("ui.ws.")) { const v = boardPref(k.slice(3)); if (v && typeof v === "object") lists[k.slice(6)] = v; }
  Entomatica.loadLists(lists); startWhereLeft();
}
function takeLook(look) {
  state = { ...state, look: look && typeof look === "object" && !Array.isArray(look) ? look : {} };
  lookArrived = true; eaTakeOwnLook(); takeBoardParts();
  const recipes = state.look.workspaces && typeof state.look.workspaces === "object" ? state.look.workspaces : {}, sig = JSON.stringify(recipes);
  if (sig === workspaceSig) return;
  workspaceSig = sig; Entomatica.loadProfiles(recipes); if (mounted && LOOK_IMPLS[mounted.look]?.workspace) unmountLook();
}
const HOST_ACTIONS = {
  compose: () => openComposer(), search: () => openSearch(), appearance: () => BoardTheme.openEditor(), settings: (v) => ensureSettings(typeof v === "string" ? v : ""), accounts: () => toggleAccounts(true),
  profiles: (v) => ensureProfileEditor(v),
  planSetup: (v) => ensurePlanSetup(v),
  focus: () => { const open = boardUi.sel && firstShown('.card[data-task="' + cssEsc(boardUi.sel) + '"]'); if (open) { open.tabIndex = -1; open.focus(); } else openComposer(); },
  open: (v) => { if (v != null) { syncRenderIndexes(); eaPeek({ id: String(v) }); } },
  carryOn: (v) => { if (v?.id != null) { HOST_ACTIONS.open(v.id); openCarryOn(renderTasksById.get(String(v.id)), v.from === "finish" ? "finish" : ""); } },
};
// Asked for while the board was still being read: done once it is here, since the editor asks once.
let askedEarly = null;
function hostAsked(what, value) {
  if (state.mode === "loading") { askedEarly = [what, value]; return; }
  if (state.mode !== "board") return;
  if (what === "prs") ensurePr((pr) => pr.openList());
  else HOST_ACTIONS[what]?.(value);
}
function pruneObj(obj, ids) {
  if (!obj || typeof obj !== "object") return;
  for (const k of Object.keys(obj)) if (!ids.has(k)) delete obj[k];
}
function pruneDeletedTasks(ids) {
  for (const key of ["details", "changes", "delegationLogs", "finishLogs", "screens", "goals"]) pruneObj(state[key], ids);
  for (const m of [delegationSeen, delegationAsked, changesAsked, detailRevs, changesRevs,
    typeof delegationRevs !== "undefined" ? delegationRevs : null,
    typeof cardTermFellBack !== "undefined" ? cardTermFellBack : null,
    typeof typeDrafts !== "undefined" ? typeDrafts : null]) {
    if (m) for (const k of [...m.keys()]) if (!ids.has(k)) m.delete(k);
  }
  if (typeof typeSent !== "undefined") for (const [ask, sent] of [...typeSent.entries()]) if (!sent || !ids.has(sent.id)) typeSent.delete(ask);
  for (const s of [openPrompts, showAll, detailOpen, briefOpen, turnsAll, openTimelines, openDelegationLogs,
    typeof openLoose !== "undefined" ? openLoose : null]) {
    if (s) for (const k of [...s.values()]) if (!ids.has(k)) s.delete(k);
  }
  if (typeof partsOpen !== "undefined") for (const k of [...partsOpen.values()]) { const i = k.lastIndexOf(":"); if (i >= 0 && !ids.has(k.slice(i + 1))) partsOpen.delete(k); }
  BoardAgents.prune?.(ids);
  if (typeof BoardTime === "object") BoardTime.prune(ids);
}
let snapshotRevision;
function clearBoardRuntime() {
  snapshotRevision = undefined;
  state.accounts = []; state.accountsError = "";
  state.addon = null; state.addonStore = null; state.addonSlots = []; state.addonSlotsSig = ""; state.addonSlotsRev = (state.addonSlotsRev || 0) + 1; state.measure = null;
  snapshotReady = false; bumpBoardTasksRev(); indexedBoardRev = -1; indexedAgentsRunRev = -1; renderRunningWhy = new Map();
  for (const c of [timelines, adapted, changesAsked, delegationSeen, delegationAsked, detailRevs, changesRevs, openPrompts, showAll, detailOpen, briefOpen, turnsAll, openTimelines, openDelegationLogs, typeof openLoose !== "undefined" ? openLoose : null, partsOpen, cardTermFellBack, typeDrafts, typeSent, dailySignIns]) c?.clear?.();
  if (typeof delegationRevs !== "undefined") delegationRevs.clear();
  if (typeof disposeCardTerminals === "function") disposeCardTerminals();
  if (typeof resetDaily === "function") resetDaily(); if (typeof lhLastInsights !== "undefined") lhLastInsights = null;
  BoardAgents.reset();
  if (typeof BoardTime === "object") BoardTime.clear();
  if (typeof BoardPr === "object") BoardPr?.reset?.();
}

const isBoard = () => state.mode === "board", ifBoard = (fn) => (m) => { if (isBoard()) fn(m); }, byId = (fn) => (m) => (Number.isInteger(m.id) ? fn(m, String(m.id)) : false);
const filterProv = (a) => (Array.isArray(a) ? a.filter((r) => r && PROVIDER_NAMES[r.provider] && typeof r.dir === "string") : []);
const RENDER_MSG = {
  state(m) {
    const prevFolder = state.folder, prevTerm = rawHash(state.cardTerminal); state = { ...state, ...(m.state || {}) };
    if (state.longHorizon === true && typeof paintHorizon !== "function") ensureHorizon().then((ok) => { if (ok && typeof paintHorizon === "function") paintHorizon(); });
    if (rawHash(state.cardTerminal) !== prevTerm) cardTermFellBack.clear();
    const switched = !!(prevFolder && state.folder && prevFolder !== state.folder);
    if (!isBoard() && state.mode !== "loading") askedEarly = null;
    if (!isBoard() || switched) {
      clearBoardRuntime(); if (switched) boardUi.sel = null;
      state = { ...state, tasks: [], live: [], screens: {}, details: {}, changes: {}, usage: null, limits: null, usageBusy: false, daily: null, dailyError: "", delegationLogs: {}, finishLogs: {}, finishing: {}, pendingFinishes: {}, conflicts: null, chat: [], ...(switched ? { goals: {} } : {}) };
    }
  },
  board: (m) => {
    if (Array.isArray(m.patch)) {
      if (!snapshotReady || !Number.isSafeInteger(m.base) || m.base !== snapshotRevision || m.revision !== m.base + 1 || !takeBoardPatch(m.patch)) {
        send("boardSnapshot");
        return false;
      }
      if (state.error) state = { ...state, error: "" };
    } else {
      takeBoard(m.board); state = { ...state, trusted: m.trusted !== false, error: "" };
    }
    snapshotRevision = m.revision;
    if (askedEarly && isBoard()) { const asked = askedEarly; askedEarly = null; hostAsked(...asked); }
  },
  events: (m) => { if (typeof BoardTime === "object") BoardTime.take(m.events); return refreshTasks(takeEvents(m.events)); },
  history: byId((m) => { if (typeof BoardTime === "object") BoardTime.takeHistory(m); }),
  prefs: (m) => takePrefs(m.prefs), look: (m) => takeLook(m.look), daily: (m) => takeDaily(m),
  accounts: (m) => {
    const accounts = Array.isArray(m.accounts) ? m.accounts.filter((a) => a && typeof a.name === "string") : state.accounts;
    state = { ...state, accounts, accountsError: typeof m.error === "string" ? m.error : "" };
  },
  prompts: (m) => { state = { ...state, prompts: Array.isArray(m.prompts) ? m.prompts.filter((p) => p && typeof p.id === "string" && typeof p.name === "string") : [] }; },
  models: (m) => { state = { ...state, models: m.providers && typeof m.providers === "object" && !Array.isArray(m.providers) ? m.providers : {}, modelAsks: Array.isArray(m.asking) ? m.asking : [], modelFails: m.failed && typeof m.failed === "object" ? m.failed : {} }; modelsRev += 1; },
  usage: (m) => { state = { ...state, usage: filterProv(m.usage) }; }, limits: (m) => { state = { ...state, limits: filterProv(m.limits) }; },
  usageBusy: (m) => { state = { ...state, usageBusy: m.busy === true }; },
  detail: byId((m, id) => { const hash = rawHash(m); if (state.details[id]?.hash === hash) return false; state = { ...state, details: { ...state.details, [id]: { data: m, hash } } }; detailRevs.set(id, (detailRevs.get(id) || 0) + 1); if (Object.hasOwn(m, "swarm")) BoardAgents.receive({ type: "swarm", id: m.id, swarm: m.swarm }); if (typeof editorDetailArrived === "function") editorDetailArrived(id, m); }),
  changes: byId((m, id) => { const data = m.changes && typeof m.changes === "object" ? m.changes : null, error = typeof m.error === "string" ? m.error : "", hash = rawHash([data, error]); if (state.changes[id]?.hash === hash) return false; state = { ...state, changes: { ...state.changes, [id]: { data, error, hash } } }; changesRevs.set(id, (changesRevs.get(id) || 0) + 1); }),
  delegationLog: byId((m) => takeDelegationLog(m)),
  ended: byId((_, id) => { changesAsked.delete(id); changesRevs.set(id, (changesRevs.get(id) || 0) + 1); }),
  finishLog: byId((m, id) => { state = { ...state, finishLogs: { ...(state.finishLogs || {}), [id]: m.log || null } }; }),
  finishing: (m) => { state = { ...state, finishing: m.active && typeof m.active === "object" && !Array.isArray(m.active) ? m.active : {} }; },
  pendingFinishes: (m) => { state = { ...state, pendingFinishes: m.active && typeof m.active === "object" && !Array.isArray(m.active) ? m.active : {} }; },
  conflicts: (m) => { state = { ...state, conflicts: m.conflicts && typeof m.conflicts === "object" ? m.conflicts : null }; },
  addonSlots: (m) => {
    const next = Array.isArray(m.slots) ? m.slots : [];
    const sig = rawHash(next);
    if (state.addonSlotsSig === sig) return false;
    state = { ...state, addonSlots: next, addonSlotsSig: sig, addonSlotsRev: (state.addonSlotsRev || 0) + 1 };
    if (typeof syncAddonSlots === "function") syncAddonSlots();
  },
  error: (m) => { state = { ...state, error: typeof m.error === "string" ? m.error : "" }; },
  codexGoal: byId((m, id) => {
    const prev = state.goals || Object.create(null);
    if (m.goal == null && !Object.hasOwn(prev, id)) return false;
    const next = Object.assign(Object.create(null), prev);
    if (m.goal == null) delete next[id]; else next[id] = m.goal;
    state = { ...state, goals: next };
  }),
};
const ADDON_LIVE = ["state", "running", "connected", "lag", "gaps", "last_stop", "last_error", "web_url"];
const DIRECT_MSG = {
  addonStatus: ifBoard((m) => {
    // Without a list this is news of one add-on, or an error. The others stay in the list.
    const was = state.addon || {}, news = m.list ? null : m.status;
    const live = news ? Object.fromEntries(ADDON_LIVE.filter((k) => Object.hasOwn(news, k)).map((k) => [k, news[k]])) : {};
    const list = m.list || was.list?.map((a) => (news && a.id === news.id ? { ...a, ...live } : a));
    state = { ...state, addon: { ...m, ...(list ? { list } : {}), error: m.error || (news ? was.error : "") } };
    if (typeof syncSettings === "function") syncSettings();
  }),
  addonStore: ifBoard((m) => { state = { ...state, addonStore: m }; if (typeof syncSettings === "function") syncSettings(); }),
  addonList: ifBoard((m) => { state = { ...state, addon: { ...(state.addon || {}), list: Array.isArray(m.addons) ? m.addons : [] } }; if (typeof syncSettings === "function") syncSettings(); }),
  measureStatus: ifBoard((m) => { state = { ...state, measure: m }; if (typeof syncSettings === "function") syncSettings(); }),
  vscodeSettings: (m) => { if (typeof takeEditorSettings === "function") takeEditorSettings(m.settings); else pendingEditorSettings = m.settings; }, promptBuilt: ifBoard((m) => promptBuilt(m)),
  attached: ifBoard((m) => (m.target && typeof attachPasted === "function" ? attachPasted(m.target, m.paths) : attachPaths(m.paths))),
  insertPrompt: ifBoard((m) => insertPrompt(m.prompt, m.title)), previousTask: ifBoard((m) => previousTaskAnswer(m.requestId, m.text)),
  addFailed: ifBoard((m) => typeof restoreFailedAdd === "function" && restoreFailedAdd(m)),
  editFailed: ifBoard((m) => typeof restoreFailedEdit === "function" && restoreFailedEdit(m)),
  longHorizonPreview: ifBoard((m) => (typeof previewHorizonCase === "function" ? previewHorizonCase(m) : ensureHorizon().then(() => typeof previewHorizonCase === "function" && previewHorizonCase(m)))),
  dictating: (m) => dictationState(m), dictated: (m) => dictationWords(m), speechSetup: (m) => ensureSpeechSetup(m),
  typed: (m) => { if (Number.isInteger(m.ask)) typedAnswer(m.ask, m.ok === true); },
  screen: (m) => {
    if (!state.screens || typeof state.screens !== "object") state.screens = Object.create(null);
    const id = String(m.id);
    if (id !== "__proto__" && id !== "constructor" && id !== "prototype") state.screens[id] = { text: typeof m.text === "string" ? m.text : "", gone: !!m.gone };
    if (selectHold.holding()) { directDirty.screens = true; return; }
    paintScreens();
  },
  carryOnNext: (m) => takeCarryOnNext(m),
  do: (m) => hostAsked(m.what, m.value), workspaceSources: (m) => typeof WorkspaceEditor === "object" && WorkspaceEditor.receive(m), longHorizonSaved: (m) => typeof finishHorizonSave === "function" && finishHorizonSave(m),
  horizon: (m) => { const could = grading(); state = { ...state, horizon: m.horizon && typeof m.horizon === "object" ? m.horizon : null }; if (typeof paintHorizon === "function") paintHorizon(); else if (state.longHorizon === true) ensureHorizon().then(() => typeof paintHorizon === "function" && paintHorizon()); if (grading() !== could) queueRender(); },
  longHorizonInsights: (m) => typeof takeHorizonInsights === "function" && takeHorizonInsights(m),
  longHorizonBackfilled: (m) => typeof takeHorizonBackfill === "function" && takeHorizonBackfill(m),
  chat: (m) => { state = { ...state, chat: Array.isArray(m.messages) ? m.messages : [] }; if (selectHold.holding()) { directDirty.chat = true; return; } if (typeof syncChatBoard === "function") syncChatBoard(); },
  chatFailed: (m) => typeof cbRestoreFailed === "function" && cbRestoreFailed(m),
  planSetupOpen: (m) => ensurePlanSetup(m),
  planPreviewResult: (m) => { if (typeof BoardPlanSetup === "object" && BoardPlanSetup.setPreview) BoardPlanSetup.setPreview(m.preview || null, m.error || null, m.file); },
  planRunResult: (m) => { if (typeof BoardPlanSetup === "object" && BoardPlanSetup.setResult) BoardPlanSetup.setResult(m); },
  planPresets: (m) => { const list = Array.isArray(m.presets) ? m.presets : []; if (typeof BoardPlanSetup === "object" && BoardPlanSetup.setPresets) BoardPlanSetup.setPresets(list); else pendingPlanPresets = list; },
};
for (const [types, fn] of [
  [["refining", "refined", "refineFailed"], (m) => (typeof takeRefine === "function" ? takeRefine(m) : ensureRefine().then(() => typeof takeRefine === "function" && takeRefine(m)))],
  [["agents", "agent_log", "agentsClear", "processes", "swarm"], (m) => BoardAgents.receive(m)],
  [["prList", "prConfig", "prSeen", "prTackled", "prTackleError", "prPreview", "prCreated", "prCreateError", "prStatus"], (m) => {
    if (typeof BoardPr === "object" && BoardPr.receive) { BoardPr.receive(m); return; }
    if (typeof takeLazyPrBadge === "function") takeLazyPrBadge(m);
    if (m.type === "prPreview" || m.type === "prCreated" || m.type === "prCreateError" || m.type === "prTackled" || m.type === "prTackleError" || (m.type === "prStatus" && m.pr)) ensurePr((pr) => pr.receive(m));
  }],
  [["profileEditorResult", "profileEditorState"], (m) => (typeof BoardProfileEditor === "object" ? BoardProfileEditor.receive?.(m) : ensureProfileEditor().then(() => typeof BoardProfileEditor === "object" && BoardProfileEditor.receive?.(m)))],
]) for (const t of types) DIRECT_MSG[t] = fn;

window.addEventListener("message", (event) => {
  const m = event.data;
  if (!m || typeof m.type !== "string") return;
  switch (m.type) {
    case "notifications":
      state = { ...state, notifications: Array.isArray(m.items) ? m.items : [], notificationsUnread: Number.isInteger(m.unread) && m.unread >= 0 ? m.unread : 0 };
      if (selectHold.holding()) { directDirty.notif = true; return; }
      if (typeof syncNotifications === "function") syncNotifications();
      return;
    case "peerDraft": if (typeof peerDraftReceive === "function") peerDraftReceive(m); return;
    default:
      if (Object.hasOwn(DIRECT_MSG, m.type)) DIRECT_MSG[m.type](m);
      else if (Object.hasOwn(RENDER_MSG, m.type)) { if (RENDER_MSG[m.type](m) !== false) queueRender(); }
      else BoardTheme.receive(m);
  }
});

if (typeof ResizeObserver === "function") {
  let resizeRaf;
  new ResizeObserver(() => {
    if (resizeRaf !== undefined) return;
    resizeRaf = requestAnimationFrame(() => {
      resizeRaf = undefined;
      const w = boardRoot.clientWidth; if (!w) return;
      lastWidth = w; lastMode = w < narrowBelow() ? "narrow" : "wide";
      if (boardRoot.dataset.mode && currentMode() !== boardRoot.dataset.mode) queueRender();
      else { placeFilters(true); placeAccounts(true); placeDrawer(); if (typeof syncNotifications === "function") syncNotifications(); }
    });
  }).observe(boardRoot);
}
if (typeof MutationObserver === "function") { let drawnKind = BoardTheme.kind(); new MutationObserver(() => { const k = BoardTheme.kind(); if (k !== drawnKind) { drawnKind = k; queueRender(); } }).observe(document.body, { attributes: true, attributeFilter: ["class"] }); }
// accountsPop & notifPop click-away and Escape (guarded by if (e.defaultPrevented) return; in bar.js)
// are unified through openLayers() + click-away.js; duplicate document listeners removed.
const clickAway = BoardClickAway.create({ layers: () => (partOn("keys.clickAway") ? openLayers() : []), menuOpen: () => !!openMenuEl || (typeof refineWith !== "undefined" && !!refineWith && !refineWith.hidden), focused: () => document.activeElement });
window.addEventListener("pointerdown", clickAway.down, true);
window.addEventListener("click", clickAway.click, true);

function boardTick(forceAges = false) {
  if (document.hidden) return;
  tickCount += 1;
  if (isBoard()) {
    if (state.live?.length) {
      for (const s of boardRoot.querySelectorAll("[data-live-at]")) setText(s, liveAgo(Number(s.dataset.liveAt)));
      paintBackground(boardRoot);
    }
    BoardAgents.tick?.();
    if (forceAges || tickCount % 30 === 0) paintAges(document.body);
  }
  if (tickCount % 60 === 0 && usageOn()) paintUsage();
}
document.addEventListener("visibilitychange", () => { document.body.classList.toggle("page-hidden", document.hidden); if (!document.hidden) boardTick(true); });
setInterval(boardTick, 1000); render(); send("ready", { boardPatches: true });
