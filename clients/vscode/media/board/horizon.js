// Long Horizon, on the New task form, while the setting entomatica.experimental.longHorizon is on
// (state.longHorizon, from the editor). With it off nothing here shows, and a dialog that is open
// closes. Long Horizon in the strip and in the form's header opens a dialog with a test-case plan the
// editor proposed from the draft by fixed rules (no model is called): Use test case puts it at the end
// of the prompt in a [Long Horizon v1] block, once, and Remove test case gives the draft back. Queue
// question and Save local check ask the editor to write one small file in the local LongHoriZen
// inbox; the draft stays as it is and nothing is started. The page only reports clicks and typed
// values: the editor checks each one again and decides what is written. Loaded after card.js, whose
// prompt box and form it uses, and after shell.js, whose strip holds the other button.
//
// Adapted from the original app's Long Horizon dialog (media/board/compose.js:
// clearHorizonAttachment, activeHorizonAttachment, finishHorizonSave, requestHorizonCase,
// horizonLocalCheck, previewHorizonCase and horizonComposer; media/board/accounts.js: horizonButton
// and its part of paintUsage; media/board/form.js: what Add task sends and clears; media/board.js: the
// two messages; r-spring/entomatical development/entomatica at
// 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee, GNU GPL version 3 by its LICENSE file). Changed: there are
// no plans on this board, so nothing waits on one; the dialog is this board's own (a header with a
// Close button); the attached labels are kept with this view's draft, so a reload keeps them with the
// block in the prompt; the words are the original's.
let horizonRequest, horizonAttachment = savedDrafts.horizon && typeof savedDrafts.horizon === "object" ? savedDrafts.horizon : undefined;
const horizonSaves = new Map();
const horizonPrefix = "\n\n[Long Horizon v1]\n", horizonSuffix = "\n[/Long Horizon]";
const horizonOn = () => state.longHorizon === true;
const newHorizonId = () => `h${Date.now().toString(36)}${Math.random().toString(36).slice(2, 10)}`;
function keepHorizonAttachment(next) {
  horizonAttachment = next || undefined;
  vscode.setState({ ...(vscode.getState?.() || {}), horizon: horizonAttachment || null });
}
function clearHorizonAttachment() { if (horizonAttachment) keepHorizonAttachment(undefined); }
// What Add task sends with the prompt: the labels, only while the prompt still ends with the block.
function activeHorizonAttachment(prompt) {
  if (!horizonOn() || !horizonAttachment || typeof prompt !== "string") return undefined;
  const marker = prompt.lastIndexOf(horizonPrefix);
  if (marker < 0 || !prompt.endsWith(horizonSuffix)) { clearHorizonAttachment(); return undefined; }
  return horizonAttachment;
}
function finishHorizonSave(reply) {
  const key = `${reply.kind}:${reply.requestId}`;
  const current = horizonSaves.get(key);
  if (!current) return;
  horizonSaves.delete(key);
  current.settle(reply.ok === true);
}
function requestHorizonCase() {
  if (!horizonOn()) return;
  // Its button in the strip is outside the form, so the form takes the keyboard back and stays open.
  openComposer();
  const draft = promptBox.value;
  if (!draft.trim()) return;
  const marker = draft.lastIndexOf(horizonPrefix);
  const attached = marker >= 0 && draft.endsWith(horizonSuffix);
  const original = attached ? draft.slice(0, marker) : draft;
  const requestId = newHorizonId();
  horizonRequest = { requestId, draft, original, attached };
  send("longHorizon", { requestId, prompt: original });
}
// Recognize whole, unambiguous prompts only. Other drafts start with blank inputs.
function horizonLocalCheck(original, onSave) {
  const prompt = original.trim();
  const tick = /^Initial x=(-?\d+), v=(-?\d+)\. Each tick first adds (-?\d+) to v, then adds the new v to x\. Give x at ticks (\d+(?:,\d+)*)\.(?: step\(x,v\) returns \(x\+v\+\3,v\+\3\)\.)?(?: Reply comma-separated integers only, no spaces\.)?$/.exec(prompt);
  const count = /^Of (\d+) records, (\d+) are missing\. How many are present\?$/.exec(prompt);
  const kind = el("select", { ariaLabel: "Calculation" }, ...optList([["tick", "Tick positions"], ["remaining", "Remaining count"]]));
  if (count) kind.value = "remaining";
  const fields = el("div", { className: "row" });
  const hint = el("p");
  const output = el("p", { attr: { "aria-live": "polite" } });
  let saveId;
  const save = button("Save local check", () => {
    const data = calculate();
    if (!data) return;
    saveId ??= newHorizonId();
    save.disabled = true;
    onSave({ ...data, requestId: saveId }, (ok) => {
      if (ok) saveId = undefined;
      refresh();
    });
  }, "", "b-sec");
  const input = (title, value = "", size = 10) => el("label", {}, title + " ", el("input", { type: "text", size, value: value || "" }));
  const positions = [input("Initial position", tick?.[1]), input("Velocity", tick?.[2]),
    input("Acceleration", tick?.[3]), input("Ticks", tick?.[4], 20)];
  const counts = [input("Total", count?.[1]), input("Excluded", count?.[2])];

  function calculate() {
    const moving = kind.value === "tick";
    const raw = (moving ? positions : counts).map((label) => label.lastElementChild.value.trim());
    if (moving) {
      const ticks = raw.pop().split(",", 33);
      if (ticks.length > 32) return;
      raw.push(...ticks.map((s) => s.trim()));
    }
    if (raw.some((s) => !/^-?\d+$/.test(s) || Math.abs(Number(s)) > 1000000)) return;
    const values = raw.map(Number);
    if (!moving) {
      const [total, excluded] = values;
      if (excluded < 0 || excluded > total) return;
      return { kind: kind.value, values, preview: [total - excluded] };
    }
    const [initial, velocity, acceleration, ...times] = values;
    if (times.some((t) => t < 0 || t > 10000)) return;
    // Simulate each update once. The hub uses a closed form instead.
    const samples = [initial];
    let v = velocity;
    const last = Math.max(...times);
    for (let t = 1; t <= last; t++) {
      v += acceleration;
      samples.push(samples[t - 1] + v);
    }
    return { kind: kind.value, values, preview: times.map((t) => samples[t]) };
  }
  function refresh() {
    const data = calculate();
    save.disabled = !data;
    output.textContent = data ? "Result · " + data.preview.join(",") : "Check the numbers and limits.";
  }
  function choose() {
    const moving = kind.value === "tick";
    fields.replaceChildren(...(moving ? positions : counts));
    hint.textContent = moving ? "Add acceleration to velocity before moving. Enter up to 32 comma-separated ticks from 0 to 10000."
      : "Subtract excluded from total. Both counts must be nonnegative.";
    refresh();
  }
  kind.addEventListener("change", () => { saveId = undefined; choose(); });
  fields.addEventListener("input", () => { saveId = undefined; refresh(); });
  choose();
  return el("details", { open: !!(tick || count) }, el("summary", { textContent: "Check locally" }),
    el("label", {}, "Calculation ", kind), hint, fields, output,
    el("p", { textContent: "Use whole numbers up to 1000000 in magnitude. Saving shares only the numeric check in the local inbox." }), save);
}
// Whether the dialog still speaks for the form as it is now: the setting on, the form open, the draft unchanged.
const horizonStill = (draft) => horizonOn() && boardUi.compose && draft === promptBox.value;
function previewHorizonCase(reply) {
  if (!horizonRequest || horizonRequest.requestId !== reply.requestId) return;
  const { draft, original, attached, refresh, owner } = horizonRequest;
  horizonRequest = undefined;
  if (!horizonStill(draft)) { owner?.close(); return; }
  if (reply.invalidClass) { owner?.close(); return; }
  if (refresh) { refresh(reply); return; }
  if (!reply.choices || !reply.bucket || typeof reply.plan !== "string") return;
  let generatedPlan = reply.plan, generatedQuestion = reply.question, latestAdvisory = reply.advisorySnapshot;
  const plan = el("textarea", { rows: 8, ariaLabel: "Test case",
    value: attached ? draft.slice(draft.lastIndexOf(horizonPrefix) + horizonPrefix.length, -horizonSuffix.length) : reply.plan });
  const question = el("textarea", { rows: 3, maxLength: 600, ariaLabel: "Research question", value: reply.question });
  const labels = { family: "Family", operation: "Operation", complexity: "Complexity", difficulty: "Difficulty", role: "Role", sources: "Sources" };
  const selectors = {};
  const controls = Object.entries(labels).map(([key, title]) => {
    const select = el("select", { ariaLabel: title }, ...(reply.choices[key] || []).map((value) =>
      el("option", { value: String(value), textContent: String(value) })));
    select.value = String(reply.bucket[key]);
    selectors[key] = select;
    return el("label", {}, title + " ", select);
  });
  const procedure = el("input", { type: "number", min: "1", step: "1", placeholder: "Optional", ariaLabel: "Procedure receipt" });
  const detail = el("input", { type: "checkbox" });
  const count = el("input", { type: "checkbox" });
  const countHint = "One independent count up to 100 characters. Uses single-source validation 2/2 and a numeric answer.";
  const countFields = { family: "validation", operation: "validate", complexity: "2", difficulty: "2", sources: "single" };
  const previous = {};
  const checkLength = () => question.setCustomValidity(count.checked && question.value.trim().length > 100 ? countHint : "");
  let queueSaveId;
  const resetQueueSaveId = () => { queueSaveId = undefined; };
  question.addEventListener("input", () => { resetQueueSaveId(); checkLength(); });
  procedure.addEventListener("input", resetQueueSaveId);
  detail.addEventListener("change", resetQueueSaveId);
  count.addEventListener("change", () => {
    resetQueueSaveId();
    for (const [key, value] of Object.entries(countFields)) {
      if (count.checked) previous[key] = selectors[key].value;
      selectors[key].value = count.checked ? value : previous[key];
      selectors[key].disabled = count.checked;
    }
    if (count.checked && question.value === generatedQuestion) question.value = "";
    if (!count.checked && !question.value) question.value = generatedQuestion;
    detail.disabled = procedure.disabled = count.checked;
    checkLength();
  });
  const selectedClass = () => Object.fromEntries(Object.entries(selectors).map(([key, select]) =>
    [key, key === "complexity" || key === "difficulty" ? Number(select.value) : select.value]));
  const settings = el("details", {}, el("summary", { textContent: "Case and question settings" }),
    el("div", { className: "row" }, ...controls),
    el("div", { className: "row" }, el("label", {}, count, "Short count"), el("span", { textContent: countHint })),
    el("div", { className: "row" }, el("label", {}, "Procedure receipt", procedure), el("label", {}, detail, "Per-model evidence")));
  const queue = button("Queue question", () => {
    if (!question.value.trim()) { question.focus(); return; }
    if (!horizonStill(draft)) { dialog.close(); return; }
    if (!question.reportValidity() || !procedure.reportValidity()) return;
    const selection = { ...selectedClass(), detail: !count.checked && detail.checked, count: count.checked };
    if (!count.checked && procedure.value) selection.reuse = Number(procedure.value);
    const requestId = queueSaveId ?? (queueSaveId = newHorizonId());
    queue.disabled = true;
    horizonSaves.set(`queue:${requestId}`, { requestId, kind: "queue", owner: dialog, settle(ok) {
      if (!dialog.open) return;
      if (ok) { queueSaveId = undefined; dialog.close(); return; }
      queue.disabled = horizonRequest?.owner === dialog;
      question.focus();
    } });
    send("longHorizonQueue", { requestId, prompt: original, question: question.value, selection });
  }, "", "b-sec");
  const finish = (remove) => {
    if (horizonStill(draft)) {
      if (!remove && !plan.value.trim()) { plan.focus(); return; }
      if (remove) {
        clearHorizonAttachment();
      } else {
        const reuseNum = !count.checked && procedure.value ? Number(procedure.value) : undefined;
        keepHorizonAttachment({
          selected: selectedClass(),
          ...(reuseNum && Number.isSafeInteger(reuseNum) && reuseNum > 0 ? { reuse: reuseNum } : {}),
          ...(latestAdvisory ? { advisory: latestAdvisory } : {}),
        });
      }
      promptBox.value = remove ? original : original + horizonPrefix + plan.value.trim() + horizonSuffix;
      settlePrompt();
    }
    dialog.close();
    promptBox.focus();
  };
  const advisory = el("p", { textContent: reply.advisory });
  const use = button("Use test case", () => finish(false), "", "b-pri");
  const actions = el("div", { className: "row" },
    attached ? button("Remove test case", () => finish(true), "", "b-sec") : null,
    el("span", { className: "sp" }), button("Cancel", () => dialog.close(), "", "b-sec"),
    use);
  const local = horizonLocalCheck(original, (data, done) => {
    if (!horizonStill(draft)) {
      done(false);
      dialog.close();
      return;
    }
    horizonSaves.set(`local:${data.requestId}`, { requestId: data.requestId, kind: "local", owner: dialog, settle(ok) {
      done(ok);
      if (ok && dialog.open) dialog.close();
    } });
    send("longHorizonLocal", data);
  });
  const dialog = el("dialog", { className: "vs ea-dialog horizon-case", ariaLabel: "Long Horizon" },
    el("div", { className: "row" }, el("h2", { textContent: "Long Horizon" }), el("span", { className: "sp" }), iconButton("Close", "x", () => dialog.close())),
    el("details", {}, el("summary", { textContent: "Original prompt" }), el("pre", { textContent: original })),
    local, settings, advisory,
    reply.pending > 0 ? button("Copy resume command", () => send("longHorizonResume", {}),
      "Run in the LongHoriZen terminal to review the oldest pending answer.", "b-sec") : null,
    reply.livePending > 0 ? button("Copy live review command", () => send("longHorizonResume", { live: true }),
      "Show the oldest pending unpaired submission in the LongHoriZen terminal.", "b-sec") : null,
    el("p", { textContent: "Edit the plan before adding it to the draft. No extra runs start." }), plan, actions,
    el("hr"), el("strong", { textContent: "Research question" }),
    el("p", { textContent: "Queue this question and its class locally. Omit private details. The draft stays unchanged." }),
    question, queue);
  function refreshClass() {
    if (!horizonStill(draft)) { dialog.close(); return; }
    resetQueueSaveId();
    const requestId = newHorizonId();
    use.disabled = queue.disabled = true;
    advisory.textContent = "Updating class evidence…";
    // Only the latest request can update this dialog. Edits can happen while it is in flight.
    horizonRequest = { requestId, draft, original, attached, owner: dialog, refresh(next) {
      if (!dialog.open) return;
      const keepPlan = plan.value !== generatedPlan;
      const keepQuestion = question.value !== generatedQuestion && (!count.checked || !!question.value);
      if (!keepPlan) plan.value = next.plan;
      if (!keepQuestion && !count.checked) question.value = next.question;
      generatedPlan = next.plan;
      generatedQuestion = next.question;
      latestAdvisory = next.advisorySnapshot;
      advisory.textContent = next.advisory + (keepPlan || keepQuestion ? " Edited text kept. Check it against the selected class." : "");
      checkLength();
      use.disabled = false;
      if (![...horizonSaves.values()].some((s) => s.owner === dialog && s.kind === "queue")) queue.disabled = false;
    } };
    send("longHorizon", { requestId, prompt: original, selection: selectedClass() });
  }
  for (const control of [...Object.values(selectors), count]) control.addEventListener("change", refreshClass);
  dialog.addEventListener("close", () => {
    if (horizonRequest?.owner === dialog) horizonRequest = undefined;
    for (const [key, entry] of horizonSaves) if (entry.owner === dialog) horizonSaves.delete(key);
    dialog.remove();
  }, { once: true });
  openDialog(dialog);
  if (local.open) local.querySelector("select").focus();
  else plan.focus();
}
// In the New task form's header, and as a MetaLord-style On/Off toggle pill + inspector across
// every board layout (Control Desk, Lanes, Inbox, Focus, Table, and workspaces).
const horizonComposer = button("Long Horizon", requestHorizonCase, "", "b-sec");
horizonComposer.hidden = true;
horizonComposer.classList.add("horizon-btn");
composerBox.querySelector(".cmp-h h3").after(horizonComposer);
promptBox.addEventListener("input", () => { horizonComposer.disabled = !promptBox.value.trim(); });

const horizonAutoOn = () => state.horizon?.auto === true;
const lhPillDot = el("span", { className: "lh-dot" });
const lhPillSwText = el("span", { textContent: "Off" });
const lhPillBadge = el("span", { className: "lh-badge", hidden: true });
const lhPillSw = el("button", {
  type: "button",
  className: "lh-sw",
  title: "Turn Long Horizon passive data accumulation On or Off for this workspace.",
  attr: { "aria-pressed": "false" },
  onclick: () => send("longHorizonToggle", { on: !horizonAutoOn() }),
}, lhPillDot, lhPillSwText);
const lhPillOpen = el("button", {
  type: "button",
  className: "lh-open",
  title: "Open Long Horizon status, active control signals, accumulated telemetry, and routing insights.",
  onclick: () => openHorizonInspector(),
}, el("span", { textContent: "Long Horizon" }), lhPillBadge);
const horizonPill = el("div", { className: "lh-pill", hidden: true, role: "group", ariaLabel: "Long Horizon" }, lhPillSw, lhPillOpen);
const horizonButton = horizonPill;
function horizonTopControl() { return horizonPill; }

let lhInspectorDialog = null;
let lhInspectorBody = null;
let lhInspectorMsg = null;
let lhInspectorAllProjects = false;
let lhLastInsights = null;

function lhFmtPct(bps) {
  if (typeof bps !== "number" || !Number.isFinite(bps)) return "—";
  return `${(bps / 100).toFixed(1)}%`;
}

function lhFmtBrier(micro) {
  if (typeof micro !== "number" || !Number.isFinite(micro)) return "—";
  return (micro / 1_000_000).toFixed(3);
}

function renderHorizonInspector() {
  if (!lhInspectorBody) return;
  const st = (lhLastInsights && lhLastInsights.status) || state.horizon || {};
  const ins = lhLastInsights && lhLastInsights.insights;
  const controls = Array.isArray(lhLastInsights?.controls) ? lhLastInsights.controls : [];
  const alerts = controls.filter((c) => c && c.signal && c.signal !== "nominal");
  const kpi = (k, v) => el("div", { className: "lh-kpi" }, el("div", { className: "k", textContent: k }), el("div", { className: "v", textContent: String(v) }));

  const kpis = el("div", { className: "lh-kpis" },
    kpi("Passive Capture", st.auto ? "On" : "Off"),
    kpi("Settled Episodes", ins ? ins.settled_episodes : (st.telemetry_this_board ?? 0)),
    kpi("Metered / Graded", ins ? `${ins.metered_episodes} / ${ins.verdict_episodes}` : `${st.pending_live_metered ?? 0} live`),
    kpi("4+ Turn Tail", ins ? `${ins.turn_4_plus_count} (${lhFmtPct(ins.tail_turn_share_bps)})` : "—"),
    kpi("Retry / Escalation", ins ? `${lhFmtPct(ins.retry_rate_bps)} / ${lhFmtPct(ins.escalation_rate_bps)}` : "—"),
    kpi("Brier Calibration", ins ? lhFmtBrier(ins.brier_score_micro) : "—"),
  );

  const alertSec = el("div", { className: "lh-sec" }, el("h3", { textContent: `Active Task Control (${alerts.length} alert${alerts.length === 1 ? "" : "s"})` }));
  if (!alerts.length) {
    alertSec.append(el("p", { className: "lh-msg", textContent: controls.length ? `All ${controls.length} active/review task(s) are nominal within turn and retry budgets.` : "No active or review tasks to evaluate." }));
  } else {
    const list = el("div", { className: "lh-alerts" }, ...alerts.map((a) => {
      const cls = a.signal === "circuit_break" ? "hot" : "warn";
      const openBtn = button(`#${a.task_id}`, () => { lhInspectorDialog?.close(); openCard(String(a.task_id)); }, `Open task #${a.task_id}`, "b-sec");
      return el("div", { className: `lh-alert-row ${cls}` },
        el("div", {},
          el("strong", { textContent: `${a.signal.replace(/_/g, " ")} · #${a.task_id}` }),
          el("div", { textContent: a.reason }),
          el("div", { className: "lh-msg", textContent: a.action })),
        openBtn);
    }));
    alertSec.append(list);
  }

  const gapSec = el("div", { className: "lh-sec" }, el("h3", { textContent: "Top Evidence Gaps (Research Priority)" }));
  const gaps = Array.isArray(ins?.top_evidence_gaps) ? ins.top_evidence_gaps : [];
  if (!gaps.length) {
    gapSec.append(el("p", { className: "lh-msg", textContent: "No settled telemetry episodes yet. Click Backfill completed tasks or finish tasks with Long Horizon on." }));
  } else {
    gapSec.append(el("table", { className: "lh-tbl" },
      el("thead", {}, el("tr", {},
        el("th", { textContent: "Bucket" }), el("th", { textContent: "Episodes" }),
        el("th", { textContent: "Unreviewed" }), el("th", { textContent: "Retries" }),
        el("th", { textContent: "Next Methodology Step" }))),
      el("tbody", {}, ...gaps.map((g) => el("tr", {},
        el("td", { textContent: g.bucket_key }), el("td", { textContent: String(g.episodes) }),
        el("td", { textContent: String(g.unreviewed) }), el("td", { textContent: String(g.retried) }),
        el("td", { textContent: g.next_step }))))));
  }

  const scoreSec = el("div", { className: "lh-sec" }, el("h3", { textContent: "Observed Model Scorecard (Passive Telemetry)" }));
  const rows = Array.isArray(ins?.model_scorecard) ? ins.model_scorecard.slice(0, 8) : [];
  if (!rows.length) {
    scoreSec.append(el("p", { className: "lh-msg", textContent: "Model scorecard fills automatically as tasks settle." }));
  } else {
    scoreSec.append(el("table", { className: "lh-tbl" },
      el("thead", {}, el("tr", {},
        el("th", { textContent: "Model / Effort" }), el("th", { textContent: "Tasks" }),
        el("th", { textContent: "Pass / Miss" }), el("th", { textContent: "Avg Turns" }),
        el("th", { textContent: "Avg Tokens" }))),
      el("tbody", {}, ...rows.map((r) => el("tr", {},
        el("td", { textContent: `${r.provider} · ${r.model} (${r.effort})` }),
        el("td", { textContent: String(r.episodes) }),
        el("td", { textContent: `${r.passes} / ${r.misses}` }),
        el("td", { textContent: (r.mean_turns_tenths / 10).toFixed(1) }),
        el("td", { textContent: r.mean_tokens != null ? r.mean_tokens.toLocaleString() : "—" }))))));
  }

  lhInspectorBody.replaceChildren(kpis, alertSec, gapSec, scoreSec);
}

function openHorizonInspector() {
  if (!horizonOn()) return;
  if (lhInspectorDialog && lhInspectorDialog.open) {
    send("longHorizonInsights", { allProjects: lhInspectorAllProjects });
    return;
  }
  lhInspectorBody = el("div");
  lhInspectorMsg = el("span", { className: "lh-msg", textContent: "Loading passive telemetry & algorithm insights…" });
  const toggleBtn = button(horizonAutoOn() ? "Pause Capture" : "Enable Capture", () => {
    send("longHorizonToggle", { on: !horizonAutoOn() });
  }, "Toggle passive data accumulation for this workspace.", "b-sec");
  const scopeBtn = button(lhInspectorAllProjects ? "Scope: All Workspaces" : "Scope: This Workspace", () => {
    lhInspectorAllProjects = !lhInspectorAllProjects;
    scopeBtn.textContent = lhInspectorAllProjects ? "Scope: All Workspaces" : "Scope: This Workspace";
    lhInspectorMsg.textContent = "Refreshing insights…";
    send("longHorizonInsights", { allProjects: lhInspectorAllProjects });
  }, "Switch between this workspace and all workspaces in ~/.longhorizen/telemetry.", "b-sec");
  const backfillBtn = button("Backfill Completed Tasks", () => {
    backfillBtn.disabled = true;
    lhInspectorMsg.textContent = "Backfilling settled tasks idempotently…";
    send("longHorizonBackfill", {});
  }, "Capture already-completed tasks on this board into passive telemetry without duplicates.", "b-sec");
  const refreshBtn = button("Refresh", () => {
    lhInspectorMsg.textContent = "Refreshing…";
    send("longHorizonInsights", { allProjects: lhInspectorAllProjects });
  }, "Reload passive telemetry and live control signals.", "b-sec");
  const copyReviewBtn = button("Copy Live Review Cmd", () => send("longHorizonResume", { live: true }),
    "Copy the LongHoriZen review command to run in the separate LongHoriZen repository.", "b-sec");

  const dialog = el("dialog", { className: "vs lh-inspector", ariaLabel: "Long Horizon Inspector" },
    el("div", { className: "lh-head" },
      el("h2", { textContent: "Long Horizon" }),
      el("span", { className: "lh-tag", textContent: state.horizon?.algo_policy || "horizon-control-v1" }),
      el("span", { className: "lh-tag", textContent: "Experimental · Zero-LLM Passive" }),
      el("span", { className: "sp" }),
      toggleBtn,
      iconButton("Close", "x", () => dialog.close())),
    lhInspectorBody,
    el("div", { className: "lh-foot" }, backfillBtn, scopeBtn, refreshBtn, copyReviewBtn, el("span", { className: "sp" }), lhInspectorMsg));
  dialog.dataset.backfill = "1";
  dialog._backfillBtn = backfillBtn;
  dialog._toggleBtn = toggleBtn;
  dialog.addEventListener("close", () => {
    lhInspectorDialog = null;
    lhInspectorBody = null;
    lhInspectorMsg = null;
    dialog.remove();
  }, { once: true });
  lhInspectorDialog = dialog;
  renderHorizonInspector();
  openDialog(dialog);
  send("longHorizonInsights", { allProjects: lhInspectorAllProjects });
}

function takeHorizonInsights(reply) {
  if (!reply || !lhInspectorDialog) return;
  if (!reply.ok) {
    if (lhInspectorMsg) lhInspectorMsg.textContent = reply.error || "Could not load insights.";
    return;
  }
  lhLastInsights = reply.data;
  if (lhInspectorMsg) lhInspectorMsg.textContent = `Updated · catalog #${reply.data?.status?.through ?? "—"}`;
  if (lhInspectorDialog._toggleBtn) lhInspectorDialog._toggleBtn.textContent = horizonAutoOn() ? "Pause Capture" : "Enable Capture";
  renderHorizonInspector();
}

function takeHorizonBackfill(reply) {
  if (!lhInspectorDialog) return;
  if (lhInspectorDialog._backfillBtn) lhInspectorDialog._backfillBtn.disabled = false;
  if (!reply || !reply.ok) {
    if (lhInspectorMsg) lhInspectorMsg.textContent = reply?.error || "Backfill failed.";
    return;
  }
  const r = reply.report || {};
  if (lhInspectorMsg) lhInspectorMsg.textContent = `Backfilled ${r.captured ?? 0} task(s), skipped ${r.skipped ?? 0} already recorded.`;
}

// Drawn with the board, in every mode: with the setting off nothing shows and an open dialog closes.
function paintHorizon() {
  const on = horizonOn() && state.mode === "board";
  const auto = on && horizonAutoOn();
  horizonPill.hidden = !on;
  horizonPill.classList.toggle("on", auto);
  lhPillDot.classList.toggle("on", auto);
  lhPillSwText.textContent = auto ? "On" : "Off";
  lhPillSw.setAttribute("aria-pressed", String(auto));
  const alerts = Number(state.horizon?.active_alerts) || 0;
  const eps = Number(state.horizon?.telemetry_this_board) || 0;
  if (alerts > 0) {
    lhPillBadge.hidden = false;
    lhPillBadge.classList.add("alert");
    lhPillBadge.textContent = `!${alerts}`;
  } else if (eps > 0) {
    lhPillBadge.hidden = false;
    lhPillBadge.classList.remove("alert");
    lhPillBadge.textContent = String(eps);
  } else {
    lhPillBadge.hidden = true;
  }
  if (lhInspectorDialog && lhInspectorDialog._toggleBtn) {
    lhInspectorDialog._toggleBtn.textContent = auto ? "Pause Capture" : "Enable Capture";
  }
  horizonComposer.hidden = !on;
  horizonComposer.disabled = !promptBox.value.trim();
  if (on) return;
  horizonRequest = undefined;
  horizonSaves.clear();
  for (const open of document.querySelectorAll("dialog.horizon-case[open], dialog.lh-inspector[open]")) open.close();
  if (!horizonOn()) clearHorizonAttachment();
}
