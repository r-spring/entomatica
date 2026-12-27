// Entomatica board, Table look: status-sorted table with inline expanded cards (dense list when narrow) and modal composer.
// Adapted from r-spring/entomatical (development/entomatica at 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee,
// GNU GPL version 3 by its LICENSE file): media/board/looks/table.js
// Changed: uses shared dataTable() for the table header/shell and single-pass row reconciliation; drops dead shims.
const TABLE_HEADERS = [
  { cls: "c-st", attr: { "aria-sort": "ascending" }, kids: () => [el("span", { text: "Status" }), icon("sort")] },
  { cls: "c-task", text: "Task" }, { cls: "c-agent", text: "Agent" }, { cls: "c-now", text: "Now" },
  { cls: "c-age", text: "Updated" }, { cls: "c-act", kids: () => [el("span", { cls: "vh", text: "Actions" })] },
];

function updateTableBody(model, mode, slots) {
  const wide = mode === "wide", all = boardUi.filter === "all", groups = groupsFor(model, boardUi.filter);
  const cardOpts = wide ? { nohead: true } : { nohead: true, brief: true }, items = [];
  for (const g of groups) {
    const done = g.key === "done";
    if (done && all && g.cards.length) items.push({ kind: "fold", key: "fold:done", sig: `f:${g.all.length}:${boardUi.doneOpen ? 1 : 0}`, count: g.all.length, open: !!boardUi.doneOpen });
    if (done && all && !boardUi.doneOpen) continue;
    const trees = localTreeLayout(g.cards, model.treeIndex), nowOn = partOn("table.now");
    for (const t of g.cards) {
      const tree = trees.get(t.id) || null, kid = (tree?.depth || 0) > 0, subOpen = boardUi.subtasks[t.id] === 1;
      items.push({ kind: "row", key: `r:${t.id}`, sig: `${summarySig(t, { kid, narrow: !wide, tree })}|so${subOpen ? 1 : 0}|tn${nowOn ? 1 : 0}`, t, kid, tree, subOpen, nowOn });
      if (t.id === boardUi.sel) { items.push({ kind: "card", key: `x:${t.id}`, sig: openCardSig(t, cardOpts), t }); noteVisibleCard(t); }
    }
  }
  const lead = !model.tasks.length ? (model.empty && !model.setup ? (slots.emptyEl || (slots.emptyEl = emptyState())) : null)
    : !groups.some((g) => g.cards.length) ? (slots.noneEl || (slots.noneEl = el("p", { cls: "none", text: "No cards match." }))) : null;
  const desired = lead ? [lead] : [];
  if (items.length) {
    let ts = slots.tState;
    if (!ts) {
      if (wide) { const table = dataTable(TABLE_HEADERS.map((h) => (h.kids ? { ...h, kids: h.kids() } : h)), [], "tb"); BoardTheme.cells(table.tHead.rows[0]); ts = slots.tState = { table, list: table.lastChild }; }
      else ts = slots.tState = { sortline: el("p", { cls: "sortline" }, icon("sort"), el("span", { text: "Sorted by status, Queued first" })), list: el("ul", { cls: "dense" }) };
    }
    const wrap = (cls, node) => (wide ? el("tr", { cls }, el("td", { colSpan: 6 }, node)) : el("li", { cls }, node));
    reconcileKeyed(ts.list, items, (it) => it.key, (it) => it.sig, (it) => {
      if (it.kind === "fold") return wrap("tb-fold", groupHead("done", it.count, () => setUi({ doneOpen: !boardUi.doneOpen }), it.open));
      if (it.kind === "row") {
        if (!wide) return summaryRow(summaryOf(it.t), { narrow: true, kid: it.kid, tree: it.tree });
        const m = summaryOf(it.t);
        // Keep blockers in one place (Now column) instead of duplicating Waits for in Task too.
        if (it.nowOn && waiting(it.t)) m.chips = m.chips.filter((c) => c.dataset.part !== "card.waitsFor");
        const tr = summaryCells(m, { kid: it.kid, tree: it.tree });
        tr.dataset.subOpen = it.subOpen ? "1" : "0";
        return tr;
      }
      const agent = !!BoardAgents.sig(it.t.id), prev = ts.cardCache;
      if (prev && prev.id === it.t.id && prev.wide === wide && !prev.agent && !agent && prev.node.parentNode === ts.list
        && typeof patchOpenCard === "function" && patchOpenCard(prev.inner, it.t, cardOpts)) return prev.node;
      const inner = card(it.t, cardOpts), node = wrap(wide ? "tb-x" : "row-x", inner);
      ts.cardCache = { id: it.t.id, wide, agent, node, inner };
      return node;
    });
    if (wide) desired.push(ts.table); else { if (items.some((it) => it.kind === "row")) desired.push(ts.sortline); desired.push(ts.list); }
  }
  syncChildren(slots.body, desired);
}

registerLook("table", {
  mount(root, mode) {
    const chips = el("div", { cls: "tb-chips" }), body = el("div", { cls: "tb-body" }), { modal, layers } = mountLookLayers(mode, { composer: "modal" });
    root.append(el("div", { cls: "scroll tb-main", data: { scroll: "main" } },
      ...(mode === "wide" ? [el("div", { cls: "tb-bar" }, searchBox, chips, el("span", { cls: "sp" }), newTaskBtn())] : [el("div", { cls: "l-top" }, newTaskBtn()), searchBox, chips]),
      usageStrip, noticeBox, body), ...layers);
    layers.forEach((l) => showLayer(l, boardUi.compose));
    return { chips, body, modal: modal.box, layers };
  },
  update(model, mode, slots) {
    syncFilterChips(slots.chips, model, boardUi.filter, (k) => setUi({ filter: k }));
    updateTableBody(model, mode, slots); slots.layers.forEach((l) => showLayer(l, boardUi.compose));
  },
  search: () => true, cardOverlay: () => false, toggleOpen: true,
});
