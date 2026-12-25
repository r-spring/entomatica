// Entomatica board page: Pull Requests (F176, F199).
// SOURCE: media/board/pr.js (r-spring/entomatical development/entomatica at 1a7e7f0,
// GNU GPL version 3 by its LICENSE file; see board/LICENSE).
// Changes: shared dialogBox/el/chipEl; state kept locally via BoardPr.receive; branch `entomatica/<id>`;
// card section shows read time and last error with per-task revision tracking.
const PR_HOSTS = { gitlab: "GitLab", azure: "Azure DevOps", bitbucket: "Bitbucket", github: "GitHub" };
const prHostName = (h) => PR_HOSTS[h] || "Git", prPrefixOf = (h) => (h === "gitlab" ? "!" : "#"), prShortOf = (h) => (h === "gitlab" ? "MR" : "PR");
const prHttp = (u) => typeof u === "string" && /^https?:\/\//i.test(u);
const prState = { repo: null, prs: [], loading: false, error: "", available: true, stateFilter: "open" }, prByTask = new Map(), prRevs = new Map();
const prRepaint = () => { if (typeof queueRender === "function") queueRender(); };
function prNote(id, what) {
  if (what) prByTask.set(String(id), { ...prByTask.get(String(id)), asking: false, ...what });
  else prByTask.delete(String(id));
  prRevs.set(String(id), (prRevs.get(String(id)) || 0) + 1);
  prRepaint();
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
  const pfx = prPrefixOf(pr.host), short = prShortOf(pr.host);
  const st = pr.state === "MERGED" ? "Merged" : pr.state === "CLOSED" ? "Closed" : pr.isDraft ? "Draft" : "Open";
  const chips = [chipEl(`${short} ${pfx}${pr.number} · ${st}`, pr.state === "MERGED" ? "pr-merged" : "", `${prHostName(pr.host)} ${short} ${pfx}${pr.number}: ${pr.title || st}`)];
  if (pr.state === "OPEN") {
    const rev = { APPROVED: ["Approved", "pr-ok"], CHANGES_REQUESTED: ["Changes requested", "warn"], REVIEW_REQUIRED: ["Review needed"] }[pr.reviewDecision];
    const chk = { SUCCESS: ["Checks passed", "pr-ok"], FAILURE: ["Checks failing", "err"], PENDING: ["Checks running", "warn"] }[pr.checksState];
    if (rev) chips.push(chipEl(...rev));
    if (chk) chips.push(chipEl(chk[0], chk[1], pr.checksSummary || chk[0]));
    if (pr.mergeable === "CONFLICTING") chips.push(chipEl("Merge conflicts", "err"));
  }
  return chips;
}
const prStatusChips = (t) => prSummaryChipsFrom(prByTask.get(String(t?.id))?.pr);
function prCardSection(t) {
  const known = prByTask.get(String(t?.id)), live = known?.pr;
  if (!live && !known?.error) return null;
  const again = button(known.asking ? "Reading…" : "Refresh PR", () => { prNote(t.id, { asking: true }); send("prStatus", { id: t.n }); }, "Read its pull request’s state, checks and review from your Git remote now", "b-sec");
  again.disabled = !!known.asking; again.dataset.focusKey = `act:${t.id}:pr`;
  const wrong = known.error ? el("div", { cls: "pr-err", role: "alert", text: `It could not be read: ${known.error}` }) : null;
  if (!live) return el("div", { cls: "pr-card-box" }, wrong, el("div", { cls: "row" }, again));
  const pfx = prPrefixOf(live.host), short = prShortOf(live.host);
  const meta = [prHostName(live.host), live.headRefName && live.baseRefName ? `${live.headRefName} → ${live.baseRefName}` : live.headRefName, live.author && `by ${live.author}`,
    typeof live.commentCount === "number" && `${live.commentCount} comment${live.commentCount === 1 ? "" : "s"}`, live.checksSummary && `Checks: ${live.checksSummary}`, known.at && `read at ${commandTime(known.at)}`].filter(Boolean);
  return el("div", { cls: "pr-card-box" },
    el("div", { cls: "pr-card-head" }, el("strong", { text: `${short} ${pfx}${live.number}: ${live.title || t.title}` }), prSummaryChipsFrom(live)),
    el("div", { cls: "pr-card-meta", text: meta.join(" · ") }), wrong,
    el("div", { cls: "row" }, prHttp(live.url) ? button(`Open ${short}`, () => send("openExternalUrl", { url: live.url }), "Open this pull request in your browser", "b-sec") : null, again));
}

let prListSearchTimer;
const prListStateSelect = choose("PR state", [["open", "Open"], ["all", "All"], ["merged", "Merged"], ["closed", "Closed"]], "Filter pull requests by status: Open, Merged, Closed, or All.");
const prListSearchInput = el("input", { type: "search", placeholder: "Filter by title, branch, or #", ariaLabel: "Filter pull requests", title: "Filter pull requests by title, branch name, or PR number.",
  on: { input: () => { clearTimeout(prListSearchTimer); prListSearchTimer = setTimeout(syncPrListDialog, 120); }, keydown: (e) => { if (e.key === "Enter") { e.preventDefault(); clearTimeout(prListSearchTimer); requestPrListRefresh(); } } } });
const prListRefreshBtn = button("Refresh", () => requestPrListRefresh(), "Fetch the latest pull requests from your Git remote.", "b-sec");
const prListRepoBadge = el("span", { cls: "chip", hidden: true }), prListStatus = el("div", { cls: "pr-status", role: "status" });
const prListError = el("div", { cls: "pr-err", role: "alert", hidden: true }), prListItems = el("div", { cls: "pr-list" });
const prListBox = dialogBox("pr-dialog", "Pull Requests", [el("div", { cls: "pr-toolbar" }, prListStateSelect, prListSearchInput, prListRefreshBtn, prListRepoBadge), prListStatus, prListError, prListItems], { live: true });
const requestPrListRefresh = () => { prState.loading = true; prState.stateFilter = prListStateSelect.value; syncPrListDialog(); send("prList", { state: prListStateSelect.value, search: prListSearchInput.value.trim() }); };
prListStateSelect.onchange = requestPrListRefresh;
const openPrListDialog = () => { prListBox.open(); syncPrListDialog(); if (!prState.loading) requestPrListRefresh(); prListSearchInput.focus(); };
function syncPrListDialog() {
  if (!prListBox.dlg.open) return;
  const p = prState; prListRepoBadge.hidden = !p.repo;
  if (p.repo) prListRepoBadge.textContent = `${prHostName(p.repo.host)} · ${p.repo.nameWithOwner}`;
  prListRefreshBtn.disabled = p.loading; prListError.textContent = p.error || ""; prListError.hidden = !p.error;
  const q = prListSearchInput.value.trim().toLowerCase(), numQ = q.replace(/^[#!]+/, ""), all = p.prs || [];
  const filtered = q ? all.filter((i) => (numQ && String(i.number) === numQ) || [i.title, i.headRefName, i.author].some((s) => (s || "").toLowerCase().includes(q))) : all;
  prListStatus.textContent = p.loading ? "Loading pull requests…" : !p.available && !p.error ? "No PR remote detected for this repository. Configure a GitHub, GitLab, Azure DevOps, or Bitbucket remote." : `${filtered.length} ${filtered.length === 1 ? "pull request" : "pull requests"}`;
  const cardByPr = new Map();
  for (const t of state.tasks || []) { const n = prNumberOf(t); if (n && !cardByPr.has(n)) cardByPr.set(n, t); }
  if (!filtered.length) { prListItems.replaceChildren(el("div", { cls: "muted", text: p.loading ? "" : "No pull requests match." })); return; }
  prListItems.replaceChildren(...filtered.map((pr) => {
    const linked = cardByPr.get(pr.number);
    const meta = [`${pr.headRefName || "?"} → ${pr.baseRefName || "?"}`, pr.author && `by ${pr.author}`, pr.updatedAt && `${shortAge(pr.updatedAt)} ago`, typeof pr.commentCount === "number" && `${pr.commentCount} comment${pr.commentCount === 1 ? "" : "s"}`].filter(Boolean).join(" · ");
    return el("div", { cls: "pr-item" },
      el("div", { cls: "pr-item-head" }, el("span", { cls: "pr-item-num", text: `${prPrefixOf(pr.host)}${pr.number}` }), el("span", { cls: "pr-item-title", text: pr.title || "(untitled)" })),
      el("div", { cls: "chips" }, prSummaryChipsFrom(pr)), el("div", { cls: "pr-item-meta", text: meta }),
      el("div", { cls: "pr-item-acts" },
        linked && typeof openCard === "function" ? button("Open card", () => { prListBox.close(); openCard(linked.id, { focus: true }); }, `Open linked card: ${linked.title}`, "b-sec") : null,
        prHttp(pr.url) ? button("Open in browser", () => send("openExternalUrl", { url: pr.url }), "Open this pull request in your browser", "b-sec") : null));
  }));
}

let prCreateTaskId = null, prCreatePreview = null, prCreateSubmitting = false, prPreviewSeq = 0;
const prCreateRepoInfo = el("div", { cls: "pr-status" }), prCreateWarnings = el("div"), prCreateCommits = el("ul", { cls: "pr-commits", hidden: true });
const prCreateExisting = el("div", { cls: "row", hidden: true }), prCreateError = el("div", { cls: "pr-err", role: "alert", hidden: true });
const prCreateBaseSelect = el("select", { id: "pr-create-base", ariaLabel: "Base branch", title: "Target branch on your Git remote that this pull request will merge into.",
  onchange: () => { if (!prCreateTaskId || prCreateSubmitting) return; prCreateSubmitBtn.disabled = true; prCreateRepoInfo.textContent = "Updating preview for base branch…"; send("prPreview", { id: prCreateTaskId, base: prCreateBaseSelect.value, request: ++prPreviewSeq }); } });
const prCreateTitleInput = el("input", { id: "pr-create-title", type: "text", placeholder: "Pull request title", title: "Title for the new pull request." });
const prCreateBodyInput = el("textarea", { id: "pr-create-body", rows: 8, placeholder: "Pull request description", title: "Description shown in the pull request body." });
const prCreateDraftBox = el("input", { id: "pr-create-draft", type: "checkbox" }), prCreatePushBox = el("input", { id: "pr-create-push", type: "checkbox" });
const prCreatePushLabel = el("span", { text: "Push branch to remote" }), prCreateSubmitBtn = el("button", { cls: "b b-pri", type: "submit", text: "Create PR", title: "Create the pull request on your remote host with the settings above." });
const prCreateFields = el("fieldset", { cls: "pr-fields" }, field("Target base branch", prCreateBaseSelect), field("Title", prCreateTitleInput), field("Description", prCreateBodyInput),
  el("div", { cls: "pr-toggles" }, el("label", { cls: "toggle", title: "Push this task’s branch to your remote before creating the pull request." }, prCreatePushBox, prCreatePushLabel),
    el("label", { cls: "toggle", title: "Create as a draft pull request marked as work in progress." }, prCreateDraftBox, "Draft")), prCreateWarnings, prCreateCommits, prCreateExisting);
const prCreateBox = dialogBox("pr-dialog", "Create Pull Request", [prCreateRepoInfo, el("form", { onsubmit: (e) => { e.preventDefault(); submitPrCreate(); } }, prCreateFields, prCreateError,
  el("div", { cls: "row" }, prCreateSubmitBtn, button("Cancel", () => prCreateBox.close(), "Close without pushing or creating a pull request.", "b-sec")))], { onClose: () => { prPreviewSeq++; prCreateSubmitting = false; } });
const syncPrCreateButtonLabel = () => {
  const push = prCreatePushBox.checked, draft = prCreateDraftBox.checked, s = prShortOf(prCreatePreview?.repo?.host);
  prCreateSubmitBtn.textContent = prCreateSubmitting ? (push ? `Pushing & creating ${s}…` : `Creating ${s}…`) : `${push ? "Push & " : ""}Create ${draft ? "Draft " : ""}${s}`;
};
prCreateDraftBox.onchange = prCreatePushBox.onchange = syncPrCreateButtonLabel;
function openPrCreateDialog(taskId) {
  prCreateTaskId = taskId; prCreatePreview = null; prCreateSubmitting = false;
  prCreateTitleInput.value = prCreateBodyInput.value = ""; prCreateDraftBox.checked = prCreatePushBox.checked = false;
  prCreateBaseSelect.replaceChildren(); prCreateCommits.replaceChildren(); prCreateWarnings.replaceChildren();
  prCreateFields.disabled = prCreateSubmitBtn.disabled = prCreateError.hidden = prCreateExisting.hidden = prCreateCommits.hidden = true;
  prCreateRepoInfo.textContent = "Loading PR preview…"; syncPrCreateButtonLabel();
  prCreateBox.open(); send("prPreview", { id: taskId, request: ++prPreviewSeq });
}
function applyPrPreview(msg) {
  if (!prCreateBox.dlg.open || msg.taskId !== prCreateTaskId || (msg.request !== undefined && msg.request !== prPreviewSeq)) return;
  prCreateSubmitting = false;
  if (msg.error || !msg.preview) { prCreateFields.disabled = !prCreatePreview; prCreateSubmitBtn.disabled = true; prCreateRepoInfo.textContent = ""; prCreateError.textContent = msg.error || "Could not read the PR preview."; prCreateError.hidden = false; return; }
  const p = msg.preview, first = !prCreatePreview, remote = p.repo?.remote || "origin", short = prShortOf(p.repo?.host);
  prCreatePreview = p; prCreateError.hidden = true; prCreateFields.disabled = false;
  prCreateRepoInfo.textContent = `${prHostName(p.repo?.host)} · ${p.repo?.nameWithOwner || ""} · ${p.head} → ${p.base} (${p.commitCount} commit${p.commitCount === 1 ? "" : "s"})`;
  const choices = p.baseChoices?.length ? p.baseChoices : [p.base || "main"];
  fillSelect(prCreateBaseSelect, choices.map((b) => [b, b])); prCreateBaseSelect.value = p.base || choices[0];
  if (first) { prCreateTitleInput.value = p.proposedTitle || ""; prCreateBodyInput.value = p.proposedBody || ""; prCreateDraftBox.checked = false; }
  prCreatePushBox.checked = p.pushed === false || (p.unpushedCount ?? 0) > 0;
  prCreatePushLabel.textContent = p.pushed === false ? `Push new branch to ${remote}` : p.unpushedCount > 0 ? `Push ${p.unpushedCount} unpushed commit${p.unpushedCount === 1 ? "" : "s"} to ${remote}` : `Push branch to ${remote} (already up to date)`;
  prCreateWarnings.replaceChildren(...(p.warnings || []).map((w) => el("div", { cls: "pr-warn", text: w })));
  prCreateCommits.hidden = !p.commits?.length;
  if (p.commits?.length) prCreateCommits.replaceChildren(...p.commits.slice(0, 8).map((c) => el("li", {}, el("code", { text: c.sha }), ` ${c.subject || "(no subject)"}`)), ...(p.commits.length > 8 ? [el("li", { text: `… and ${p.commits.length - 8} more` })] : []));
  const open = p.existingPr?.state === "OPEN" ? p.existingPr : null; prCreateExisting.hidden = !open;
  if (open) prCreateExisting.replaceChildren(...(prHttp(open.url) ? [button(`Open ${short} ${prPrefixOf(open.host)}${open.number}`, () => send("openExternalUrl", { url: open.url }), "", "b-sec")] : []));
  prCreateSubmitBtn.disabled = !!open || p.commitCount === 0; syncPrCreateButtonLabel(); if (first) prCreateTitleInput.focus();
}
function submitPrCreate() {
  if (!prCreateBox.dlg.open || prCreateSubmitBtn.disabled || !prCreateTaskId || !prCreatePreview || prCreateSubmitting) return;
  const title = prCreateTitleInput.value.trim();
  if (!title) { prCreateError.textContent = "Enter a pull request title."; prCreateError.hidden = false; prCreateTitleInput.focus(); return; }
  prCreateSubmitting = prCreateFields.disabled = prCreateSubmitBtn.disabled = prCreateError.hidden = true;
  holdDialog(prCreateBox.dlg); syncPrCreateButtonLabel();
  send("prCreate", { id: prCreateTaskId, head: prCreatePreview.head, base: prCreateBaseSelect.value || prCreatePreview.base, title, body: prCreateBodyInput.value, draft: prCreateDraftBox.checked, push: prCreatePushBox.checked });
}

const BoardPr = {
  openList: openPrListDialog, openCreate: openPrCreateDialog, chips: prStatusChips, section: prCardSection, rev: (id) => prRevs.get(String(id)) || 0,
  anyOpen: () => prListBox.dlg.open || prCreateBox.dlg.open,
  reset() { prByTask.clear(); prRevs.clear(); Object.assign(prState, { repo: null, prs: [], loading: false, error: "", available: true, stateFilter: "open" }); prCreateTaskId = prCreatePreview = null; prCreateSubmitting = false; prPreviewSeq++; clearTimeout(prListSearchTimer); },
  receive(m) {
    switch (m?.type) {
      case "prList": Object.assign(prState, { loading: false, error: typeof m.error === "string" ? m.error : "", repo: m.repo || null, prs: Array.isArray(m.prs) ? m.prs.filter((p) => p && Number.isInteger(p.number)) : [], available: m.available !== false }); syncPrListDialog(); return true;
      case "prPreview": applyPrPreview(m); return true;
      case "prCreated": if (m.taskId === prCreateTaskId) { prCreateSubmitting = false; prCreateBox.close(); send("prStatus", { id: m.taskId }); } return true;
      case "prCreateError": if (m.taskId === prCreateTaskId) { prCreateSubmitting = prCreateFields.disabled = prCreateSubmitBtn.disabled = prCreateError.hidden = false; prCreateError.textContent = m.error || "Could not create pull request."; syncPrCreateButtonLabel(); } return true;
      case "prStatus": if (m.taskId != null) { if (m.error) prNote(m.taskId, { error: String(m.error) }); else prNote(m.taskId, m.pr && typeof m.pr === "object" ? { pr: m.pr, at: m.at || Date.now(), error: "" } : null); } return true;
      default: return false;
    }
  },
};
