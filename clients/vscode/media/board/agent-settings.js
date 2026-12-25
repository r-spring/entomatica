// What each agent calls its own settings, for New task, Edit and the fix dialog: the permissions it
// has and the efforts it takes, in that agent's words. The command says them with the models
// (`entomatica models --json`, src/provider.rs `permissions`). An older command does not, and then
// the board's own words are offered, as before.
const ANY_PERMISSIONS = [["ask", "Ask before acting"], ["edits", "Accept edits"], ["auto", "Auto"], ["plan", "Plan only"], ["bypass", "Bypass permissions"]];
const agentRow = (provider) => (PROVIDER_NAMES[provider] && state.models && state.models[provider]) || null;
const effortName = (provider, effort) => agentRow(provider)?.effortNames?.[effort] || EFFORT_NAMES[effort] || effort.charAt(0).toUpperCase() + effort.slice(1);
// [word, name, false, what it does], as fillSelect takes them.
function permissionItems(provider) {
  const own = agentRow(provider)?.permissions;
  return own?.length ? own.map((p) => [p.value, p.label, false, p.about]) : ANY_PERMISSIONS;
}
const permissionName = (provider, word) => (permissionItems(provider).find(([w]) => w === word) || ANY_PERMISSIONS.find(([w]) => w === word) || [word, word])[1];
const permissionAbout = (provider, word) => (permissionItems(provider).find(([w]) => w === word) || [])[3] || "";

// Ultracode, a setting of Claude Code's. Whether a session of this agent's can run with it on this
// model, as the command says with the models (src/provider.rs, `takes_ultracode`). A model it has not
// listed may, so it is offered there. With an older command, which says nothing, it is not offered.
function takesUltracode(provider, model) {
  const row = agentRow(provider), known = row?.choices?.find((c) => c.value === model) || row?.choices?.find((c) => c.id === model);
  return row?.ultracode === true && (!known || known.ultracode === true);
}
const ULTRACODE_TIP = "Ultracode on: this task’s Claude sessions run dynamic workflows, many agents in parallel, which use far more of the account’s limits. Ultracode off: they run none by themselves, even where your Claude settings turn it on.";

// Choose a value a menu may not offer yet: a saved draft, a recipe or the last task sets the agent
// and its settings together, before the menus have been filled for that agent.
function setSelect(box, value, label = value) {
  if (value && ![...box.options].some((o) => o.value === value)) box.append(el("option", { value, textContent: label }));
  box.value = value || "";
}
// Fill a menu and keep what is chosen. A value the menu does not have stays, marked "as it is", so
// that saving changes nothing it was not asked to, unless `drop` says the person has just picked
// something that does not take it.
function refillSelect(box, items, { drop = false, keep = "", name = (v) => v } = {}) {
  const was = box.value, has = (v) => items.some(([x]) => x === v);
  const all = items.slice();
  for (const v of new Set([keep, drop ? "" : was])) if (v && !has(v)) all.push([v, `${name(v)} · as it is`]);
  const offer = JSON.stringify(all);
  if (box.dataset.offer !== offer) { box.dataset.offer = offer; fillSelect(box, all); }
  box.value = all.some(([v]) => v === was) ? was : "";
  return box.value !== was;
}

// A task kept from before with nothing chosen says so in Edit, and stays so until you choose.
const NOT_SET = "Not set · as it is";
// The permission menu of one form. With nothing chosen it is on the most permissive, unless the
// task being edited has none (`unset`). `sync` offers the agent's own, `agentPicked` is called when the
// person picks another agent, and `note` says so where the agent's panel does not take a permission.
function permissionMenu(providerOf, placeOf, box, { keep = "", keepFor = "", unset = false } = {}) {
  const tip = box.title;
  const note = el("p", { className: "muted cmp-limit-note", hidden: true, role: "status" });
  function sync(drop = false) {
    const provider = providerOf();
    const asItIs = unset && provider === keepFor;
    if (provider) refillSelect(box, [...(asItIs ? [["", NOT_SET]] : []), ...permissionItems(provider)], { drop, keep: provider === keepFor ? keep : "", name: (v) => permissionName("", v) });
    if (provider && !box.value && !asItIs) box.value = "bypass";
    const ignored = placeOf() === "panel" && agentRow(provider)?.panelPermission === false;
    note.hidden = !ignored;
    // Pointing at the menu says what the chosen permission does.
    box.title = permissionAbout(provider, box.value) || tip;
    if (ignored) setText(note, `${PROVIDER_NAMES[provider]}’s panel uses the mode you pick there. This applies in a terminal, and limits the tasks this one opens.`);
  }
  return { note, sync: () => sync(), agentPicked: () => sync(true) };
}

// Antigravity Orchestrator: pairs a Planner model + effort with an Executor model + effort.
const AGY_ORCH_EFFORT_TIP = "Orchestrator uses separate Planner and Executor settings below.";
const isAgyOrchestrator = (model) => !!model && /^gemini-pro-orchestrator(?:-[a-z0-9-]+)?$/i.test(String(model).trim());
const FALLBACK_AGY_ORCH = {
  planners: [
    { id: "gemini-4-neon", label: "Gemini Neon", efforts: ["low", "medium", "high", "xhigh"] },
    { id: "gemini-4-carbon", label: "Gemini Carbon", efforts: ["low", "medium", "high"] },
    { id: "claude-opus-5-5", label: "Claude Opus 5.5", efforts: ["low", "medium", "high"] },
  ],
  executors: [
    { id: "gemini-helium", label: "Gemini Helium", efforts: ["low", "medium", "high", "xhigh"] },
    { id: "gemini-4-hydrogen", label: "Gemini Hydrogen", efforts: ["low", "medium", "high", "xhigh"] },
    { id: "gemini-4-neon", label: "Gemini Neon", efforts: ["low", "medium", "high", "xhigh"] },
    { id: "claude-sonnet-5-5", label: "Claude Sonnet 5.5", efforts: ["low", "medium", "high"] },
  ],
  defaultPlannerFor: { "gemini-pro-orchestrator-neon": "gemini-4-neon", "gemini-pro-orchestrator": "gemini-4-carbon" },
  defaultExecutor: "gemini-helium",
};
function agyOrchData() {
  const from = agentRow("antigravity")?.orchestrator;
  if (from && (from.planners?.length || from.executors?.length)) return from;
  return FALLBACK_AGY_ORCH;
}
function agyOrchModelShort(id) {
  const m = agyOrchData(), entry = (m.planners || []).find((p) => p.id === id) || (m.executors || []).find((e) => e.id === id);
  return (entry?.label || id).replace(/^Gemini (?:\d+(?:\.\d+)? )?|^Claude /, "");
}
function agyOrchSummary(cfg) {
  if (!cfg || typeof cfg !== "object") return "";
  const fmtEff = (e) => (e ? effortName("antigravity", e) : "");
  return [
    (cfg.planner || cfg.plannerEffort) && `Planner: ${[cfg.planner ? agyOrchModelShort(cfg.planner) : "default", fmtEff(cfg.plannerEffort)].filter(Boolean).join(" ")}`,
    (cfg.executor || cfg.executorEffort) && `Executor: ${[cfg.executor ? agyOrchModelShort(cfg.executor) : "default", fmtEff(cfg.executorEffort)].filter(Boolean).join(" ")}`,
  ].filter(Boolean).join(" · ");
}
// Reusable Planner/Executor model + effort pickers for New task and Edit.
function agyOrchestratorMenu(providerOf, modelOf, initial = null, onChange = () => {}) {
  const plannerBox = choose("Orchestrator planner model", [], "Model that plans and reviews work for this Orchestrator session.");
  const plannerEffortBox = choose("Orchestrator planner effort", [], "Reasoning effort for the Orchestrator planner model.");
  const executorBox = choose("Orchestrator executor model", [], "Fast model that carries out implementation steps for this Orchestrator session.");
  const executorEffortBox = choose("Orchestrator executor effort", [], "Reasoning effort for the Orchestrator executor model.");
  const boxes = [plannerBox, plannerEffortBox, executorBox, executorEffortBox];
  const row = el("div", { className: "cmp-orch", hidden: true },
    field("Planner", plannerBox),
    field("Planner effort", plannerEffortBox),
    field("Executor", executorBox),
    field("Executor effort", executorEffortBox));
  let want = { planner: "", plannerEffort: "", executor: "", executorEffort: "" };
  const readInit = (cfg) => {
    const c = cfg && typeof cfg === "object" ? cfg : {};
    want = {
      planner: typeof c.planner === "string" ? c.planner.trim() : "",
      plannerEffort: typeof c.plannerEffort === "string" ? c.plannerEffort.trim().toLowerCase() : "",
      executor: typeof c.executor === "string" ? c.executor.trim() : "",
      executorEffort: typeof c.executorEffort === "string" ? c.executorEffort.trim().toLowerCase() : "",
    };
  };
  readInit(initial);
  let lastSig = "";
  function sync(drop = false) {
    const active = providerOf() === "antigravity" && isAgyOrchestrator(modelOf());
    row.hidden = !active;
    if (!active) { lastSig = ""; return; }
    const model = String(modelOf() || "").trim().toLowerCase();
    const orch = agyOrchData();
    const planners = orch.planners || [], executors = orch.executors || [];
    const defPlanner = planners.find((p) => p.id === (orch.defaultPlannerFor?.[model] || ""));
    const defExecutor = executors.find((e) => e.id === orch.defaultExecutor) || executors[0];
    const sig = JSON.stringify([model, orch, want]);
    if (sig === lastSig && !drop) return;
    lastSig = sig;
    const syncRole = (mBox, eBox, list, defItem, mKey, eKey, emptyMsg) => {
      const mItems = [["", defItem ? `Default (${defItem.label})` : "Default"], ...list.map((p) => [p.id, p.label])];
      setSelect(mBox, want[mKey]);
      refillSelect(mBox, mItems, { drop, name: (v) => agyOrchModelShort(v) });
      want[mKey] = mBox.value;
      const picked = list.find((p) => p.id === mBox.value) || defItem;
      const efforts = picked?.efforts?.length ? picked.efforts : [];
      eBox.disabled = !efforts.length;
      const eItems = efforts.length
        ? [["", `Default (${effortName("antigravity", efforts.includes("high") ? "high" : efforts[0])})`], ...efforts.map((e) => [e, effortName("antigravity", e)])]
        : [["", emptyMsg]];
      setSelect(eBox, want[eKey]);
      refillSelect(eBox, eItems, { drop: true, name: (e) => effortName("antigravity", e) });
      want[eKey] = eBox.disabled ? "" : eBox.value;
    };
    syncRole(plannerBox, plannerEffortBox, planners, defPlanner, "planner", "plannerEffort", "Pick a Planner first");
    syncRole(executorBox, executorEffortBox, executors, defExecutor, "executor", "executorEffort", "Not adjustable");
  }
  plannerBox.addEventListener("change", () => { want.planner = plannerBox.value; sync(true); onChange(); });
  plannerEffortBox.addEventListener("change", () => { want.plannerEffort = plannerEffortBox.value; onChange(); });
  executorBox.addEventListener("change", () => { want.executor = executorBox.value; sync(true); onChange(); });
  executorEffortBox.addEventListener("change", () => { want.executorEffort = executorEffortBox.value; onChange(); });
  function value() {
    if (providerOf() !== "antigravity" || !isAgyOrchestrator(modelOf())) return undefined;
    const out = {};
    if (plannerBox.value) out.planner = plannerBox.value;
    if (!plannerEffortBox.disabled && plannerEffortBox.value) out.plannerEffort = plannerEffortBox.value;
    if (executorBox.value) out.executor = executorBox.value;
    if (!executorEffortBox.disabled && executorEffortBox.value) out.executorEffort = executorEffortBox.value;
    return Object.keys(out).length ? out : undefined;
  }
  function set(cfg) { readInit(cfg); lastSig = ""; sync(true); }
  return { el: row, boxes, sync: () => sync(), value, set };
}
