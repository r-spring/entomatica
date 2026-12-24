// Carried over from Robert's own Entomatical board (the reference snapshot in this repository, imported from
// Entomatical's development/entomatica at 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee, GNU GPL version 3 by its LICENSE file):
//   media/board/looks/focus.js
// Changed: the dock names the agent and where a new task opens, which are this project's run settings.
// Entomatical board, Focus look: waiting card as hero, side list of remaining cards, and docked composer.
const FOCUS_COUNT_WORDS = { queued: { textContent: "queued" }, running: { textContent: "running" }, review: { textContent: "to review" }, "needs-input": { textContent: "need you" } };
const FOCUS_SIDE_GROUPS = ["queued", "running", "done"];

function syncFocusCounts(slots, model) {
  if (!slots.countMap) {
    slots.countMap = new Map();
    slots.counts.replaceChildren(...Object.entries(FOCUS_COUNT_WORDS).map(([key, word]) => {
      const b = el("b", { textContent: "0" }), span = el("span", { className: `f-ct ${STATUS_INFO[key].cls} zero` }, b, el("span", word));
      slots.countMap.set(key, { span, b });
      return span;
    }));
  }
  for (const [key, rec] of slots.countMap) {
    const n = model.counts[key];
    rec.span.classList.toggle("zero", !n);
    setText(rec.b, String(n));
  }
}
function focusCurrent(model) {
  const q = model.queue.length;
  return model.open || (q ? model.queue[((boardUi.idx % q) + q) % q] : null);
}
function focusPager(model, at) {
  const q = model.queue.length, step = (by) => setUi({ sel: null, idx: (Math.max(at, 0) + by + q) % q });
  const prev = Object.assign(iconButton("Previous card", "cl", () => step(-1)), { disabled: q === 0, title: "Show the previous card waiting for your attention." });
  const next = Object.assign(iconButton("Next card", "right", () => step(1)), { disabled: q === 0, title: "Show the next card waiting for your attention." });
  prev.dataset.focusKey = "pager:prev"; next.dataset.focusKey = "pager:next";
  return el("span", { className: "pager" }, prev, el("span", { textContent: at >= 0 ? `${at + 1} of ${q} waiting on you` : "Not waiting on you" }), next);
}
function ensureFocusState(slots) {
  if (slots.fState) return slots.fState;
  const firstCol = el("div", { className: "f-col" }), secondCol = el("div", { className: "f-col" }), grid = el("div", { className: "f-grid" }, firstCol, secondCol);
  const idle = el("div", { className: "f-idle" }, el("h3", { textContent: "Nothing waits on you" }), el("p", { textContent: "Open a card from the lists to see it here." }));
  const upNextBadge = countBadge(0), upNextHead = withFeatureSettings("order", el("h3", { className: "grp" }, el("span", { textContent: "Up next" }), upNextBadge));
  const upNextUl = el("ul", { className: "srows rows" }), side = new Map();
  for (const key of FOCUS_SIDE_GROUPS) {
    const ul = el("ul", { className: "srows rows" }), head = key === "done" ? groupHead("done", 0, () => setUi({ doneOpen: !boardUi.doneOpen }), false) : groupHead(key, 0);
    const btn = key === "done" ? head.querySelector("button") : null;
    side.set(key, { head, badge: head.querySelector(".count"), btn, chev: btn?.lastElementChild || null, open: false, ul, archEl: null, archSig: "" });
  }
  return (slots.fState = { grid, firstCol, secondCol, idle, upNextHead, upNextBadge, upNextUl, side, heroCache: null });
}
function syncFocusRows(ul, model, tasks) {
  const trees = localTreeLayout(tasks, model.treeIndex);
  reconcileKeyed(ul, tasks, (t) => t.id, (t) => { const tr = trees.get(t.id); return summarySig(t, { narrow: true, kid: (tr?.depth || 0) > 0, tree: tr }); },
    (t) => { const tr = trees.get(t.id); return summaryRow(summaryOf(t), { narrow: true, kid: (tr?.depth || 0) > 0, tree: tr }); });
}
function updateFocusBody(model, mode, slots) {
  if (!model.tasks.length) { syncEmptyArchive(slots, model); return; }
  const f = ensureFocusState(slots), cur = focusCurrent(model);
  let lead;
  if (cur) {
    const at = model.queue.indexOf(cur), sig = openCardSig(cur, { brief: true, pagerSig: `${at}/${model.queue.length}` }), prev = f.heroCache;
    if (prev && prev.id === cur.id && prev.sig === sig) {
      lead = prev.node;
      noteVisibleCard(cur);
    } else {
      lead = el("article", { className: "hero" }, card(cur, { brief: true, pager: focusPager(model, at) }));
      f.heroCache = { id: cur.id, sig, node: lead };
    }
  } else { f.heroCache = null; lead = f.idle; }
  const first = [lead], restQueue = model.queue.filter((t) => t !== cur);
  if (restQueue.length) { setText(f.upNextBadge, String(restQueue.length)); syncFocusRows(f.upNextUl, model, restQueue); first.push(f.upNextHead, f.upNextUl); }
  const second = [];
  for (const key of FOCUS_SIDE_GROUPS) {
    const group = model.byKey[key], rec = f.side.get(key), rest = group.cards.filter((t) => t !== cur);
    setText(rec.badge, String(group.cards.length));
    rec.head.classList.toggle("zero", !group.cards.length);
    if (key !== "done") { second.push(rec.head); if (rest.length) { syncFocusRows(rec.ul, model, rest); second.push(rec.ul); } continue; }
    const open = !!boardUi.doneOpen;
    syncDoneToggle(rec, open, "btn", "open", "chev");
    second.push(rec.head);
    if (open) {
      if (rest.length) { syncFocusRows(rec.ul, model, rest); second.push(rec.ul); }
      const archEl = cachedArchivedRuns(rec);
      if (archEl) second.push(archEl);
    }
  }
  if (mode === "narrow") syncChildren(slots.body, [...first, ...second]);
  else { syncChildren(f.firstCol, first); syncChildren(f.secondCol, second); syncChildren(slots.body, [f.grid]); }
}
function paintFocusDock(slots) {
  slots.dock.classList.toggle("open", boardUi.compose);
  showLayer(slots.mini, !boardUi.compose); showLayer(slots.panel, boardUi.compose);
}
function paintDockSettings(slots) {
  const picks = [providerBox, placeBox, permissionBox].filter((box) => box.selectedIndex >= 0 && (box !== permissionBox || box.value));
  const words = picks.map((box) => box.options[box.selectedIndex].textContent), title = words.join(" · "), sig = `${title}|${permissionBox.value === "bypass" ? 1 : 0}`;
  if (slots.lastDockSettingsSig === sig) return;
  slots.lastDockSettingsSig = sig; slots.settings.title = title;
  slots.settingsText.replaceChildren(...picks.flatMap((box, i) => [i ? " · " : null, box === permissionBox && box.value === "bypass" ? el("span", { className: "warn", textContent: words[i] }) : words[i]].filter((x) => x !== null)));
}

registerLook("focus", {
  mount(root, mode) {
    const wide = mode === "wide", counts = withFeatureSettings("statusColors", el("div", { className: "f-counts" })), body = el("div", { className: "f-body" });
    const head = el("div", { className: wide ? "f-sum" : "l-top" }, counts, el("span", { className: "sp" }), notifTopCtrl(), chatTopCtrl(), mlTopCtrl(), themeButton(!wide), settingsButton(!wide));
    const main = el("div", { className: "scroll f-main", data: { scroll: "main" } }, head, usageStrip, noticeBox, mlCrownCtrl(), body);
    const newbar = withFeatureSettings("autoStart", el("button", { className: "newbar task-btn", title: "Open the New task form to create and start (or queue) a task (shortcut: N).", data: { focusKey: "new" }, onclick: () => openComposer() }, el("span", { textContent: "New task" })));
    const settingsText = wide ? el("span") : null;
    const settings = wide ? withFeatureSettings("newTask", el("button", { className: "dock-set", ariaLabel: "Task settings", onclick: () => openComposer() }, settingsText, icon("up"))) : null;
    const mini = el("div", { className: "dock-mini" }, newbar, settings ? el("span", { className: "sp" }) : null, settings), panel = el("div", { className: "dock-panel" }, composerBox);
    const dock = el("div", { className: "dock", data: { scroll: "dock" } }, mini, panel);
    root.append(main, dock);
    const slots = { counts, body, dock, mini, panel, settings, settingsText };
    paintFocusDock(slots);
    return slots;
  },
  update(model, mode, slots) { syncFocusCounts(slots, model); updateFocusBody(model, mode, slots); paintFocusDock(slots); },
  sync(mode, slots) { if (slots.settings) paintDockSettings(slots); },
  search: () => false, cardOverlay: () => false, toggleOpen: false,
});
