// Entomatica board page: Pull Requests (F176, F199). The Pull Requests list, the editable Create PR
// form, and a card's PR status chips and section. Everything here only asks the editor, which runs
// `entomatica pr list|preview|create|status --json`; nothing is pushed or opened without a click on
// Create, and Push is a box the person ticks.
//
// SOURCE: media/board/pr.js (r-spring/entomatical development/entomatica at
// 1a7e7f0, GNU GPL version 3, by its LICENSE file; see board/LICENSE). Changes: the dialogs use this
// page's own `ea-dialog` frame (no hdrDialog, shutActionMenu or reportFocusState here); the state is
// kept in this file and given to it by `BoardPr.receive`; the merge, push-to-PR, pull-comments,
// review and work-on-PR actions and the PR Review Comments dialog are left out, as the command does
// not offer them yet; a card's branch is `entomatica/<id>`, as `finish` names it; a click outside the
// list closes it, and Create PR too until something in it is changed or sent (core.js, openDialog); a
// card's section also says when it was read, and why it could not be.
const PR_HOST_NAMES = { gitlab: "GitLab", azure: "Azure DevOps", bitbucket: "Bitbucket", github: "GitHub" };
const prHostName = (host) => PR_HOST_NAMES[host] || "Git";
const prPrefixOf = (host) => host === "gitlab" ? "!" : "#";
const prShortOf = (host) => host === "gitlab" ? "MR" : "PR";
const prHttp = (url) => typeof url === "string" && /^https?:\/\//i.test(url);
const prState = { repo: null, prs: [], loading: false, error: "", available: true, stateFilter: "open" };
// What was last read of each task's pull request: { pr, at }, and `error` when the last look failed.
// It is read when the person asks (the list, the Create form, Refresh on its card) and at no other
// time. `prRevs` counts the changes, for the cards that show it.
const prByTask = new Map(), prRevs = new Map();
const prRepaint = () => { if (typeof queueRender === "function") queueRender(); };
function prNote(id, what) {
  if (what) prByTask.set(String(id), { ...prByTask.get(String(id)), asking: false, ...what });
  else prByTask.delete(String(id));
  prRevs.set(String(id), (prRevs.get(String(id)) || 0) + 1);
  prRepaint();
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

// ---- Pull Requests list -------------------------------------------------------------------------
const prListStateSelect = choose("PR state", [["open", "Open"], ["all", "All"], ["merged", "Merged"], ["closed", "Closed"]], "Filter pull requests by status: Open, Merged, Closed, or All.");
const prListSearchInput = el("input", { type: "search", placeholder: "Filter by title, branch, or #", ariaLabel: "Filter pull requests", title: "Filter pull requests by title, branch name, or PR number." });
const prListRefreshBtn = button("Refresh", () => requestPrListRefresh(), "Fetch the latest pull requests from your Git remote.", "b-sec");
const prListRepoBadge = el("span", { className: "chip", hidden: true });
const prListStatus = el("div", { className: "pr-status", role: "status" });
const prListError = el("div", { className: "pr-err", role: "alert", hidden: true });
const prListItems = el("div", { className: "pr-list" });
const prListDialog = prDialog("Pull Requests",
  el("div", { className: "pr-toolbar" }, prListStateSelect, prListSearchInput, prListRefreshBtn, prListRepoBadge), prListStatus, prListError, prListItems);

let prListSearchTimer;
function requestPrListRefresh() {
  prState.loading = true; prState.stateFilter = prListStateSelect.value; syncPrListDialog();
  send("prList", { state: prListStateSelect.value, search: prListSearchInput.value.trim() });
}
prListStateSelect.onchange = requestPrListRefresh;
prListSearchInput.oninput = () => { clearTimeout(prListSearchTimer); prListSearchTimer = setTimeout(syncPrListDialog, 120); };
prListSearchInput.onkeydown = (e) => { if (e.key === "Enter") { e.preventDefault(); clearTimeout(prListSearchTimer); requestPrListRefresh(); } };
function openPrListDialog() {
  openDialog(prListDialog, { live: true }); syncPrListDialog();
  if (!prState.loading) requestPrListRefresh();
  prListSearchInput.focus();
}
function syncPrListDialog() {
  if (!prListDialog.open) return;
  const p = prState;
  prListRepoBadge.hidden = !p.repo;
  if (p.repo) prListRepoBadge.textContent = `${prHostName(p.repo.host)} · ${p.repo.nameWithOwner}`;
  prListRefreshBtn.disabled = p.loading;
  prListError.textContent = p.error || ""; prListError.hidden = !p.error;
  const q = prListSearchInput.value.trim().toLowerCase(), numQ = q.replace(/^[#!]+/, ""), all = p.prs || [];
  const filtered = q ? all.filter((i) => (numQ && String(i.number) === numQ) || [i.title, i.headRefName, i.author].some((s) => (s || "").toLowerCase().includes(q))) : all;
  prListStatus.textContent = p.loading ? "Loading pull requests…"
    : !p.available && !p.error ? "No PR remote detected for this repository. Configure a GitHub, GitLab, Azure DevOps, or Bitbucket remote."
    : `${filtered.length} ${filtered.length === 1 ? "pull request" : "pull requests"}`;
  const cardByPr = new Map();
  for (const t of state.tasks || []) { const n = prNumberOf(t); if (n && !cardByPr.has(n)) cardByPr.set(n, t); }
  if (!filtered.length) { prListItems.replaceChildren(el("div", { className: "muted", textContent: p.loading ? "" : "No pull requests match." })); return; }
  prListItems.replaceChildren(...filtered.map((pr) => {
    const prefix = prPrefixOf(pr.host), linked = cardByPr.get(pr.number);
    const meta = [`${pr.headRefName || "?"} → ${pr.baseRefName || "?"}`, pr.author && `by ${pr.author}`, pr.updatedAt && `${shortAge(pr.updatedAt)} ago`,
      typeof pr.commentCount === "number" && `${pr.commentCount} comment${pr.commentCount === 1 ? "" : "s"}`].filter(Boolean).join(" · ");
    return el("div", { className: "pr-item" },
      el("div", { className: "pr-item-head" }, el("span", { className: "pr-item-num", textContent: `${prefix}${pr.number}` }), el("span", { className: "pr-item-title", textContent: pr.title || "(untitled)" })),
      el("div", { className: "chips" }, ...prSummaryChipsFrom(pr)),
      el("div", { className: "pr-item-meta", textContent: meta }),
      el("div", { className: "pr-item-acts" },
        linked && typeof openCard === "function" ? button("Open card", () => { prListDialog.close(); openCard(linked.id, { focus: true }); }, `Open linked card: ${linked.title}`, "b-sec") : null,
        prHttp(pr.url) ? button("Open in browser", () => send("openExternalUrl", { url: pr.url }), "Open this pull request in your browser", "b-sec") : null));
  }));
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
  Object.assign(prState, { repo: null, prs: [], loading: false, error: "", available: true, stateFilter: "open" });
  prCreateTaskId = null;
  prCreatePreview = null;
  prCreateSubmitting = false;
  prPreviewSeq += 1;
  clearTimeout(prListSearchTimer);
}
const prAnyDialogOpen = () => prListDialog.open || prCreateDialog.open;

// What the editor sends back. True when the message was this file's.
const BoardPr = {
  openList: openPrListDialog,
  openCreate: openPrCreateDialog,
  chips: prStatusChips,
  section: prCardSection,
  rev: (id) => prRevs.get(String(id)) || 0,
  anyOpen: prAnyDialogOpen,
  reset: resetPr,
  receive(m) {
    switch (m?.type) {
      case "prList":
        Object.assign(prState, { loading: false, error: typeof m.error === "string" ? m.error : "", repo: m.repo || null,
          prs: Array.isArray(m.prs) ? m.prs.filter((p) => p && Number.isInteger(p.number)) : [], available: m.available !== false });
        syncPrListDialog(); return true;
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
