// Carried over from Robert's own Entomatical board (the reference snapshot in this repository, imported from
// Entomatical's development/entomatica at 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee, GNU GPL version 3 by its LICENSE file):
//   media/board/looks/lanes.js
// Changed: the lanes keep their set widths, so dragging a lane wider is taken out, and the three names
// below stand in for that part. Dragging a card up or down its lane is in arrange.js (arrangeTile,
// handPlaces, saveLayout), and only changes the order shown. A tile's size is one choice in Controls,
// not dragged. An empty lane says "No tasks here." in place of "No cards here.". A lane holds its order
// while keyboard focus is in it as well as while the pointer is (holdLane), holds again at once after
// you move a card in it or apply what it held, and the one lane of the narrow view holds too.
// Freeze batch on Needs you and Review is the original's (F209 there).
const growLane = () => {}, laneShare = () => 0, lanesShared = () => false;
// Entomatical board, Lanes look: status lanes (folded to rails when empty/collapsed), drawer card view, and popover composer.
function lanesTile(t, tree) {
  return arrangeTile(summaryTile(summaryOf(t), { tree }), t);
}
function syncLanesContent(container, afterNode, model, group) {
  const cards = group.cards;
  let noneEl = null;
  if (!cards.length) {
    noneEl = container._none || (container._none = el("p", { className: "none", textContent: "No cards here." }));
    if (noneEl.parentNode !== container) container.append(noneEl);
  } else if (container._none?.parentNode === container) container._none.remove();
  const archEl = group.key === "done" ? cachedArchivedRuns(container, "_arch", "_archSig") : null;
  if (archEl) {
    if (archEl.parentNode !== container || container.lastChild !== archEl) container.append(archEl);
  } else if (container._arch?.parentNode === container) container._arch.remove();
  if (noneEl && archEl && noneEl.nextSibling !== archEl) container.insertBefore(noneEl, archEl);
  const trees = localTreeLayout(cards, model.treeIndex);
  reconcileKeyed(container, cards, (t) => t.id, (t) => {
    const tr = trees.get(t.id);
    return `${summarySig(t, { kid: (tr?.depth || 0) > 0, tree: tr })}|${boardUi.cardSize}`;
  }, (t) => lanesTile(t, trees.get(t.id)), afterNode, noneEl || archEl || null);
}

function anchorLaneOrder(lockedIds, liveCards) {
  if (!Array.isArray(lockedIds) || !liveCards.length) return { cards: liveCards, arrivals: 0, orderHeld: false };
  const byId = new Map(liveCards.map((t) => [t.id, t])), kept = new Set(), cards = [];
  for (const id of lockedIds) { const t = byId.get(id); if (t && !kept.has(t.id)) { kept.add(t.id); cards.push(t); } }
  let arrivals = 0;
  for (const t of liveCards) if (!kept.has(t.id)) { kept.add(t.id); cards.push(t); arrivals++; }
  return { cards, arrivals, orderHeld: liveCards.some((t, i) => cards[i] !== t) };
}
const laneAnchors = new Map();
function clearLaneAnchor(key) { const entry = laneAnchors.get(key); if (entry) { if (entry.timer) clearTimeout(entry.timer); laneAnchors.delete(key); } }
function clearAllLaneAnchors(but = "") { for (const key of [...laneAnchors.keys()]) if (key !== but) clearLaneAnchor(key); }
// While the pointer is over a lane, or keyboard focus is in it, its cards keep their places: a task
// that changes or arrives does not move the one you are reading. Released 350 ms after both leave.
// A click on a tile focuses it without :focus-visible, so a card opened with the mouse does not hold
// its lane for as long as the card is open.
function holdLane(sec, keyOf) {
  const hold = () => {
    const key = keyOf();
    if (!key || sec.classList.contains("arranging")) return;
    const prev = laneAnchors.get(key);
    if (prev?.timer) { clearTimeout(prev.timer); prev.timer = null; }
    if (!prev) {
      const ids = [...sec.querySelectorAll(":scope > .tile[data-id]")].map((n) => n.dataset.id).filter(Boolean);
      if (ids.length) laneAnchors.set(key, { ids, initialIds: new Set(ids), pending: false, timer: null });
    }
  };
  const release = () => {
    const key = keyOf(), entry = key ? laneAnchors.get(key) : null;
    if (!entry || sec.matches(":hover") || sec.querySelector(":focus-visible")) return;
    if (entry.timer) clearTimeout(entry.timer);
    entry.timer = setTimeout(() => { const wasPending = entry.pending; if (laneAnchors.get(key) === entry) laneAnchors.delete(key); if (wasPending) render(); }, 350);
  };
  sec.addEventListener("pointerenter", hold);
  sec.addEventListener("pointerleave", release);
  sec.addEventListener("focusin", (e) => { if (e.target?.matches?.(":focus-visible")) hold(); });
  sec.addEventListener("focusout", (e) => { if (!sec.contains(e.relatedTarget)) setTimeout(release); });
}
// The cards a lane draws: in the order it holds, if it holds one. A lane the pointer is over that
// holds nothing (just after you moved a card in it, or applied what it held) holds from now.
function heldLane(key, sec, group) {
  if (sec.classList.contains("arranging")) { clearLaneAnchor(key); return { group, pending: false, arrivals: 0 }; }
  let entry = laneAnchors.get(key);
  if (!entry && group.cards.length && sec.isConnected && sec.matches(":hover")) {
    const ids = group.cards.map((t) => t.id);
    laneAnchors.set(key, entry = { ids, initialIds: new Set(ids), pending: false, timer: null });
  }
  if (!entry) return { group, pending: false, arrivals: 0 };
  const res = anchorLaneOrder(entry.ids, group.cards);
  const arrivals = entry.initialIds ? group.cards.filter((t) => !entry.initialIds.has(t.id)).length : res.arrivals;
  entry.ids = res.cards.map((t) => t.id); entry.pending = res.orderHeld || arrivals > 0;
  return { group: { ...group, cards: res.cards }, pending: entry.pending, arrivals };
}
function makeLanesColumn(key, foldBtn) {
  const word = STATUS_INFO[key].word, badge = countBadge(0);
  const undo = Object.assign(iconButton(`Put ${word} back in its own order`, "refresh", () => { clearLaneAnchor(key); saveLayout({ order: { [key]: null } }); }), { hidden: true });
  const anchorBtn = Object.assign(button("Order held", () => { clearLaneAnchor(key); render(); }, "Background updates are held so cards stay under your cursor. Click to apply now.", "b-ghost"), { hidden: true });
  anchorBtn.classList.add("lane-pill");
  const roundBtn = key === "review" || key === "needs-input" ? button("Freeze batch", () => toggleReviewRound(), "Freeze the current Needs you and Review batch so newly arriving cards wait for the next round", "b-ghost") : null;
  if (roundBtn) roundBtn.classList.add("lane-pill");
  const head = withFeatureSettings(`order.${key}`, el("h2", { className: "col-h" }, statusIcon(key), el("span", { textContent: word }), badge, anchorBtn, roundBtn, el("span", { className: "sp" }), undo, foldBtn));
  const sec = el("section", { className: `col ${STATUS_INFO[key].cls}`, ariaLabel: word, data: { lane: key } }, foldBtn ? edgeGrip("lane") : null, head);
  holdLane(sec, () => key);
  return { sec, head, badge, undo, anchorBtn, roundBtn };
}
function syncLanesColumn(col, model, group) {
  const countText = String(group.cards.length), places = handPlaces(group.key);
  setText(col.badge, countText);
  col.undo.hidden = !group.cards.some((t) => places.has(t.id));
  if (col.roundBtn) {
    const frozen = !!boardUi.reviewRound;
    setText(col.roundBtn, frozen ? "Frozen" : "Freeze batch");
    col.roundBtn.setAttribute("aria-pressed", String(frozen));
  }
  const held = heldLane(group.key, col.sec, group);
  col.anchorBtn.hidden = !held.pending;
  if (held.pending) setText(col.anchorBtn, held.arrivals > 0 ? `${held.arrivals} new` : "Order held");
  syncLanesContent(col.sec, col.head, model, held.group);
}
function makeLanesEmptyRail(key) {
  const { word, cls } = STATUS_INFO[key];
  return withFeatureSettings(`order.${key}`, el("div", { className: `rail ${cls}`, ariaLabel: `${word}, 0`, data: { lane: key }, attr: { role: "group" } }, statusIcon(key), el("span", { textContent: word }), countBadge(0)));
}
function lanesMoveTab(e) {
  const at = STATUS_ORDER.indexOf(e.target?.closest?.(".ctr")?.dataset.tab);
  if (at < 0) return;
  const n = STATUS_ORDER.length, to = { ArrowLeft: at - 1, ArrowRight: at + 1, Home: 0, End: n - 1 }[e.key];
  if (to === undefined) return;
  e.preventDefault();
  boardRoot.querySelector(`[data-focus-key="tab:${STATUS_ORDER[(to + n) % n]}"]`)?.focus();
}
function ensureLanesWide(slots) {
  if (slots.wideState) return slots.wideState;
  const cols = el("div", { className: "cols" }), lanes = new Map();
  for (const key of STATUS_ORDER) {
    if (key === "done") continue;
    const word = STATUS_INFO[key].word, foldBtn = attrs(iconButton(`Fold ${word}`, "right", () => setUi({ folded: [...new Set([...boardUi.folded, key])] })), { "aria-expanded": "true", "data-focus-key": `grp:${key}` });
    foldBtn.title = `Collapse the ${word} column into a narrow strip to make more room.`;
    const foldedBadge = countBadge(0);
    const foldedRail = withFeatureSettings(`order.${key}`, el("button", { className: `rail ${STATUS_INFO[key].cls}`, ariaLabel: `Show ${word}`,
      title: `Expand the ${word} column back into view.`,
      data: { focusKey: `grp:${key}` }, attr: { "aria-expanded": "false" }, onclick: () => setUi({ folded: boardUi.folded.filter((k) => k !== key) }),
    }, statusIcon(key), el("span", { textContent: word }), foldedBadge));
    lanes.set(key, { ...makeLanesColumn(key, foldBtn), emptyRail: makeLanesEmptyRail(key), foldedRail, foldedBadge, filled: false });
  }
  const doneFoldBtn = attrs(iconButton("Fold Done", "right", () => setUi({ doneOpen: false })), { "aria-expanded": "true", "data-focus-key": "grp:done" });
  doneFoldBtn.title = "Collapse the Done column to save space.";
  const doneCol = makeLanesColumn("done", doneFoldBtn);
  const railBadge = countBadge(0);
  const rail = withFeatureSettings("order.done", el("button", { className: "rail", ariaLabel: "Show Done", title: "Expand the Done column to view completed tasks.", data: { focusKey: "grp:done" }, attr: { "aria-expanded": "false" }, onclick: () => setUi({ doneOpen: true }) },
    statusIcon("done"), el("span", { textContent: "Done" }), railBadge));
  return (slots.wideState = { cols, lanes, doneCol, rail, railBadge });
}
function ensureLanesNarrow(slots) {
  if (slots.narrowState) return slots.narrowState;
  const counters = withFeatureSettings("statusColors", el("div", { className: "counters", ariaLabel: "Lanes", attr: { role: "group" } })), tabs = new Map(), lanes = new Map();
  for (const key of STATUS_ORDER) {
    const word = STATUS_INFO[key].word, countEl = el("b", { textContent: "0" });
    const btn = el("button", { className: `ctr ${STATUS_INFO[key].cls}`, id: `lanes-tab-${key}`, ariaLabel: `${word}, 0`,
      title: `Show or focus the ${word} column. ${STATUS_TIPS[key] || ""}`.trim(),
      data: { tab: key, focusKey: `tab:${key}` }, attr: { "aria-pressed": "false" }, onclick: () => setUi({ tab: boardUi.tab === key ? "" : key }),
    }, countEl, el("span", { textContent: word }));
    tabs.set(key, { btn, countEl, word }); counters.append(btn);
    if (key !== "done") lanes.set(key, makeLanesColumn(key));
  }
  counters.onkeydown = lanesMoveTab;
  // The one lane a tab shows holds its order as a lane does, under its own key.
  const single = el("div", { className: "col" });
  holdLane(single, () => (STATUS_ORDER.includes(boardUi.tab) ? "tab:" + boardUi.tab : ""));
  return (slots.narrowState = { counters, tabs, lanes, stack: el("div", { className: "narrow-lanes" }), single, panel: el("div", { className: "narrow-panel", id: "lanes-panel" }), noneEl: el("p", { className: "none", textContent: "No cards here." }) });
}
function lanesRoundBar(model, slots) {
  if (!model.roundHeld?.active) return null;
  if (!slots.roundBar) {
    const label = el("span", { className: "round-msg" });
    const nextBtn = button("Next round", () => advanceReviewRound(), "Bring newly arrived Needs you and Review cards into the active batch", "b-sec");
    slots.roundBar = { bar: el("div", { className: "round-bar", role: "status" }, label, nextBtn, button("Unfreeze", () => toggleReviewRound(), "Stop holding newly arrived cards out of Review and Needs you", "b-ghost")), label, nextBtn };
  }
  const held = model.roundHeld.total;
  setText(slots.roundBar.label, held > 0 ? `Review round frozen · ${held} waiting` : "Review round frozen");
  slots.roundBar.nextBtn.disabled = held === 0;
  return slots.roundBar.bar;
}
function updateLanesBody(model, mode, slots) {
  const roundBar = lanesRoundBar(model, slots);
  if (!model.tasks.length) {
    clearAllLaneAnchors();
    syncEmptyArchive(slots, model, roundBar ? [roundBar] : []);
    return;
  }
  if (model.none) {
    clearAllLaneAnchors();
    const noneEl = slots.noneMatchEl || (slots.noneMatchEl = el("p", { className: "none", textContent: "No cards match." }));
    syncChildren(slots.body, roundBar ? [roundBar, noneEl] : [noneEl]);
    return;
  }
  if (mode === "wide") {
    const w = ensureLanesWide(slots), colEls = [];
    setCls(w.cols, `cols${boardUi.doneOpen ? " open" : ""}${lanesShared() ? " shared" : ""}`);
    for (const key of STATUS_ORDER) {
      if (key === "done") continue;
      const g = model.byKey[key], col = w.lanes.get(key);
      if (!g.cards.length) { clearLaneAnchor(key); if (col.filled) { syncLanesContent(col.sec, col.head, model, g); col.filled = false; } colEls.push(col.emptyRail); continue; }
      if (boardUi.folded.includes(key)) { clearLaneAnchor(key); setText(col.foldedBadge, String(g.cards.length)); colEls.push(col.foldedRail); continue; }
      col.filled = true; syncLanesColumn(col, model, g); growLane(col.sec, laneShare(key)); colEls.push(col.sec);
    }
    const done = model.byKey.done;
    if (boardUi.doneOpen) { syncLanesColumn(w.doneCol, model, done); growLane(w.doneCol.sec, laneShare("done")); colEls.push(w.doneCol.sec); }
    else { clearLaneAnchor("done"); setText(w.railBadge, String(done.cards.length)); colEls.push(w.rail); }
    if (colEls.some((lane) => lane.matches(".col:is(.s-running, .s-review)"))) {
      const firstOpen = colEls.findIndex((lane) => lane.classList.contains("col")), before = colEls.slice(0, firstOpen), after = colEls.slice(firstOpen);
      syncChildren(w.cols, [...before, ...after.filter((l) => l.classList.contains("col")), ...after.filter((l) => l.classList.contains("rail"))]);
    } else syncChildren(w.cols, colEls);
    syncChildren(slots.body, roundBar ? [roundBar, w.cols] : [w.cols]);
    return;
  }
  const n = ensureLanesNarrow(slots), tab = STATUS_ORDER.includes(boardUi.tab) ? boardUi.tab : "";
  for (const g of model.groups) {
    const t = n.tabs.get(g.key), on = g.key === tab, countText = String(g.cards.length);
    setText(t.countEl, countText);
    if (t.btn.ariaLabel !== `${t.word}, ${countText}`) t.btn.ariaLabel = `${t.word}, ${countText}`;
    setAttr(t.btn, "aria-pressed", String(on));
  }
  if (tab) { clearAllLaneAnchors("tab:" + tab); syncLanesContent(n.single, null, model, heldLane("tab:" + tab, n.single, model.byKey[tab]).group); syncChildren(n.panel, [n.single]); }
  else {
    clearLaneAnchor("done");
    for (const key of [...laneAnchors.keys()]) if (key.startsWith("tab:")) clearLaneAnchor(key);
    const colEls = [];
    for (const key of STATUS_ORDER) {
      if (key === "done") continue;
      const g = model.byKey[key];
      if (!g.cards.length) { clearLaneAnchor(key); continue; }
      const col = n.lanes.get(key); syncLanesColumn(col, model, g); colEls.push(col.sec);
    }
    syncChildren(n.stack, colEls.length ? colEls : [n.noneEl]); syncChildren(n.panel, [n.stack]);
  }
  syncChildren(slots.body, roundBar ? [roundBar, n.counters, n.panel] : [n.counters, n.panel]);
}

registerLook("lanes", {
  mount(root, mode) {
    clearAllLaneAnchors();
    const wide = mode === "wide", body = el("div", { className: "l-body" }), notifTop = notifTopCtrl(), chatTop = chatTopCtrl(), mlTop = mlTopCtrl();
    const tools = (notifTop || chatTop || mlTop) ? el("div", { className: "l-top" }, el("span", { className: "sp" }), notifTop, chatTop, mlTop) : null;
    const header = entomatica ? [el("div", { className: "ea-lanes-head" }, usageStrip, tools)] : [tools, usageStrip];
    const main = el("div", { className: "scroll l-main", data: { scroll: "main" } }, ...header, noticeBox, mlCrownCtrl(), body);
    const drawer = layerDrawer("Card", "drawer", !wide, () => closeCard());
    if (wide) drawer.el.append(edgeGrip("card"));
    const composer = layerPopover("New task", "cmp");
    composer.classList.add("cmp-pop"); composer.removeAttribute("data-scroll");
    composer.append(el("div", { className: "pop-body", data: { scroll: "cmp" } }, composerBox), edgeGrip("cmp-w"), edgeGrip("cmp-h"), edgeGrip("cmp-wh"));
    root.append(main, drawer.el, composer);
    return { body, drawer, composer };
  },
  update(model, mode, slots) {
    updateLanesBody(model, mode, slots);
    const openId = model.open?.id ?? null;
    const cardChanged = openId !== slots.lastOpenId;
    slots.lastOpenId = openId;
    const composeOpened = !!boardUi.compose && !slots.wasComposeOpen;
    slots.wasComposeOpen = !!boardUi.compose;
    memoCard(slots.drawer.body, model.open, {}, null, "closed");
    if (mode === "wide") sizeDrawer(slots.drawer.el);
    showLayer(slots.drawer.el, !!model.open);
    if (cardChanged) queueMicrotask(() => { slots.drawer.body.scrollTop = slots.drawer.body._scrollTop = 0; });
    showLayer(slots.composer, boardUi.compose);
    if (composeOpened) {
      const popBody = slots.composer.querySelector(".pop-body");
      if (popBody) queueMicrotask(() => { popBody.scrollTop = popBody._scrollTop = 0; });
    }
    sizeComposer(slots.composer);
  },
  search: () => true, searchOnRequest: true, cardOverlay: () => true, toggleOpen: false, reviewRound: true,
});
