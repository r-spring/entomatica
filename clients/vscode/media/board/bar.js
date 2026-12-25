// Entomatica board page, the bar above every original look: back, counts, search, the layout of
// this view, controls and appearance. Also peeking at a card, going back to what was being read,
// the "changed since you looked" mark and the keys that move between cards.
//
// Adapted from Robert's own Entomatical board (the reference snapshot in this repository, imported
// from r-spring/entomatical's development/entomatica at 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee, GNU GPL version 3 by its LICENSE file):
//   media/board/entomatica.js
// Changed: the layout and appearance a view shows are stored by the command (the shared look), with
// this view's own layout kept beside it. The control presets are one switch, Everyday or Full, in
// the shared look. Controls also holds this board's card size, the order set by hand and the parts
// of an open card (arrange.js). The draft copied between views, the delivery preview and the composer's folding
// groups are not here. A question is the line a session
// said when it asked, since the command has no planner. A click outside Controls closes it.
const eaSaved = savedDrafts.boardUi?.edition || {};
const ea = {
  look: knownLook(eaSaved.look) || "", marks: eaSaved.marks !== false,
  seen: new Map(Object.entries(eaSaved.seen || {})), history: [], laneFocus: new Map(), undo: null, created: "",
};
// Classic Entomatical 0.15.6 chrome is the default: Follow VS Code, no top Entomatica bar, and the
// original stylesheets. Turning classic off restores the redesign bar (ea-bar + entomatica.css).
lookOverride = ea.look || null;
document.body.classList.toggle("entomatica", !classicMode());
function eaPreferences() {
  return { look: ea.look, marks: ea.marks, seen: Object.fromEntries(ea.seen), workspaces: Entomatica.preferences() };
}
const eaLookName = (id) => (id === "control" ? "Control Desk" : LOOK_IMPLS[id]?.workspace?.name || id[0].toUpperCase() + id.slice(1));
function eaSelect(label, fn) {
  const sel = el("select", { ariaLabel: label, title: label });
  sel.onchange = () => { fn(sel.value); saveBoardUi(); };
  return sel;
}
const eaLayout = eaSelect("Layout for this view", (value) => {
  ea.look = value; ea.history.length = 0; ea.undo = null; setLookOverride(value || null);
  if (eaBar.hidden) firstShown("[data-ws-switch][aria-pressed=true]")?.focus({ preventScroll: true });
});
fillSelect(eaLayout, [["", "Shared layout"], ...visibleLooks().map((x) => [x, eaLookName(x)])]);
const eaPalette = eaSelect("Appearance", (value) => {
  if (value === "edit") { eaPalette.value = state.look?.palette || "editor"; BoardTheme.openEditor(); return; }
  saveLook({ palette: value });
});
const eaBack = button("Back", eaReturn, "Return to the card or view you were looking at before.", "b-sec", "left");
const eaUndo = button("Undo clear", () => {
  if (!ea.undo) return;
  const { workspace, ...patch } = ea.undo; ea.undo = null;
  Entomatica.restore(workspace);
  searchInput.value = patch.query; setUi(patch);
}, "Restore the search query and filters you just cleared.", "b-ghost");
const eaControls = button("Controls", eaShowControls, "Open board controls: layout, theme, slot limit, card sections, worktree auto-sync, and finish cleanup.", "b-sec");
const eaCounts = el("span", { className: "ea-counts" });
// The Review tasks snoozed out of the list, beside the count they left. A click brings them back.
const eaSnoozed = button("", () => wakeTasks((cachedBoardModel?.snoozed || []).map((t) => t.id)), "", "b-ghost");
eaSnoozed.classList.add("ea-snoozed"); eaSnoozed.hidden = true;
const eaSearch = iconButton("Search cards", "search", openSearch);
eaSearch.title = "Search cards by title, prompt text, or task number (shortcut: /).";
const eaSettings = iconButton("Settings", "gear", () => send("openSettingsMenu"));
eaSettings.title = "Open VS Code settings for Entomatica, dictation, terminals, and usage tracking.";
const eaChatBtn = typeof chatBoardTopControl === "function" ? chatBoardTopControl() : null;
const eaHorizonBtn = typeof horizonTopControl === "function" ? horizonTopControl() : null;
// The bell (notifications.js, F225) and the Pull Requests list (pr.js, F199).
const eaNotifBtn = typeof notifBoardTopControl === "function" ? notifBoardTopControl() : null;
const eaPrs = iconButton("Pull requests", "branch", () => { if (typeof BoardPr === "object" && BoardPr.openList) BoardPr.openList(); });
eaPrs.title = "View open and recent pull requests on this project’s remote. Nothing is pushed or opened until you choose to.";
const eaBarSp = el("span", { className: "sp" });
const eaBar = el("div", { className: "vs ea-bar", role: "region", ariaLabel: "Entomatica" },
  Entomatica.logo(), el("strong", { textContent: "Entomatica" }), eaBack, eaCounts, eaSnoozed, eaUndo, eaBarSp, eaHorizonBtn, eaNotifBtn, eaChatBtn, eaPrs, eaSearch, eaLayout, eaControls, eaSettings, eaPalette);
const classicTools = el("span", { className: "classic-tools" });
let classicPlaced = null;
function placeHeaderTools(classic) {
  if (classic && currentLook() === "control") {
    classicPlaced = "control";
    classicTools.remove();
    return;
  }
  const target = classic ? (currentLook() === "inbox" && currentMode() === "wide" ? usageRail : usageStrip) : eaBar;
  const tools = [eaBack, eaSnoozed, eaUndo, eaHorizonBtn, eaNotifBtn, eaChatBtn, eaPrs, eaControls].filter(Boolean);
  const intact = classic ? (classicTools.parentNode === target && tools.every((n) => n.parentNode === classicTools)) : tools.every((n) => n.parentNode === eaBar);
  if (classicPlaced === target && intact) return;
  classicPlaced = target;
  if (classic) {
    classicTools.append(...tools);
    target.append(classicTools);
  } else {
    classicTools.remove();
    eaBar.replaceChildren(Entomatica.logo(), el("strong", { textContent: "Entomatica" }), eaBack, eaCounts, eaSnoozed, eaUndo, eaBarSp,
      ...[eaHorizonBtn, eaNotifBtn, eaChatBtn, eaPrs].filter(Boolean), eaSearch, eaLayout, eaControls, eaSettings, eaPalette);
  }
}
boardRoot.before(eaBar);
let paletteSig = "", layoutSig = "";
function eaSyncHeader() {
  const classic = classicMode();
  document.body.classList.toggle("entomatica", !classic);
  placeHeaderTools(classic);
  eaBar.hidden = classic || state.mode !== "board" || !!LOOK_IMPLS[currentLook()]?.workspace;
  eaBack.hidden = !ea.history.length;
  const backTo = renderTasksById.get(ea.history.at(-1)?.sel);
  eaBack.title = eaBack.ariaLabel = backTo ? "Back to " + backTo.title : "Return to what I was reading";
  eaCounts.hidden = currentLook() === "focus";
  eaUndo.hidden = !ea.undo;
  const choices = [...BoardTheme.choices(state.look), ["edit", "Edit appearance…"]], sig = JSON.stringify(choices);
  if (sig !== paletteSig) { paletteSig = sig; fillSelect(eaPalette, choices); }
  const looks = visibleLooks(), lSig = JSON.stringify(looks);
  if (lSig !== layoutSig) { layoutSig = lSig; fillSelect(eaLayout, [["", "Shared layout"], ...looks.map((x) => [x, eaLookName(x)])]); }
  const palette = state.look?.palette || "editor";
  eaPalette.value = choices.some(([v]) => v === palette) ? palette : "editor";
  eaLayout.value = activeLook(ea.look) || "";
  eaPalette.title = isHighContrast() ? "High contrast keeps the editor’s colors" : "Appearance · shared by every board and client";
  setText(eaLayout.options[0], "Shared · " + eaLookName(sharedLook()));
  if (ea.created) {
    const added = renderTasksById.get(ea.created);
    if (added) { announce(added.title + " · " + STATUS_INFO[columnOf(added)].word); ea.created = ""; }
  }
}

const eaDialog = el("dialog", { className: "vs ea-dialog", ariaLabel: "Entomatica controls" });
function eaShowControls() {
  const close = () => eaDialog.close(), then = (fn) => () => { close(); fn(); };
  const marks = el("input", { type: "checkbox", checked: ea.marks, onchange: () => { ea.marks = marks.checked; saveBoardUi(); drawnKey = ""; render(); } });
  const looks = visibleLooks();
  const shared = choose("Shared layout", looks.map((x) => [x, eaLookName(x)]),
    "Default board layout shared across all Entomatica views and clients for this project.");
  shared.value = sharedLook();
  shared.onchange = () => saveLook({ layout: shared.value });
  const here = choose("Layout for this view", [["", "Follow the shared layout"], ...looks.map((x) => [x, eaLookName(x)])],
    "Override the layout in this specific view (sidebar or editor tab) only, or follow the shared layout.");
  here.value = activeLook(ea.look) || "";
  here.onchange = () => { eaLayout.value = here.value; eaLayout.onchange(); };
  // Everyday or Full, kept in the shared look like the layout above.
  const preset = choose("Controls shown", [["full", "Full · every control"], ["everyday", "Everyday · the specialist ones hidden"]],
    "Everyday hides Load handoff, Previous task, Write handoff, Continue, Manage saved prompts, Timeline, and Snooze. Full shows every control.");
  preset.value = boardPreset();
  preset.onchange = () => saveLook({ preset: preset.value });
  const chrome = choose("Board chrome", [["classic", "Classic · Entomatical 0.15.6"], ["redesign", "Redesign bar · Entomatica"]],
    "Classic keeps a compact header inside the board; Redesign adds a full top bar with quick layout, search, and theme pickers.");
  chrome.value = classicMode() ? "classic" : "redesign";
  chrome.onchange = () => { saveLook({ classic: chrome.value === "classic" }); eaShowControls(); };
  eaDialog.replaceChildren(
    el("div", { className: "row" }, el("h2", { textContent: "Entomatica" }), el("span", { className: "sp" }), button("Close", close, "Close Controls. All changes apply immediately.", "b-sec")),
    el("p", { textContent: "The shared layout and appearance are kept by the entomatica command, so every board and every client shows them. A view can also keep a layout of its own." }),
    el("div", { className: "form" }, el("div", { className: "cmp-grid" }, field("Shared layout", shared), field("This view", here), field("Controls", preset), field("Chrome", chrome))),
    el("div", { className: "row" }, button("Appearance…", then(() => BoardTheme.openEditor()), "Customize colors, fonts, spacing, and saved themes for this board.", "b-sec", "layout"),
      button(`${state.occupied} of ${state.limit} slots…`, then(() => send("limit")), "Change the maximum number of tasks allowed to run at the same time.", "b-sec"),
      button("Open board in a tab", then(() => send("openTab")), "Open a wide copy of this board in an editor tab beside your code.", "b-sec"),
      // F110 / F224: the capability profiles a task or a governed run may use (profile-editor.js).
      typeof openProfileEditor === "function" ? button("Capability profiles\u2026", then(() => openProfileEditor()), "Create, check and apply the capability profiles tasks and governed runs use. Nothing is applied until you choose to.", "b-sec") : null),
    el("label", { title: "Highlight Needs you and Review cards with a “New” badge whenever they change after you last opened them." }, marks, " Mark what changed since I looked"),
    // Card size, the order you set and the parts of an open card, kept for this board (arrange.js).
    ...cardsControls(),
    ...newTaskControls(),
    ...agentDefaultControls(),
    ...deliveryControls(),
    ...finishControls(),
    el("h3", { textContent: state.folder ? `This folder · ${state.folder}` : "This folder" }),
    el("p", { className: "muted", textContent: [state.command ? `entomatica ${state.command}` : "", state.pushed ? "Live updates from the command" : "Reading the board every two seconds"].filter(Boolean).join(" · ") }),
    el("div", { className: "row" },
      state.entomaticalTasks > 0 ? button(`Import from Entomatical (${state.entomaticalTasks})…`, then(() => send("importEntomatical")), "Convert open and done Entomatical cards with their history into this board. Leaves .entomatical/ untouched.", "b-sec") : null,
      button("Settings", then(() => send("settings")), "Where the command is, and the programs offered for a task with no agent", "b-sec", "gear"),
      button("Turn off in this folder", then(() => send("off")), "Stop showing and reading this folder’s board. Tasks and running sessions are left alone.", "b-ghost")),
    el("p", { className: "muted", textContent: "J / K move between titles. Shift + Left / Right changes lane. P peeks. N starts a task. / searches. Escape, or a click elsewhere, closes what is open." }));
  openDialog(eaDialog, { live: true });
}

// What a new task starts on, for each agent, kept for the board as ui.defaults: { agent: { setting:
// value } }. A setting left on "Last used" is not kept, and follows that agent's last task
// (form-start.js). One agent is shown at a time, and its models are listed as New task lists them.
let defaultsFor = "";
function agentDefaultControls() {
  if (!PROVIDER_NAMES[defaultsFor]) defaultsFor = PROVIDER_NAMES[providerBox.value] ? providerBox.value : AGENT_PROVIDERS[0][0];
  const LAST = "\u0001last", which = choose("Agent", AGENT_PROVIDERS, "Whose starting settings to set.");
  which.value = defaultsFor;
  const boxes = {
    model: choose("Model", [], "The model a new task starts on."), effort: choose("Effort", [], "The effort a new task starts on."),
    permission: choose("Permissions", [], "The permission a new task starts on. Until this agent has run a task, Last used is its most permissive one."),
    place: choose("Opens in", [], "Where a new task opens."), account: choose("Account", [], "The account a new task runs on."),
  };
  let sig = "";
  const paint = () => {
    const p = defaultsFor, set = BoardStart.setFor(boardPref("defaults", null), p), list = listedModels(p)?.choices || [], choices = list.length ? list : FALLBACK_MODEL_CHOICES[p] || [];
    const chosen = choices.find((c) => c.value === set.model), all = agentRow(p)?.efforts;
    const efforts = chosen && choices.some((c) => c.efforts?.length) ? chosen.efforts || [] : all?.length ? all : Object.keys(EFFORT_NAMES);
    const items = {
      model: choices.map((c) => [c.value, c.label]), effort: efforts.map((e) => [e, effortName(p, e)]), permission: permissionItems(p),
      place: [["terminal", "This terminal"], ["held", "A terminal that keeps running"], ...panelPlaces(p).map(([v, label]) => [v, label.replace(/^Opens in /, "")])],
      account: usageOn() ? signInChoices(p) : [["", "This computer’s sign-in"], ...(state.accounts || []).filter((a) => a.provider === p).map((a) => [a.name, a.name])],
    };
    const now = JSON.stringify([p, set, items]);
    if (now === sig) return;
    sig = now;
    for (const [key, box] of Object.entries(boxes)) {
      const has = key in set, known = !has || items[key].some(([v]) => v === set[key]);
      fillSelect(box, [[LAST, "Last used"], ...items[key], ...(known ? [] : [[set[key], set[key]]])]);
      box.value = has ? set[key] : LAST;
    }
  };
  for (const [key, box] of Object.entries(boxes)) box.onchange = () => {
    const kept = boardPref("defaults", null), all = kept && typeof kept === "object" && !Array.isArray(kept) ? { ...kept } : {};
    const mine = BoardStart.setFor(all, defaultsFor);
    if (box.value === LAST) delete mine[key]; else mine[key] = box.value;
    all[defaultsFor] = mine;
    saveBoardPref("defaults", all); paint(); startWhereLeft(); syncComposer();
  };
  which.onchange = () => { defaultsFor = which.value; send("modelsWanted", { provider: defaultsFor }); paint(); };
  // Models that arrive while this is open are offered at once.
  if (defaultsMenu) liveModelMenus.delete(defaultsMenu);
  defaultsMenu = { sync: paint };
  liveModelMenus.add(defaultsMenu);
  paint();
  return [el("h3", { textContent: "What new tasks start on" }),
    el("div", { className: "form" }, el("div", { className: "cmp-grid" }, field("Agent", which), field("Model", boxes.model), field("Effort", boxes.effort), field("Permissions", boxes.permission), field("Opens in", boxes.place), field("Account", boxes.account))),
    el("p", { className: "muted", textContent: "Set for each agent. Last used follows that agent’s last task here. An agent with no task yet starts on its most permissive permission." })];
}
let defaultsMenu = null;

// A New task switch kept for this board so every view and window follows it:
// - ui.title-field (off until turned on): show the optional Title bar above the prompt box.
function newTaskControls() {
  const titleBar = el("input", { type: "checkbox", checked: showTitleBox(), onchange: () => { saveBoardPref("title-field", titleBar.checked); syncComposer(); } });
  return [el("h3", { textContent: "New tasks" }),
    el("label", { title: "Show an optional Title field above the prompt in New task. Off lets each provider name the task automatically." }, titleBar, " Show title bar in New task"),
    el("p", { className: "muted", textContent: "Off by default, leaving task naming to each provider’s default title. Turn on to show an optional Title box above the prompt." })];
}

// With a 0.9.0 command: the board's setting for automatically syncing a worktree task's work into
// the main folder while it keeps running. Stored as `deliver --every N`; off until set here.
function deliveryControls() {
  if (!delivering() || state.deliver === null || state.deliver === undefined) return [];
  const every = choose("Auto-sync worktree tasks to main", deliverChoices(state.deliver),
    "Automatically commits uncommitted worktree changes, merges main into the task’s branch, and fast-forwards your main folder every few turns and when a session ends. Never pushes, never runs checks, and keeps the task running.");
  every.value = String(state.deliver);
  every.onchange = () => send("deliverEvery", { turns: Number(every.value) });
  return [el("h3", { textContent: "Sync worktrees to main" }),
    el("div", { className: "form" }, field("Auto-sync worktree tasks to main", every)),
    el("p", { className: "muted", textContent: "Automatically commits uncommitted files in a task’s worktree, merges the main branch into it, and fast-forwards your main folder every few turns and when its session ends. Nothing is pushed, checked, or removed, and the task stays open. Applies to new worktree tasks; change an existing card from its menu (Auto-sync to main…)." })];
}

// Whether Finish ends leftover helper processes, deletes the task's worktree and merged branch,
// and runs `git worktree prune` after commit/merge/push succeed. On by default; kept for the board
// as ui.prune-worktree-on-finish so both the sidebar and CLI follow it.
const pruneWorktreeOnFinish = () => boardPref("prune-worktree-on-finish", true) !== false;
function finishControls() {
  const box = el("input", { type: "checkbox", checked: pruneWorktreeOnFinish(), onchange: () => saveBoardPref("prune-worktree-on-finish", box.checked) });
  return [el("h3", { textContent: "Finish" }),
    el("label", { title: "When Finish succeeds, stop leftover helper processes, delete the task’s worktree and branch, and prune stale git worktree entries." }, box, " Delete and prune worktrees when finished"),
    el("p", { className: "muted", textContent: "On by default. After Finish commits, merges, and pushes cleanly, it ends leftover helper processes, deletes the task’s worktree and branch, and runs git worktree prune. Turn off to keep finished worktrees on disk." })];
}

function eaFilters() {
  const { query, provider, account, stateFilter, filter, tab } = boardUi;
  return { query, provider, account, stateFilter, filter, tab };
}
function eaClear() {
  const workspace = Entomatica.capture();
  ea.undo = { ...eaFilters(), workspace }; searchInput.value = "";
  if (workspace) Entomatica.restore({ ...workspace, filter: "all" });
  setUi({ query: "", provider: "", account: "", stateFilter: "", filter: "all", tab: "", filtersOpen: false });
  (firstShown(".ws-undo") || eaUndo).focus();
}
function eaSyncBody() {
  const model = boardModel(currentLook(), currentMode());
  const n = model.counts["needs-input"], r = model.counts.review;
  setText(eaCounts, n + (n === 1 ? " needs you · " : " need you · ") + r + " to review");
  const z = model.snoozed || [];
  eaSnoozed.hidden = !z.length;
  if (z.length) {
    setText(eaSnoozed, `Snoozed ${z.length}`);
    eaSnoozed.title = `Snoozed out of Review: ${z.map((t) => `#${t.id} ${t.title}, until ${stamp(boardUi.snoozes[t.id].until)}`).join("; ")}. Click to show ${z.length === 1 ? "it" : "them"} again now.`;
  }
  const filter = eaFilters();
  const terms = [filter.query, PROVIDER_NAMES[filter.provider] || (filter.provider && "Terminal"), filter.account, filter.stateFilter && stateFilterWord(filter.stateFilter), STATUS_INFO[filter.filter]?.word].filter(Boolean);
  for (const p of boardRoot.querySelectorAll(".none")) {
    if (p.textContent !== "No cards match." && !p.dataset.eaEmpty) continue;
    const text = terms.length ? "No matches for " + terms.join(" · ") : "No cards match.";
    if (p.dataset.eaEmpty === text) continue;
    p.dataset.eaEmpty = text;
    p.replaceChildren(text, ...(terms.length ? [" ", button("Clear filters", eaClear, "Clear search text and all active filters to show every card.", "b-sec")] : []));
  }
  const idle = boardRoot.querySelector(".f-idle");
  if (idle) {
    setText(idle.querySelector("h3"), "No questions or reviews");
    setText(idle.querySelector("p"), model.counts.running + " running · " + model.counts.queued + " queued");
    let running = idle.querySelector("button");
    if (!running) {
      running = button("View running", () => { const t = boardModel(currentLook(), currentMode()).byKey.running.cards[0]; if (t) eaPeek(t); }, "Open the first currently running card to check its progress.", "b-sec");
      idle.append(running);
    }
    running.hidden = !model.counts.running;
  }
  if (snapshotReady && ea.seenTasks !== state.tasks) {
    ea.seenTasks = state.tasks;
    for (const id of ea.seen.keys()) if (!renderTasksById.has(id)) ea.seen.delete(id);
  }
}
// What a session asked, when it is waiting for the person.
const eaQuestion = (t) => (isRunning(t) && t.attention === "asked" ? (t.said || t.line || "It is waiting for your answer").trim() : "");
const eaEvidence = (t) => [t.isolated ? `Its own worktree · branch ${t.branch}` : "", t.checks === "passed" ? "Checks passed" : t.checks === "failed" ? "Checks failed" : ""].filter(Boolean).join(" · ");
// Only a fingerprint is kept, never the words. A step or the passing of time is not a new decision.
function eaRevision(t) {
  let h = 2166136261;
  for (const ch of [eaQuestion(t), columnOf(t), t.state, t.reply || ""].join("\u0001")) { h ^= ch.charCodeAt(0); h = Math.imul(h, 16777619); }
  return String(h >>> 0);
}
function eaChanged(t) {
  return ea.marks && ea.seen.has(t.id) && ea.seen.get(t.id) !== eaRevision(t) && (columnOf(t) === "needs-input" || columnOf(t) === "review");
}
function eaVisit(t) {
  ea.seen.set(t.id, eaRevision(t));
  if (boardUi.sel === t.id) return;
  const active = document.activeElement;
  const titles = [...boardRoot.querySelectorAll("button.tt")].filter(isShown);
  const index = titles.findIndex((b) => b.closest("[data-id]")?.dataset.id === t.id);
  ea.history.push({ ...eaFilters(), workspace: Entomatica.capture(), sel: boardUi.sel, idx: boardUi.idx, doneOpen: boardUi.doneOpen,
    focus: active?.dataset?.focusKey || "tt:" + t.id, index: Math.max(0, index),
    scroll: [...boardRoot.querySelectorAll("[data-scroll]")].filter(isShown).map((e) => [e.dataset.scroll, e.scrollTop, e.scrollLeft]) });
  if (ea.history.length > 50) ea.history.shift();
}
function eaReturn() {
  const prior = ea.history.pop();
  if (!prior) return;
  const { focus, index, scroll, workspace, ...patch } = prior;
  Entomatica.restore(workspace);
  const missing = patch.sel && !renderTasksById.has(patch.sel);
  if (missing) patch.sel = null;
  searchInput.value = patch.query; setUi({ ...patch, compose: false, accounts: false, filtersOpen: false });
  queueMicrotask(() => { for (const [k, y, x] of scroll) firstShown('[data-scroll="' + cssEsc(k) + '"]')?.scrollTo(x, y); });
  const target = firstShown('[data-focus-key="' + cssEsc(focus) + '"]');
  const titles = [...boardRoot.querySelectorAll("button.tt")].filter(isShown);
  (target || titles[Math.min(index, titles.length - 1)] || eaLayout).focus({ preventScroll: !!target });
  if (missing || !target) announce("The previous item is no longer visible. Returned to the nearest available item.");
}
function eaPeek(t) {
  if (!openCard(t.id)) return;
  const cardEl = firstShown('.card[data-task="' + cssEsc(t.id) + '"]');
  if (cardEl) { cardEl.tabIndex = -1; cardEl.focus(); }
}
// Whether this window can show the session of a task that asked something: its Focus or Open panel.
const eaShowsQuestion = (m) => !!eaQuestion(m.t) && showsSession(m.t);
// The setting entomatica.card.click: a click on a card brings up its session, unless it says "card".
const clickShowsSession = () => state.cardClick !== "card";
function eaPeekButton(m, compact) {
  // Where a click on the card goes to its session already, the small eye stays Peek.
  if (eaShowsQuestion(m) && !(compact && clickShowsSession())) return eaQuestionButton(m, compact);
  const label = eaQuestion(m.t) && !eaShowsQuestion(m) ? "View question" : m.status === "review" ? "Inspect" : "Peek";
  const b = button(compact ? "" : label, (e) => { e.stopPropagation(); eaPeek(m.t); }, label + " without leaving the board (P)", !compact && eaQuestion(m.t) ? "b-pri" : "b-ghost", compact ? "eye" : undefined);
  b.classList.add("ea-peek"); b.dataset.focusKey = "peek:" + m.id; b.ariaLabel = label + " · " + m.title;
  return b;
}
// Focus on a card that asked goes to the session itself, at its newest line, where the question is answered.
function eaQuestionButton(m, compact) {
  const b = button(compact ? "" : "Focus", (e) => { e.stopPropagation(); ea.seen.set(m.id, eaRevision(m.t)); send("show", { id: m.t.n }); },
    "Open the panel or terminal it runs in, at the bottom, to answer it", compact ? "b-ghost" : "b-pri", compact ? "eye" : undefined);
  b.classList.add("ea-peek"); b.dataset.focusKey = "question:" + m.id; b.ariaLabel = "Focus · " + m.title;
  return b;
}
// A card's buttons: Peek, then its own. The Focus above already goes where its own Focus or Open panel would,
// so a card that asked shows one of them, with Peek as an eye beside it.
function eaCardButtons(m) {
  const asks = eaShowsQuestion(m);
  return [eaPeekButton(m, false), ...(asks && clickShowsSession() ? [eaPeekButton(m, true)] : []),
    ...(asks ? m.main.filter((b) => b.dataset.cardAction !== "show") : m.main)];
}
const eaBadge = (m) => (eaChanged(m.t) ? el("span", { className: "ea-changed", textContent: "New", title: "Changed since you looked" }) : null);
function eaJump(target) {
  target.tabIndex = -1; target.focus({ preventScroll: true });
  target.scrollIntoView({ block: "nearest" });
}
function eaCardTools(node, t, acts) {
  if (classicMode()) return;
  const strip = el("div", { className: "ea-strip" });
  for (const [label, selector] of [["Question", ".asks"], ["Reply", '[data-sec="reply"]'], ["Terminal", '[data-sec="terminal"]'], ["Changes", '[data-sec="work"]'],
    ["Checks", '[data-sec="checks"]'], ["Prompts", '[data-sec="turns"]'], ["Agents", '[data-sec="run"]'], ["Activity", '[data-sec="activity"]']]) {
    const dest = node.querySelector(selector);
    if (!dest || dest.hidden) continue;
    const b = button(label, () => eaJump(dest), "Go to " + label, "b-ghost");
    b.dataset.focusKey = "jump:" + t.id + ":" + label;
    strip.append(b);
  }
  if (strip.childElementCount > 1) acts.before(strip);
}

// What a click on a card does, by the setting entomatica.card.click: bring up the terminal or panel
// its session runs in, or open the card on the board. A card with no session to show (queued, done,
// or in another window's terminal) opens on the board either way, so nothing is ever started here.
const openByClick = (id) => openCard(id, { toggle: !!LOOK_IMPLS[currentLook()]?.toggleOpen });
function activateCard(id) {
  const t = renderTasksById.get(id);
  if (!t) return;
  if (!clickShowsSession() || !showsSession(t)) { openByClick(id); return; }
  // It has been looked at, so its New mark goes. Back is for cards read on the board, and stays as it is.
  ea.seen.set(t.id, eaRevision(t));
  saveBoardUi();
  send("show", { id: t.n });
  announce(`Showing the session of ${t.title}`);
  render();
}
// One click handler for every card: its title, or anywhere on it that is not a control of its own.
// Peek, and a subtask's row inside an open card, always open the card on the board.
const CLICK_KEEPS = "button, select, input, textarea, label, summary, a, pre, [contenteditable], .card[data-task]";
boardRoot.addEventListener("click", (e) => {
  const opener = e.target.closest?.("[data-open]");
  if (opener && boardRoot.contains(opener)) {
    const id = opener.dataset.id || opener.closest("[data-id]")?.dataset.id;
    if (id) (opener.closest(".card[data-task]") ? openByClick : activateCard)(id);
    return;
  }
  // A workspace theme says itself what a click on its tasks does (workspaces/kit.js).
  if (menuDismissed || LOOK_IMPLS[currentLook()]?.workspace || e.target.closest?.(CLICK_KEEPS)) return;
  const found = summaryAt(e.target);
  if (found && !selectionOn(found.hit)) activateCard(found.t.id);
});
const typingIn = (node) => !!node?.closest?.("input, textarea, select, [contenteditable]");
document.addEventListener("keydown", (e) => {
  if (e.defaultPrevented || e.ctrlKey || e.altKey || e.metaKey) return;
  if (e.key === "Escape") {
    if (openMenuEl) { closeMenu(); e.preventDefault(); return; }
    if (anyModalDialogOpen() || document.querySelector("dialog.theme-editor[open]")) return;
    if (closeTopLayer()) e.preventDefault();
    return;
  }
  if (state.mode !== "board" || anyModalDialogOpen() || typingIn(e.target)) return;
  const impl = LOOK_IMPLS[currentLook()];
  if (impl?.key?.(e)) { e.preventDefault(); return; }
  const title = e.target.closest?.("button.tt"), id = title?.closest("[data-id]")?.dataset.id;
  if (e.key === "p" && id) { const t = renderTasksById.get(id); if (t) { e.preventDefault(); eaPeek(t); } return; }
  if (e.key === "j" || e.key === "k") {
    const titles = [...boardRoot.querySelectorAll("button.tt")].filter(isShown);
    if (!titles.length) return;
    const at = titles.indexOf(title), to = at < 0 ? 0 : Math.min(titles.length - 1, Math.max(0, at + (e.key === "j" ? 1 : -1)));
    e.preventDefault(); titles[to].focus();
    return;
  }
  if (impl?.workspace) return;
  if (e.key === "n" && !e.shiftKey) { e.preventDefault(); openComposer(); return; }
  if (e.key === "/") { e.preventDefault(); openSearch(); return; }
  if (!title || !e.shiftKey || !["ArrowLeft", "ArrowRight"].includes(e.key) || currentLook() !== "lanes") return;
  const lane = title.closest("[data-lane]");
  if (!lane) return;
  const lanes = [...boardRoot.querySelectorAll("[data-lane]")].filter((n) => isShown(n) && n.querySelector("button.tt"));
  const next = lanes[lanes.indexOf(lane) + (e.key === "ArrowLeft" ? -1 : 1)];
  if (!next) return;
  e.preventDefault();
  ea.laneFocus.set(lane.dataset.lane, id);
  const previous = ea.laneFocus.get(next.dataset.lane);
  (previous && next.querySelector('[data-id="' + cssEsc(previous) + '"] button.tt') || next.querySelector("button.tt")).focus();
});

const eaTitlePreview = el("div", { className: "ea-preview", attr: { "aria-hidden": "true" } });
boardRoot.addEventListener("focusin", (event) => {
  const title = event.target.closest?.("button.tt");
  if (eaBar.hidden || !title || !title.matches(":focus-visible")) return;
  eaTitlePreview.textContent = title.textContent + " · P to peek · J / K to move";
  eaBar.append(eaTitlePreview);
  eaTitlePreview.classList.toggle("ea-above", title.getBoundingClientRect().bottom > window.innerHeight * .75);
});
boardRoot.addEventListener("focusout", () => eaTitlePreview.remove());
