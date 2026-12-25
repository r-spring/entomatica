// Refine draft, on the New task form, with a 0.12.0 command: the draft in the prompt box goes to a
// model through `entomatica refine`, which the editor runs in a terminal the person watches. What
// comes back shows here, for this view only: a proposal to Apply or Keep (and, once applied, to
// Restore), a note that the draft is already clear, or up to three questions with a suggested
// answer each, for a second round. Nothing is applied by itself. A proposal, the draft as it was
// and unanswered questions are kept with this view's state, so a redraw, a change of layout or a
// reload keeps them. Loaded after card.js, whose prompt box it reads and writes.
//
// Adapted from the original app's Refine draft (media/board/helpers.js:
// requestRefinement, refinementSection and their words, and helpers.css; docs/parity/FEATURES.md
// F19, F20, F59 and F107; Robert's own Entomatical board, r-spring/entomatical development/entomatica
// at 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee, GNU GPL version 3 by its LICENSE file). Changed: it
// runs in a terminal by the command, so the form says where and waits for it to end; the arrow on the
// button picks who is asked; a suggested answer has a button that puts it back; there
// is no Show changes, Show progress or Cancel (Ctrl+C in its terminal ends it); the words are
// shorter.
const REFINE_SINCE = "0.12.0";
const refineTaken = (r) => (r && typeof r === "object" && typeof r.id === "string" ? r : null);
let refinement = refineTaken(savedDrafts.refine), refineAsked = null;
const refineButton = button("Refine draft", () => askRefine(), "", "b-sec", "sparkle");
const refineArrow = button("", () => openRefineWith(refineWith.hidden),
  "Choose the agent, model, effort and account Refine draft asks. The board remembers your choice.", "b-sec", "down");
refineArrow.classList.add("split-arrow");
attrs(refineArrow, { "aria-label": "Choose who refines the draft", "aria-expanded": "false", "aria-controls": "refine-with" });

// Who is asked. The arrow opens these choices under the button, and the button asks whoever they
// name, which is said beside it. Kept for the board as ui.refine-with. An empty model or effort is
// the command's own default for a refinement (src/refine.rs), not the provider's.
const REFINERS = AGENT_PROVIDERS.filter(([p]) => p === "claude" || p === "codex");
const REFINE_OWN = {
  claude: { model: "Fable", effort: "Max", label: "Fable", tip: "Claude’s most capable model. Its allowance is scarce.", is: (c) => /fable/i.test(c.id || c.value) },
  codex: { model: "newest Astra", effort: "highest effort", label: "Newest Astra", tip: "The newest Astra model Codex listed", is: (c) => !c.hidden && /astra/i.test(c.id || c.value) },
};
const refineProvider = choose("Agent", REFINERS, "Which agent refines the draft.");
const refineModel = el("input", { type: "text", className: "cmp-model", ariaLabel: "Model", title: "Type a model name, or leave blank for its most capable one.", attr: { list: "refine-models" } });
const refineModelList = el("datalist", { id: "refine-models" });
const refineEffort = choose("Effort", Object.entries(EFFORT_NAMES), "How hard the model thinks about the draft. Higher effort takes longer and uses more of the allowance.");
const refineAccount = choose("Account", [["", "This computer’s sign-in"]], "Which signed-in account refines the draft. Its allowance is used.");
const [refineRoom, refineLimit] = signInHintEls();
const refineMenu = modelMenu(() => refineProvider.value, refineModel, refineEffort, "", { shown: () => !refineWith.hidden, ownDefault: () => REFINE_OWN[refineProvider.value] });
refineMenu.pick.title = "Which model refines the draft.";
const refineWith = el("div", { id: "refine-with", className: "refine-with", role: "group", ariaLabel: "Who refines the draft", hidden: true },
  el("div", { className: "cmp-grid" }, field("Agent", refineProvider), field("Model", refineMenu.pick, refineModel, refineModelList), field("Effort", refineEffort),
    field("Account", refineAccount, refineRoom, refineLimit)), refineMenu.line);
const refineWho = el("span", { className: "muted" });
const refineOut = el("div", { className: "refine-out", hidden: true });
const refineBox = el("section", { className: "refine", ariaLabel: "Refine draft", hidden: true },
  el("div", { className: "row" }, el("span", { className: "split" }, refineButton, refineArrow), refineWho, refineWith), refineOut);

// The choice kept for the board, made safe to use. A sign-in that has gone gives way to the default.
function refineChoice() {
  const kept = boardPref("refine-with", null), text = (v, test) => (typeof v === "string" && test.test(v) ? v : "");
  if (!kept || !REFINERS.some(([p]) => p === kept.provider)) return { provider: "claude", account: "", model: "", effort: "" };
  return { provider: kept.provider, account: (state.accounts || []).some((a) => a.provider === kept.provider && a.name === kept.account) ? kept.account : "",
    model: text(kept.model, /^(?!-)\S{1,200}$/), effort: text(kept.effort, /^[a-z0-9_-]{1,20}$/i) };
}
let refineWithSig = "", refineFilling = false;
function paintRefineWith() {
  const c = refineChoice(), own = REFINE_OWN[c.provider];
  const names = (state.accounts || []).filter((a) => a.provider === c.provider).map((a) => a.name);
  const sig = JSON.stringify([c, names, modelsRev, usageOn() ? [state.usage, state.limits, state.look?.meters, Math.floor(Date.now() / 60_000)] : null]);
  if (sig === refineWithSig) return;
  refineWithSig = sig;
  // Filling the boxes changes nothing that is kept.
  refineFilling = true;
  refineProvider.value = c.provider;
  if (document.activeElement !== refineModel) refineModel.value = c.model;
  refineModel.placeholder = own.label;
  refineModelList.replaceChildren(...MODEL_HINTS[c.provider].map((value) => el("option", { value })));
  setSelect(refineEffort, c.effort);
  refineMenu.sync();
  fillSelect(refineAccount, usageOn() ? signInChoices(c.provider) : [["", "This computer’s sign-in"], ...names.map((n) => [n, n])]);
  refineAccount.value = c.account;
  paintSignInHints(c.provider, c.account, refineRoom, refineLimit);
  refineFilling = false;
  const who = [PROVIDER_NAMES[c.provider], c.model ? modelName(c) : own.model, c.effort ? effortName(c.provider, c.effort) : own.effort, choiceLabel(c.account)].join(" · ");
  setText(refineWho, who);
  refineButton.title = `Ask ${who} to make this draft clearer. Each refinement uses that account’s allowance. It runs in a terminal you can watch, may ask up to three questions or say the draft is already clear, and changes nothing until you apply it.`;
}
function keepRefineWith() {
  if (refineFilling) return;
  const next = { provider: refineProvider.value, account: refineAccount.value, model: refineModel.value.trim(), effort: refineEffort.value };
  if (JSON.stringify(next) !== JSON.stringify(refineChoice())) saveBoardPref("refine-with", next);
  // Drawn again even when nothing kept changed, so that a name that cannot be used does not stay.
  refineWithSig = "";
  paintRefineWith();
}
// A model, an effort and a sign-in are one agent's own.
refineProvider.addEventListener("change", () => { refineModel.value = refineEffort.value = refineAccount.value = ""; keepRefineWith(); });
for (const box of [refineMenu.pick, refineModel, refineEffort, refineAccount]) box.addEventListener("change", keepRefineWith);
function openRefineWith(open) {
  refineWith.hidden = !open;
  setAttr(refineArrow, "aria-expanded", String(open));
  // Open, it has the agent's models listed when they are missing or a day old, as New task does.
  refineMenu.sync();
}
document.addEventListener("pointerdown", (e) => { if (!refineWith.hidden && !refineWith.contains(e.target) && !refineArrow.contains(e.target)) openRefineWith(false); }, true);
// Escape closes the choices, not the form behind them.
document.addEventListener("keydown", (e) => { if (e.key === "Escape" && !refineWith.hidden) { e.preventDefault(); e.stopPropagation(); openRefineWith(false); refineArrow.focus(); } }, true);
// Under the prompt's frame, outside it: the frame's own rules are for its small tools.
promptNote.closest(".cmp-box").after(refineBox);

const newRefineId = () => `${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 10)}`;
function saveRefinement() { vscode.setState({ ...(vscode.getState?.() || {}), refine: refinement }); }
function setRefinement(next) { refinement = next; saveRefinement(); paintRefine(); }
// Shown with a command that has `refine`, on the New task form.
function syncRefine() {
  const shown = commandAtLeast(REFINE_SINCE);
  if (refineBox.hidden === shown) refineBox.hidden = !shown;
  if (shown) paintRefineWith();
}
// Gone with the task it was for.
function dropRefinement() { refineAsked = null; if (refinement) setRefinement(null); }

// Pressed again before the editor has said the first round began: one round, not two, whose answers
// would be taken for each other's. A press the editor never answers is let go after a few seconds.
const refineBusy = () => !!refinement?.pending || (!!refineAsked && Date.now() - refineAsked.at < 10_000);
function askRefine() {
  if (refineBusy()) return;
  openRefineWith(false);
  const draft = promptBox.value;
  if (!draft.trim()) { setRefinement({ id: "", note: "Write a draft first." }); promptBox.focus(); return; }
  if (refinement?.note) setRefinement(null);
  refineAsked = { id: newRefineId(), draft, previous: null, at: Date.now() };
  send("refine", { id: refineAsked.id, draft, pick: refineChoice() });
}
// A second round, on the draft the questions were asked about, with the same model.
function answerRefine() {
  const r = refinement;
  if (!r || r.kind !== "questions" || refineBusy()) return;
  if (promptBox.value !== r.draft) {
    setRefinement({ ...r, notice: "Your draft changed after these questions were asked. Refine the current draft before using these answers." });
    return;
  }
  const answers = r.questions.map((q, i) => ({ question: q.question, answer: String(r.answers?.[i] ?? q.suggested ?? "").trim() }));
  refineAsked = { id: newRefineId(), draft: r.draft, previous: { ...r, notice: "" }, at: Date.now() };
  send("refine", { id: refineAsked.id, draft: r.draft, answers, pick: r.pick || undefined });
}

// What the editor said of a round this view asked for. Anything else is another view's.
function takeRefine(m) {
  const r = refinement, asked = refineAsked && refineAsked.id === m.id ? refineAsked : null, open = r && r.pending && r.id === m.id ? r : null;
  if (m.type === "refining") {
    if (!asked) return;
    refineAsked = null;
    setRefinement({ id: m.id, pending: true, draft: asked.draft, words: typeof m.words === "string" ? m.words : "", previous: asked.previous });
    return;
  }
  if (!asked && !open) return;
  refineAsked = null;
  const draft = (open || asked).draft, previous = (open || asked).previous;
  if (m.type === "refined") {
    const questions = Array.isArray(m.questions) ? m.questions.filter((q) => q && typeof q.question === "string").slice(0, 3) : [];
    setRefinement({ id: m.id, kind: m.kind, revision: typeof m.revision === "string" ? m.revision : "", questions,
      answers: questions.map((q) => (typeof q.suggested === "string" ? q.suggested : "")), assumptions: Array.isArray(m.assumptions) ? m.assumptions.filter((a) => typeof a === "string") : [],
      mode: m.mode === "handoff" ? "handoff" : "draft", pick: m.pick && typeof m.pick === "object" ? m.pick : null, draft, applied: false, notice: "" });
    return;
  }
  const why = typeof m.why === "string" ? m.why : "";
  // A second round that gave nothing gives the questions and the answers back.
  if (previous) setRefinement({ ...previous, notice: `It did not give a proposal${open ? ": its terminal says why" : ""}. Your answers are kept.${why ? " " + why : ""}` });
  else setRefinement({ id: m.id, failed: true, terminal: !!open, why });
}

function setPromptText(text) {
  promptBox.value = text;
  settlePrompt(); rememberDraft();
}
function applyRefine() {
  const r = refinement;
  if (!r || r.kind !== "revision" || r.applied) return;
  if (promptBox.value !== r.draft) { setRefinement({ ...r, notice: "Your draft changed after it was sent. Refine it again, so that your edits are not overwritten." }); return; }
  setRefinement({ ...r, applied: true, notice: "" });
  setPromptText(r.revision);
}
function restoreRefine() {
  const r = refinement;
  if (!r || !r.applied) return;
  if (promptBox.value !== r.revision) { setRefinement({ ...r, notice: "Your draft changed after Apply, so Restore would overwrite your edits. Your draft as it was is below to copy from." }); return; }
  setRefinement({ ...r, applied: false, notice: "" });
  setPromptText(r.draft);
}

function paintRefine() {
  const r = refinement;
  refineButton.disabled = !!r?.pending;
  refineOut.hidden = !r;
  if (!r) { refineOut.replaceChildren(); return; }
  const say = (text, role = "status") => el("p", { role, textContent: text });
  const muted = (text) => el("p", { className: "muted", textContent: text });
  const close = (label = "Close", tip = "") => button(label, () => setRefinement(null), tip, "b-sec");
  const parts = [];
  if (r.note) parts.push(say(r.note));
  else if (r.pending) {
    parts.push(say(`Refining in a terminal: ${r.words || "the command’s default"}.`),
      muted("When it has ended, press Enter in its terminal, and what came back shows here. Your draft stays as it is."),
      close("Stop waiting", "Forget this round here. Its terminal goes on until it ends, or until you press Ctrl+C there."));
  } else if (r.failed) {
    parts.push(say(r.terminal ? "It did not give a proposal. Its terminal says why." : "It did not give a proposal.", "alert"), ...(r.why ? [muted(r.why)] : []), close());
  } else {
    if (r.notice) parts.push(say(r.notice, "alert"));
    if (r.mode === "handoff") parts.push(muted("Handoff mode: the handoff was turned into a task prompt for a new session. Apply replaces the handoff in the box."));
    if (r.kind === "unchanged") parts.push(say("Your draft is already clear. Nothing was changed."), close());
    if (r.kind === "revision") {
      parts.push(say(r.applied ? "Applied. Restore puts your draft back as it was." : "Proposed draft"),
        el("div", { className: "row" }, ...(r.applied
          ? [button("Restore", restoreRefine, "Put your draft back as it was before Apply", "b-sec"), close("Keep", "Keep the applied draft and close this")]
          : [button("Apply", applyRefine, "Put the proposal in the prompt box. Your draft as it is now is kept for Restore.", "b-pri"), close("Keep", "Drop the proposal and keep your draft as it is")])),
        el("textarea", { readOnly: true, rows: 8, value: r.revision, ariaLabel: "Proposed draft" }));
      if (r.assumptions.length) parts.push(muted("It assumed:"), el("ul", {}, ...r.assumptions.map((a) => el("li", { textContent: a }))));
      if (r.applied) parts.push(el("details", {}, el("summary", { textContent: "Your draft as it was" }), el("textarea", { readOnly: true, rows: 6, value: r.draft, ariaLabel: "Your draft as it was" })));
    }
    if (r.kind === "questions") {
      parts.push(say("It asks before it proposes:"));
      r.questions.forEach((q, i) => {
        const box = el("textarea", { rows: 2, value: r.answers?.[i] ?? "", ariaLabel: q.question });
        box.addEventListener("input", () => { r.answers[i] = box.value; saveRefinement(); });
        const suggested = typeof q.suggested === "string" && q.suggested.trim() ? button("Use suggested", () => { box.value = q.suggested; r.answers[i] = q.suggested; saveRefinement(); box.focus(); },
          `Answer with its suggestion: ${q.suggested}`, "b-ghost") : null;
        parts.push(el("div", { className: "refine-q" }, el("strong", { textContent: q.question }), q.reason ? el("span", { className: "muted", textContent: q.reason }) : null, box, suggested));
      });
      parts.push(muted("Each box starts with its suggested answer. Type over it to answer otherwise; an empty box is sent as unanswered."),
        el("div", { className: "row" }, button("Refine with these answers", answerRefine, "Send the answers as shown, to whoever was asked, in a new terminal", "b-pri"),
          close("Skip", "Drop the questions and keep your draft as it is")));
    }
  }
  refineOut.replaceChildren(...parts.filter(Boolean));
}
paintRefine();
