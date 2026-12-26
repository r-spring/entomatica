// Entomatica board page, drawing: render(), mounting a look, what the editor sends and the ready
// call. Loaded last. The page draws what it is sent and reports each click. It never reads files,
// runs anything or answers a session's question.
//
// The order of a draw follows Robert's own Entomatical board (the reference snapshot in this
// repository, imported from Entomatical's development/entomatica at
// 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee, GNU GPL version 3 by its LICENSE file): media/board.js
// Changed: written again. The board arrives as the command's own lines (board, events, prefs,
// look, accounts, limits, usage, screen), pushed when something changes, and not as one
// editor-made state.
let indexedTasks, indexedHere, indexedClosing, hostFrame, blankFor = "", workspaceSig = "", lastLook = "";
function syncRenderIndexes() {
  if (indexedTasks !== state.tasks) {
    indexedTasks = state.tasks;
    renderTasksById = new Map((state.tasks || []).map((t) => [t.id, t]));
    renderLiveSet = new Set(state.live || []);
  }
  if (indexedHere !== state.here) { indexedHere = state.here; renderOwnSet = new Set((state.here || []).map(String)); drawnKey = ""; }
  // With a 0.14.0 command: tasks whose terminal in this window closed a moment ago (card.js, closingNow).
  if (indexedClosing !== state.closing) { indexedClosing = state.closing; renderClosingSet = new Set((state.closing || []).map(String)); drawnKey = ""; }
}
function unmountLook() {
  if (mounted) LOOK_IMPLS[mounted.look]?.unmount?.(mounted.slots);
  mounted = null;
}
function mountLook() {
  const look = currentLook(), mode = currentMode(), impl = LOOK_IMPLS[look];
  if (!impl) return null;
  if (lastLook && lastLook !== look) eaNewLook();
  lastLook = look;
  if (mounted?.look !== look || mounted.mode !== mode) {
    keepFocus(() => {
      unmountLook();
      document.body.classList.toggle("ws-active", !!impl.workspace);
      boardRoot.replaceChildren();
      boardRoot.dataset.look = look; boardRoot.dataset.mode = mode;
      const slots = impl.mount(boardRoot, mode), scrollRegions = [...boardRoot.querySelectorAll("[data-scroll]")];
      trackScrollRegions(scrollRegions);
      mounted = { look, mode, slots, scrollRegions };
      boardRoot.append(accountsPop, filterPop);
      if (typeof mountChatBoardOverlays === "function") mountChatBoardOverlays(boardRoot);
      // The bell's popover (notifications.js, F225).
      if (typeof mountNotifOverlays === "function") mountNotifOverlays(boardRoot);
    });
    blankFor = "";
  }
  return mounted;
}

// What the page shows when there is no board to draw.
function drawBlank() {
  const h = (text) => el("h3", { textContent: text }), p = (text) => el("p", { textContent: text });
  const act = (label, type, kind = "b-sec", extra) => { const b = button(label, () => send(type, extra), "", kind); b.dataset.focusKey = type; return b; };
  const parts = [Entomatica.logo()];
  if (state.mode === "nofolder") parts.push(h("Open a folder first"), p("Entomatica keeps one board for each project folder."));
  else if (state.mode === "off") parts.push(h("Entomatica is off in this folder"), p("Your tasks are kept. Anything already running keeps running."), el("div", { className: "acts" }, act("Turn on", "on", "b-pri")));
  else if (state.mode === "nocli") parts.push(h("The entomatica command was not found"), p("Build and install it from the Entomatica project folder:"), el("code", { textContent: "cargo install --path . --locked" }),
    el("div", { className: "acts" }, act("Check again", "refresh", "b-pri"), act("Set its location", "settings")));
  else if (state.mode === "empty") {
    const count = el("input", { type: "number", min: "1", max: "64", value: "4", ariaLabel: "Tasks that may run at once" });
    const create = button("Create board", () => send("create", { limit: Math.max(1, Math.floor(Number(count.value)) || 4) }), "", state.entomaticalTasks > 0 ? "b-sec" : "b-pri");
    const legacyBtn = state.entomaticalTasks > 0
      ? button(`Import from Entomatical (${state.entomaticalTasks} cards)…`, () => send("importEntomatical"), "Create this board and convert all open and done Entomatical cards with their history. Leaves .entomatical/ untouched.", "b-pri")
      : null;
    parts.push(h(`No board in ${state.folder || "this folder"} yet`), p("A board is a private .entomatica folder inside this project. Nothing leaves this computer."),
      el("label", { className: "blank-field" }, "Tasks that may run at once", count), el("div", { className: "acts" }, legacyBtn, create));
  } else if (state.mode === "error") parts.push(h("The board could not be read"), p(state.error || ""), el("div", { className: "acts" }, act("Try again", "refresh", "b-pri"), act("Turn off in this folder", "off", "b-ghost")));
  else parts.push(h("Reading the board…"));
  boardRoot.replaceChildren(el("div", { className: "scroll blank", data: { scroll: "main" } }, el("div", { className: "empty" }, ...parts)));
}

function render() {
  if (hostFrame !== undefined) { cancelAnimationFrame(hostFrame); hostFrame = undefined; }
  BoardTheme.apply(state.look); applyParts();
  if (lastWidth) lastMode = lastWidth < narrowBelow() ? "narrow" : "wide";
  syncRenderIndexes();
  syncNewer();
  // Long Horizon's buttons, while its setting is on; with it off, an open dialog closes (horizon.js).
  paintHorizon();
  if (state.mode !== "board") {
    // A notice is drawn again only when it changes, so a number being typed into it is kept.
    const notice = [state.mode, state.error, state.folder, state.entomaticalTasks || 0].join("\n");
    if (notice !== blankFor) {
      unmountLook();
      document.body.classList.remove("ws-active");
      boardRoot.dataset.look = "blank"; boardRoot.dataset.mode = currentMode();
      drawBlank(); blankFor = notice;
    }
    eaSyncHeader();
    return;
  }
  const m = mountLook();
  if (!m) return;
  const impl = LOOK_IMPLS[m.look];
  if (boardUi.sel && snapshotReady && !renderTasksById.has(boardUi.sel)) boardUi.sel = null;
  syncFiltersUi(); syncComposer(); syncNotice(); paintUsage();
  activeVisibleCards = new Set(); detailCards = new Set();
  const model = boardModel(m.look, m.mode);
  keepFocus(() => keepScroll(() => { impl.update(model, m.mode, m.slots); impl.sync?.(m.mode, m.slots); }));
  placeFilters(); placeAccounts();
  eaSyncHeader(); eaSyncBody();
  if (typeof syncChatBoard === "function") syncChatBoard();
  if (typeof syncNotifications === "function") syncNotifications();
  if (typeof BoardPr === "object" && BoardPr.sync) BoardPr.sync();
  paintScreens(); syncWatch(); syncDetail(); BoardAgents.paint();
}
// Several lines from the command arrive together. They are drawn once, on the next frame. While text
// is being selected (copy-select.js) they wait, and are drawn when the selection is let go.
let renderHeld = false;
function queueRender() {
  if (copyOnSelect.holding()) { renderHeld = true; return; }
  if (hostFrame === undefined) hostFrame = requestAnimationFrame(() => { hostFrame = undefined; render(); });
}
copyOnSelect.onRelease(() => { if (renderHeld) { renderHeld = false; queueRender(); } });

function takePrefs(prefs) {
  state = { ...state, prefs: prefs && typeof prefs === "object" ? prefs : {} };
  // The order set in each lane (arrange.js). It is replaced only when it changed, since the board is
  // ordered again then.
  const order = BoardOrder.take(boardPref("order", {}));
  if (JSON.stringify(order) !== JSON.stringify(boardUi.order)) boardUi.order = order;
  takeBoardParts();
  const lists = {};
  for (const key of Object.keys(state.prefs)) if (key.startsWith("ui.ws.")) { const value = boardPref(key.slice(3)); if (value && typeof value === "object") lists[key.slice(6)] = value; }
  Entomatica.loadLists(lists);
  // The New task form starts on the board's last task, unless this view's form is its own (card.js).
  startWhereLeft();
}
function takeLook(look) {
  state = { ...state, look: look && typeof look === "object" && !Array.isArray(look) ? look : {} };
  lookArrived = true;
  eaTakeOwnLook(); takeBoardParts();
  const recipes = state.look.workspaces && typeof state.look.workspaces === "object" ? state.look.workspaces : {}, sig = JSON.stringify(recipes);
  if (sig === workspaceSig) return;
  workspaceSig = sig;
  Entomatica.loadProfiles(recipes);
  // A workspace on screen takes a recipe changed elsewhere the next time it is drawn.
  if (mounted && LOOK_IMPLS[mounted.look]?.workspace) unmountLook();
}
function hostAsked(what, value) {
  if (state.mode !== "board") return;
  if (what === "compose") openComposer();
  else if (what === "search") openSearch();
  else if (what === "appearance") BoardTheme.openEditor();
  else if (what === "settings") openSettings(typeof value === "string" ? value : "");
  else if (what === "accounts") toggleAccounts(true);
  else if (what === "profiles" && typeof openProfileEditor === "function") openProfileEditor(value);
  else if (what === "planSetup" && typeof BoardPlanSetup === "object" && BoardPlanSetup.open) BoardPlanSetup.open(value);
  // Pull Requests, from the palette (pr.js, F199).
  else if (what === "prs" && typeof BoardPr === "object" && BoardPr.openList) BoardPr.openList();
  // Focus Board lands on the open card, else in the New task form's box (the original app's F200,
  // media/board.js boardAction "focus"; r-spring/entomatical
  // development/entomatica at 1a7e7f0, GNU GPL v3). Changed: no card open opens the form.
  else if (what === "focus") {
    const open = boardUi.sel && firstShown('.card[data-task="' + cssEsc(boardUi.sel) + '"]');
    if (open) { open.tabIndex = -1; open.focus(); } else openComposer();
  }
  // The board may have arrived in the same breath and not been drawn yet.
  else if (what === "open" && value != null) { syncRenderIndexes(); eaPeek({ id: String(value) }); }
}
// What the command sent about an open card. A copy that says nothing new is not drawn again.
function takeDetail(m) {
  const id = String(m.id), was = state.details[id];
  const text = JSON.stringify(m);
  if (was && was.text === text) return false;
  state = { ...state, details: { ...state.details, [id]: { data: m, text } } };
  detailRevs.set(id, (detailRevs.get(id) || 0) + 1);
  return true;
}
function takeChanges(m) {
  const id = String(m.id);
  state = { ...state, changes: { ...state.changes, [id]: { data: m.changes && typeof m.changes === "object" ? m.changes : null, error: typeof m.error === "string" ? m.error : "" } } };
  changesRevs.set(id, (changesRevs.get(id) || 0) + 1);
}
window.addEventListener("message", (event) => {
  const m = event.data;
  if (!m || typeof m.type !== "string") return;
  switch (m.type) {
    case "state":
      state = { ...state, ...(m.state || {}) };
      // Another folder's board may use the same task numbers, so nothing of this one is kept.
      if (state.mode !== "board") {
        snapshotReady = false; timelines.clear(); adapted.clear(); changesAsked.clear(); delegationSeen.clear(); delegationAsked.clear();
        if (typeof disposeCardTerminals === "function") disposeCardTerminals();
        BoardAgents.reset();
        if (typeof BoardPr === "object") BoardPr?.reset?.();
        state = { ...state, tasks: [], live: [], screens: {}, details: {}, changes: {}, usage: null, limits: null, usageBusy: false, daily: null, dailyError: "", delegationLogs: {}, finishLogs: {}, finishing: {}, pendingFinishes: {}, chat: [] };
      }
      break;
    case "board": takeBoard(m.board); state = { ...state, trusted: m.trusted !== false, error: "" }; break;
    case "events": takeEvents(m.events); refreshTasks(); break;
    case "prefs": takePrefs(m.prefs); break;
    case "look": takeLook(m.look); break;
    case "accounts": state = { ...state, accounts: Array.isArray(m.accounts) ? m.accounts.filter((a) => a && typeof a.name === "string") : [] }; break;
    // With a 0.5.0 command: the saved prompts, and the models each provider's program listed.
    case "prompts": state = { ...state, prompts: Array.isArray(m.prompts) ? m.prompts.filter((p) => p && typeof p.id === "string" && typeof p.name === "string") : [] }; break;
    case "models": state = { ...state, models: m.providers && typeof m.providers === "object" && !Array.isArray(m.providers) ? m.providers : {},
      modelAsks: Array.isArray(m.asking) ? m.asking : [], modelFails: m.failed && typeof m.failed === "object" ? m.failed : {} }; modelsRev += 1; break;
    // With a 0.6.0 command: every sign-in a task could run on, the sign-ins seen at a limit, and
    // whether their programs are being asked now.
    case "usage": state = { ...state, usage: Array.isArray(m.usage) ? m.usage.filter((r) => r && PROVIDER_NAMES[r.provider] && typeof r.dir === "string") : [] }; break;
    case "limits": state = { ...state, limits: Array.isArray(m.limits) ? m.limits.filter((r) => r && PROVIDER_NAMES[r.provider] && typeof r.dir === "string") : [] }; break;
    // This extension's settings in VS Code, for the Settings page (settings.js).
    case "vscodeSettings": takeEditorSettings(m.settings); return;
    case "usageBusy": state = { ...state, usageBusy: m.busy === true }; break;
    // With a 0.16.0 command: the days Daily usage in Accounts asked for (accounts.js).
    case "daily": takeDaily(m); break;
    // A saved prompt written for this page's prompt box, and the files picked with Attach.
    case "promptBuilt": if (state.mode === "board") promptBuilt(m); return;
    // Files picked with Attach go at the end; pasted ones ({ target }) at the caret of their box (card.js).
    case "attached": if (state.mode === "board") { if (m.target && typeof attachPasted === "function") attachPasted(m.target, m.paths); else attachPaths(m.paths); } return;
    // F225: the bell's recent notifications and how many are unread, for every view.
    case "notifications":
      state = { ...state, notifications: Array.isArray(m.items) ? m.items : [], notificationsUnread: Number.isInteger(m.unread) && m.unread >= 0 ? m.unread : 0 };
      if (typeof syncNotifications === "function") syncNotifications();
      return;
    // F229: another view's draft offer, request or reply, relayed by the editor (card.js).
    case "peerDraft": if (typeof peerDraftReceive === "function") peerDraftReceive(m); return;
    // Dictate: where this window's recording stands, and words for a box of this page.
    case "dictating": dictationState(m); return;
    case "dictated": dictationWords(m); return;
    // Dictate's setup (speech-setup.js): what the editor says of this computer, a download and its check.
    case "speechSetup": BoardSpeechSetup.receive(m); return;
    // Refine draft: a round this page asked for opened its terminal, came back, or gave nothing (refine.js).
    case "refining": case "refined": case "refineFailed": takeRefine(m); return;
    // Whether a line typed into a held session from its card went.
    case "typed": if (Number.isInteger(m.ask)) typedAnswer(m.ask, m.ok === true); return;
    // The agents of a task's session, and the record of the one whose card is open (agents.js).
    case "agents": case "agent_log": case "agentsClear": BoardAgents.receive(m); return;
    case "screen": state = { ...state, screens: { ...state.screens, [String(m.id)]: { text: typeof m.text === "string" ? m.text : "", gone: !!m.gone } } }; paintScreens(); return;
    case "detail": if (!Number.isInteger(m.id) || !takeDetail(m)) return; break;
    case "changes": if (!Number.isInteger(m.id)) return; takeChanges(m); break;
    // With a 0.17.0 command: an open card's record of who did what under delegation (card.js).
    case "delegationLog": if (!Number.isInteger(m.id)) return; takeDelegationLog(m); break;
    // A Finish or a run of checks ended: its card reads what changed again.
    case "ended": if (!Number.isInteger(m.id)) return; changesAsked.delete(String(m.id)); changesRevs.set(String(m.id), (changesRevs.get(String(m.id)) || 0) + 1); break;
    case "finishLog": if (!Number.isInteger(m.id)) return; state = { ...state, finishLogs: { ...(state.finishLogs || {}), [String(m.id)]: m.log || null } }; break;
    case "finishing": state = { ...state, finishing: m.active && typeof m.active === "object" && !Array.isArray(m.active) ? m.active : {} }; break;
    case "pendingFinishes": state = { ...state, pendingFinishes: m.active && typeof m.active === "object" && !Array.isArray(m.active) ? m.active : {} }; break;
    case "conflicts": state = { ...state, conflicts: m.conflicts && typeof m.conflicts === "object" ? m.conflicts : null }; break;
    // Carry on…, asked for from a message of the editor: the one about a usage limit, or about a
    // Finish that stopped. And where the command would move a task at a limit, for the open form.
    case "openCarryOn": openCarryOn(renderTasksById.get(String(m.id)), m.from === "finish" ? "finish" : ""); return;
    case "carryOnNext": takeCarryOnNext(m); return;
    case "error": state = { ...state, error: typeof m.error === "string" ? m.error : "" }; break;
    case "do": hostAsked(m.what, m.value); return;
    // Words for the New task form, sent only after the person picked them in the editor.
    case "insertPrompt": if (state.mode === "board") insertPrompt(m.prompt, m.title); return;
    case "previousTask": if (state.mode === "board") previousTaskAnswer(m.requestId, m.text); return;
    // Long Horizon (horizon.js): workspace toggle status, insights, backfill, test-case preview.
    case "horizon": state = { ...state, horizon: m.horizon && typeof m.horizon === "object" ? m.horizon : null }; paintHorizon(); return;
    case "longHorizonPreview": if (state.mode === "board") previewHorizonCase(m); return;
    case "longHorizonSaved": finishHorizonSave(m); return;
    case "longHorizonInsights": if (typeof takeHorizonInsights === "function") takeHorizonInsights(m); return;
    case "longHorizonBackfilled": if (typeof takeHorizonBackfill === "function") takeHorizonBackfill(m); return;
    case "workspaceSources": WorkspaceEditor.receive(m); return;
    case "prList": case "prConfig": case "prSeen": case "prTackled": case "prTackleError": case "prPreview": case "prCreated": case "prCreateError": case "prStatus": BoardPr.receive(m); return;
    case "chat": state = { ...state, chat: Array.isArray(m.messages) ? m.messages : [] }; if (typeof syncChatBoard === "function") syncChatBoard(); return;
    case "chatFailed": if (typeof cbRestoreFailed === "function") cbRestoreFailed(m); return;
    case "profileEditorResult": case "profileEditorState": if (typeof BoardProfileEditor === "object" && BoardProfileEditor.receive) BoardProfileEditor.receive(m); return;
    case "planSetupOpen": if (typeof BoardPlanSetup === "object" && BoardPlanSetup.open) BoardPlanSetup.open(m); return;
    case "planPreviewResult": if (typeof BoardPlanSetup === "object" && BoardPlanSetup.setPreview) BoardPlanSetup.setPreview(m.preview || null, m.error || null); return;
    case "planRunResult": if (typeof BoardPlanSetup === "object" && BoardPlanSetup.setResult) BoardPlanSetup.setResult(m); return;
    case "planPresets": if (typeof BoardPlanSetup === "object" && BoardPlanSetup.setPresets) BoardPlanSetup.setPresets(Array.isArray(m.presets) ? m.presets : []); return;
    case "codexGoal": state = { ...state, goals: { ...(state.goals || {}), [String(m.id)]: m.goal || null } }; break;
    default: BoardTheme.receive(m); return;
  }
  queueRender();
});

if (typeof ResizeObserver === "function") {
  new ResizeObserver(() => {
    const w = boardRoot.clientWidth;
    if (!w) return;
    lastWidth = w; lastMode = w < narrowBelow() ? "narrow" : "wide";
    if (boardRoot.dataset.mode && currentMode() !== boardRoot.dataset.mode) render();
    else { placeFilters(); placeAccounts(); }
  }).observe(boardRoot);
}
// A change of VS Code's own theme is said by the body's classes alone, with no message to draw for.
if (typeof MutationObserver === "function") {
  let drawnKind = BoardTheme.kind();
  new MutationObserver(() => { const kind = BoardTheme.kind(); if (kind !== drawnKind) { drawnKind = kind; render(); } }).observe(document.body, { attributes: true, attributeFilter: ["class"] });
}
document.addEventListener("visibilitychange",() => document.body.classList.toggle("page-hidden", document.hidden));
// The bell's popover and the Accounts card close on a click elsewhere or on Escape.
document.addEventListener("pointerdown", (e) => {
  if (!partOn("keys.clickAway")) return;
  const pop = typeof notifBoardPopup === "function" ? notifBoardPopup() : null;
  if (pop && !pop.el.contains(e.target) && !e.target?.closest?.("#notif-btn")) pop.close();
  if (boardUi.accounts && !accountsPop.contains(e.target) && !e.target?.closest?.(".up-pill, .usage-btn, .cd-dock-head, [data-accounts-toggle], .ib-usage .lnk")) {
    toggleAccounts(false);
  }
});
document.addEventListener("keydown", (e) => {
  if (e.defaultPrevented) return;
  const pop = e.key === "Escape" && typeof notifBoardPopup === "function" ? notifBoardPopup() : null;
  if (pop) { e.stopPropagation(); pop.close(); }
});
// So does everything else in front of the cards, once the click has done what it was for. Heard at the
// window, first, while a menu this press is about to close (card.js, refine.js) still says it is open.
const clickAway = BoardClickAway.create({ layers: () => (partOn("keys.clickAway") ? openLayers() : []), menuOpen: () => !!openMenuEl || !refineWith.hidden, focused: () => document.activeElement });
window.addEventListener("pointerdown", clickAway.down, true);
window.addEventListener("click", clickAway.click, true);
// Ages such as "5 min" go stale without this.
setInterval(() => { if (state.mode === "board") paintAges(document.body); }, 30_000);
// A working session's live line counts its seconds (ui.js, liveAgo), while the board is in view.
setInterval(() => { if (state.mode === "board" && !document.hidden) paintLive(document.body); }, 1000);
render();
send("ready");
