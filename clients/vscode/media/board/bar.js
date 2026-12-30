// Entomatica board page: top bar (back, counts, search, Settings, appearance), settings controls,
// peeking, navigation history, and card keyboard shortcuts.
// Adapted from r-spring/entomatical (development/entomatica at 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee,
// GNU GPL version 3 by its LICENSE file): media/board/entomatica.js.
// Changed: shared look in Settings (settings.js), createAgentFields(lastUsed) with close disposal.
const eaSaved = savedDrafts.boardUi?.edition || {}, ea = { history: [], laneFocus: new Map(), undo: null, created: "" };
document.body.classList.add("entomatica");
const eaPreferences = () => ({ workspaces: Entomatica.preferences() });
let eaOwnLook = eaSaved.look;
function eaTakeOwnLook() {
  const own = knownLook(eaOwnLook), was = sharedLook(); eaOwnLook = null;
  if (own && own !== was && !tabLook()) saveLook({ ...(inTab ? {} : { layout: own }), parts: { ...(state.look?.parts || {}), "layout.tab": inTab ? own : was } });
}
const eaNewLook = () => { ea.history.length = 0; ea.undo = null; closeAllOverlays(); };
const eaLookName = (id) => (id === "control" ? "Control Desk" : Entomatica.nameOf(id) || id[0].toUpperCase() + id.slice(1));

const eaPalette = button("Themes", () => ensureThemes(), "Switch or preview a theme", "b-sec", "layout");
eaPalette.setAttribute("aria-haspopup", "dialog");
const eaBack = button("Back", eaReturn, "Return to the card or view you were looking at before.", "b-sec", "left");
const eaUndo = button("Undo clear", () => { if (!ea.undo) return; const { workspace, ...patch } = ea.undo; ea.undo = null; Entomatica.restore(workspace); searchInput.value = patch.query; setUi(patch); }, "Restore the search query and filters you just cleared.", "b-ghost");
const eaFinishClean = Object.assign(button("Finish clean", () => send("finishClean"), "Finish every clean Review card in conflict-radar order, skipping any that conflict.", "b-sec", "done"), { hidden: true });
const eaCounts = el("span", { cls: "ea-counts" });
const tipIcon = (l, ic, fn, title) => Object.assign(iconButton(l, ic, fn), { title });
const eaSearch = tipIcon("Search cards", "search", openSearch, "Search cards by title, prompt text, or task number (shortcut: /).");
const eaSettings = tipIcon("Settings", "gear", () => ensureSettings(), "Settings: the layout and theme, every part of the board, what new tasks start on, Finish, and this extension’s settings.");
const eaChatBtn = typeof chatBoardTopControl === "function" ? chatBoardTopControl() : null;
const eaHorizonBtn = typeof horizonTopControl === "function" ? horizonTopControl() : el("div", { cls: "lh-pill", hidden: true });
const eaNotifBtn = typeof notifBoardTopControl === "function" ? notifBoardTopControl() : null;
const eaPrs = Object.assign(iconButton("Pull requests", "branch", () => ensurePr((pr) => pr.openList())), { title: "View open and recent pull requests on this project’s remote. Nothing is pushed or opened until you choose to." });
const pendingPrMsgs = [];
let lazyPrBadge = null, lazyPrOpen = 0, lazyPrNew = 0, lazyPrSecs = 60;
if (typeof BoardPr === "object" && BoardPr.attachTopButton) BoardPr.attachTopButton(eaPrs);
else { eaPrs.classList.add("pr-top-btn"); lazyPrBadge = el("span", { cls: "pr-badge", hidden: true }); eaPrs.append(lazyPrBadge); }
function paintPrBadge(btn, badge, open, fresh, secs) {
  if (!btn || !badge) return;
  const n = Number.isInteger(open) && open > 0 ? open : 0;
  badge.hidden = n === 0; badge.textContent = n > 99 ? "99+" : String(n); badge.classList.toggle("has-new", fresh > 0);
  const live = secs > 0 ? `Live every ${secs}s` : "Manual refresh";
  btn.title = `Pull requests · ${n ? `${n} open${fresh ? ` (${fresh} new)` : ""}` : "No open pull requests yet"} · ${live}. Click to view live PRs or assign a model to tackle them.`;
  btn.ariaLabel = n ? `Pull requests (${n} open${fresh ? `, ${fresh} new` : ""})` : "Pull requests";
}
function takeLazyPrBadge(m) {
  if (!m || typeof m !== "object") return;
  if (["prList", "prConfig", "prSeen", "prStatus"].includes(m.type)) { if (pendingPrMsgs.length >= 24) pendingPrMsgs.shift(); pendingPrMsgs.push(m); }
  if (m.type === "prList") {
    if (Number.isInteger(m.openCount) && m.openCount >= 0) lazyPrOpen = m.openCount;
    else if (Array.isArray(m.prs) && (m.state || "open") === "open") lazyPrOpen = m.prs.filter((p) => p && p.state === "OPEN").length;
    if (Array.isArray(m.newNumbers)) lazyPrNew = m.newNumbers.filter((n) => Number.isInteger(n)).length;
  }
  if (typeof m.refreshSeconds === "number") lazyPrSecs = m.refreshSeconds;
  if (m.type === "prSeen") lazyPrNew = 0;
  paintPrBadge(eaPrs, lazyPrBadge, lazyPrOpen, lazyPrNew, lazyPrSecs);
}
function replayPendingPr() {
  if (typeof BoardPr !== "object" || !BoardPr.receive) return;
  if (BoardPr.attachTopButton) { lazyPrBadge?.remove(); lazyPrBadge = null; BoardPr.attachTopButton(eaPrs); }
  for (const msg of pendingPrMsgs.splice(0)) BoardPr.receive(msg);
}
const eaAddonPills = el("span", { cls: "ea-addon-pills", hidden: true });
for (const [id, node] of [["bar.theme", eaPalette], ["bar.settings", eaSettings], ["bar.back", eaBack], ["bar.undo", eaUndo], ["bar.finishClean", eaFinishClean], ["bar.search", eaSearch], ["bar.prs", eaPrs], ["bar.horizon", eaHorizonBtn], ["bar.addonPills", eaAddonPills], ["bar.bell", eaNotifBtn], ["bar.chat", eaChatBtn]]) asPart(id, node);
const eaBar = el("div", { cls: "vs ea-bar", role: "region", ariaLabel: "Entomatica" },
  Entomatica.logo(), el("strong", { text: "Entomatica" }), eaPalette, eaBack, eaCounts, eaUndo, eaFinishClean, el("span", { cls: "sp" }),
  eaAddonPills, eaHorizonBtn, eaNotifBtn, eaChatBtn, eaPrs, eaSearch, eaSettings);
boardRoot.before(eaBar);
// Extra actions and large fonts may wrap. Reserve only the height actually drawn, for the bar and the banner under it.
if (typeof ResizeObserver === "function") {
  const heights = new ResizeObserver(() => {
    if (!eaBar.hidden) document.body.style.setProperty("--header-height", eaBar.offsetHeight + "px");
    document.body.style.setProperty("--newer-height", newerBar.offsetHeight + "px");
  });
  for (const bar of [eaBar, newerBar]) heights.observe(bar, { box: "border-box" });
}

const eaTools = [eaAddonPills, eaHorizonBtn, eaNotifBtn, eaChatBtn, eaPrs].filter(Boolean);
let lastAddonPillsSig = "";
function syncAddonSlots() {
  const pills = partOn("bar.addonPills")
    ? (state.addonSlots || []).filter((s) => s && s.mount === "bar.pill" && s.descriptor?.kind === "pill")
    : [];
  const sig = rawHash(pills);
  if (sig !== lastAddonPillsSig) {
    lastAddonPillsSig = sig;
    eaAddonPills.hidden = !pills.length;
    replaceKids(eaAddonPills, pills.map((s) => {
      const d = s.descriptor;
      const tone = d.tone && d.tone !== "neutral" ? ` tone-${d.tone}` : "";
      return el("button", {
        type: "button",
        cls: `b b-sec addon-pill${tone}`,
        title: d.tooltip || d.text,
        ariaLabel: d.badge != null ? `${d.text} (${d.badge})` : d.text,
        onclick: () => {
          if (d.action?.type === "open_panel") {
            send("addon", { action: "open-panel", id: s.addonId, ...(d.action.panel_id ? { panelId: d.action.panel_id } : {}) });
          } else if (d.action?.type === "emit_event" && d.action.event) {
            send("addon", { action: "slot-event", id: s.addonId, slotId: s.slotId, event: d.action.event, payload: {} });
          }
        },
      }, el("span", { cls: "addon-pill-text", text: d.text }),
        d.badge != null ? el("span", { cls: "addon-pill-badge", text: String(d.badge) }) : null);
    }));
  }
  if (typeof syncComposerAddonSlots === "function") syncComposerAddonSlots();
}
function placeTools() {
  const header = eaBar.hidden && boardRoot.querySelector(".ws-header");
  if (header && eaPalette.parentNode !== header) header.querySelector(".ws-brand").after(eaPalette);
  else if (!header && eaPalette.parentNode !== eaBar) eaBack.before(eaPalette);
  eaSearch.hidden = searchBox.parentNode !== popSearchSlot && isShown(searchBox);
  const foot = eaBar.hidden ? boardRoot.querySelector(".ws-utilities") : null;
  if (!eaTools.every((n) => n.parentNode === (foot || eaBar))) { if (foot) foot.append(...eaTools); else eaSearch.before(...eaTools); }
}
function eaSyncHeader() {
  if (typeof syncSettings === "function") syncSettings();
  syncAddonSlots();
  eaBar.hidden = state.mode !== "board" || !!LOOK_IMPLS[currentLook()]?.workspace;
  document.body.classList.toggle("ea-bar-hidden", eaBar.hidden);
  placeTools();
  eaBack.hidden = !ea.history.length;
  const backTo = renderTasksById.get(ea.history.at(-1)?.sel);
  eaBack.title = eaBack.ariaLabel = backTo ? "Back to " + backTo.title : "Return to what I was reading";
  eaCounts.hidden = ["focus", "operator", "starter"].includes(currentLook()); eaUndo.hidden = !ea.undo;
  const cleanReview = Array.isArray(state.conflicts?.clean_review) ? state.conflicts.clean_review : [];
  const hasAnyConflict = Array.isArray(state.conflicts?.tasks) && state.conflicts.tasks.some((t) => Array.isArray(t?.conflicts_with_main) && t.conflicts_with_main.length > 0);
  const showFinishClean = finishing() && partOn("bar.finishClean") && (cleanReview.length >= 2 || (cleanReview.length >= 1 && hasAnyConflict));
  eaFinishClean.hidden = !showFinishClean;
  if (showFinishClean) {
    setText(eaFinishClean, `Finish clean (${cleanReview.length})`);
    eaFinishClean.title = `Finish ${cleanReview.length} clean Review ${cleanReview.length === 1 ? "card" : "cards"} in radar order (${cleanReview.map((id) => `#${id}`).join(", ")}), skipping any that conflict.`;
  }
  const rawChoices = BoardTheme.choices(state.look), palette = state.look?.palette || "editor";
  const [id, name] = rawChoices.find(([key]) => key === palette) || rawChoices[0];
  eaPalette.dataset.palette = id;
  eaPalette.title = eaLookName(currentLook()) + " · " + name + " — switch or preview themes";
  const added = ea.created && renderTasksById.get(ea.created);
  if (added) { announce(added.title + " · " + STATUS_INFO[columnOf(added)].word); ea.created = ""; }
}

let defaultsFor = "", defaultsFields = null;

function agentDefaultControls() {
  defaultsFields?.dispose();
  if (!PROVIDER_NAMES[defaultsFor]) defaultsFor = PROVIDER_NAMES[composerProvider()] ? composerProvider() : AGENT_PROVIDERS[0][0];
  defaultsFields = createAgentFields({
    lastUsed: true, dialog: eaDialog, initial: { provider: defaultsFor },
    getSet: (p) => BoardStart.setFor(boardPref("defaults", null), p), onProviderChange: (p) => { defaultsFor = p; },
    onSet: (p, key, val) => {
      const kept = boardPref("defaults", null), all = kept && typeof kept === "object" && !Array.isArray(kept) ? { ...kept } : {}, mine = BoardStart.setFor(all, p);
      if (val === undefined) delete mine[key]; else mine[key] = val;
      all[p] = mine; saveBoardPref("defaults", all); startWhereLeft(); syncComposer();
    },
  });
  return [el("h3", { text: "What new tasks start on" }), el("div", { cls: "form" }, el("div", { cls: "cmp-grid" }, defaultsFields.fields)),
    el("p", { cls: "muted", text: "Set for each agent. Last used follows that agent’s last task here. An agent with no task yet starts on its most permissive permission." })];
}

const DELIVER_TARGETS = [["local", "Local git only"], ["remote", "Remote git only"], ["both", "Local and remote git"]];
function deliveryControls() {
  if (!delivering() || state.deliver == null) return [];
  const every = choose("Auto-commit and sync worktrees", deliverChoices(state.deliver), "Automatically commits uncommitted worktree files (skipping secrets) and syncs them to local and/or remote git every few turns and when a session ends. Keeps the task and worktree open.");
  every.value = String(state.deliver); every.onchange = () => send("deliverEvery", { turns: Number(every.value) });
  const target = choose("Sync destination", DELIVER_TARGETS, "Choose whether worktree auto-sync updates local main only, pushes the task’s branch to the remote only, or merges into local main and pushes to the remote.");
  target.value = state.deliverTarget || "local"; target.onchange = () => send("deliverTarget", { target: target.value });
  return [el("h3", { textContent: "Auto-commit and sync worktrees" }),
    el("div", { cls: "form" }, field("Auto-commit and sync worktrees", every), field("Sync destination", target)),
    el("p", { cls: "muted", text: "Applies to all open and new worktree tasks. Commits uncommitted files (skipping secrets) every few turns and when a session ends, then merges into local main, pushes the worktree branch to the remote, or both. Tasks and worktrees stay open." })];
}

const pruneWorktreeOnFinish = () => boardPref("prune-worktree-on-finish", true) !== false;
const FINISH_PUSH = [["push", "Finish pushes"], ["local", "Finish pushes nothing"], ["ask", "Finish asks whether to push"]];
const finishPush = () => { const kept = boardPref("finish-push", "push"); return FINISH_PUSH.some(([v]) => v === kept) ? kept : "push"; };
const FINISH_CONFLICTS = [["resolve", "Resolve in task’s session, then finish"], ["ask", "Ask before resolving"], ["stop", "Stop Finish on conflict"]];
const finishConflicts = () => { const kept = boardPref("finish-conflicts", "resolve"); return FINISH_CONFLICTS.some(([v]) => v === kept) ? kept : "resolve"; };
function finishControls() {
  const sel = (l, v, items, tip, onSet) => { const s = choose(l, items, tip); s.value = v; s.onchange = () => onSet(s.value); return field(l, s); };
  const box = el("input", { type: "checkbox", checked: pruneWorktreeOnFinish(), onchange: () => saveBoardPref("prune-worktree-on-finish", box.checked) });
  return [el("h3", { textContent: "Finish" }),
    el("div", { className: "form" },
      sel("Finish in Review and Needs you", finishPush(), FINISH_PUSH, "What Finish does about the remote for a card in Review or Needs you. On any other card it always asks.", (v) => { saveBoardPref("finish-push", v); render(); }),
      sel("When Finish hits a merge conflict", finishConflicts(), FINISH_CONFLICTS, "What Finish does when a worktree branch conflicts with main (or origin/main when pushing).", (v) => { saveBoardPref("finish-conflicts", v); render(); })),
    el("label", { title: "When Finish succeeds, stop leftover helper processes, delete the task’s worktree and branch, and prune stale git worktree entries." }, box, " Delete and prune worktrees when finished"),
    el("p", { className: "muted", textContent: "On by default. After Finish commits, merges, and pushes cleanly, it ends leftover helper processes, deletes the task’s worktree and branch, and runs git worktree prune. Turn off to keep finished worktrees on disk." })];
}

const eaFilters = () => { const { query, provider, account, stateFilter, filter, tab } = boardUi; return { query, provider, account, stateFilter, filter, tab }; };
function eaClear() {
  const workspace = Entomatica.capture(); ea.undo = { ...eaFilters(), workspace }; searchInput.value = "";
  if (workspace) Entomatica.restore({ ...workspace, filter: "all" });
  setUi({ query: "", provider: "", account: "", stateFilter: "", filter: "all", tab: "", filtersOpen: false });
  (firstShown(".ws-undo") || eaUndo).focus();
}
function eaSyncBody() {
  const model = boardModel(currentLook(), currentMode()), n = model.counts["needs-input"], f = eaFilters();
  setText(eaCounts, `${n} ${n === 1 ? "needs" : "need"} you · ${model.counts.review} to review`);
  const terms = [f.query, PROVIDER_NAMES[f.provider] || (f.provider && "Terminal"), f.account, f.stateFilter && stateFilterWord(f.stateFilter), STATUS_INFO[f.filter]?.word].filter(Boolean);
  for (const p of boardRoot.querySelectorAll(".none")) {
    if (p.textContent !== "No cards match." && !p.dataset.eaEmpty) continue;
    const text = terms.length ? "No matches for " + terms.join(" · ") : "No cards match.";
    if (p.dataset.eaEmpty !== text) { p.dataset.eaEmpty = text; replaceKids(p, [text, terms.length && [" ", button("Clear filters", eaClear, "Clear search text and all active filters to show every card.", "b-sec")]]); }
  }
  const idle = boardRoot.querySelector(".f-idle");
  if (idle) {
    setText(idle.querySelector("h3"), "No questions or reviews");
    setText(idle.querySelector("p"), `${model.counts.running} running · ${model.counts.queued} queued`);
    let running = idle.querySelector("button");
    if (!running) idle.append(running = button("View running", () => { const t = boardModel(currentLook(), currentMode()).byKey.running.cards[0]; if (t) eaPeek(t); }, "Open the first currently running card to check its progress.", "b-sec"));
    running.hidden = !model.counts.running;
  }
}

const eaQuestion = (t) => (isRunning(t) && t.attention === "asked" ? (t.said || t.line || "It is waiting for your answer").trim() : "");
const eaEvidence = (t) => [t.isolated && `Its own worktree · branch ${t.branch}`, t.checks === "passed" ? "Checks passed" : t.checks === "failed" && "Checks failed"].filter(Boolean).join(" · ");
function eaVisit(t) {
  if (boardUi.sel === t.id) return;
  const titles = [...boardRoot.querySelectorAll("button.tt")].filter(isShown);
  ea.history.push({ ...eaFilters(), workspace: Entomatica.capture(), sel: boardUi.sel, idx: boardUi.idx, doneOpen: boardUi.doneOpen,
    focus: document.activeElement?.dataset?.focusKey || "tt:" + t.id, index: Math.max(0, titles.findIndex((b) => b.closest("[data-id]")?.dataset.id === t.id)),
    scroll: [...boardRoot.querySelectorAll("[data-scroll]")].filter(isShown).map((e) => [e.dataset.scroll, e.scrollTop, e.scrollLeft]) });
  if (ea.history.length > 50) ea.history.shift();
}
function eaReturn() {
  const prior = ea.history.pop(); if (!prior) return;
  const { focus, index, scroll, workspace, ...patch } = prior, missing = patch.sel && !renderTasksById.has(patch.sel);
  Entomatica.restore(workspace); if (missing) patch.sel = null;
  searchInput.value = patch.query; setUi({ ...patch, ...overlayResetPatch(), compose: false });
  queueMicrotask(() => { for (const [k, y, x] of scroll) firstShown('[data-scroll="' + cssEsc(k) + '"]')?.scrollTo(x, y); });
  const target = firstShown('[data-focus-key="' + cssEsc(focus) + '"]'), titles = [...boardRoot.querySelectorAll("button.tt")].filter(isShown);
  (target || titles[Math.min(index, titles.length - 1)] || firstShown("[data-focus-key=ws-tools]") || eaSettings).focus({ preventScroll: !!target });
  if (missing || !target) announce("The previous item is no longer visible. Returned to the nearest available item.");
}
const eaPeek = (t) => { if (!openCard(t.id)) return; const c = firstShown('.card[data-task="' + cssEsc(t.id) + '"]'); if (c) { c.tabIndex = -1; c.focus(); } };
const eaShowsQuestion = (m) => !!eaQuestion(m.t) && showsSession(m.t);
const clickShowsSession = () => state.cardClick !== "card";
function eaPeekButton(m, compact) {
  const make = (label, key, fn, tip, kind) => { const b = button(compact ? "" : label, (e) => { e.stopPropagation(); fn(); }, tip, kind, compact ? "eye" : undefined); b.classList.add("ea-peek"); b.dataset.focusKey = `${key}:${m.id}`; b.ariaLabel = `${label} · ${m.title}`; return b; };
  if (eaShowsQuestion(m) && !(compact && clickShowsSession())) return make("Focus", "question", () => send("show", { id: m.t.n }), "Open the panel or terminal it runs in, at the bottom, to answer it", compact ? "b-ghost" : "b-pri");
  const label = eaQuestion(m.t) && !eaShowsQuestion(m) ? "View question" : "Peek";
  return make(label, "peek", () => eaPeek(m.t), label + " without leaving the board (P)", !compact && eaQuestion(m.t) ? "b-pri" : "b-ghost");
}
const eaCardButtons = (m) => { const asks = eaShowsQuestion(m); return [eaPeekButton(m, false), ...(asks && clickShowsSession() ? [eaPeekButton(m, true)] : []), ...(asks ? m.main.filter((b) => b.dataset.cardAction !== "show") : m.main), ...(stopInRow(m.t) && m.stop ? [m.stop] : [])]; };
function eaCardTools(node, t, acts) {
  const btns = [["Question", ".asks"], ["Reply", '[data-sec="reply"]'], ["Terminal", '[data-sec="terminal"]'], ["Changes", '[data-sec="work"]'], ["Checks", '[data-sec="checks"]'], ["Prompts", '[data-sec="turns"]'], ["Agents", '[data-sec="run"]'], ["Activity", '[data-sec="activity"]']]
    .map(([l, sel]) => { const d = node.querySelector(sel); if (!d || d.hidden) return null; const b = button(l, () => { d.tabIndex = -1; d.focus({ preventScroll: true }); d.scrollIntoView({ block: "nearest" }); }, "Go to " + l, "b-ghost"); b.dataset.focusKey = `jump:${t.id}:${l}`; return b; }).filter(Boolean);
  if (btns.length > 1) acts.before(el("div", { cls: "ea-strip" }, btns));
}

const openByClick = (id) => openCard(id, { toggle: !!LOOK_IMPLS[currentLook()]?.toggleOpen });
function activateCard(id) {
  const t = renderTasksById.get(id); if (!t) return;
  if (!clickShowsSession() || !showsSession(t)) { openByClick(id); return; }
  send("show", { id: t.n }); announce(`Showing the session of ${t.title}`);
}
boardRoot.addEventListener("click", (e) => {
  const opener = e.target.closest?.("[data-open]");
  // The click that closes an open menu opens nothing. A key press has no pointer, so it has no detail.
  if (opener && menuDismissed && e.detail) return;
  if (opener && boardRoot.contains(opener)) { const id = opener.dataset.id || opener.closest("[data-id]")?.dataset.id; if (id) (opener.closest(".card[data-task]") ? openByClick : activateCard)(id); return; }
  if (menuDismissed || LOOK_IMPLS[currentLook()]?.workspace || e.target.closest?.("button, select, input, textarea, label, summary, a, pre, [contenteditable], .card[data-task]")) return;
  const found = summaryAt(e.target); if (found && !selectionOn(found.hit)) activateCard(found.t.id);
});
document.addEventListener("keydown", (e) => {
  if (e.defaultPrevented || e.ctrlKey || e.altKey || e.metaKey) return;
  if (e.key === "Escape") { if (openMenuEl) { closeMenu(); e.preventDefault(); } else if (!anyModalDialogOpen() && !document.querySelector("dialog.theme-editor[open]") && closeTopLayer()) e.preventDefault(); return; }
  if (state.mode !== "board" || anyModalDialogOpen() || e.target?.closest?.("input, textarea, select, [contenteditable], .card-terminal, dialog")) return;
  const impl = LOOK_IMPLS[currentLook()]; if (impl?.key?.(e)) { e.preventDefault(); return; }
  const title = e.target.closest?.("button.tt"), id = title?.closest("[data-id]")?.dataset.id;
  if (e.key === "p" && id && partOn("keys.peek")) { const t = renderTasksById.get(id); if (t) { e.preventDefault(); eaPeek(t); } return; }
  if ((e.key === "j" || e.key === "k") && partOn("keys.move")) {
    const titles = [...boardRoot.querySelectorAll("button.tt")].filter(isShown); if (!titles.length) return;
    const at = titles.indexOf(title); e.preventDefault(); titles[at < 0 ? 0 : Math.min(titles.length - 1, Math.max(0, at + (e.key === "j" ? 1 : -1)))].focus(); return;
  }
  if (impl?.workspace) return;
  if (e.key === "n" && !e.shiftKey && partOn("keys.newTask")) { e.preventDefault(); openComposer(); return; }
  if (e.key === "/" && partOn("keys.search")) { e.preventDefault(); openSearch(); return; }
  if (!title || !e.shiftKey || !["ArrowLeft", "ArrowRight"].includes(e.key) || currentLook() !== "lanes") return;
  const lane = title.closest("[data-lane]"), lanes = lane && [...boardRoot.querySelectorAll("[data-lane]")].filter((n) => isShown(n) && n.querySelector("button.tt"));
  const next = lanes?.[lanes.indexOf(lane) + (e.key === "ArrowLeft" ? -1 : 1)]; if (!next) return;
  e.preventDefault(); ea.laneFocus.set(lane.dataset.lane, id);
  const prev = ea.laneFocus.get(next.dataset.lane);
  ((prev && next.querySelector('[data-id="' + cssEsc(prev) + '"] button.tt')) || next.querySelector("button.tt")).focus();
});

const eaTitlePreview = el("div", { cls: "ea-preview", attr: { "aria-hidden": "true" } });
boardRoot.addEventListener("focusin", (e) => {
  const title = e.target.closest?.("button.tt");
  if (eaBar.hidden || !title || !title.matches(":focus-visible")) return;
  eaTitlePreview.textContent = [title.textContent, partOn("keys.peek") && "P to peek", partOn("keys.move") && "J / K to move"].filter(Boolean).join(" · ");
  eaBar.append(eaTitlePreview); eaTitlePreview.classList.toggle("ea-above", title.getBoundingClientRect().bottom > window.innerHeight * .75);
});
boardRoot.addEventListener("focusout", () => eaTitlePreview.remove());
