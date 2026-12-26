// Entomatica board page: Live Pull Requests (F176, F199), repo-level PR assignment defaults,
// per-PR Tackle/Assign form, Create PR form, and a card's PR status chips and section.
// Everything here asks the editor (`entomatica pr list|show|preview|create|status --json`);
// live polling only reads the Git remote, and no model is ever started until you click Tackle or
// Start now.
//
// SOURCE: media/board/pr.js (r-spring/entomatical development/entomatica at
// 1a7e7f0, GNU GPL version 3, by its LICENSE file; see board/LICENSE). Changes: the dialogs use this
// page's own `ea-dialog` frame; state is kept here and updated by `BoardPr.receive`; added live PR
// polling status & top-bar badge, multi-remote selector, repository default PR assignment controls
// (`ui.pr-tackle`), one-click Tackle and per-PR Assign/Tackle dialog (Work on PR or Review PR, with
// each provider's own live models, efforts, permissions, opens-in, account, Goal/Swarm, and worktree).
const PR_HOST_NAMES = { gitlab: "GitLab", azure: "Azure DevOps", bitbucket: "Bitbucket", github: "GitHub" };
const prHostName = (host) => PR_HOST_NAMES[host] || "Git";
const prPrefixOf = (host) => host === "gitlab" ? "!" : "#";
const prShortOf = (host) => host === "gitlab" ? "MR" : "PR";
const prHttp = (url) => typeof url === "string" && /^https?:\/\//i.test(url);
const PR_TACKLE_MODES = [["work", "Work on PR (fix feedback & checks)"], ["review", "Review PR (read-only)"]];
const PR_TACKLE_SHORT = { work: "Work on PR", review: "Review PR" };

const prState = {
  repo: null,
  prs: [],
  remotes: [],
  remote: "",
  loading: false,
  error: "",
  available: true,
  stateFilter: "open",
  openCount: 0,
  at: 0,
  live: true,
  refreshSeconds: 60,
  newNumbers: new Set(),
};
// PR numbers currently being turned into tasks, and per-PR tackle errors.
const prTackling = new Set(), prTackleErrors = new Map();
// What was last read of each task's pull request: { pr, at }, and `error` when the last look failed.
// `prRevs` counts the changes, for the cards that show it.
const prByTask = new Map(), prRevs = new Map();
const prRepaint = () => { if (typeof queueRender === "function") queueRender(); };
function prNote(id, what) {
  if (what) prByTask.set(String(id), { ...prByTask.get(String(id)), asking: false, ...what });
  else prByTask.delete(String(id));
  prRevs.set(String(id), (prRevs.get(String(id)) || 0) + 1);
  prRepaint();
  syncPrListDialog();
}

function prDialog(title, ...kids) {
  const dlg = el("dialog", { className: "vs ea-dialog pr-dialog", ariaLabel: title });
  const close = typeof iconButton === "function" ? iconButton("Close", "x", () => dlg.close()) : button("Close", () => dlg.close(), "", "b-sec");
  dlg.append(el("header", { className: "row" }, el("h3", { textContent: title }), el("span", { className: "sp" }), close), ...kids);
  return dlg;
}

function prNumberOf(t) {
  const live = prByTask.get(String(t?.id))?.pr;
  if (Number.isInteger(live?.number) && live.number > 0) return live.number;
  if (Number.isInteger(t?.pullRequestNumber) && t.pullRequestNumber > 0) return t.pullRequestNumber;
  const m = /\/(?:pull|-\/merge_requests|pullrequest|pull-requests)\/(\d+)(?:[/?#]|$)/i.exec(t?.pullRequest || "");
  return m ? Number(m[1]) : undefined;
}
function prSummaryChipsFrom(pr) {
  if (!pr) return [];
  const prefix = prPrefixOf(pr.host), short = prShortOf(pr.host);
  const st = pr.state === "MERGED" ? "Merged" : pr.state === "CLOSED" ? "Closed" : pr.isDraft ? "Draft" : "Open";
  const chips = [chipEl(`${short} ${prefix}${pr.number} · ${st}`, pr.state === "MERGED" ? "pr-merged" : "", `${prHostName(pr.host)} ${short} ${prefix}${pr.number}: ${pr.title || st}`)];
  if (pr.state === "OPEN") {
    if (pr.reviewDecision === "APPROVED") chips.push(chipEl("Approved", "pr-ok"));
    else if (pr.reviewDecision === "CHANGES_REQUESTED") chips.push(chipEl("Changes requested", "warn"));
    else if (pr.reviewDecision === "REVIEW_REQUIRED") chips.push(chipEl("Review needed"));
    if (pr.checksState === "SUCCESS") chips.push(chipEl("Checks passed", "pr-ok", pr.checksSummary || "Checks passed"));
    else if (pr.checksState === "FAILURE") chips.push(chipEl("Checks failing", "err", pr.checksSummary || "Checks failing"));
    else if (pr.checksState === "PENDING") chips.push(chipEl("Checks running", "warn", pr.checksSummary || "Checks running"));
    if (pr.mergeable === "CONFLICTING") chips.push(chipEl("Merge conflicts", "err"));
  }
  return chips;
}
// A card's chips: what the editor last read of its pull request, if any. The first says which it is.
function prStatusChips(t) {
  return prSummaryChipsFrom(prByTask.get(String(t?.id))?.pr);
}
// The open card's Pull request section, or null when none is known.
function prCardSection(t) {
  const known = prByTask.get(String(t?.id)), live = known?.pr;
  if (!live && !known?.error) return null;
  const again = button(known.asking ? "Reading…" : "Refresh PR", () => { prNote(t.id, { asking: true }); send("prStatus", { id: t.n }); }, "Read its pull request’s state, checks and review from your Git remote now", "b-sec");
  again.disabled = !!known.asking; again.dataset.focusKey = `act:${t.id}:pr`;
  const wrong = known.error ? el("div", { className: "pr-err", role: "alert", textContent: `It could not be read: ${known.error}` }) : null;
  if (!live) return el("div", { className: "pr-card-box" }, wrong, el("div", { className: "row" }, again));
  const prefix = prPrefixOf(live.host), short = prShortOf(live.host);
  const metaParts = [prHostName(live.host), live.headRefName && live.baseRefName ? `${live.headRefName} → ${live.baseRefName}` : live.headRefName,
    live.author && `by ${live.author}`, typeof live.commentCount === "number" && `${live.commentCount} comment${live.commentCount === 1 ? "" : "s"}`,
    live.checksSummary && `Checks: ${live.checksSummary}`, known.at && `read at ${commandTime(known.at)}`].filter(Boolean);
  const acts = [
    prHttp(live.url) && button(`Open ${short}`, () => send("openExternalUrl", { url: live.url }), "Open this pull request in your browser", "b-sec"),
    again,
  ].filter(Boolean);
  return el("div", { className: "pr-card-box" },
    el("div", { className: "pr-card-head" }, el("strong", { textContent: `${short} ${prefix}${live.number}: ${live.title || t.title}` }), ...prSummaryChipsFrom(live)),
    el("div", { className: "pr-card-meta", textContent: metaParts.join(" · ") }), wrong, el("div", { className: "row" }, ...acts));
}

// ---- Top-bar live badge -------------------------------------------------------------------------
let prTopBtn = null, prTopBadge = null;
function attachPrTopButton(btn) {
  if (!btn) return;
  prTopBtn = btn;
  btn.classList.add("pr-top-btn");
  prTopBadge = el("span", { className: "pr-badge", hidden: true });
  btn.append(prTopBadge);
  syncPrTopButton();
}
function syncPrTopButton() {
  if (!prTopBtn || !prTopBadge) return;
  const open = Number.isInteger(prState.openCount) && prState.openCount > 0 ? prState.openCount : 0;
  const fresh = prState.newNumbers.size;
  prTopBadge.hidden = open === 0;
  prTopBadge.textContent = open > 99 ? "99+" : String(open);
  prTopBadge.classList.toggle("has-new", fresh > 0);
  const liveLabel = prState.refreshSeconds > 0 ? `Live every ${prState.refreshSeconds}s` : "Manual refresh";
  const countPart = open ? `${open} open${fresh ? ` (${fresh} new)` : ""}` : "No open pull requests yet";
  prTopBtn.title = `Pull requests · ${countPart} · ${liveLabel}. Click to view live PRs or assign a model to tackle them.`;
  prTopBtn.ariaLabel = open ? `Pull requests (${open} open${fresh ? `, ${fresh} new` : ""})` : "Pull requests";
}

// ---- Repository PR Tackle defaults (`ui.pr-tackle`) ---------------------------------------------
function cleanPrTackleConfig(raw) {
  const providers = typeof AGENT_PROVIDERS !== "undefined" ? AGENT_PROVIDERS.map(([id]) => id) : ["claude", "codex", "grok", "antigravity"];
  const fallbackProvider = (typeof BoardStart === "object" && typeof boardPref === "function" ? BoardStart.take(boardPref("new-task", null))?.provider : "") || providers[0];
  const base = raw && typeof raw === "object" && !Array.isArray(raw) ? raw : null;
  const provider = base && providers.includes(base.provider) ? base.provider : fallbackProvider;
  const start = typeof providerStart === "function" ? providerStart(provider) : { account: "", model: "", effort: "", permission: "bypass", place: "panel" };
  const taken = typeof BoardStart === "object" ? BoardStart.take({ ...start, ...(base || {}), provider }) : null;
  const mode = base?.mode === "review" ? "review" : "work";
  return {
    mode,
    provider,
    model: taken?.model ?? (typeof base?.model === "string" ? base.model.trim() : start.model || ""),
    effort: taken?.effort ?? (typeof base?.effort === "string" ? base.effort : start.effort || ""),
    permission: taken?.permission || start.permission || "bypass",
    place: taken?.place || start.place || "panel",
    account: taken?.account ?? (typeof base?.account === "string" ? base.account : start.account || ""),
    worktree: base && typeof base.worktree === "boolean" ? base.worktree : true,
    goalMode: base?.goalMode === true && (provider === "codex" || provider === "antigravity"),
    swarmMode: base?.swarmMode === true && provider === "antigravity",
    ...(taken?.agyOrchestrator ? { agyOrchestrator: taken.agyOrchestrator } : {}),
  };
}
function readPrTacklePref() {
  return cleanPrTackleConfig(typeof boardPref === "function" ? boardPref("pr-tackle", null) : null);
}
function savePrTacklePref(cfg) {
  const clean = cleanPrTackleConfig(cfg);
  if (typeof saveBoardPref === "function") saveBoardPref("pr-tackle", clean);
  return clean;
}
function formatPrTackleSummary(cfg) {
  const c = cleanPrTackleConfig(cfg);
  const provName = (typeof PROVIDER_NAMES === "object" && PROVIDER_NAMES[c.provider]) || c.provider;
  const effLabel = c.effort && typeof effortName === "function" ? effortName(c.provider, c.effort) : c.effort;
  const modelPart = c.model ? (effLabel ? `${c.model} (${effLabel})` : c.model) : (effLabel ? `Default model (${effLabel})` : "Default model");
  const permPart = typeof permissionItems === "function"
    ? (permissionItems(c.provider).find(([v]) => v === c.permission)?.[1] || c.permission || "Default permissions")
    : (c.permission || "Default permissions");
  const placePart = c.place === "panel" ? "Panel" : c.place === "held" ? "Held terminal" : "Terminal";
  return [PR_TACKLE_SHORT[c.mode] || "Work on PR", provName, modelPart, permPart, placePart, c.worktree ? "Worktree" : "Main folder"].filter(Boolean).join(" · ");
}

// Reusable native Entomatica assignment picker (reuses card.js's modelMenu, permissionMenu,
// agyOrchestratorMenu, signInChoices, panelPlaces, Goal/Swarm toggles, and liveModelMenus).
function buildPrAssignControls(initial, { onChange } = {}) {
  const cfg = cleanPrTackleConfig(initial);
  const mode = choose("Action", PR_TACKLE_MODES, "Work on PR fixes feedback and failing checks; Review PR performs a read-only review.");
  mode.value = cfg.mode;
  const providerList = typeof AGENT_PROVIDERS !== "undefined" ? AGENT_PROVIDERS : [["claude", "Claude"], ["codex", "Codex"], ["grok", "Grok"], ["antigravity", "Antigravity"]];
  const provider = choose("Agent", providerList, "Choose which AI provider tackles the pull request. Its available models, efforts, and permissions load automatically.");
  provider.value = cfg.provider;
  const model = el("input", { type: "text", value: cfg.model, placeholder: "Model ID", title: "Type a custom model ID." });
  const effortItems = typeof EFFORT_NAMES === "object" ? Object.entries(EFFORT_NAMES) : [["low", "Low"], ["medium", "Medium"], ["high", "High"]];
  const effort = choose("Effort", effortItems, "How hard the model thinks before answering.");
  if (typeof setSelect === "function") setSelect(effort, cfg.effort); else effort.value = cfg.effort;
  const permItems = typeof ANY_PERMISSIONS !== "undefined" ? ANY_PERMISSIONS : [["ask", "Ask"], ["edits", "Edits"], ["auto", "Auto"], ["plan", "Plan"], ["bypass", "Bypass"]];
  const permission = choose("Permissions", permItems, "What the agent may do without asking, in that agent’s own words.");
  if (typeof setSelect === "function") setSelect(permission, cfg.permission); else permission.value = cfg.permission;
  const place = choose("Opens in", [["terminal", "This terminal"]], "Where the task’s session opens: This terminal, a held terminal, or the agent’s IDE panel.");
  const placeChoices = () => {
    const was = place.value || cfg.place;
    const panels = typeof panelPlaces === "function" ? panelPlaces(provider.value).map(([v, label]) => [v, label.replace(/^Opens in /, "").replace(/^./, (c) => c.toUpperCase())]) : [];
    fillSelect(place, [["terminal", "This terminal"], ["held", "A terminal that keeps running"], ...panels]);
    place.value = [...place.options].some((o) => o.value === was) ? was : (panels[0]?.[0] || "terminal");
  };
  placeChoices();
  if ([...place.options].some((o) => o.value === cfg.place)) place.value = cfg.place;

  const account = choose("Account", [["", "This computer’s sign-in"], ...((state.accounts || []).map((a) => [a.name, `${a.name} · ${(typeof PROVIDER_NAMES === "object" && PROVIDER_NAMES[a.provider]) || a.provider}`]))], "Which logged-in account runs this task.");
  account.value = cfg.account;
  const [accountRoom, accountNote] = typeof signInHintEls === "function" ? signInHintEls() : [el("span", { hidden: true }), el("span", { hidden: true })];
  const paintAccount = (fill) => {
    if (typeof usageOn === "function" && usageOn()) {
      if (fill && typeof signInChoices === "function") {
        const was = account.value;
        fillSelect(account, signInChoices(provider.value));
        account.value = [...account.options].some((o) => o.value === was) ? was : "";
      }
      if (typeof paintSignInHints === "function") paintSignInHints(provider.value, account.value, accountRoom, accountNote);
    }
  };
  paintAccount(true);
  const accountField = field("Account", account, accountRoom, accountNote);
  const inCodexPanel = () => provider.value === "codex" && place.value === "panel" && typeof codexPanels === "function" && codexPanels();
  const paintSignIn = () => { accountField.hidden = inCodexPanel(); };

  const menu = typeof modelMenu === "function"
    ? modelMenu(() => provider.value, model, effort, cfg.effort, { keepFor: cfg.provider, unset: { model: !cfg.model, effort: !cfg.effort } })
    : { pick: el("span", { hidden: true }), line: el("span", { hidden: true }), sync() {}, agentPicked() {} };
  const allowed = typeof permissionMenu === "function"
    ? permissionMenu(() => provider.value, () => place.value, permission, { keep: cfg.permission, keepFor: cfg.provider, unset: !cfg.permission })
    : { note: el("span", { hidden: true }), sync() {}, agentPicked() {} };
  const orch = typeof agyOrchestratorMenu === "function"
    ? agyOrchestratorMenu(() => provider.value, () => model.value, cfg.agyOrchestrator)
    : { el: el("span", { hidden: true }), sync() {}, set() {}, value: () => null };
  if (typeof liveModelMenus === "object" && liveModelMenus.add) liveModelMenus.add(menu).add(allowed).add(orch);
  menu.sync(); allowed.sync(); orch.sync();

  const goalBtn = typeof toggleButton === "function" ? toggleButton(cfg.goalMode, "Goal: On", "Goal: Off", typeof GOAL_TIP_CODEX === "string" ? GOAL_TIP_CODEX : "") : el("span", { hidden: true });
  const swarmBtn = typeof toggleButton === "function" ? toggleButton(cfg.swarmMode, "Swarm: On", "Swarm: Off", typeof SWARM_TIP_AGY === "string" ? SWARM_TIP_AGY : "") : el("span", { hidden: true });
  const modeRow = el("div", { className: "cmp-opts" }, goalBtn, swarmBtn);
  const worktreeBox = el("input", { type: "checkbox", checked: cfg.worktree });
  const worktreeToggle = el("label", { className: "toggle", title: "Run in its own isolated Git worktree branch so your main folder stays untouched." }, worktreeBox, "Own worktree");

  const syncModes = () => {
    const p = provider.value, codexGoalOk = p === "codex" && typeof codexPanels === "function" && codexPanels(), agyOn = p === "antigravity";
    goalBtn.hidden = !(codexGoalOk || agyOn);
    if (typeof GOAL_TIP_AGY === "string" && typeof GOAL_TIP_CODEX === "string") goalBtn.title = agyOn ? GOAL_TIP_AGY : GOAL_TIP_CODEX;
    if (goalBtn.hidden) goalBtn.checked = false;
    if (codexGoalOk && goalBtn.checked && place.value !== "panel") place.value = "panel";
    swarmBtn.hidden = !agyOn;
    if (swarmBtn.hidden) swarmBtn.checked = false;
    modeRow.hidden = goalBtn.hidden && swarmBtn.hidden;
    orch.sync();
  };

  const read = () => cleanPrTackleConfig({
    mode: mode.value,
    provider: provider.value,
    model: model.value.trim(),
    effort: effort.disabled ? "" : effort.value,
    permission: permission.value,
    place: place.value,
    account: inCodexPanel() ? "" : account.value,
    worktree: worktreeBox.checked,
    goalMode: !goalBtn.hidden && !!goalBtn.checked,
    swarmMode: !swarmBtn.hidden && !!swarmBtn.checked,
    agyOrchestrator: orch.value() || undefined,
  });
  const notify = () => { if (typeof onChange === "function") onChange(read()); };

  provider.addEventListener("change", () => {
    const s = typeof providerStart === "function" ? providerStart(provider.value) : {};
    menu.agentPicked(s);
    if (typeof setSelect === "function") setSelect(permission, s.permission || "bypass");
    orch.set(provider.value === "antigravity" ? s.agyOrchestrator : null);
    paintAccount(true);
    if (s.account && [...account.options].some((o) => o.value === s.account)) account.value = s.account;
    paintAccount(false); placeChoices(); syncModes(); paintSignIn(); allowed.agentPicked();
    notify();
  });
  place.addEventListener("change", () => {
    if (provider.value === "codex" && place.value !== "panel" && goalBtn.checked) goalBtn.checked = false;
    paintSignIn(); allowed.sync(); notify();
  });
  mode.addEventListener("change", notify);
  menu.pick.addEventListener("change", () => { orch.sync(); notify(); });
  model.addEventListener("input", () => { orch.sync(); notify(); });
  effort.addEventListener("change", notify);
  permission.addEventListener("change", notify);
  account.addEventListener("change", () => { paintAccount(false); notify(); });
  worktreeBox.addEventListener("change", notify);
  goalBtn.addEventListener("change", () => {
    if (goalBtn.checked && provider.value === "codex" && typeof codexPanels === "function" && codexPanels()) { place.value = "panel"; paintSignIn(); }
    notify();
  });
  swarmBtn.addEventListener("change", notify);
  orch.el.addEventListener("change", notify);

  syncModes(); paintSignIn();
  const rootEl = el("div", { className: "form" },
    el("div", { className: "cmp-grid" },
      field("Action", mode),
      field("Agent", provider),
      field("Model", menu.pick, model),
      field("Effort", effort),
      field("Permissions", permission, allowed.note),
      field("Opens in", place),
      accountField),
    orch.el,
    el("div", { className: "pr-toggles" }, worktreeToggle, modeRow),
    menu.line);

  return {
    el: rootEl,
    read,
    focus: () => provider.focus(),
    dispose() {
      if (typeof liveModelMenus === "object" && liveModelMenus.delete) {
        liveModelMenus.delete(menu);
        liveModelMenus.delete(allowed);
        liveModelMenus.delete(orch);
      }
    },
  };
}

// ---- Pull Requests list (live) ------------------------------------------------------------------
const prListRemoteSelect = choose("Remote", [], "Switch between Git remotes configured in this repository.");
prListRemoteSelect.hidden = true;
const prListStateSelect = choose("PR state", [["open", "Open"], ["all", "All"], ["merged", "Merged"], ["closed", "Closed"]], "Filter pull requests by status: Open, Merged, Closed, or All.");
const prListSearchInput = el("input", { type: "search", placeholder: "Filter by title, branch, author, or #", ariaLabel: "Filter pull requests", title: "Filter pull requests by title, branch name, author, or PR number." });
const prListRefreshBtn = button("Refresh", () => requestPrListRefresh(), "Fetch the latest pull requests from your Git remote now.", "b-sec");
const prListRepoBadge = el("span", { className: "chip", hidden: true });
const prListLiveDot = el("span", { className: "pr-live-dot", attr: { "aria-hidden": "true" } });
const prListLiveText = el("span", { textContent: "Live" });
const prListLivePill = el("button", {
  type: "button",
  className: "pr-live-pill",
  title: "Configure how often Entomatica checks your Git remote for open pull requests (entomatica.prs.refreshSeconds).",
  onclick: () => send("openSettings", { about: "prs" }),
}, prListLiveDot, prListLiveText);
const prListStatus = el("div", { className: "pr-status", role: "status" });
const prListError = el("div", { className: "pr-err", role: "alert", hidden: true });
const prListItems = el("div", { className: "pr-list" });

// Collapsible repository PR tackle default bar.
let prDefaultsExpanded = false, prDefaultsControls = null;
const prDefaultsSummary = el("div", { className: "pr-defaults-summary" });
const prDefaultsToggleBtn = button("Configure", () => togglePrDefaultsPanel(), "Choose this repository’s default agent, model, effort, permissions, opens-in, and action for tackling PRs.", "b-sec");
const prDefaultsPanel = el("div", { className: "pr-defaults-panel", hidden: true });
const prDefaultsBar = el("div", { className: "pr-defaults-bar" },
  el("div", { className: "pr-defaults-head" }, prDefaultsSummary, prDefaultsToggleBtn),
  prDefaultsPanel);

function syncPrDefaultsBar() {
  const cfg = readPrTacklePref();
  prDefaultsSummary.replaceChildren(el("strong", { textContent: "Repo default: " }), el("span", { textContent: formatPrTackleSummary(cfg) }));
  prDefaultsToggleBtn.textContent = prDefaultsExpanded ? "Hide" : "Configure";
  prDefaultsPanel.hidden = !prDefaultsExpanded;
}
function disposePrDefaultsPanel() {
  if (prDefaultsControls) { prDefaultsControls.dispose(); prDefaultsControls = null; }
  prDefaultsPanel.replaceChildren();
}
function togglePrDefaultsPanel(force) {
  const next = typeof force === "boolean" ? force : !prDefaultsExpanded;
  if (next === prDefaultsExpanded) return;
  prDefaultsExpanded = next;
  disposePrDefaultsPanel();
  if (prDefaultsExpanded) {
    prDefaultsControls = buildPrAssignControls(readPrTacklePref(), {
      onChange(cfg) {
        savePrTacklePref(cfg);
        syncPrDefaultsBar();
        syncPrListDialog();
      },
    });
    prDefaultsPanel.append(prDefaultsControls.el);
  }
  syncPrDefaultsBar();
}

const prListDialog = prDialog("Pull Requests",
  el("div", { className: "pr-toolbar" }, prListRemoteSelect, prListStateSelect, prListSearchInput, prListRefreshBtn, prListRepoBadge, prListLivePill),
  prDefaultsBar,
  prListStatus,
  prListError,
  prListItems);

let prListSearchTimer, prListAgeTimer;
function requestPrListRefresh() {
  prState.loading = true;
  prState.stateFilter = prListStateSelect.value;
  syncPrListDialog();
  send("prList", { state: prListStateSelect.value, search: prListSearchInput.value.trim(), remote: prState.remote });
}
prListRemoteSelect.onchange = () => {
  prState.remote = prListRemoteSelect.value;
  send("prWatch", { open: prListDialog.open, remote: prState.remote, state: prListStateSelect.value });
  requestPrListRefresh();
};
prListStateSelect.onchange = () => {
  send("prWatch", { open: prListDialog.open, remote: prState.remote, state: prListStateSelect.value });
  requestPrListRefresh();
};
prListSearchInput.oninput = () => { clearTimeout(prListSearchTimer); prListSearchTimer = setTimeout(syncPrListDialog, 120); };
prListSearchInput.onkeydown = (e) => { if (e.key === "Enter") { e.preventDefault(); clearTimeout(prListSearchTimer); requestPrListRefresh(); } };
prListDialog.addEventListener("close", () => {
  clearInterval(prListAgeTimer); prListAgeTimer = null;
  prDefaultsExpanded = false;
  disposePrDefaultsPanel();
  send("prWatch", { open: false, remote: prState.remote, state: prListStateSelect.value });
});

function openPrListDialog() {
  openDialog(prListDialog, { live: true });
  syncPrDefaultsBar();
  syncPrListDialog();
  send("prWatch", { open: true, remote: prState.remote, state: prListStateSelect.value, markSeen: true });
  if (!prState.loading) requestPrListRefresh();
  clearInterval(prListAgeTimer);
  prListAgeTimer = setInterval(() => { if (prListDialog.open) syncPrListStatusOnly(); }, 15000);
  prListSearchInput.focus();
}

function quickTacklePr(pr) {
  if (!pr || !Number.isInteger(pr.number) || prTackling.has(pr.number)) return;
  const cfg = readPrTacklePref();
  prTackling.add(pr.number);
  prTackleErrors.delete(pr.number);
  syncPrListDialog();
  send("prTackle", {
    number: pr.number,
    pr,
    remote: prState.remote || prState.repo?.remote || "",
    ...cfg,
    start: true,
  });
}

function syncPrListStatusOnly() {
  const p = prState;
  const q = prListSearchInput.value.trim().toLowerCase(), numQ = q.replace(/^[#!]+/, ""), all = p.prs || [];
  const filtered = q ? all.filter((i) => (numQ && String(i.number) === numQ) || [i.title, i.headRefName, i.author].some((s) => (s || "").toLowerCase().includes(q))) : all;
  const updated = p.at ? ` · updated ${shortAge(new Date(p.at).toISOString())} ago` : "";
  prListStatus.textContent = p.loading ? "Loading pull requests…"
    : !p.available && !p.error ? "No PR remote detected for this repository. Configure a GitHub, GitLab, Azure DevOps, or Bitbucket remote."
    : `${filtered.length} ${filtered.length === 1 ? "pull request" : "pull requests"}${updated}`;
  const liveOn = p.refreshSeconds > 0 && p.available;
  prListLivePill.classList.toggle("on", liveOn);
  prListLiveText.textContent = liveOn ? `Live · ${p.refreshSeconds}s` : "Manual";
}

function syncPrListDialog() {
  syncPrTopButton();
  if (!prListDialog.open) return;
  const p = prState;
  syncPrDefaultsBar();
  const remotes = Array.isArray(p.remotes) ? p.remotes : [];
  prListRemoteSelect.hidden = remotes.length <= 1;
  if (remotes.length > 1) {
    const key = remotes.join("\0");
    if (prListRemoteSelect.dataset.key !== key) {
      prListRemoteSelect.dataset.key = key;
      fillSelect(prListRemoteSelect, remotes.map((r) => [r, `Remote: ${r}`]));
    }
    const want = p.remote || p.repo?.remote || remotes[0];
    if ([...prListRemoteSelect.options].some((o) => o.value === want)) prListRemoteSelect.value = want;
  }
  prListRepoBadge.hidden = !p.repo;
  if (p.repo) prListRepoBadge.textContent = `${prHostName(p.repo.host)} · ${p.repo.nameWithOwner}`;
  prListRefreshBtn.disabled = p.loading;
  prListError.textContent = p.error || ""; prListError.hidden = !p.error;
  syncPrListStatusOnly();

  const q = prListSearchInput.value.trim().toLowerCase(), numQ = q.replace(/^[#!]+/, ""), all = p.prs || [];
  const filtered = q ? all.filter((i) => (numQ && String(i.number) === numQ) || [i.title, i.headRefName, i.author].some((s) => (s || "").toLowerCase().includes(q))) : all;
  const cardByPr = new Map();
  for (const t of state.tasks || []) {
    const n = prNumberOf(t);
    if (!n) continue;
    const prev = cardByPr.get(n);
    // Prefer an active (non-done) card over a finished one if multiple tasks tackled the same PR.
    if (!prev || (prev.state === "done" && t.state !== "done")) cardByPr.set(n, t);
  }
  if (!filtered.length) { prListItems.replaceChildren(el("div", { className: "muted", textContent: p.loading ? "" : "No pull requests match." })); return; }
  const defaultSummary = formatPrTackleSummary(readPrTacklePref());
  prListItems.replaceChildren(...filtered.map((pr) => {
    const prefix = prPrefixOf(pr.host), short = prShortOf(pr.host), linked = cardByPr.get(pr.number);
    const activeLinked = linked && linked.state !== "done" ? linked : null;
    const isNew = p.newNumbers.has(pr.number);
    const busy = prTackling.has(pr.number);
    const rowErr = prTackleErrors.get(pr.number);
    const linkedState = linked && typeof STATUS_INFO === "object" && typeof columnOf === "function" ? STATUS_INFO[columnOf(linked)]?.word || linked.state : linked?.state;
    const meta = [`${pr.headRefName || "?"} → ${pr.baseRefName || "?"}`, pr.author && `by ${pr.author}`, pr.updatedAt && `${shortAge(pr.updatedAt)} ago`,
      typeof pr.commentCount === "number" && `${pr.commentCount} comment${pr.commentCount === 1 ? "" : "s"}`].filter(Boolean).join(" · ");
    const tackleBtn = busy
      ? Object.assign(button("Starting…", () => {}, "Fetching PR context and starting task…", "b-pri"), { disabled: true })
      : !activeLinked
        ? button("Tackle", () => quickTacklePr(pr), `Start a task for ${short} ${prefix}${pr.number} with repo default: ${defaultSummary}`, "b-pri")
        : null;
    const assignBtn = button("Assign…", () => openPrTackleDialog(pr), `Choose provider, model, effort, permissions, action, and instructions to tackle ${short} ${prefix}${pr.number}.`, "b-sec");
    assignBtn.disabled = busy;
    return el("div", { className: `pr-item${isNew ? " is-new" : ""}` },
      el("div", { className: "pr-item-head" },
        el("span", { className: "pr-item-num", textContent: `${prefix}${pr.number}` }),
        el("span", { className: "pr-item-title", textContent: pr.title || "(untitled)" }),
        isNew ? chipEl("New", "pr-new", "Arrived since you last opened Pull Requests.") : null,
        linked ? chipEl(`#${linked.id} · ${linkedState}`, activeLinked ? "pr-ok" : "", `Linked card #${linked.id}: ${linked.title}`) : null),
      el("div", { className: "chips" }, ...prSummaryChipsFrom(pr)),
      el("div", { className: "pr-item-meta", textContent: meta }),
      rowErr ? el("div", { className: "pr-err", role: "alert", textContent: rowErr }) : null,
      el("div", { className: "pr-item-acts" },
        activeLinked && typeof openCard === "function"
          ? button(`Open card #${activeLinked.id}`, () => { prListDialog.close(); openCard(activeLinked.id, { focus: true }); }, `Open linked card: ${activeLinked.title}`, "b-pri")
          : null,
        tackleBtn,
        assignBtn,
        !activeLinked && linked && typeof openCard === "function"
          ? button(`Open card #${linked.id}`, () => { prListDialog.close(); openCard(linked.id, { focus: true }); }, `Open linked card: ${linked.title}`, "b-sec")
          : null,
        prHttp(pr.url) ? button("Open in browser", () => send("openExternalUrl", { url: pr.url }), "Open this pull request in your browser", "b-sec") : null));
  }));
}

// ---- Assign / Tackle a specific Pull Request ----------------------------------------------------
let prTacklePr = null, prTackleControls = null, prTackleSubmitting = false;
const prTackleHeading = el("h3", { textContent: "Tackle Pull Request" });
const prTackleCloseBtn = typeof iconButton === "function" ? iconButton("Close", "x", () => prTackleDialog.close()) : button("Close", () => prTackleDialog.close(), "", "b-sec");
const prTackleSummaryBox = el("div", { className: "pr-tackle-summary" });
const prTackleControlsHost = el("div", {});
const prTackleNotes = el("textarea", { id: "pr-tackle-notes", rows: 3, placeholder: "Optional: specific feedback to focus on, tests to run, or scope", title: "Optional extra instructions prepended to the pull request context." });
const prTackleRememberBox = el("input", { id: "pr-tackle-remember", type: "checkbox", checked: true });
const prTackleError = el("div", { className: "pr-err", role: "alert", hidden: true });
const prTackleStartBtn = el("button", { className: "b b-pri", type: "submit", textContent: "Start now", title: "Fetch this PR’s context, create a task with these settings, and start it immediately." });
const prTackleQueueBtn = Object.assign(button("Queue", () => submitPrTackle(false), "Fetch this PR’s context and add the task to Queued without starting it yet.", "queue-task-btn"), { type: "button" });
const prTackleCancelBtn = Object.assign(button("Cancel", () => prTackleDialog.close(), "Close without creating a task.", "b-sec"), { type: "button" });
const prTackleFields = el("fieldset", { className: "pr-fields" },
  prTackleControlsHost,
  field("Extra instructions (optional)", prTackleNotes),
  el("div", { className: "pr-toggles" },
    el("label", { className: "toggle", title: "Save this provider, model, effort, permissions, opens-in, action, and worktree choice as this repository’s default for tackling PRs." }, prTackleRememberBox, "Remember as this repository’s PR default")));
const prTackleDialog = el("dialog", { className: "vs ea-dialog pr-dialog", ariaLabel: "Tackle Pull Request" },
  el("header", { className: "row" }, prTackleHeading, el("span", { className: "sp" }), prTackleCloseBtn),
  prTackleSummaryBox,
  el("form", { onsubmit: (e) => { e.preventDefault(); submitPrTackle(true); } },
    prTackleFields,
    prTackleError,
    el("div", { className: "row" }, prTackleStartBtn, prTackleQueueBtn, prTackleCancelBtn)));

prTackleDialog.addEventListener("close", () => {
  prTackleSubmitting = false;
  if (prTackleControls) { prTackleControls.dispose(); prTackleControls = null; }
  prTackleControlsHost.replaceChildren();
  prTacklePr = null;
});

function openPrTackleDialog(pr) {
  if (!pr || !Number.isInteger(pr.number)) return;
  prTacklePr = pr;
  prTackleSubmitting = false;
  const prefix = prPrefixOf(pr.host), short = prShortOf(pr.host);
  prTackleHeading.textContent = `Tackle ${short} ${prefix}${pr.number}`;
  const meta = [`${pr.headRefName || "?"} → ${pr.baseRefName || "?"}`, pr.author && `by ${pr.author}`].filter(Boolean).join(" · ");
  prTackleSummaryBox.replaceChildren(
    el("div", { className: "pr-item-head" }, el("span", { className: "pr-item-num", textContent: `${prefix}${pr.number}` }), el("span", { className: "pr-item-title", textContent: pr.title || "(untitled)" })),
    el("div", { className: "chips" }, ...prSummaryChipsFrom(pr)),
    el("div", { className: "pr-item-meta", textContent: meta }));
  if (prTackleControls) { prTackleControls.dispose(); prTackleControls = null; }
  prTackleControls = buildPrAssignControls(readPrTacklePref());
  prTackleControlsHost.replaceChildren(prTackleControls.el);
  prTackleNotes.value = "";
  prTackleRememberBox.checked = true;
  prTackleFields.disabled = prTackleStartBtn.disabled = prTackleQueueBtn.disabled = false;
  prTackleStartBtn.textContent = "Start now";
  prTackleQueueBtn.textContent = "Queue";
  prTackleError.hidden = true;
  prTackleError.textContent = "";
  openDialog(prTackleDialog);
  prTackleControls.focus();
}

function submitPrTackle(startNow) {
  if (!prTackleDialog.open || !prTacklePr || !prTackleControls || prTackleSubmitting) return;
  const cfg = prTackleControls.read();
  if (prTackleRememberBox.checked) {
    savePrTacklePref(cfg);
    syncPrDefaultsBar();
  }
  prTackleSubmitting = true;
  prTackleFields.disabled = prTackleStartBtn.disabled = prTackleQueueBtn.disabled = true;
  prTackleError.hidden = true;
  prTackleStartBtn.textContent = startNow ? "Starting…" : "Start now";
  prTackleQueueBtn.textContent = startNow ? "Queue" : "Queueing…";
  holdDialog(prTackleDialog);
  prTackling.add(prTacklePr.number);
  prTackleErrors.delete(prTacklePr.number);
  syncPrListDialog();
  send("prTackle", {
    number: prTacklePr.number,
    pr: prTacklePr,
    remote: prState.remote || prState.repo?.remote || "",
    instructions: prTackleNotes.value.trim(),
    ...cfg,
    start: startNow !== false,
  });
}

function applyPrTackled(msg) {
  const num = Number(msg.number);
  if (num) { prTackling.delete(num); prTackleErrors.delete(num); prState.newNumbers.delete(num); }
  if (prTackleDialog.open && prTacklePr && prTacklePr.number === num) {
    prTackleSubmitting = false;
    prTackleDialog.close();
  }
  if (typeof announce === "function" && msg.taskId) {
    announce(`${msg.started ? "Started" : "Queued"} task #${msg.taskId} for PR #${num}`);
  }
  syncPrListDialog();
}
function applyPrTackleError(msg) {
  const num = Number(msg.number);
  const err = typeof msg.error === "string" && msg.error ? msg.error : "Could not tackle pull request.";
  if (num) { prTackling.delete(num); prTackleErrors.set(num, err); }
  if (prTackleDialog.open && prTacklePr && prTacklePr.number === num) {
    prTackleSubmitting = false;
    prTackleFields.disabled = prTackleStartBtn.disabled = prTackleQueueBtn.disabled = false;
    prTackleStartBtn.textContent = "Start now";
    prTackleQueueBtn.textContent = "Queue";
    prTackleError.textContent = err;
    prTackleError.hidden = false;
  }
  syncPrListDialog();
}

// ---- Create Pull Request ------------------------------------------------------------------------
const prCreateRepoInfo = el("div", { className: "pr-status" });
const prCreateBaseSelect = el("select", { id: "pr-create-base", ariaLabel: "Base branch", title: "Target branch on your Git remote that this pull request will merge into." });
const prCreateTitleInput = el("input", { id: "pr-create-title", type: "text", placeholder: "Pull request title", title: "Title for the new pull request." });
const prCreateBodyInput = el("textarea", { id: "pr-create-body", rows: 8, placeholder: "Pull request description", title: "Description shown in the pull request body." });
const prCreateDraftBox = el("input", { id: "pr-create-draft", type: "checkbox" });
const prCreatePushBox = el("input", { id: "pr-create-push", type: "checkbox" });
const prCreatePushLabel = el("span", { textContent: "Push branch to remote" });
const prCreateWarnings = el("div", {}), prCreateCommits = el("ul", { className: "pr-commits", hidden: true });
const prCreateExisting = el("div", { className: "row", hidden: true }), prCreateError = el("div", { className: "pr-err", role: "alert", hidden: true });
const prCreateSubmitBtn = el("button", { className: "b b-pri", type: "submit", textContent: "Create PR", title: "Create the pull request on your remote host with the settings above." });
const prCreateCancelBtn = Object.assign(button("Cancel", () => prCreateDialog.close(), "Close without pushing or creating a pull request.", "b-sec"), { type: "button" });
const prCreateFields = el("fieldset", { className: "pr-fields" },
  field("Target base branch", prCreateBaseSelect), field("Title", prCreateTitleInput), field("Description", prCreateBodyInput),
  el("div", { className: "pr-toggles" },
    el("label", { className: "toggle", title: "Push this task’s branch to your remote before creating the pull request." }, prCreatePushBox, prCreatePushLabel),
    el("label", { className: "toggle", title: "Create as a draft pull request marked as work in progress." }, prCreateDraftBox, "Draft")),
  prCreateWarnings, prCreateCommits, prCreateExisting);
const prCreateDialog = prDialog("Create Pull Request", prCreateRepoInfo,
  el("form", { onsubmit: (e) => { e.preventDefault(); submitPrCreate(); } }, prCreateFields, prCreateError, el("div", { className: "row" }, prCreateSubmitBtn, prCreateCancelBtn)));

let prCreateTaskId = null, prCreatePreview = null, prCreateSubmitting = false, prPreviewSeq = 0;
prCreateDialog.addEventListener("close", () => { prPreviewSeq++; prCreateSubmitting = false; });
function syncPrCreateButtonLabel() {
  const push = prCreatePushBox.checked, draft = prCreateDraftBox.checked, short = prShortOf(prCreatePreview?.repo?.host);
  prCreateSubmitBtn.textContent = prCreateSubmitting ? (push ? `Pushing & creating ${short}…` : `Creating ${short}…`)
    : push ? (draft ? `Push & Create Draft ${short}` : `Push & Create ${short}`) : (draft ? `Create Draft ${short}` : `Create ${short}`);
}
prCreateDraftBox.onchange = prCreatePushBox.onchange = syncPrCreateButtonLabel;
prCreateBaseSelect.onchange = () => {
  if (!prCreateTaskId || prCreateSubmitting) return;
  prCreateSubmitBtn.disabled = true;
  prCreateRepoInfo.textContent = "Updating preview for base branch…";
  send("prPreview", { id: prCreateTaskId, base: prCreateBaseSelect.value, request: ++prPreviewSeq });
};
function openPrCreateDialog(taskId) {
  prCreateTaskId = taskId; prCreatePreview = null; prCreateSubmitting = false;
  prCreateTitleInput.value = ""; prCreateBodyInput.value = ""; prCreateDraftBox.checked = false; prCreatePushBox.checked = false;
  prCreateBaseSelect.replaceChildren(); prCreateCommits.replaceChildren();
  prCreateFields.disabled = prCreateSubmitBtn.disabled = prCreateError.hidden = prCreateExisting.hidden = prCreateCommits.hidden = true;
  prCreateWarnings.replaceChildren(); prCreateRepoInfo.textContent = "Loading PR preview…";
  syncPrCreateButtonLabel();
  openDialog(prCreateDialog); send("prPreview", { id: taskId, request: ++prPreviewSeq });
}
function applyPrPreview(msg) {
  if (!prCreateDialog.open || msg.taskId !== prCreateTaskId) return;
  if (msg.request !== undefined && msg.request !== prPreviewSeq) return;
  prCreateSubmitting = false;
  if (msg.error || !msg.preview) {
    prCreateFields.disabled = !prCreatePreview; prCreateSubmitBtn.disabled = true; prCreateRepoInfo.textContent = "";
    prCreateError.textContent = msg.error || "Could not read the PR preview."; prCreateError.hidden = false; return;
  }
  const p = msg.preview, firstLoad = !prCreatePreview, remote = p.repo?.remote || "origin";
  prCreatePreview = p; prCreateError.hidden = true; prCreateFields.disabled = false;
  const short = prShortOf(p.repo?.host);
  prCreateRepoInfo.textContent = `${prHostName(p.repo?.host)} · ${p.repo?.nameWithOwner || ""} · ${p.head} → ${p.base} (${p.commitCount} commit${p.commitCount === 1 ? "" : "s"})`;
  const choices = p.baseChoices?.length ? p.baseChoices : [p.base || "main"];
  fillSelect(prCreateBaseSelect, choices.map((b) => [b, b]));
  prCreateBaseSelect.value = p.base || choices[0];
  if (firstLoad) { prCreateTitleInput.value = p.proposedTitle || ""; prCreateBodyInput.value = p.proposedBody || ""; prCreateDraftBox.checked = false; }
  prCreatePushBox.checked = p.pushed === false || (p.unpushedCount ?? 0) > 0;
  prCreatePushLabel.textContent = p.pushed === false ? `Push new branch to ${remote}`
    : p.unpushedCount > 0 ? `Push ${p.unpushedCount} unpushed commit${p.unpushedCount === 1 ? "" : "s"} to ${remote}`
    : `Push branch to ${remote} (already up to date)`;
  prCreateWarnings.replaceChildren(...(p.warnings || []).map((w) => el("div", { className: "pr-warn", textContent: w })));
  prCreateCommits.hidden = !p.commits?.length;
  if (p.commits?.length) prCreateCommits.replaceChildren(...p.commits.slice(0, 8).map((c) => el("li", {}, el("code", { textContent: c.sha }), ` ${c.subject || "(no subject)"}`)),
    ...(p.commits.length > 8 ? [el("li", { textContent: `… and ${p.commits.length - 8} more` })] : []));
  const open = p.existingPr?.state === "OPEN" ? p.existingPr : null;
  prCreateExisting.hidden = !open;
  if (open) prCreateExisting.replaceChildren(
    ...(prHttp(open.url) ? [Object.assign(button(`Open ${short} ${prPrefixOf(open.host)}${open.number}`, () => send("openExternalUrl", { url: open.url }), "", "b-sec"), { type: "button" })] : []));
  prCreateSubmitBtn.disabled = !!open || p.commitCount === 0;
  syncPrCreateButtonLabel();
  if (firstLoad) prCreateTitleInput.focus();
}
function submitPrCreate() {
  if (!prCreateDialog.open || prCreateSubmitBtn.disabled || !prCreateTaskId || !prCreatePreview || prCreateSubmitting) return;
  const title = prCreateTitleInput.value.trim();
  if (!title) { prCreateError.textContent = "Enter a pull request title."; prCreateError.hidden = false; prCreateTitleInput.focus(); return; }
  prCreateSubmitting = prCreateFields.disabled = prCreateSubmitBtn.disabled = prCreateError.hidden = true;
  holdDialog(prCreateDialog);
  syncPrCreateButtonLabel();
  send("prCreate", { id: prCreateTaskId, head: prCreatePreview.head, base: prCreateBaseSelect.value || prCreatePreview.base, title,
    body: prCreateBodyInput.value, draft: prCreateDraftBox.checked, push: prCreatePushBox.checked });
}
function applyPrCreated(msg) {
  if (msg.taskId !== prCreateTaskId) return;
  prCreateSubmitting = false;
  if (prCreateDialog.open) prCreateDialog.close();
  send("prStatus", { id: msg.taskId });
}
function applyPrCreateError(msg) {
  if (msg.taskId !== prCreateTaskId) return;
  prCreateSubmitting = prCreateFields.disabled = prCreateSubmitBtn.disabled = prCreateError.hidden = false;
  prCreateError.textContent = msg.error || "Could not create pull request.";
  syncPrCreateButtonLabel();
}
function resetPr() {
  prByTask.clear(); prRevs.clear();
  prTackling.clear(); prTackleErrors.clear();
  Object.assign(prState, {
    repo: null, prs: [], remotes: [], remote: "", loading: false, error: "", available: true,
    stateFilter: "open", openCount: 0, at: 0, newNumbers: new Set(),
  });
  prCreateTaskId = null;
  prCreatePreview = null;
  prCreateSubmitting = false;
  prPreviewSeq += 1;
  clearTimeout(prListSearchTimer);
  clearInterval(prListAgeTimer); prListAgeTimer = null;
  prDefaultsExpanded = false;
  disposePrDefaultsPanel();
  syncPrTopButton();
}
const prAnyDialogOpen = () => prListDialog.open || prCreateDialog.open || prTackleDialog.open;

// What the editor sends back. True when the message was this file's.
const BoardPr = {
  openList: openPrListDialog,
  openCreate: openPrCreateDialog,
  openTackle: openPrTackleDialog,
  attachTopButton: attachPrTopButton,
  sync: syncPrListDialog,
  chips: prStatusChips,
  section: prCardSection,
  rev: (id) => prRevs.get(String(id)) || 0,
  anyOpen: prAnyDialogOpen,
  reset: resetPr,
  receive(m) {
    switch (m?.type) {
      case "prList": {
        const isBackground = m.background === true;
        // A background open-PR poll never overwrites a non-open filter the user is currently browsing.
        const keepVisibleList = isBackground && prListDialog.open && prListStateSelect.value !== "open";
        const prs = Array.isArray(m.prs) ? m.prs.filter((p) => p && Number.isInteger(p.number)) : [];
        if (!keepVisibleList) {
          prState.loading = false;
          prState.error = typeof m.error === "string" ? m.error : "";
          prState.prs = prs;
          if (typeof m.remote === "string") prState.remote = m.remote;
          if (Number.isFinite(m.at) && m.at > 0) prState.at = m.at;
        }
        if (m.repo) prState.repo = m.repo;
        else if (!keepVisibleList) prState.repo = null;
        if (Array.isArray(m.remotes)) prState.remotes = m.remotes;
        if (Number.isInteger(m.openCount) && m.openCount >= 0) prState.openCount = m.openCount;
        else if ((m.state || "open") === "open") prState.openCount = prs.filter((p) => p.state === "OPEN").length;
        if (typeof m.refreshSeconds === "number") prState.refreshSeconds = m.refreshSeconds;
        prState.live = m.live !== false && prState.refreshSeconds > 0;
        prState.available = m.available !== false;
        if (Array.isArray(m.newNumbers)) prState.newNumbers = new Set(m.newNumbers.filter((n) => Number.isInteger(n)));
        syncPrListDialog();
        return true;
      }
      case "prConfig":
        if (typeof m.refreshSeconds === "number") prState.refreshSeconds = m.refreshSeconds;
        prState.live = prState.refreshSeconds > 0;
        syncPrListDialog();
        return true;
      case "prSeen":
        prState.newNumbers.clear();
        syncPrListDialog();
        return true;
      case "prTackled": applyPrTackled(m); return true;
      case "prTackleError": applyPrTackleError(m); return true;
      case "prPreview": applyPrPreview(m); return true;
      case "prCreated": applyPrCreated(m); return true;
      case "prCreateError": applyPrCreateError(m); return true;
      case "prStatus":
        if (m.taskId == null) return true;
        if (m.error) prNote(m.taskId, { error: String(m.error) });
        else prNote(m.taskId, m.pr && typeof m.pr === "object" ? { pr: m.pr, at: m.at || Date.now(), error: "" } : null);
        return true;
      default: return false;
    }
  },
};
