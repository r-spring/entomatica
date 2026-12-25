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
