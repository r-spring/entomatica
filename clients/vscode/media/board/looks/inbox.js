// Carried over from Robert's own Entomatical board (the reference snapshot in this repository, imported from
// Entomatical's development/entomatica at 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee, GNU GPL version 3 by its LICENSE file):
//   media/board/looks/inbox.js
// Changed: its empty lists say "tasks" in place of "cards".
// Entomatical board, Inbox look: grouped status list + side-by-side inspector (or stacked pages when narrow).
const inboxRegion = (className, key, ...kids) => el("div", { className, data: { scroll: key } }, ...kids);
const inboxNone = (text) => el("p", { className: "none", textContent: text });

function syncInboxNav(slots, model) {
  if (!slots.navItems) {
    slots.navItems = new Map();
    slots.nav.replaceChildren(...["all", ...STATUS_ORDER].map((k) => {
      const badge = countBadge(0);
      const b = el("button", { className: "", title: k === "all" ? STATUS_TIPS.all : `Show only ${STATUS_INFO[k].word} cards. ${STATUS_TIPS[k] || ""}`.trim(), data: { filter: k, focusKey: `nav:${k}` }, attr: { "aria-pressed": "false" }, onclick: () => setUi({ filter: k }) },
        k === "all" ? icon("filter") : statusIcon(k), el("span", { textContent: k === "all" ? "All cards" : STATUS_INFO[k].word }), badge);
      slots.navItems.set(k, { b, badge });
      return el("li", {}, b);
    }));
  }
  for (const [k, { b, badge }] of slots.navItems) {
    const on = boardUi.filter === k;
    setCls(b, [k === "all" ? "" : STATUS_INFO[k].cls, on ? "on" : ""].filter(Boolean).join(" "));
    setAttr(b, "aria-pressed", String(on));
    setText(badge, String(model.counts[k]));
  }
}
function ensureInboxGroup(slots, key, narrow) {
  if (!slots.groupMap) slots.groupMap = new Map();
  let g = slots.groupMap.get(key);
  if (!g) {
    const ul = el("ul", { className: narrow ? "srows rows" : "srows" }), plainHead = groupHead(key, 0);
    const toggleHead = key === "done" ? groupHead("done", 0, () => setUi({ doneOpen: !boardUi.doneOpen }), false) : null;
    const toggleBtn = toggleHead?.querySelector("button") || null;
    g = { ul, plainHead, plainBadge: plainHead.querySelector(".count"), toggleHead, toggleBtn, toggleBadge: toggleHead?.querySelector(".count") || null, toggleIcon: toggleBtn?.lastElementChild || null, toggleOpen: false, archEl: null, archSig: "" };
    slots.groupMap.set(key, g);
  }
  return g;
}
function syncInboxList(slots, model, narrow) {
  const nodes = [];
  for (const g of groupsFor(model, boardUi.filter)) {
    const archived = g.key === "done" && !!renderArchivedSig;
    if (!g.cards.length && !archived) continue;
    const rec = ensureInboxGroup(slots, g.key, narrow), countText = String(g.cards.length);
    const syncRows = () => {
      const trees = localTreeLayout(g.cards, model.treeIndex);
      reconcileKeyed(rec.ul, g.cards, (t) => t.id, (t) => { const tr = trees.get(t.id); return summarySig(t, { narrow, kid: (tr?.depth || 0) > 0, tree: tr }); },
        (t) => { const tr = trees.get(t.id); return summaryRow(summaryOf(t), { narrow, kid: (tr?.depth || 0) > 0, tree: tr }); });
    };
    if (g.key !== "done") { setText(rec.plainBadge, countText); syncRows(); nodes.push(rec.plainHead, rec.ul); continue; }
    const showBody = boardUi.filter === "done" || boardUi.doneOpen;
    if (boardUi.filter === "done") { setText(rec.plainBadge, countText); nodes.push(rec.plainHead); }
    else { setText(rec.toggleBadge, countText); syncDoneToggle(rec, !!boardUi.doneOpen, "toggleBtn", "toggleOpen", "toggleIcon"); nodes.push(rec.toggleHead); }
    if (showBody) {
      if (g.cards.length) { syncRows(); nodes.push(rec.ul); }
      const archEl = cachedArchivedRuns(rec);
      if (archEl) nodes.push(archEl);
    }
  }
  if (nodes.length) { syncChildren(slots.groups, nodes); return; }
  if (model.empty) syncChildren(slots.groups, [narrow && !model.setup ? (slots.listEmptyEl || (slots.listEmptyEl = emptyState())) : (slots.listNoCardsEl || (slots.listNoCardsEl = inboxNone("No cards.")))]);
  else if (model.tasks.length) syncChildren(slots.groups, [slots.listNoMatchEl || (slots.listNoMatchEl = inboxNone("No cards match."))]);
  else syncChildren(slots.groups, []);
}
function inboxPlaceScroll(slots, region, view) {
  if (slots.view === view) return;
  if (slots.region) slots.tops.set(slots.view, slots.region.scrollTop);
  slots.view = view; slots.region = region;
  const top = slots.tops.get(view) || 0;
  queueMicrotask(() => { region.scrollTop = top; region._scrollTop = top; });
}
const inboxShowPane = (slots) => { showLayer(slots.cmp, boardUi.compose); showLayer(slots.pane, !boardUi.compose); };
function inboxMountWide(root) {
  const nav = withFeatureSettings("statusColors", el("ul", { className: "ib-nav" })), groups = el("div", { className: "ib-groups" });
  const cmp = el("div", { className: "ib-cmp" }, composerBox), pane = el("div", { className: "ib-card" }), insp = inboxRegion("ib-insp", "insp", cmp, pane);
  root.append(el("div", { className: "ib" },
    el("nav", { className: "ib-rail", ariaLabel: "Board" }, newTaskBtn(), nav, usageRail, notifTopCtrl(), chatTopCtrl(), mlTopCtrl(), themeButton(false), settingsButton(false)),
    inboxRegion("ib-list", "list", el("div", { className: "ib-find" }, searchBox, noticeBox), mlCrownCtrl(), groups), insp));
  const slots = { nav, groups, insp, cmp, pane, tops: new Map() };
  inboxShowPane(slots); return slots;
}
function inboxUpdateWide(model, slots) {
  inboxPlaceScroll(slots, slots.insp, boardUi.compose ? "cmp" : `card:${model.open?.id ?? ""}`);
  inboxShowPane(slots); syncInboxNav(slots, model); syncInboxList(slots, model, false);
  const fallbackKey = model.empty && !model.setup ? "empty" : model.tasks.length ? "select" : "blank";
  memoCard(slots.pane, model.open, {}, () => (model.empty && !model.setup ? [emptyState()] : model.tasks.length ? [inboxNone("Select a card.")] : []), fallbackKey);
}
const inboxShowPage = (slots, page) => [slots.listPage, slots.cardPage, slots.cmpPage].forEach((p) => showLayer(p, p === page));
function inboxMountNarrow(root) {
  const chips = el("div", { className: "ib-chips" }), groups = el("div", { className: "ib-groups" }), pane = el("div", { className: "ib-card" });
  const listPage = inboxRegion("scroll ib-page", "main", el("div", { className: "l-top" }, newTaskBtn(), el("span", { className: "sp" }), notifTopCtrl(), chatTopCtrl(), mlTopCtrl(), themeButton(true), settingsButton(true)), searchBox, chips, usageStrip, noticeBox, mlCrownCtrl(), groups);
  const cardPage = inboxRegion("scroll ib-page", "page", pageBar(() => closeCard()), pane);
  const cmpPage = inboxRegion("scroll ib-page", "cmp", pageBar(() => closeComposer()), composerBox);
  root.append(listPage, cardPage, cmpPage);
  const slots = { listPage, cardPage, cmpPage, chips, groups, pane, tops: new Map() };
  inboxShowPage(slots, boardUi.compose ? cmpPage : listPage); return slots;
}
function inboxUpdateNarrow(model, slots) {
  const page = boardUi.compose ? slots.cmpPage : model.open ? slots.cardPage : slots.listPage;
  inboxPlaceScroll(slots, page, page === slots.cmpPage ? "cmp" : page === slots.listPage ? "list" : `card:${model.open.id}`);
  inboxShowPage(slots, page);
  syncFilterChips(slots.chips, model, boardUi.filter, (k) => setUi({ filter: k }));
  syncInboxList(slots, model, true);
  memoCard(slots.pane, model.open, {}, null, "blank");
}
registerLook("inbox", {
  mount: (root, mode) => (mode === "wide" ? inboxMountWide(root) : inboxMountNarrow(root)),
  update: (model, mode, slots) => (mode === "wide" ? inboxUpdateWide(model, slots) : inboxUpdateNarrow(model, slots)),
  search: () => true, cardOverlay: (mode) => mode === "narrow", toggleOpen: false,
});
