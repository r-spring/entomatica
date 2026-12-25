// Carried over from Robert's own Entomatical board (the reference snapshot in this repository, imported from
// Entomatical's development/entomatica at 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee, GNU GPL version 3 by its LICENSE file):
//   media/board/looks/table.js
// Changed: "No tasks match." in place of "No cards match."; the shade behind New task has no click of
// its own, since a click elsewhere closes the form in every look (click-away.js).
// Entomatical board, Table look: status-sorted table with inline expanded cards (dense list when narrow) and modal composer.
function tableLines(model) {
  const lines = [], all = boardUi.filter === "all";
  for (const g of groupsFor(model, boardUi.filter)) {
    const done = g.key === "done";
    if (done && all && (g.cards.length || renderArchivedSig)) lines.push({ fold: g });
    if (done && all && !boardUi.doneOpen) continue;
    for (const t of g.cards) lines.push({ t, groupKey: g.key });
    if (done && renderArchivedSig) lines.push({ runs: true });
  }
  const open = model.open;
  if (open && !lines.some((l) => l.t?.id === open.id)) {
    const at = lines.findIndex((l) => l.t && (l.t.id === open.ownerCardId || foldedKids(l.t).some((c) => c.id === open.id)));
    if (at >= 0) lines.splice(at + 1, 0, { t: open, groupKey: lines[at].groupKey });
  }
  for (let i = 0; i < lines.length; ) {
    if (!lines[i].t) { i++; continue; }
    const gk = lines[i].groupKey;
    let j = i;
    while (j < lines.length && lines[j].t && lines[j].groupKey === gk) j++;
    const slice = lines.slice(i, j), trees = localTreeLayout(slice.map((l) => l.t), model.treeIndex);
    for (const l of slice) { l.tree = trees.get(l.t.id) || null; l.kid = (l.tree?.depth || 0) > 0; }
    i = j;
  }
  return lines;
}
function tableHead() {
  return withFeatureSettings("order", el("thead", {}, el("tr", {},
    el("th", { className: "c-st", attr: { "aria-sort": "ascending" } }, el("span", { textContent: "Status" }), icon("sort")),
    el("th", { className: "c-task", textContent: "Task" }), el("th", { className: "c-agent", textContent: "Agent" }),
    el("th", { className: "c-now", textContent: "Now" }), el("th", { className: "c-age", textContent: "Updated" }),
    el("th", { className: "c-act" }, el("span", { className: "vh", textContent: "Actions" })))));
}
function ensureTableState(slots, wide) {
  if (slots.tState) return slots.tState;
  if (wide) { const list = el("tbody"); return (slots.tState = { table: el("table", { className: "tb" }, tableHead(), list), list }); }
  return (slots.tState = { sortline: withFeatureSettings("order", el("p", { className: "sortline" }, icon("sort"), el("span", { textContent: "Sorted by status, Queued first" }))), list: el("ul", { className: "dense" }) });
}
function updateTableBody(model, mode, slots) {
  const wide = mode === "wide", lines = tableLines(model);
  const lead = !model.tasks.length ? (model.empty && !model.setup ? (slots.emptyEl || (slots.emptyEl = emptyState())) : null)
    : !groupsFor(model, boardUi.filter).some((g) => g.cards.length) ? (slots.noneEl || (slots.noneEl = el("p", { className: "none", textContent: "No cards match." }))) : null;
  const desired = lead ? [lead] : [];
  if (lines.length) {
    const ts = ensureTableState(slots, wide), wrap = (className, node) => (wide ? el("tr", { className }, el("td", { colSpan: 6 }, node)) : el("li", { className }, node));
    const cardOpts = wide ? { nohead: true } : { nohead: true, brief: true }, items = [];
    for (const l of lines) {
      if (l.fold) items.push({ kind: "fold", key: "fold:done", sig: `f:${l.fold.cards.length}:${boardUi.doneOpen ? 1 : 0}`, count: l.fold.cards.length, open: !!boardUi.doneOpen });
      else if (l.runs) items.push({ kind: "runs", key: "runs:done", sig: `a:${renderArchivedSig}` });
      else {
        items.push({ kind: "row", key: `r:${l.t.id}`, sig: summarySig(l.t, { kid: l.kid, narrow: !wide, tree: l.tree }), t: l.t, kid: l.kid, tree: l.tree });
        if (l.t.id === boardUi.sel) { items.push({ kind: "card", key: `x:${l.t.id}`, sig: openCardSig(l.t, cardOpts), t: l.t }); noteVisibleCard(l.t); }
      }
    }
    reconcileKeyed(ts.list, items, (it) => it.key, (it) => it.sig, (it) => {
      if (it.kind === "fold") return wrap("tb-fold", groupHead("done", it.count, () => setUi({ doneOpen: !boardUi.doneOpen }), it.open));
      if (it.kind === "runs") return wrap("tb-runs", archivedRuns());
      if (it.kind === "row") { const m = summaryOf(it.t); return wide ? summaryCells(m, { kid: it.kid, tree: it.tree }) : summaryRow(m, { narrow: true, kid: it.kid, tree: it.tree }); }
      return wrap(wide ? "tb-x" : "row-x", card(it.t, cardOpts));
    });
    if (wide) desired.push(ts.table);
    else { if (lines.some((l) => l.t)) desired.push(ts.sortline); desired.push(ts.list); }
  }
  syncChildren(slots.body, desired);
}
const tableShowComposer = (slots) => slots.layers.forEach((layer) => showLayer(layer, boardUi.compose));
registerLook("table", {
  mount(root, mode) {
    const chips = el("div", { className: "tb-chips" }), body = el("div", { className: "tb-body" }), main = el("div", { className: "scroll tb-main", data: { scroll: "main" } });
    if (mode === "wide") {
      main.append(el("div", { className: "tb-bar" }, searchBox, chips, el("span", { className: "sp" }), notifTopCtrl(), chatTopCtrl(), mlTopCtrl(), themeButton(true), settingsButton(true), newTaskBtn()), usageStrip, noticeBox, mlCrownCtrl(), body);
    } else {
      main.append(el("div", { className: "l-top" }, newTaskBtn(), el("span", { className: "sp" }), notifTopCtrl(), chatTopCtrl(), mlTopCtrl(), themeButton(true), settingsButton(true)), searchBox, chips, usageStrip, noticeBox, mlCrownCtrl(), body);
    }
    const modal = layerModal("New task", "cmp");
    modal.box.removeAttribute("data-scroll");
    modal.box.append(el("div", { className: "pop-body", data: { scroll: "cmp" } }, composerBox), edgeGrip("cmp-wl"), edgeGrip("cmp-w"), edgeGrip("cmp-h"), edgeGrip("cmp-whl"), edgeGrip("cmp-wh"));
    root.append(main, modal.shade, modal.box);
    const slots = { chips, body, modal: modal.box, layers: [modal.shade, modal.box] };
    tableShowComposer(slots);
    return slots;
  },
  update(model, mode, slots) {
    syncFilterChips(slots.chips, model, boardUi.filter, (k) => setUi({ filter: k }));
    updateTableBody(model, mode, slots); tableShowComposer(slots);
    if (slots.modal) sizeComposer(slots.modal);
  },
  search: () => true, cardOverlay: () => false, toggleOpen: true,
});
