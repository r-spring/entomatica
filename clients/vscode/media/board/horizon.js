// Legacy Long Horizon (deprecated in favor of the Ento-zon v2 native add-on and `entomatica measure`),
// on the New task form and board top bar, while `entomatica.experimental.longHorizon`
// is on (`state.longHorizon`). Adapted from r-spring/entomatical (development/entomatica at
// 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee, GNU GPL version 3): media/board/compose.js,
// accounts.js, form.js, board.js. Changed: shared dialogBox/dataTable/rpcGate; persisted labels.
const lhDeprecationCopy = "Legacy Long Horizon is deprecated. Migrate to the Ento-zon v2 add-on (Settings → Add-ons or entomatica addons) and opt-in entomatica measure. Finish Pass/Miss grading, horizon checks, and ~/.longhorizen remain supported.";
let horizonRequest, horizonAttachment = savedDrafts.horizon && typeof savedDrafts.horizon === "object" ? savedDrafts.horizon : undefined;
const horizonSaves = new Map(), lhPreviewGate = rpcGate(), lhBackfillGate = rpcGate();
const horizonPrefix = "\n\n[Long Horizon v1]\n", horizonSuffix = "\n[/Long Horizon]";
const horizonOn = () => state.longHorizon === true, horizonAutoOn = () => state.horizon?.auto === true;
const newHorizonId = () => `h${Date.now().toString(36)}${Math.random().toString(36).slice(2, 10)}`;
const horizonStill = (draft) => horizonOn() && boardUi.compose && draft === promptBox.value;
const keepHorizonAttachment = (next) => { horizonAttachment = next || undefined; vscode.setState({ ...(vscode.getState?.() || {}), horizon: horizonAttachment || null }); };
const clearHorizonAttachment = () => { if (horizonAttachment) keepHorizonAttachment(undefined); };
function activeHorizonAttachment(prompt) {
  if (!horizonOn() || !horizonAttachment || typeof prompt !== "string") return undefined;
  const marker = prompt.lastIndexOf(horizonPrefix);
  if (marker < 0 || !prompt.endsWith(horizonSuffix)) { clearHorizonAttachment(); return undefined; }
  return horizonAttachment;
}
function finishHorizonSave(reply) {
  const key = `${reply.kind}:${reply.requestId}`, cur = horizonSaves.get(key);
  if (cur) { horizonSaves.delete(key); cur.settle(reply.ok === true); }
}
function requestHorizonCase() {
  if (!horizonOn()) return;
  if (!boardUi.compose) openComposer();
  const draft = promptBox.value;
  if (!draft.trim()) { promptBox.focus(); return; }
  const marker = draft.lastIndexOf(horizonPrefix), attached = marker >= 0 && draft.endsWith(horizonSuffix);
  const original = attached ? draft.slice(0, marker) : draft;
  lhPreviewGate.reset();
  horizonRequest = { requestId: lhPreviewGate.start("preview", "longHorizon", { prompt: original }), draft, original, attached };
}

function horizonLocalCheck(original, onSave) {
  const prompt = original.trim();
  const tick = /^Initial x=(-?\d+), v=(-?\d+)\. Each tick first adds (-?\d+) to v, then adds the new v to x\. Give x at ticks (\d+(?:,\d+)*)\.(?: step\(x,v\) returns \(x\+v\+\3,v\+\3\)\.)?(?: Reply comma-separated integers only, no spaces\.)?$/.exec(prompt);
  const count = /^Of (\d+) records, (\d+) are missing\. How many are present\?$/.exec(prompt);
  const kind = el("select", { ariaLabel: "Calculation" }, optList([["tick", "Tick positions"], ["remaining", "Remaining count"]]));
  if (count) kind.value = "remaining";
  const fields = el("div", { cls: "row" }), hint = el("p"), output = el("p", { attr: { "aria-live": "polite" } });
  let saveId;
  const save = button("Save local check", () => {
    const data = calculate();
    if (!data) return;
    saveId ??= newHorizonId(); save.disabled = true;
    onSave({ ...data, requestId: saveId }, (ok) => { if (ok) saveId = undefined; refresh(); });
  }, "", "b-sec");
  const inp = (title, value = "", size = 10) => el("label", {}, `${title} `, el("input", { type: "text", size, value: value || "" }));
  const positions = [inp("Initial position", tick?.[1]), inp("Velocity", tick?.[2]), inp("Acceleration", tick?.[3]), inp("Ticks", tick?.[4], 20)];
  const counts = [inp("Total", count?.[1]), inp("Excluded", count?.[2])];
  function calculate() {
    const moving = kind.value === "tick", raw = (moving ? positions : counts).map((l) => l.lastElementChild.value.trim());
    if (moving) { const ticks = raw.pop().split(",", 33); if (ticks.length > 32) return; raw.push(...ticks.map((s) => s.trim())); }
    if (raw.some((s) => !/^-?\d+$/.test(s) || Math.abs(Number(s)) > 1000000)) return;
    const values = raw.map(Number);
    if (!moving) return values[1] < 0 || values[1] > values[0] ? undefined : { kind: kind.value, values, preview: [values[0] - values[1]] };
    const [initial, velocity, acceleration, ...times] = values;
    if (times.some((t) => t < 0 || t > 10000)) return;
    const samples = [initial];
    for (let t = 1, v = velocity, last = Math.max(...times); t <= last; t++) { v += acceleration; samples.push(samples[t - 1] + v); }
    return { kind: kind.value, values, preview: times.map((t) => samples[t]) };
  }
  const refresh = () => { const d = calculate(); save.disabled = !d; output.textContent = d ? "Result · " + d.preview.join(",") : "Check the numbers and limits."; };
  const pick = () => {
    const moving = kind.value === "tick";
    fields.replaceChildren(...(moving ? positions : counts));
    hint.textContent = moving ? "Add acceleration to velocity before moving. Enter up to 32 comma-separated ticks from 0 to 10000." : "Subtract excluded from total. Both counts must be nonnegative.";
    refresh();
  };
  kind.addEventListener("change", () => { saveId = undefined; pick(); });
  fields.addEventListener("input", () => { saveId = undefined; refresh(); });
  pick();
  return el("details", { open: !!(tick || count) }, el("summary", { text: "Check locally" }), el("label", {}, "Calculation ", kind), hint, fields, output,
    el("p", { text: "Use whole numbers up to 1000000 in magnitude. Saving shares only the numeric check in the local inbox." }), save);
}

function previewHorizonCase(reply) {
  if (!horizonRequest || !lhPreviewGate.match(reply)) return;
  const { draft, original, attached, refresh, owner } = horizonRequest;
  horizonRequest = undefined;
  if (!horizonStill(draft) || reply.invalidClass) { owner?.close(); return; }
  if (refresh) { refresh(reply); return; }
  if (!reply.choices || !reply.bucket || typeof reply.plan !== "string") return;
  let generatedPlan = reply.plan, generatedQuestion = reply.question, latestAdvisory = reply.advisorySnapshot, queueSaveId;
  const plan = el("textarea", { rows: 8, ariaLabel: "Test case", value: attached ? draft.slice(draft.lastIndexOf(horizonPrefix) + horizonPrefix.length, -horizonSuffix.length) : reply.plan });
  const question = el("textarea", { rows: 3, maxLength: 600, ariaLabel: "Research question", value: reply.question });
  const selectors = {}, controls = [["family", "Family"], ["operation", "Operation"], ["complexity", "Complexity"], ["difficulty", "Difficulty"], ["role", "Role"], ["sources", "Sources"]].map(([k, title]) => {
    const sel = el("select", { ariaLabel: title }, (reply.choices[k] || []).map((v) => el("option", { value: String(v), text: String(v) })));
    sel.value = String(reply.bucket[k]); selectors[k] = sel; return el("label", {}, `${title} `, sel);
  });
  const procedure = el("input", { type: "number", min: "1", step: "1", placeholder: "Optional", ariaLabel: "Procedure receipt" });
  const detail = el("input", { type: "checkbox" }), count = el("input", { type: "checkbox" });
  const countHint = "One independent count up to 100 characters. Uses single-source validation 2/2 and a numeric answer.";
  const countFields = { family: "validation", operation: "validate", complexity: "2", difficulty: "2", sources: "single" }, prev = {};
  const checkLen = () => question.setCustomValidity(count.checked && question.value.trim().length > 100 ? countHint : "");
  const resetQueueId = () => { queueSaveId = undefined; };
  const selectedClass = () => Object.fromEntries(Object.entries(selectors).map(([k, s]) => [k, k === "complexity" || k === "difficulty" ? Number(s.value) : s.value]));
  question.addEventListener("input", () => { resetQueueId(); checkLen(); });
  procedure.addEventListener("input", resetQueueId); detail.addEventListener("change", resetQueueId);
  count.addEventListener("change", () => {
    resetQueueId();
    for (const [k, v] of Object.entries(countFields)) { if (count.checked) prev[k] = selectors[k].value; selectors[k].value = count.checked ? v : prev[k]; selectors[k].disabled = count.checked; }
    if (count.checked && question.value === generatedQuestion) question.value = "";
    if (!count.checked && !question.value) question.value = generatedQuestion;
    detail.disabled = procedure.disabled = count.checked; checkLen();
  });
  const advisory = el("p", { text: reply.advisory });
  const queue = button("Queue question", () => {
    if (!question.value.trim()) { question.focus(); return; }
    if (!horizonStill(draft)) { box.close(); return; }
    if (!question.reportValidity() || !procedure.reportValidity()) return;
    const selection = { ...selectedClass(), detail: !count.checked && detail.checked, count: count.checked, ...(!count.checked && procedure.value ? { reuse: Number(procedure.value) } : {}) };
    const requestId = queueSaveId ?? (queueSaveId = newHorizonId()); queue.disabled = true;
    horizonSaves.set(`queue:${requestId}`, { requestId, kind: "queue", owner: box.dlg, settle(ok) {
      if (!box.dlg.open) return;
      if (ok) { queueSaveId = undefined; box.close(); return; }
      queue.disabled = horizonRequest?.owner === box.dlg; question.focus();
    } });
    send("longHorizonQueue", { requestId, prompt: original, question: question.value, selection });
  }, "", "b-sec");
  const finish = (remove) => {
    if (horizonStill(draft)) {
      if (!remove && !plan.value.trim()) { plan.focus(); return; }
      if (remove) clearHorizonAttachment();
      else {
        const r = !count.checked && procedure.value ? Number(procedure.value) : undefined;
        keepHorizonAttachment({ selected: selectedClass(), ...(r && Number.isSafeInteger(r) && r > 0 ? { reuse: r } : {}), ...(latestAdvisory ? { advisory: latestAdvisory } : {}) });
      }
      promptBox.value = remove ? original : original + horizonPrefix + plan.value.trim() + horizonSuffix; settlePrompt();
    }
    box.close(); promptBox.focus();
  };
  const use = button("Use test case", () => finish(false), "", "b-pri");
  const local = horizonLocalCheck(original, (data, done) => {
    if (!horizonStill(draft)) { done(false); box.close(); return; }
    horizonSaves.set(`local:${data.requestId}`, { requestId: data.requestId, kind: "local", owner: box.dlg, settle(ok) { done(ok); if (ok && box.dlg.open) box.close(); } });
    send("longHorizonLocal", data);
  });
  const box = dialogBox("horizon-case", "Long Horizon (Legacy)", [
    el("div", { cls: "lh-dep", text: lhDeprecationCopy }),
    el("details", {}, el("summary", { text: "Original prompt" }), el("pre", { text: original })), local,
    el("details", {}, el("summary", { text: "Case and question settings" }), el("div", { cls: "row" }, controls),
      el("div", { cls: "row" }, el("label", {}, count, "Short count"), el("span", { text: countHint })),
      el("div", { cls: "row" }, el("label", {}, "Procedure receipt", procedure), el("label", {}, detail, "Per-model evidence"))),
    advisory,
    reply.pending > 0 ? button("Copy resume command", () => send("longHorizonResume", {}), "Run in the LongHoriZen terminal to review the oldest pending answer.", "b-sec") : null,
    reply.livePending > 0 ? button("Copy live review command", () => send("longHorizonResume", { live: true }), "Show the oldest pending unpaired submission in the LongHoriZen terminal.", "b-sec") : null,
    el("p", { text: "Edit the plan before adding it to the draft. No extra runs start." }), plan,
    el("div", { cls: "row" }, attached ? button("Remove test case", () => finish(true), "", "b-sec") : null, el("span", { cls: "sp" }), button("Cancel", () => box.close(), "", "b-sec"), use),
    el("hr"), el("strong", { text: "Research question" }), el("p", { text: "Queue this question and its class locally. Omit private details. The draft stays unchanged." }), question, queue,
  ], { onClose: () => { if (horizonRequest?.owner === box.dlg) { horizonRequest = undefined; lhPreviewGate.reset(); } for (const [k, e] of horizonSaves) if (e.owner === box.dlg) horizonSaves.delete(k); box.dlg.remove(); } });
  function refreshClass() {
    if (!horizonStill(draft)) { box.close(); return; }
    resetQueueId(); lhPreviewGate.reset(); use.disabled = queue.disabled = true; advisory.textContent = "Updating class evidence…";
    horizonRequest = { requestId: lhPreviewGate.start("refresh", "longHorizon", { prompt: original, selection: selectedClass() }), draft, original, attached, owner: box.dlg, refresh(next) {
      if (!box.dlg.open) return;
      const keepP = plan.value !== generatedPlan, keepQ = question.value !== generatedQuestion && (!count.checked || !!question.value);
      if (!keepP) plan.value = next.plan; if (!keepQ && !count.checked) question.value = next.question;
      generatedPlan = next.plan; generatedQuestion = next.question; latestAdvisory = next.advisorySnapshot;
      advisory.textContent = next.advisory + (keepP || keepQ ? " Edited text kept. Check it against the selected class." : "");
      checkLen(); use.disabled = false;
      if (![...horizonSaves.values()].some((s) => s.owner === box.dlg && s.kind === "queue")) queue.disabled = false;
    } };
  }
  for (const c of [...Object.values(selectors), count]) c.addEventListener("change", refreshClass);
  box.open(); (local.open ? local.querySelector("select") : plan).focus();
}

const horizonComposer = asPart("horizon.composer", button("Long Horizon (Legacy)", requestHorizonCase, "Legacy Long Horizon case helper (deprecated — use the Ento-zon v2 add-on and entomatica measure).", "b-sec"));
horizonComposer.hidden = true; horizonComposer.classList.add("horizon-btn");
composerBox.querySelector(".cmp-h h3").after(horizonComposer);
promptBox.addEventListener("input", () => { horizonComposer.disabled = !promptBox.value.trim(); });
const lhPillDot = el("span", { cls: "lh-dot" }), lhPillSwText = el("span", { text: "Off" }), lhPillBadge = el("span", { cls: "lh-badge", hidden: true });
const lhPillSw = el("button", { type: "button", cls: "lh-sw", title: "Turn legacy Long Horizon passive data accumulation On or Off for this workspace (deprecated — migrate to Ento-zon v2 add-on & entomatica measure).", attr: { "aria-pressed": "false" }, onclick: () => send("longHorizonToggle", { on: !horizonAutoOn() }) }, lhPillDot, lhPillSwText);
const lhPillOpen = el("button", { type: "button", cls: "lh-open", ariaLabel: "Long Horizon (Legacy)", title: "Open legacy Long Horizon inspector (deprecated — migrate to Ento-zon v2 add-on & entomatica measure).", onclick: () => openHorizonInspector() }, el("span", { text: "Long Horizon (Legacy)" }), lhPillBadge);
const horizonPill = el("div", { cls: "lh-pill", hidden: true, role: "group", ariaLabel: "Long Horizon (Legacy)" }, lhPillSw, lhPillOpen);
const horizonButton = horizonPill, horizonTopControl = () => horizonPill;

let lhInspectorDialog = null, lhInspectorBody = null, lhInspectorMsg = null, lhInspectorAllProjects = false, lhLastInsights = null, lhDrawnStatus, lhBackfillNote = "";
const lhFmtPct = (b) => (typeof b === "number" && Number.isFinite(b) ? `${(b / 100).toFixed(1)}%` : "—");
const lhFmtBrier = (u) => (typeof u === "number" && Number.isFinite(u) ? (u / 1_000_000).toFixed(3) : "—");
function renderHorizonInspector() {
  if (!lhInspectorBody) return;
  lhDrawnStatus = state.horizon;
  const st = state.horizon || lhLastInsights?.status || {}, ins = lhLastInsights?.insights;
  const controls = Array.isArray(lhLastInsights?.controls) ? lhLastInsights.controls : [], alerts = controls.filter((c) => c?.signal && c.signal !== "nominal");
  const gaps = Array.isArray(ins?.top_evidence_gaps) ? ins.top_evidence_gaps : [], rows = Array.isArray(ins?.model_scorecard) ? ins.model_scorecard.slice(0, 8) : [];
  const sec = (t, b) => el("div", { cls: "lh-sec" }, el("h3", { text: t }), b);
  lhInspectorBody.replaceChildren(
    el("div", { cls: "lh-dep", text: lhDeprecationCopy }),
    el("div", { cls: "lh-kpis" }, [
      ["Passive Capture", st.auto ? "On" : "Off"], ["Settled Episodes", ins ? ins.settled_episodes : (st.telemetry_this_board ?? 0)],
      ["Metered / Graded", ins ? `${ins.metered_episodes} / ${ins.verdict_episodes}` : `${st.pending_live_metered ?? 0} live`],
      ["4+ Turn Tail", ins ? `${ins.turn_4_plus_count} (${lhFmtPct(ins.tail_turn_share_bps)})` : "—"],
      ["Retry / Escalation", ins ? `${lhFmtPct(ins.retry_rate_bps)} / ${lhFmtPct(ins.escalation_rate_bps)}` : "—"],
      ["Brier Calibration", ins ? lhFmtBrier(ins.brier_score_micro) : "—"],
    ].map(([k, v]) => el("div", { cls: "lh-kpi" }, el("div", { cls: "k", text: k }), el("div", { cls: "v", text: String(v) })))),
    sec(`Active Task Control (${alerts.length} alert${alerts.length === 1 ? "" : "s"})`, alerts.length
      ? el("div", { cls: "lh-alerts" }, alerts.map((a) => el("div", { cls: `lh-alert-row ${a.signal === "circuit_break" ? "hot" : "warn"}` },
        el("div", {}, el("strong", { text: `${String(a.signal).replace(/_/g, " ")} · #${a.task_id}` }), el("div", { text: a.reason }), el("div", { cls: "lh-msg", text: a.action })),
        button(`#${a.task_id}`, () => { lhInspectorDialog?.close(); openCard(String(a.task_id)); }, `Open task #${a.task_id}`, "b-sec"))))
      : el("p", { cls: "lh-msg", text: controls.length ? `All ${controls.length} active/review task(s) are nominal within turn and retry budgets.` : "No active or review tasks to evaluate." })),
    sec("Top Evidence Gaps (Research Priority)", gaps.length
      ? dataTable(["Bucket", "Episodes", "Unreviewed", "Retries", "Next Methodology Step"], gaps.map((g) => [g.bucket_key, g.episodes, g.unreviewed, g.retried, g.next_step]), "lh-tbl")
      : el("p", { cls: "lh-msg", text: "No settled telemetry episodes yet. Click Backfill completed tasks or finish tasks with Long Horizon on." })),
    sec("Observed Model Scorecard (Passive Telemetry)", rows.length
      ? dataTable(["Model / Effort", "Tasks", "Pass / Miss", "Signs of Trouble", "Checks Passed / Failed", "Avg Turns", "Avg Tokens"], rows.map((r) => [`${r.provider} · ${r.model} (${r.effort})`, r.episodes, `${r.passes} / ${r.misses}`, r.trouble ?? "—", r.checks_passed == null ? "—" : `${r.checks_passed} / ${r.checks_failed}`, Number.isFinite(r.mean_turns_tenths) ? (r.mean_turns_tenths / 10).toFixed(1) : "—", r.mean_tokens != null ? r.mean_tokens.toLocaleString() : "—"]), "lh-tbl")
      : el("p", { cls: "lh-msg", text: "Model scorecard fills automatically as tasks settle." })));
}
function openHorizonInspector() {
  if (!horizonOn()) return;
  if (lhInspectorDialog?.open) { send("longHorizonInsights", { allProjects: lhInspectorAllProjects }); return; }
  lhInspectorBody = el("div"); lhInspectorMsg = el("span", { cls: "lh-msg", text: "Loading passive telemetry & algorithm insights…" });
  const toggleBtn = button(horizonAutoOn() ? "Pause Capture" : "Enable Capture", () => send("longHorizonToggle", { on: !horizonAutoOn() }), "Toggle passive data accumulation for this workspace.", "b-sec");
  const scopeBtn = button(lhInspectorAllProjects ? "Scope: All Workspaces" : "Scope: This Workspace", () => {
    lhInspectorAllProjects = !lhInspectorAllProjects; scopeBtn.textContent = lhInspectorAllProjects ? "Scope: All Workspaces" : "Scope: This Workspace";
    lhInspectorMsg.textContent = "Refreshing insights…"; send("longHorizonInsights", { allProjects: lhInspectorAllProjects });
  }, "Switch between this workspace and all workspaces in ~/.longhorizen/telemetry.", "b-sec");
  const backfillBtn = button("Backfill Completed Tasks", () => {
    if (!lhBackfillGate.start("backfill", "longHorizonBackfill", { allProjects: lhInspectorAllProjects })) return;
    backfillBtn.disabled = true; lhInspectorMsg.textContent = "Backfilling settled tasks idempotently…";
  }, "Capture already-completed tasks on this board into passive telemetry without duplicates.", "b-sec");
  const box = dialogBox("lh-inspector", "Long Horizon (Legacy)", [lhInspectorBody, el("div", { cls: "lh-foot" }, backfillBtn, scopeBtn,
    button("Refresh", () => { lhInspectorMsg.textContent = "Refreshing…"; send("longHorizonInsights", { allProjects: lhInspectorAllProjects }); }, "Reload passive telemetry and live control signals.", "b-sec"),
    button("Copy Live Review Cmd", () => send("longHorizonResume", { live: true }), "Copy the LongHoriZen review command to run in the separate LongHoriZen repository.", "b-sec"),
    el("span", { cls: "sp" }), lhInspectorMsg)], {
    headerExtra: [el("span", { cls: "lh-tag", text: state.horizon?.algo_policy || "horizon-control-v1" }), el("span", { cls: "lh-tag dep", text: "Legacy · Deprecated" }), toggleBtn],
    onClose: () => { lhBackfillGate.reset(); lhInspectorDialog = lhInspectorBody = lhInspectorMsg = null; box.dlg.remove(); },
  });
  box.header.classList.add("lh-head"); box.dlg.setAttribute("aria-label", "Long Horizon Inspector");
  box.dlg.dataset.backfill = "1"; box.dlg._backfillBtn = backfillBtn; box.dlg._toggleBtn = toggleBtn;
  lhInspectorDialog = box.dlg; renderHorizonInspector(); box.open();
  send("longHorizonInsights", { allProjects: lhInspectorAllProjects });
}
function takeHorizonInsights(reply) {
  if (!reply || !lhInspectorDialog) return;
  if (!reply.ok) { setText(lhInspectorMsg, reply.error || "Could not load insights."); return; }
  lhLastInsights = reply.data; setText(lhInspectorMsg, lhBackfillNote || `Updated · catalog #${reply.data?.status?.through ?? "—"}`); lhBackfillNote = "";
  setText(lhInspectorDialog._toggleBtn, horizonAutoOn() ? "Pause Capture" : "Enable Capture"); renderHorizonInspector();
}
function takeHorizonBackfill(reply) {
  lhBackfillGate.reset();
  if (!lhInspectorDialog) return;
  if (lhInspectorDialog._backfillBtn) lhInspectorDialog._backfillBtn.disabled = false;
  if (!reply?.ok) { setText(lhInspectorMsg, reply?.error || "Backfill failed."); return; }
  const r = reply.report || {}; setText(lhInspectorMsg, lhBackfillNote = `Backfilled ${r.captured ?? 0} task(s), skipped ${r.skipped ?? 0} already recorded.`);
}
function paintHorizon() {
  const on = horizonOn() && state.mode === "board", auto = on && horizonAutoOn();
  horizonPill.hidden = !on; horizonPill.classList.toggle("on", auto); lhPillDot.classList.toggle("on", auto);
  setText(lhPillSwText, auto ? "On" : "Off"); setAttr(lhPillSw, "aria-pressed", String(auto));
  const alerts = Number(state.horizon?.active_alerts) || 0, eps = Number(state.horizon?.telemetry_this_board) || 0;
  lhPillBadge.hidden = !(alerts > 0 || eps > 0); lhPillBadge.classList.toggle("alert", alerts > 0);
  if (alerts > 0) setText(lhPillBadge, `!${alerts}`); else if (eps > 0) setText(lhPillBadge, String(eps));
  setText(lhInspectorDialog?._toggleBtn, auto ? "Pause Capture" : "Enable Capture");
  horizonComposer.hidden = !on || !partOn("horizon.composer"); horizonComposer.disabled = !promptBox.value.trim();
  if (on) { if (lhInspectorDialog && lhDrawnStatus !== state.horizon) renderHorizonInspector(); return; }
  horizonRequest = undefined; lhPreviewGate.reset(); lhBackfillGate.reset(); horizonSaves.clear();
  for (const open of document.querySelectorAll("dialog.horizon-case[open], dialog.lh-inspector[open]")) open.close();
  // Not while the page still waits to hear whether the setting is on: the attachment is kept across a reload.
  if (state.longHorizon === false) clearHorizonAttachment();
}
