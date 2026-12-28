// Per-agent permission & effort names from `entomatica models --json`, with fallbacks for older CLIs.
const ANY_PERMISSIONS = [["ask", "Ask before acting"], ["edits", "Accept edits"], ["auto", "Auto"], ["plan", "Plan only"], ["bypass", "Bypass permissions"]];
const NOT_SET = "Not set · as it is";
const agentRow = (p) => (PROVIDER_NAMES[p] && state.models?.[p]) || null;
const effortName = (p, e) => agentRow(p)?.effortNames?.[e] || EFFORT_NAMES[e] || e.charAt(0).toUpperCase() + e.slice(1);
const permissionItems = (p) => { const own = agentRow(p)?.permissions; return own?.length ? own.map((x) => [x.value, x.label, false, x.about]) : ANY_PERMISSIONS; };
const permissionName = (p, w) => (permissionItems(p).find(([x]) => x === w) || ANY_PERMISSIONS.find(([x]) => x === w) || [w, w])[1];
const permissionAbout = (p, w) => (permissionItems(p).find(([x]) => x === w) || [])[3] || "";

// Claude's Ultracode: offered for agents/models reporting ultracode === true (or unlisted models).
function takesUltracode(provider, model) {
  const row = agentRow(provider), known = row?.choices?.find((c) => c.value === model) || row?.choices?.find((c) => c.id === model);
  return row?.ultracode === true && (!known || known.ultracode === true);
}
const ULTRACODE_TIP = "Ultracode on: this task’s Claude sessions run dynamic workflows, many agents in parallel, which use far more of the account’s limits. Ultracode off: they run none by themselves, even where your Claude settings turn it on.";
function setSelect(box, value, label = value) {
  // What was added here is not what refillSelect last offered, so its next fill draws the list again.
  if (value && ![...box.options].some((o) => o.value === value)) { delete box.dataset.offer; box.append(el("option", { value, textContent: label })); }
  box.value = value || "";
}
function refillSelect(box, items, { drop = false, keep = "", name = (v) => v } = {}) {
  const was = box.value, all = items.slice();
  for (const v of new Set([keep, drop ? "" : was])) if (v && !items.some(([x]) => x === v)) all.push([v, `${name(v)} · as it is`]);
  const offer = JSON.stringify(all);
  if (box.dataset.offer !== offer) { box.dataset.offer = offer; fillSelect(box, all); }
  box.value = all.some(([v]) => v === was) ? was : "";
  return box.value !== was;
}
function permissionMenu(providerOf, placeOf, box, { keep = "", keepFor = "", unset = false } = {}) {
  const tip = box.title, note = el("p", { cls: "muted cmp-limit-note", hidden: true, role: "status" });
  function sync(drop = false) {
    const p = providerOf(), asItIs = unset && p === keepFor;
    if (p) refillSelect(box, [...(asItIs ? [["", NOT_SET]] : []), ...permissionItems(p)], { drop, keep: p === keepFor ? keep : "", name: (v) => permissionName("", v) });
    if (p && !box.value && !asItIs) box.value = "bypass";
    const ignored = placeOf() === "panel" && agentRow(p)?.panelPermission === false;
    note.hidden = !ignored;
    box.title = permissionAbout(p, box.value) || tip;
    if (ignored) setText(note, `${PROVIDER_NAMES[p]}’s panel uses the mode you pick there. This applies in a terminal, and limits the tasks this one opens.`);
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
  let defs = { planner: "", plannerEffort: "", executor: "", executorEffort: "", hasDefPlanner: false };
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
    const defPlanner = planners.find((p) => p.id === (orch.defaultPlannerFor?.[model] || "")) || null;
    const defExecutor = executors.find((e) => e.id === orch.defaultExecutor) || executors[0] || null;
    defs.hasDefPlanner = !!defPlanner;
    const sig = JSON.stringify([model, orch, want]);
    if (sig === lastSig && !drop) return;
    lastSig = sig;
    const syncRole = (mBox, eBox, list, defItem, mKey, eKey, emptyMsg) => {
      const shownDef = defItem || list[0] || null;
      defs[mKey] = defItem?.id || "";
      const mItems = list.length ? list.map((p) => [p.id, p.label]) : [["", emptyMsg]];
      const wantM = want[mKey], hasM = !wantM || mItems.some(([v]) => v === wantM);
      refillSelect(mBox, mItems, { drop, keep: hasM ? "" : wantM, name: (v) => agyOrchModelShort(v) });
      const targetM = wantM || shownDef?.id || "";
      if (targetM && [...mBox.options].some((o) => o.value === targetM)) mBox.value = targetM;
      const picked = list.find((p) => p.id === mBox.value) || shownDef;
      const efforts = picked?.efforts?.length ? picked.efforts : [];
      eBox.disabled = !efforts.length;
      const defE = efforts.length ? (efforts.includes("high") ? "high" : efforts[0]) : "";
      defs[eKey] = defE;
      if (drop && want[eKey] && !efforts.includes(want[eKey])) want[eKey] = "";
      const eItems = efforts.length
        ? efforts.map((e) => [e, effortName("antigravity", e)])
        : [["", emptyMsg]];
      const wantE = want[eKey], hasE = !wantE || eItems.some(([v]) => v === wantE);
      refillSelect(eBox, eItems, { drop: true, keep: hasE ? "" : wantE, name: (e) => effortName("antigravity", e) });
      if (!eBox.disabled) {
        const targetE = wantE && [...eBox.options].some((o) => o.value === wantE) ? wantE : defE;
        eBox.value = targetE;
      }
      if (eBox.disabled) want[eKey] = "";
    };
    syncRole(plannerBox, plannerEffortBox, planners, defPlanner, "planner", "plannerEffort", "Pick a Planner first");
    syncRole(executorBox, executorEffortBox, executors, defExecutor, "executor", "executorEffort", "Not adjustable");
  }
  plannerBox.addEventListener("change", () => { want.planner = plannerBox.value === defs.planner ? "" : plannerBox.value; sync(true); onChange(); });
  plannerEffortBox.addEventListener("change", () => { want.plannerEffort = plannerEffortBox.value === defs.plannerEffort ? "" : plannerEffortBox.value; onChange(); });
  executorBox.addEventListener("change", () => { want.executor = executorBox.value === defs.executor ? "" : executorBox.value; sync(true); onChange(); });
  executorEffortBox.addEventListener("change", () => { want.executorEffort = executorEffortBox.value === defs.executorEffort ? "" : executorEffortBox.value; onChange(); });
  function value() {
    if (providerOf() !== "antigravity" || !isAgyOrchestrator(modelOf())) return undefined;
    const out = {};
    if (want.planner) out.planner = want.planner;
    if (!plannerEffortBox.disabled && want.plannerEffort) {
      out.plannerEffort = want.plannerEffort;
      if (!out.planner && !defs.hasDefPlanner && plannerBox.value) out.planner = plannerBox.value;
    }
    if (want.executor) out.executor = want.executor;
    if (!executorEffortBox.disabled && want.executorEffort) out.executorEffort = want.executorEffort;
    return Object.keys(out).length ? out : undefined;
  }
  function set(cfg) { readInit(cfg); lastSig = ""; sync(true); }
  return { el: row, boxes, sync: () => sync(), value, set };
}
