// Entomatica board, Focus look: waiting card as hero, side list of remaining cards, and docked composer.
// Adapted from r-spring/entomatical (development/entomatica at 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee,
// GNU GPL version 3 by its LICENSE file): media/board/looks/focus.js
// Changed: dock shows current agent/place/permission settings; uses shared syncSummaryList() and drops dead shims.
const FOCUS_COUNTS = [["queued", "queued"], ["running", "running"], ["review", "to review"], ["needs-input", "need you"]];
const FOCUS_SIDE_GROUPS = ["queued", "running", "done"];

function focusPager(model, at) {
  const q = model.queue.length, step = (by) => setUi({ sel: null, idx: (Math.max(at, 0) + by + q) % q });
  const nav = (lbl, ic, by, fk, title) => { const b = Object.assign(iconButton(lbl, ic, () => step(by)), { disabled: !q, title }); b.dataset.focusKey = fk; return b; };
  const tip = at >= 0 ? `${at + 1} of ${q} waiting on you` : "Not waiting on you";
  return el("span", { cls: "pager" }, nav("Previous card", "cl", -1, "pager:prev", "Show the previous card waiting for your attention."),
    el("span", { text: at >= 0 ? `${at + 1} / ${q}` : "Other", title: tip }),
    nav("Next card", "right", 1, "pager:next", "Show the next card waiting for your attention."));
}

function focusQuestionLead(cur, model, at) {
  const { main, stop } = cardActions(cur, false);
  return el("div", { cls: "f-lead" },
    el("div", { cls: "f-lead-top" },
      ageSpan(cur.statusAt || cur.updatedAt, "wait"),
      el("span", { cls: "f-lead-title", text: `#${cur.n} ${cur.title}`, title: cur.title }),
      focusPager(model, at)),
    el("p", { cls: "f-question", text: eaQuestion(cur) }),
    el("div", { cls: "acts f-lead-acts" }, main, stop, moreButton(cur, true)));
}

function updateFocusBody(model, mode, slots) {
  if (!model.tasks.length) { syncEmptyArchive(slots, model); return; }
  if (model.none && !model.open) { syncChildren(slots.body, [slots.noneEl || (slots.noneEl = el("p", { cls: "none", text: "No cards match." }))]); return; }
  let f = slots.fState;
  if (!f) {
    const firstCol = el("div", { cls: "f-col" }), secondCol = el("div", { cls: "f-col" }), upNextBadge = countBadge(0), side = new Map();
    for (const key of FOCUS_SIDE_GROUPS) {
      const head = key === "done" ? groupHead("done", 0, () => setUi({ doneOpen: !boardUi.doneOpen }), false) : groupHead(key, 0);
      const btn = key === "done" ? head.querySelector("button") : null;
      side.set(key, { head, badge: head.querySelector(".count"), btn, chev: btn?.lastElementChild || null, open: false, ul: el("ul", { cls: "srows rows" }) });
    }
    f = slots.fState = { grid: el("div", { cls: "f-grid" }, firstCol, secondCol), firstCol, secondCol, side, heroCache: null, upNextBadge, upNextUl: el("ul", { cls: "srows rows" }),
      upNextHead: el("h3", { cls: "grp" }, el("span", { text: "Up next" }), upNextBadge),
      idle: el("div", { cls: "f-idle" }, el("h3", { text: "Nothing waits on you" }), el("p", { text: "Open a card from the lists to see it here." })) };
  }
  const q = model.queue.length, cur = model.open || (q ? model.queue[((boardUi.idx % q) + q) % q] : null);
  let lead = f.idle;
  if (cur) {
    const at = model.queue.indexOf(cur), pSig = `${at}/${q}`, agent = !!BoardAgents.sig(cur.id), sSig = agent ? "" : summarySig(cur);
    const asking = !agent && !!eaQuestion(cur);
    const opts = asking ? { brief: true, nohead: true, pagerSig: pSig, sSig } : { brief: true, pager: focusPager(model, at), pagerSig: pSig, sSig };
    const sig = `${asking ? "ask" : "std"}|${openCardSig(cur, { brief: true, nohead: asking, pagerSig: pSig, sSig })}`, prev = f.heroCache;
    if (prev && prev.id === cur.id && prev.sig === sig) { lead = prev.node; noteVisibleCard(cur); }
    else if (prev && prev.id === cur.id && prev.asking === asking && !prev.agent && !agent && prev.inner && typeof patchOpenCard === "function"
      && patchOpenCard(prev.inner, cur, opts)) {
      if (asking && prev.leadEl) { const nextLead = focusQuestionLead(cur, model, at); prev.leadEl.replaceWith(nextLead); prev.leadEl = nextLead; }
      prev.sig = sig; lead = prev.node;
    } else {
      const inner = card(cur, opts), leadEl = asking ? focusQuestionLead(cur, model, at) : null;
      lead = el("article", { cls: asking ? "hero f-asking" : "hero" }, leadEl, inner);
      f.heroCache = { id: cur.id, sig, node: lead, inner, leadEl, asking, agent };
    }
  } else f.heroCache = null;
  const first = [lead], restQueue = model.queue.filter((t) => t !== cur), second = [];
  if (restQueue.length) { setText(f.upNextBadge, String(restQueue.length)); syncSummaryList(f.upNextUl, model, restQueue, { narrow: true }); first.push(f.upNextHead, f.upNextUl); }
  for (const key of FOCUS_SIDE_GROUPS) {
    const group = model.byKey[key], rec = f.side.get(key), rest = group.cards.filter((t) => t !== cur);
    setText(rec.badge, String(group.all.length)); rec.head.classList.toggle("zero", !group.all.length);
    if (key === "done") syncDoneToggle(rec, !!boardUi.doneOpen, "btn", "open", "chev");
    second.push(rec.head);
    if ((key !== "done" || boardUi.doneOpen) && rest.length) { syncSummaryList(rec.ul, model, rest, { narrow: true }); second.push(rec.ul); }
  }
  if (mode === "narrow") syncChildren(slots.body, [...first, ...second]);
  else if (!partOn("focus.side")) syncChildren(slots.body, first);
  else { syncChildren(f.firstCol, first); syncChildren(f.secondCol, second); syncChildren(slots.body, [f.grid]); }
}

const paintFocusDock = (slots) => { slots.dock.classList.toggle("open", boardUi.compose); showLayer(slots.mini, !boardUi.compose); showLayer(slots.panel, boardUi.compose); };
registerLook("focus", {
  mount(root, mode) {
    const wide = mode === "wide", countMap = new Map(), body = el("div", { cls: "f-body" });
    const counts = el("div", { cls: "f-counts" }, FOCUS_COUNTS.map(([key, word]) => { const b = el("b", { text: "0" }), span = el("span", { cls: `f-ct ${STATUS_INFO[key].cls} zero` }, b, el("span", { text: word })); countMap.set(key, { span, b }); return span; }));
    const settingsText = wide ? el("span") : null, settings = wide ? el("button", { cls: "dock-set", ariaLabel: "Task settings", onclick: () => openComposer() }, settingsText, icon("up")) : null;
    const mini = el("div", { cls: "dock-mini" }, el("button", { cls: "newbar task-btn", title: "Open the New task form to create and start (or queue) a task (shortcut: N).", data: { focusKey: "new" }, onclick: () => openComposer() }, el("span", { text: "New task" })), settings ? el("span", { cls: "sp" }) : null, settings);
    const panel = el("div", { cls: "dock-panel" }, composerBox), dock = el("div", { cls: "dock", data: { scroll: "dock" } }, mini, panel);
    const slots = { countMap, body, dock, mini, panel, settings, settingsText };
    root.append(el("div", { cls: "scroll f-main", data: { scroll: "main" } }, el("div", { cls: wide ? "f-sum" : "l-top" }, counts), usageStrip, noticeBox, body), dock);
    paintFocusDock(slots);
    return slots;
  },
  update(model, mode, slots) {
    for (const [key, rec] of slots.countMap) { const n = model.counts[key]; rec.span.classList.toggle("zero", !n); setText(rec.b, String(n)); }
    updateFocusBody(model, mode, slots); paintFocusDock(slots);
  },
  sync(_mode, slots) {
    if (!slots.settings) return;
    const picks = [providerBox, placeBox, permissionBox].filter((b) => b.selectedIndex >= 0 && (b !== permissionBox || b.value));
    const words = picks.map((b) => b.options[b.selectedIndex].textContent), title = words.join(" · "), sig = `${title}|${permissionBox.value === "bypass" ? 1 : 0}`;
    if (slots.lastDockSig === sig) return;
    slots.lastDockSig = sig; slots.settings.title = title;
    slots.settingsText.replaceChildren(...picks.flatMap((b, i) => [i ? " · " : null, b === permissionBox && b.value === "bypass" ? el("span", { cls: "warn", text: words[i] }) : words[i]].filter((x) => x !== null)));
  },
  search: () => false, cardOverlay: () => false, toggleOpen: false,
});
