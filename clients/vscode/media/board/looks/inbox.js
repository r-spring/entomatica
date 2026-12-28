// Entomatica board, Inbox look: grouped status list + side-by-side inspector (or stacked pages when narrow).
// Adapted from r-spring/entomatical (development/entomatica at 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee,
// GNU GPL version 3 by its LICENSE file): media/board/looks/inbox.js
// Changed: uses shared syncSummaryList() and drops dead archive/feature shims.
const inboxRegion = (cls, key, ...kids) => el("div", { cls, data: { scroll: key } }, kids);
const inboxNone = (text) => el("p", { cls: "none", text });
function inboxSelectHint(model) {
  const nextWait = model.byKey["needs-input"].cards[0], nextReview = model.byKey.review.cards[0];
  const lead = nextWait || nextReview;
  const cta = lead ? button(nextWait ? "Open next waiting" : "Open next review", () => openCard(lead.id), `Open #${lead.n}: ${lead.title}`, "b-pri") : null;
  return el("div", { cls: "ib-empty" },
    el("h3", { text: "Select a task to inspect" }),
    el("p", { text: "Choose any task in the list to view its prompt, latest reply, changed files, and actions here. Opening details never starts or runs anything." }),
    cta ? el("div", { cls: "acts" }, cta) : null,
    el("p", { cls: "muted", text: "Shortcuts: J / K move between tasks, Enter opens details." }));
}

function syncInboxList(slots, model, narrow) {
  const map = slots.groupMap || (slots.groupMap = new Map()), nodes = [];
  for (const g of groupsFor(model, boardUi.filter)) {
    if (!g.cards.length) continue;
    let rec = map.get(g.key);
    if (!rec) {
      const plainHead = groupHead(g.key, 0), toggleHead = g.key === "done" ? groupHead("done", 0, () => setUi({ doneOpen: !boardUi.doneOpen }), false) : null, toggleBtn = toggleHead?.querySelector("button") || null;
      map.set(g.key, rec = { ul: el("ul", { cls: narrow ? "srows rows" : "srows" }), plainHead, plainBadge: plainHead.querySelector(".count"),
        toggleHead, toggleBtn, toggleBadge: toggleHead?.querySelector(".count") || null, toggleIcon: toggleBtn?.lastElementChild || null, toggleOpen: false });
    }
    const c = String(g.all.length);
    if (g.key !== "done" || boardUi.filter === "done") { setText(rec.plainBadge, c); syncSummaryList(rec.ul, model, g.cards, { narrow }); nodes.push(rec.plainHead, rec.ul); continue; }
    setText(rec.toggleBadge, c); syncDoneToggle(rec, !!boardUi.doneOpen, "toggleBtn", "toggleOpen", "toggleIcon"); nodes.push(rec.toggleHead);
    if (boardUi.doneOpen) { syncSummaryList(rec.ul, model, g.cards, { narrow }); nodes.push(rec.ul); }
  }
  syncChildren(slots.groups, nodes.length ? nodes : model.empty
    ? [narrow && !model.setup ? (slots.listEmptyEl || (slots.listEmptyEl = emptyState())) : (slots.listNoCardsEl || (slots.listNoCardsEl = inboxNone("No cards.")))]
    : model.tasks.length ? [slots.listNoMatchEl || (slots.listNoMatchEl = inboxNone("No cards match."))] : []);
}

function inboxPlaceScroll(slots, region, view) {
  if (slots.view === view) return;
  if (slots.region) slots.tops.set(slots.view, slots.region.scrollTop);
  slots.view = view; slots.region = region;
  const top = slots.tops.get(view) || 0;
  queueMicrotask(() => { region.scrollTop = region._scrollTop = top; });
}

registerLook("inbox", {
  mount(root, mode) {
    const groups = el("div", { cls: "ib-groups" }), pane = el("div", { cls: "ib-card" }), tops = new Map();
    if (mode === "wide") {
      const navItems = new Map(), cmp = el("div", { cls: "ib-cmp" }, composerBox), insp = inboxRegion("ib-insp", "insp", cmp, pane);
      const nav = el("ul", { cls: "ib-nav" }, ["all", ...STATUS_ORDER].map((k) => {
        const badge = countBadge(0), b = el("button", { title: k === "all" ? STATUS_TIPS.all : `Show only ${STATUS_INFO[k].word} cards. ${STATUS_TIPS[k] || ""}`.trim(), data: { filter: k, focusKey: `nav:${k}` }, attr: { "aria-pressed": "false" }, onclick: () => setUi({ filter: k }) },
          k === "all" ? icon("filter") : statusIcon(k), el("span", { text: k === "all" ? "All cards" : STATUS_INFO[k].word }), badge);
        navItems.set(k, { b, badge }); return el("li", {}, b);
      }));
      root.append(el("div", { cls: "ib" }, el("nav", { cls: "ib-rail", ariaLabel: "Board" }, newTaskBtn(), nav, usageRail),
        inboxRegion("ib-list", "list", el("div", { cls: "ib-find" }, searchBox, noticeBox), groups), insp));
      showLayer(cmp, boardUi.compose); showLayer(pane, !boardUi.compose);
      return { navItems, groups, insp, cmp, pane, tops };
    }
    const chips = el("div", { cls: "ib-chips" });
    const pages = [inboxRegion("scroll ib-page", "main", el("div", { cls: "l-top" }, newTaskBtn()), searchBox, chips, usageStrip, noticeBox, groups),
      inboxRegion("scroll ib-page", "page", pageBar(() => closeCard()), pane), inboxRegion("scroll ib-page", "cmp", pageBar(() => closeComposer()), composerBox)];
    root.append(...pages); pages.forEach((p) => showLayer(p, p === (boardUi.compose ? pages[2] : pages[0])));
    return { pages, chips, groups, pane, tops };
  },
  update(model, mode, slots) {
    const wide = mode === "wide";
    if (wide) {
      inboxPlaceScroll(slots, slots.insp, boardUi.compose ? "cmp" : `card:${model.open?.id ?? ""}`);
      showLayer(slots.cmp, boardUi.compose); showLayer(slots.pane, !boardUi.compose);
      for (const [k, { b, badge }] of slots.navItems) {
        const on = boardUi.filter === k;
        setCls(b, [k === "all" ? "" : STATUS_INFO[k].cls, on ? "on" : ""].filter(Boolean).join(" "));
        setAttr(b, "aria-pressed", String(on)); setText(badge, String(model.counts[k]));
      }
    } else {
      const [listPage, cardPage, cmpPage] = slots.pages, page = boardUi.compose ? cmpPage : model.open ? cardPage : listPage;
      inboxPlaceScroll(slots, page, page === cmpPage ? "cmp" : page === listPage ? "list" : `card:${model.open.id}`);
      slots.pages.forEach((p) => showLayer(p, p === page));
      syncFilterChips(slots.chips, model, boardUi.filter, (k) => setUi({ filter: k }));
    }
    syncInboxList(slots, model, !wide);
    const nextId = model.byKey["needs-input"].cards[0]?.id || model.byKey.review.cards[0]?.id || "";
    const fk = wide ? (model.empty && !model.setup ? "empty" : model.tasks.length ? `select:${model.counts["needs-input"]}:${nextId}` : "blank") : "blank";
    memoCard(slots.pane, model.open, {}, wide ? () => (model.empty && !model.setup ? [emptyState()] : model.tasks.length ? [inboxSelectHint(model)] : []) : null, fk);
  },
  search: () => true, cardOverlay: (mode) => mode === "narrow", toggleOpen: false,
});
