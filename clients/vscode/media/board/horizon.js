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
// In the New task form's header, and in the strip beside New task, as the original places them.
const horizonComposer = button("Long Horizon", requestHorizonCase, "", "b-sec");
horizonComposer.hidden = true;
horizonComposer.classList.add("horizon-btn");
composerBox.querySelector(".cmp-h h3").after(horizonComposer);
const horizonButton = button("Long Horizon", requestHorizonCase, "", "b-sec");
horizonButton.hidden = true;
horizonButton.classList.add("horizon-btn");
taskPill.after(horizonButton);
promptBox.addEventListener("input", () => { horizonComposer.disabled = !promptBox.value.trim(); });
// Drawn with the board, in every mode: with the setting off nothing shows and an open dialog closes.
function paintHorizon() {
  const on = horizonOn() && state.mode === "board";
  horizonButton.hidden = !on;
  horizonComposer.hidden = !on;
  horizonComposer.disabled = !promptBox.value.trim();
  if (on) return;
  horizonRequest = undefined;
  horizonSaves.clear();
  for (const open of document.querySelectorAll("dialog.horizon-case[open]")) open.close();
  if (!horizonOn()) clearHorizonAttachment();
}
