// Entomatica board, Lanes look: status lanes (folded to rails when empty/collapsed), drawer card view, popover composer.
// Adapted from r-spring/entomatical (development/entomatica at 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee,
// GNU GPL version 3 by its LICENSE file): media/board/looks/lanes.js
// Changed: fixed lane widths, drag reorder via arrange.js, holdLane keeps order on hover/focus-visible,
// uses shared syncSummaryList(), removed dead archive/grip/feature-settings shims.
const laneAnchors = new Map();
const anchorOf = (ids) => ({ ids, initialIds: new Set(ids), pending: false, timer: null });
const clearLaneAnchor = (k) => { const e = laneAnchors.get(k); if (e) { clearTimeout(e.timer); laneAnchors.delete(k); } };
const clearAllLaneAnchors = (but = "") => { for (const k of [...laneAnchors.keys()]) if (k !== but) clearLaneAnchor(k); };
const resetScroll = (n) => { if (n) queueMicrotask(() => { n.scrollTop = n._scrollTop = 0; }); };

function holdLane(sec, keyOf) {
  const hold = () => {
    const key = keyOf();
    if (!key || sec.classList.contains("arranging")) return;
    const prev = laneAnchors.get(key);
    if (prev?.timer) { clearTimeout(prev.timer); prev.timer = null; }
    else if (!prev) { const ids = [...sec.querySelectorAll(":scope > .tile[data-id]")].map((n) => n.dataset.id).filter(Boolean); if (ids.length) laneAnchors.set(key, anchorOf(ids)); }
  };
  const release = () => {
    const key = keyOf(), e = key ? laneAnchors.get(key) : null;
    if (!e || sec.matches(":hover") || sec.querySelector(":focus-visible")) return;
    clearTimeout(e.timer);
    e.timer = setTimeout(() => { const p = e.pending; if (laneAnchors.get(key) === e) laneAnchors.delete(key); if (p) render(); }, 350);
  };
  sec.addEventListener("pointerenter", hold); sec.addEventListener("pointerleave", release);
  sec.addEventListener("focusin", (e) => { if (e.target?.matches?.(":focus-visible")) hold(); });
  sec.addEventListener("focusout", (e) => { if (!sec.contains(e.relatedTarget)) setTimeout(release); });
}

function heldLane(key, sec, group) {
  if (sec.classList.contains("arranging")) { clearLaneAnchor(key); return group; }
  let e = laneAnchors.get(key);
  if (!e && group.cards.length && sec.isConnected && sec.matches(":hover")) laneAnchors.set(key, e = anchorOf(group.cards.map((t) => t.id)));
  if (!e || !group.cards.length) return group;
  const byId = new Map(group.cards.map((t) => [t.id, t])), kept = new Set(), cards = [];
  for (const id of e.ids) { const t = byId.get(id); if (t && !kept.has(t.id)) { kept.add(t.id); cards.push(t); } }
  for (const t of group.cards) if (!kept.has(t.id)) { kept.add(t.id); cards.push(t); }
  e.ids = cards.map((t) => t.id); e.pending = group.cards.some((t, i) => cards[i] !== t || !e.initialIds.has(t.id));
  return { ...group, cards };
}

function syncLanesContent(container, afterNode, model, group) {
  let noneEl = null;
  container.classList.toggle("has-tiles", group.cards.length > 0);
  if (!group.cards.length) { noneEl = container._none || (container._none = el("p", { cls: "none", text: "No cards here." })); if (noneEl.parentNode !== container) container.append(noneEl); }
  else if (container._none?.parentNode === container) container._none.remove();
  syncSummaryList(container, model, group.cards, { after: afterNode, end: noneEl, render: (t, tr) => arrangeTile(summaryTile(summaryOf(t), { tree: tr }), t) });
}

function makeLanesColumn(key, foldBtn) {
  const { word, cls } = STATUS_INFO[key], badge = countBadge(0);
  const head = el("h2", { cls: "col-h" }, statusIcon(key), el("span", { text: word }), badge, el("span", { cls: "sp" }), foldBtn);
  const sec = el("section", { cls: `col ${cls}`, ariaLabel: word, data: { lane: key, col: key } }, head);
  holdLane(sec, () => key); return { sec, head, badge };
}
const syncLanesColumn = (col, model, g) => { setText(col.badge, String(g.cards.length)); syncLanesContent(col.sec, col.head, model, heldLane(g.key, col.sec, g)); };

function ensureLanesWide(slots) {
  if (slots.wideState) return slots.wideState;
  const cols = el("div", { cls: "cols" }), lanes = new Map(), railBadge = countBadge(0);
  const foldBtn = (lbl, title, key, fn) => Object.assign(attrs(iconButton(lbl, "right", fn), { "aria-expanded": "true", "data-focus-key": `grp:${key}` }), { title });
  const railBtn = (cls, key, word, title, badge, onclick) => el("button", { cls, ariaLabel: `Show ${word}`, title, data: { focusKey: `grp:${key}`, col: key }, attr: { "aria-expanded": "false" }, onclick }, statusIcon(key), el("span", { text: word }), badge);
  for (const key of STATUS_ORDER) if (key !== "done") {
    const { word, cls } = STATUS_INFO[key], fb = countBadge(0);
    lanes.set(key, {
      ...makeLanesColumn(key, foldBtn(`Fold ${word}`, `Collapse the ${word} column into a narrow strip to make more room.`, key, () => setUi({ folded: [...new Set([...boardUi.folded, key])] }))),
      emptyRail: el("div", { cls: `rail ${cls}`, ariaLabel: `${word}, 0`, data: { lane: key, col: key }, attr: { role: "group" } }, statusIcon(key), el("span", { text: word }), countBadge(0)),
      foldedRail: railBtn(`rail ${cls}`, key, word, `Expand the ${word} column back into view.`, fb, () => setUi({ folded: boardUi.folded.filter((k) => k !== key) })),
      foldedBadge: fb, filled: false,
    });
  }
  return (slots.wideState = {
    cols, lanes, railBadge,
    doneCol: makeLanesColumn("done", foldBtn("Fold Done", "Collapse the Done column to save space.", "done", () => setUi({ doneOpen: false }))),
    rail: railBtn("rail", "done", "Done", "Expand the Done column to view completed tasks.", railBadge, () => setUi({ doneOpen: true })),
  });
}

function ensureLanesNarrow(slots) {
  if (slots.narrowState) return slots.narrowState;
  const tabs = new Map(), lanes = new Map(), single = el("div", { cls: "col" });
  const counters = el("div", { cls: "counters", ariaLabel: "Lanes", attr: { role: "group" }, onkeydown: (e) => {
    const at = STATUS_ORDER.indexOf(e.target?.closest?.(".ctr")?.dataset.tab), n = STATUS_ORDER.length;
    const to = at < 0 ? undefined : { ArrowLeft: at - 1, ArrowRight: at + 1, Home: 0, End: n - 1 }[e.key];
    if (to !== undefined) { e.preventDefault(); boardRoot.querySelector(`[data-focus-key="tab:${STATUS_ORDER[(to + n) % n]}"]`)?.focus(); }
  } }, STATUS_ORDER.map((key) => {
    const { word, cls } = STATUS_INFO[key], countEl = el("b", { text: "0" });
    const btn = el("button", { cls: `ctr ${cls}`, id: `lanes-tab-${key}`, ariaLabel: `${word}, 0`, title: `Show or focus the ${word} column. ${STATUS_TIPS[key] || ""}`.trim(), data: { tab: key, focusKey: `tab:${key}` }, attr: { "aria-pressed": "false" }, onclick: () => setUi({ tab: boardUi.tab === key ? "" : key }) }, countEl, el("span", { text: word }));
    tabs.set(key, { btn, countEl, word }); if (key !== "done") lanes.set(key, makeLanesColumn(key)); return btn;
  }));
  holdLane(single, () => (STATUS_ORDER.includes(boardUi.tab) ? "tab:" + boardUi.tab : ""));
  return (slots.narrowState = { counters, tabs, lanes, stack: el("div", { cls: "narrow-lanes" }), single, panel: el("div", { cls: "narrow-panel", id: "lanes-panel" }), noneEl: el("p", { cls: "none", text: "No cards here." }) });
}

function updateLanesBody(model, mode, slots) {
  if (!model.tasks.length) { clearAllLaneAnchors(); syncEmptyArchive(slots, model); return; }
  if (model.none) { clearAllLaneAnchors(); syncChildren(slots.body, [slots.noneMatchEl || (slots.noneMatchEl = el("p", { cls: "none", text: "No cards match." }))]); return; }
  const openKeys = STATUS_ORDER.filter((k) => k !== "done");
  if (mode === "wide") {
    const w = ensureLanesWide(slots), colEls = [];
    setCls(w.cols, `cols${boardUi.doneOpen ? " open" : ""}`);
    for (const key of openKeys) {
      const g = model.byKey[key], col = w.lanes.get(key);
      if (!g.cards.length) { clearLaneAnchor(key); if (col.filled) { syncLanesContent(col.sec, col.head, model, g); col.filled = false; } colEls.push(col.emptyRail); }
      else if (boardUi.folded.includes(key)) { clearLaneAnchor(key); setText(col.foldedBadge, String(g.cards.length)); colEls.push(col.foldedRail); }
      else { col.filled = true; syncLanesColumn(col, model, g); colEls.push(col.sec); }
    }
    const done = model.byKey.done;
    if (boardUi.doneOpen) { syncLanesColumn(w.doneCol, model, done); colEls.push(w.doneCol.sec); }
    else { clearLaneAnchor("done"); setText(w.railBadge, String(done.cards.length)); colEls.push(w.rail); }
    const hasActiveCol = colEls.some((l) => l.matches(".col:is(.s-running, .s-review)"));
    w.cols.classList.toggle("has-active-col", hasActiveCol);
    const ordered = hasActiveCol
      ? (() => { const i = colEls.findIndex((l) => l.classList.contains("col")), rest = colEls.slice(i); return [...colEls.slice(0, i), ...rest.filter((l) => l.classList.contains("col")), ...rest.filter((l) => l.classList.contains("rail"))]; })()
      : colEls;
    syncChildren(w.cols, ordered); syncChildren(slots.body, [w.cols]); return;
  }
  const n = ensureLanesNarrow(slots), tab = STATUS_ORDER.includes(boardUi.tab) ? boardUi.tab : "";
  for (const g of model.groups) {
    const t = n.tabs.get(g.key), c = String(g.cards.length);
    setText(t.countEl, c); if (t.btn.ariaLabel !== `${t.word}, ${c}`) t.btn.ariaLabel = `${t.word}, ${c}`; setAttr(t.btn, "aria-pressed", String(g.key === tab));
  }
  if (tab) { clearAllLaneAnchors("tab:" + tab); syncLanesContent(n.single, null, model, heldLane("tab:" + tab, n.single, model.byKey[tab])); syncChildren(n.panel, [n.single]); }
  else {
    clearLaneAnchor("done"); for (const k of [...laneAnchors.keys()]) if (k.startsWith("tab:")) clearLaneAnchor(k);
    const colEls = openKeys.map((k) => { const g = model.byKey[k]; if (!g.cards.length) { clearLaneAnchor(k); return null; } const c = n.lanes.get(k); syncLanesColumn(c, model, g); return c.sec; }).filter(Boolean);
    syncChildren(n.stack, colEls.length ? colEls : [n.noneEl]); syncChildren(n.panel, [n.stack]);
  }
  syncChildren(slots.body, [n.counters, n.panel]);
}

registerLook("lanes", {
  mount(root, mode) {
    clearAllLaneAnchors();
    const body = el("div", { cls: "l-body" }), drawer = layerDrawer("Card", "drawer", mode !== "wide", () => closeCard()), composer = layerPopover("New task", "cmp");
    composer.classList.add("cmp-pop"); composer.removeAttribute("data-scroll"); composer.append(el("div", { cls: "pop-body", data: { scroll: "cmp" } }, composerBox));
    root.append(el("div", { cls: "scroll l-main", data: { scroll: "main" } }, el("div", { cls: "ea-lanes-head" }, usageStrip), noticeBox, body), drawer.el, composer);
    return { body, drawer, composer };
  },
  update(model, mode, slots) {
    updateLanesBody(model, mode, slots);
    const openId = model.open?.id ?? null, cardChanged = openId !== slots.lastOpenId, composeOpened = !!boardUi.compose && !slots.wasComposeOpen;
    slots.lastOpenId = openId; slots.wasComposeOpen = !!boardUi.compose;
    memoCard(slots.drawer.body, model.open, {}, null, "closed");
    if (mode === "wide") sizeDrawer(slots.drawer.el);
    showLayer(slots.drawer.el, !!model.open); if (cardChanged) resetScroll(slots.drawer.body);
    showLayer(slots.composer, boardUi.compose); if (composeOpened) resetScroll(slots.composer.querySelector(".pop-body"));
    sizeComposer(slots.composer);
  },
  search: () => true, searchOnRequest: true, cardOverlay: () => true, toggleOpen: false,
});
