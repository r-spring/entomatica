// Per-agent permission & effort names from `entomatica models --json`, with fallbacks for older CLIs.
const ANY_PERMISSIONS = [["ask", "Ask before acting"], ["edits", "Accept edits"], ["auto", "Auto"], ["plan", "Plan only"], ["bypass", "Bypass permissions"]];
const NOT_SET = "Not set · as it is";
const agentRow = (p) => (PROVIDER_NAMES[p] && state.models?.[p]) || null;
const effortName = (p, e) => agentRow(p)?.effortNames?.[e] || EFFORT_NAMES[e] || e.charAt(0).toUpperCase() + e.slice(1);
const permissionItems = (p) => { const own = agentRow(p)?.permissions; return own?.length ? own.map((x) => [x.value, x.label, false, x.about]) : ANY_PERMISSIONS; };
const permissionName = (p, w) => (permissionItems(p).find(([x]) => x === w) || ANY_PERMISSIONS.find(([x]) => x === w) || [w, w])[1];
const permissionAbout = (p, w) => (permissionItems(p).find(([x]) => x === w) || [])[3] || "";

function setSelect(box, value, label = value) {
  if (value && ![...box.options].some((o) => o.value === value)) box.append(el("option", { value, textContent: label }));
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
