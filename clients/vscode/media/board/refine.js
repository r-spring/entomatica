// Refine draft on New task (0.12.0+): runs `entomatica refine` in a visible terminal; never auto-applies.
// Adapted from r-spring/entomatical (development/entomatica at 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee,
// GNU GPL version 3 by its LICENSE file): media/board/helpers.js (requestRefinement, refinementSection).
// Changed: runs in a terminal; split-button picker uses createAgentFields; rpcGate tracks in-flight rounds.
const REFINE_SINCE = "0.12.0", REFINERS = AGENT_PROVIDERS.filter(([p]) => p === "claude" || p === "codex");
const REFINE_OWN = {
  claude: { model: "Fable", effort: "Max", label: "Fable", tip: "Claude’s most capable model. Its allowance is scarce.", is: (c) => /fable/i.test(c.id || c.value) },
  codex: { model: "newest Astra", effort: "highest effort", label: "Newest Astra", tip: "The newest Astra model Codex listed", is: (c) => !c.hidden && /astra/i.test(c.id || c.value) },
};
let refinement = savedDrafts.refine && typeof savedDrafts.refine.id === "string" ? savedDrafts.refine : null;
let refineWith = null, refineFields = null, refineWithSig = "", refineFilling = false;
const refineGate = rpcGate((type, { requestId, ...rest }) => send(type, { id: requestId, ...rest }));

const refineButton = button("Refine draft", () => askRefine(), "", "b-sec", "sparkle");
const refineArrow = Object.assign(button("", () => openRefineWith(refineWith.hidden), "Choose the agent, model, effort and account Refine draft asks. The board remembers your choice.", "b-sec", "down"), { className: "b b-sec split-arrow" });
attrs(refineArrow, { "aria-label": "Choose who refines the draft", "aria-expanded": "false", "aria-controls": "refine-with" });

refineFields = createAgentFields({
  providers: REFINERS, include: { permission: false, place: false }, datalistId: "refine-models", autoWire: false,
  shown: () => !!refineWith && !refineWith.hidden, ownDefault: () => REFINE_OWN[refineFields?.providerOf?.() || "claude"],
  providerTip: "Which agent and signed-in account refine the draft. That account’s allowance is used.", modelTip: "Type a model name, or leave blank for its most capable one.",
  effortTip: "How hard the model thinks about the draft. Higher effort takes longer and uses more of the allowance.",
});
const { provider: refineProvider, model: refineModel, modelList: refineModelList, modelPick: refinePick, effort: refineEffort, menu: refineMenu } = refineFields;
refinePick.title = "Which model refines the draft.";
refineWith = el("div", { id: "refine-with", cls: "refine-with", role: "group", ariaLabel: "Who refines the draft", hidden: true }, el("div", { cls: "cmp-grid" }, refineFields.fields), refineFields.modelLine);
const refineWho = el("span", { cls: "muted" }), refineOut = el("div", { cls: "refine-out", hidden: true });
const refineBox = el("section", { cls: "refine", ariaLabel: "Refine draft", hidden: true }, el("div", { cls: "row" }, el("span", { cls: "split" }, refineButton, refineArrow), refineWho, refineWith), refineOut);

function refineChoice() {
  const kept = boardPref("refine-with", null), ok = (v, re) => (typeof v === "string" && re.test(v) ? v : "");
  if (!kept || !REFINERS.some(([p]) => p === kept.provider)) return { provider: "claude", account: "", model: "", effort: "" };
  return { provider: kept.provider, account: (state.accounts || []).some((a) => a.provider === kept.provider && a.name === kept.account) ? kept.account : "", model: ok(kept.model, /^(?!-)\S{1,200}$/), effort: ok(kept.effort, /^[a-z0-9_-]{1,20}$/i) };
}
let lastRefineProvider = "claude";
function paintRefineWith() {
  const c = refineChoice(), own = REFINE_OWN[c.provider], names = (state.accounts || []).filter((a) => REFINERS.some(([p]) => p === a.provider)).map((a) => `${a.provider}:${a.name}`);
  const sig = JSON.stringify([c, names, modelsRev, usageOn() ? [state.usage, state.limits, state.look?.meters, Math.floor(Date.now() / 60_000)] : null]);
  if (sig === refineWithSig) return;
  refineWithSig = sig; refineFilling = true;
  refineFields.fillAccounts(true); refineFields.setChoice(c.provider, c.account); lastRefineProvider = c.provider;
  if (document.activeElement !== refineModel) refineModel.value = c.model;
  refineModel.placeholder = own.label; replaceKids(refineModelList, MODEL_HINTS[c.provider].map((value) => el("option", { value })));
  setSelect(refineEffort, c.effort); refineMenu.sync(); refineFields.fillAccounts(false);
  refineFilling = false;
  const who = [PROVIDER_NAMES[c.provider], c.model ? modelName(c) : own.model, c.effort ? effortName(c.provider, c.effort) : own.effort, choiceLabel(c.account)].join(" · ");
  setText(refineWho, who);
  refineButton.title = `Ask ${who} to make this draft clearer. Each refinement uses that account’s allowance. It runs in a terminal you can watch, may ask up to three questions or say the draft is already clear, and changes nothing until you apply it.`;
}
function keepRefineWith() {
  if (refineFilling) return;
  const { provider, account } = parseSignInValue(refineProvider.value);
  const next = { provider, account, model: refineModel.value.trim(), effort: refineEffort.value };
  if (JSON.stringify(next) !== JSON.stringify(refineChoice())) saveBoardPref("refine-with", next);
  refineWithSig = ""; paintRefineWith();
}
refineProvider.addEventListener("change", () => {
  const p = refineFields.providerOf();
  if (p !== lastRefineProvider) { lastRefineProvider = p; refineModel.value = refineEffort.value = ""; }
  keepRefineWith();
});
for (const box of [refinePick, refineModel, refineEffort]) box.addEventListener("change", keepRefineWith);
const onRefinePointerDown = (e) => { if (!refineWith.hidden && !refineWith.contains(e.target) && !refineArrow.contains(e.target)) openRefineWith(false); };
const onRefineKeyDown = (e) => { if (e.key === "Escape" && !refineWith.hidden) { e.preventDefault(); e.stopPropagation(); openRefineWith(false); refineArrow.focus(); } };
const openRefineWith = (open) => {
  refineWith.hidden = !open; setAttr(refineArrow, "aria-expanded", String(open));
  if (open) { document.addEventListener("pointerdown", onRefinePointerDown, true); document.addEventListener("keydown", onRefineKeyDown, true); }
  else { document.removeEventListener("pointerdown", onRefinePointerDown, true); document.removeEventListener("keydown", onRefineKeyDown, true); }
  refineMenu.sync();
};
promptNote.closest(".cmp-box").after(refineBox);

const saveRefinement = () => vscode.setState({ ...(vscode.getState?.() || {}), refine: refinement });
const setRefinement = (next) => { refinement = next; saveRefinement(); paintRefine(); };
const syncRefine = () => { const shown = commandAtLeast(REFINE_SINCE); if (refineBox.hidden === shown) refineBox.hidden = !shown; if (shown) paintRefineWith(); };
const dropRefinement = () => { refineGate.reset(); if (refinement) setRefinement(null); };
const refineBusy = () => {
  if (refineGate.busy && Date.now() - refineGate.action.at >= 30_000) {
    refineGate.reset();
    if (!refinement?.pending) setRefinement({ id: "", note: "Timed out waiting for the refinement terminal. You can try again." });
  }
  return !!refinement?.pending || refineGate.busy;
};

function askRefine() {
  if (refineBusy()) return;
  openRefineWith(false); const draft = promptBox.value;
  if (!draft.trim()) { setRefinement({ id: "", note: "Write a draft first." }); promptBox.focus(); return; }
  if (refinement?.note) setRefinement(null);
  refineGate.start({ draft, previous: null, at: Date.now() }, "refine", { draft, pick: refineChoice() });
}
function answerRefine() {
  const r = refinement;
  if (!r || r.kind !== "questions" || refineBusy()) return;
  if (promptBox.value !== r.draft) return setRefinement({ ...r, notice: "Your draft changed after these questions were asked. Refine the current draft before using these answers." });
  const answers = r.questions.map((q, i) => ({ question: q.question, answer: String(r.answers?.[i] ?? q.suggested ?? "").trim() }));
  refineGate.start({ draft: r.draft, previous: { ...r, notice: "" }, at: Date.now() }, "refine", { draft: r.draft, answers, pick: r.pick || undefined });
}
function takeRefine(m) {
  const r = refinement, asked = m.id ? refineGate.match({ requestId: m.id })?.action : null, open = r?.pending && r.id === m.id ? r : null;
  if (m.type === "refining") { if (asked) setRefinement({ id: m.id, pending: true, draft: asked.draft, words: typeof m.words === "string" ? m.words : "", previous: asked.previous }); return; }
  if (!asked && !open) return;
  const { draft, previous } = open || asked;
  if (m.type === "refined") {
    const questions = Array.isArray(m.questions) ? m.questions.filter((q) => typeof q?.question === "string").slice(0, 3) : [];
    return setRefinement({ id: m.id, kind: m.kind, revision: typeof m.revision === "string" ? m.revision.replace(/\r\n?/g, "\n") : "", questions, answers: questions.map((q) => (typeof q.suggested === "string" ? q.suggested : "")),
      assumptions: Array.isArray(m.assumptions) ? m.assumptions.filter((a) => typeof a === "string") : [], mode: m.mode === "handoff" ? "handoff" : "draft", pick: m.pick && typeof m.pick === "object" ? m.pick : null, draft, applied: false, notice: "" });
  }
  const why = typeof m.why === "string" ? m.why : "";
  setRefinement(previous ? { ...previous, notice: `It did not give a proposal${open ? ": its terminal says why" : ""}. Your answers are kept.${why ? " " + why : ""}` } : { id: m.id, failed: true, terminal: !!open, why });
}
function swapRefine(apply) {
  const r = refinement;
  if (!r || (apply ? (r.kind !== "revision" || r.applied) : !r.applied)) return;
  if (promptBox.value !== (apply ? r.draft : r.revision)) return setRefinement({ ...r, notice: apply ? "Your draft changed after it was sent. Refine it again, so that your edits are not overwritten." : "Your draft changed after Apply, so Restore would overwrite your edits. Your draft as it was is below to copy from." });
  setRefinement({ ...r, applied: apply, notice: "" }); promptBox.value = apply ? r.revision : r.draft; settlePrompt(); rememberDraft();
}
function paintRefine() {
  const r = refinement; refineButton.disabled = !!r?.pending; refineOut.hidden = !r;
  if (!r) return refineOut.replaceChildren();
  const say = (text, role = "status") => el("p", { role, text }), muted = (text) => el("p", { cls: "muted", text }), close = (l = "Close", tip = "") => button(l, () => setRefinement(null), tip, "b-sec");
  replaceKids(refineOut, r.note ? [say(r.note)]
    : r.pending ? [say(`Refining in a terminal: ${r.words || "the command’s default"}.`), muted("When it has ended, press Enter in its terminal, and what came back shows here. Your draft stays as it is."), close("Stop waiting", "Forget this round here. Its terminal goes on until it ends, or until you press Ctrl+C there.")]
    : r.failed ? [say(r.terminal ? "It did not give a proposal. Its terminal says why." : "It did not give a proposal.", "alert"), r.why && muted(r.why), close()]
    : [r.notice && say(r.notice, "alert"), r.mode === "handoff" && muted("Handoff mode: the handoff was turned into a task prompt for a new session. Apply replaces the handoff in the box."),
      r.kind === "unchanged" && [say("Your draft is already clear. Nothing was changed."), close()],
      r.kind === "revision" && [say(r.applied ? "Applied. Restore puts your draft back as it was." : "Proposed draft"),
        el("div", { cls: "row" }, r.applied ? [button("Restore", () => swapRefine(false), "Put your draft back as it was before Apply", "b-sec"), close("Keep", "Keep the applied draft and close this")]
          : [button("Apply", () => swapRefine(true), "Put the proposal in the prompt box. Your draft as it is now is kept for Restore.", "b-pri"), close("Keep", "Drop the proposal and keep your draft as it is")]),
        el("textarea", { readOnly: true, rows: 8, value: r.revision, ariaLabel: "Proposed draft" }),
        r.assumptions.length && [muted("It assumed:"), el("ul", {}, r.assumptions.map((a) => el("li", { text: a })))],
        r.applied && el("details", {}, el("summary", { text: "Your draft as it was" }), el("textarea", { readOnly: true, rows: 6, value: r.draft, ariaLabel: "Your draft as it was" }))],
      r.kind === "questions" && [say("It asks before it proposes:"),
        ...r.questions.map((q, i) => {
          const box = el("textarea", { rows: 2, value: r.answers?.[i] ?? "", ariaLabel: q.question, on: { input: () => { r.answers[i] = box.value; saveRefinement(); } } });
          const sug = typeof q.suggested === "string" && q.suggested.trim() && button("Use suggested", () => { box.value = q.suggested; r.answers[i] = q.suggested; saveRefinement(); box.focus(); }, `Answer with its suggestion: ${q.suggested}`, "b-ghost");
          return el("div", { cls: "refine-q" }, el("strong", { text: q.question }), q.reason && el("span", { cls: "muted", text: q.reason }), box, sug);
        }),
        muted("Each box starts with its suggested answer. Type over it to answer otherwise; an empty box is sent as unanswered."),
        el("div", { cls: "row" }, button("Refine with these answers", answerRefine, "Send the answers as shown, to whoever was asked, in a new terminal", "b-pri"), close("Skip", "Drop the questions and keep your draft as it is"))]]);
}
paintRefine();
