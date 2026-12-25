// Entomatica board page, arranging the board by hand: dragging a card up or down its list (or Alt with
// the up or down arrow on it), drawing a part of an open card as Settings sets it, and the menus of a
// lane's heading and a provider's pill, each ending with Settings….
//
// Adapted from Robert's own Entomatical board (r-spring/entomatical, the reference snapshot in this
// repository, imported from development/entomatica at 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee,
// GNU GPL version 3 by its LICENSE file):
//   media/board/arrange.js  (F197: laneBlocks, placeTile, dragTile and the
//                                                  pointer and key handlers)
//   src/extension.ts        (F198: featureSettingsQuery, as Settings… here)
// Changed: the order is a board pref kept by the command (order.js), with no time a card entered its
// lane; a tile's height, a lane's width, the open card's width and the New task window are not
// dragged, and a card's size is one choice in Settings (compact, normal or roomy) instead. The parts
// of an open card (F130 there, ten settings in VS Code) are one choice each in Settings: shown,
// collapsed or hidden. Alt+Up and Alt+Down work in every look, and dragging in
// Control Desk, Lanes, Inbox, Focus and Table. Dragging only ever reorders what is shown: as in the
// original, a card is dragged only within its lane, so no task's state changes, and nothing is
// started, stopped or queued. On Control Desk a queued card can also be dropped on an agent
// (looks/control.js), which only sets who will run it.

// ---- The order you set --------------------------------------------------------------------------

// A lane's order changes (null puts the lane back in its own order). The command keeps it for this
// board as ui.order, so every view of the board shows it.
function saveLayout(change) {
  if (!change || !change.order) return;
  const next = { ...boardUi.order };
  for (const [key, list] of Object.entries(change.order)) {
    if (Array.isArray(list) && list.length) next[key] = list;
    else delete next[key];
  }
  boardUi.order = BoardOrder.take(next);
  saveBoardPref("order", boardUi.order);
  render();
}
// A card's neighbours in its lane as drawn: the cards of the same parent.
function laneNeighbours(t) {
  const cards = cachedBoardModel?.byKey?.[columnOf(t)]?.cards || [], ids = new Set(cards.map((c) => c.id));
  const parentIn = (x) => (x.parentId && ids.has(x.parentId) ? x.parentId : "");
  const mine = parentIn(t);
  return cards.filter((x) => parentIn(x) === mine);
}
// Put a card just before or just after another of its lane. Every card of the lane, those a search
// hides too, keeps the place it has now.
function moveCard(t, beside, after, to, of) {
  const key = columnOf(t), all = (state.tasks || []).filter((x) => columnOf(x) === key);
  const list = BoardOrder.move(orderedCards(key, all), t, beside.n, after);
  if (!list) return;
  if (typeof clearLaneAnchor === "function") clearLaneAnchor(key);
  saveLayout({ order: { [key]: list } });
  announce(`Moved ${t.title} to place ${to + 1} of ${of}`);
}
function moveBy(t, by) {
  const list = laneNeighbours(t), i = list.findIndex((x) => x.id === t.id), to = i + by;
  if (i < 0 || !list[to]) return false;
  moveCard(t, list[to], by > 0, to, list.length);
  return true;
}
// ---- Dragging a card --------------------------------------------------------------------------------

// A card that can be dragged, in each layout that draws its cards as a list.
const DRAG_CARD = ":is(.col > .tile, .cd-col-list > .cd-card, .cd-col-list > .cd-pod, ul > .srow, tbody > tr.r)[data-id]";
// The cards of a list that a card can trade places with, each with the ones drawn under it. A list
// that mixes lanes (Up next in Focus, the table, Control Desk's first column) keeps them apart.
function laneBlocks(tile) {
  const lane = tile.dataset.status, tiles = [...tile.parentElement.children].filter((n) => n.matches(DRAG_CARD) && n.dataset.status === lane), ids = new Set(tiles.map((n) => n.dataset.id));
  const parentOf = (n) => { const p = renderTasksById.get(n.dataset.id)?.parentId; return p && ids.has(p) ? p : ""; };
  const blocks = [], own = parentOf(tile);
  let under = new Set();
  for (const n of tiles) {
    const id = n.dataset.id, parent = parentOf(n);
    if (parent === own) { blocks.push([n]); under = new Set([id]); }
    else if (parent && under.has(parent) && blocks.length) { blocks.at(-1).push(n); under.add(id); }
  }
  return blocks;
}
function placeTile(blocks, from, to) {
  const t = renderTasksById.get(blocks[from]?.[0]?.dataset.id), beside = renderTasksById.get(blocks[to]?.[0]?.dataset.id);
  if (!t || !beside || from === to) return;
  moveCard(t, beside, to > from, to, blocks.length);
}
const dragWithin = (n, min, max) => Math.max(min, Math.min(max, n));
function dragTile(tile, from) {
  // With its order not to be dragged (Settings, card.drag), a card has nothing to trade places with.
  const blocks = laneBlocks(tile).filter((b) => partOn("card.drag") || b[0] === tile), mine = blocks.findIndex((b) => b[0] === tile);
  // The agents of Control Desk, for a queued card, which can be dropped on one (looks/control.js).
  const docks = typeof dockTargets === "function" ? dockTargets(tile) : null;
  if (mine < 0 || (blocks.length < 2 && !docks)) return null;
  const lane = tile.parentElement, scroller = tile.closest("[data-scroll]"), scale = uiScale(), scrolled = scroller ? scroller.scrollTop : 0;
  lane.classList.add("arranging");
  const boxes = blocks.map((b) => ({ top: b[0].getBoundingClientRect().top, bottom: b.at(-1).getBoundingClientRect().bottom }));
  const own = boxes[mine], span = own.bottom - own.top + (boxes.length > 1 ? boxes[1].top - boxes[0].bottom : 0), side = lane.getBoundingClientRect();
  const slide = (block, by, across = 0) => { for (const n of block) n.style.transform = by || across ? `translate(${across / scale}px, ${by / scale}px)` : ""; };
  for (const n of blocks[mine]) n.classList.add("lifted");
  let x = from.x, y = from.y, to = mine, frame;
  const place = () => {
    // Outside its own list, a card that an agent can take follows the pointer.
    if (docks && (docks.over(x, y) || x < side.left || x > side.right || y < boxes[0].top || y > boxes.at(-1).bottom)) {
      to = mine;
      blocks.forEach((block, i) => (i === mine ? slide(block, y - from.y, x - from.x) : slide(block, 0)));
      return;
    }
    const by = dragWithin(y - from.y + ((scroller ? scroller.scrollTop : 0) - scrolled) * scale, boxes[0].top - own.top, boxes.at(-1).bottom - own.bottom);
    to = mine;
    boxes.forEach((box, i) => {
      if (i === mine) { slide(blocks[i], by); return; }
      const middle = (box.top + box.bottom) / 2, up = i > mine && own.bottom + by > middle, down = i < mine && own.top + by < middle;
      to += up ? 1 : down ? -1 : 0; slide(blocks[i], up ? -span : down ? span : 0);
    });
  };
  // The board scrolls while the tile is held near its top or bottom.
  const creep = () => {
    frame = requestAnimationFrame(creep);
    if (!scroller) return;
    const view = scroller.getBoundingClientRect(), was = scroller.scrollTop;
    if (y < view.top + 32) scroller.scrollTop -= 8; else if (y > view.bottom - 32) scroller.scrollTop += 8;
    if (scroller.scrollTop !== was) place();
  };
  frame = requestAnimationFrame(creep);
  return {
    move: (e) => { x = e.clientX; y = e.clientY; place(); },
    end: (done) => {
      const dropped = docks?.end(done, x, y);
      cancelAnimationFrame(frame); lane.classList.remove("arranging");
      for (const block of blocks) { slide(block, 0); for (const n of block) n.classList.remove("lifted"); }
      if (done && !dropped) placeTile(blocks, mine, to);
    },
  };
}
// Press on a card anywhere but a button or a box, and move up or down. Moving sideways over its text
// still selects it (except a queued card on Control Desk, which can go to an agent), a plain click
// still opens it, and Escape gives the drag up.
let dragPressed = null, dragGesture = null, dragJustEnded = false;
boardRoot.addEventListener("pointerdown", (e) => {
  dragPressed = null;
  if (e.button !== 0 || e.pointerType === "touch" || openMenuEl) return;
  const tile = e.target.closest?.(DRAG_CARD);
  if (!tile || e.target.closest("button:not(.tt), select, input, textarea, label, summary, a, pre, .card[data-task], .cd-pod-kids")) return;
  dragPressed = { node: tile, at: { x: e.clientX, y: e.clientY } };
});
boardRoot.addEventListener("pointermove", (e) => {
  if (dragGesture) { dragGesture.move(e); return; }
  if (!dragPressed) return;
  if (!(e.buttons & 1)) { dragPressed = null; return; }
  const dx = Math.abs(e.clientX - dragPressed.at.x), dy = Math.abs(e.clientY - dragPressed.at.y);
  const anyWay = typeof dockable === "function" && dockable(dragPressed.node);
  if (anyWay ? Math.max(dx, dy) < 6 : dy < 6 || dy <= dx) { if (dx >= 6 && getSelection()?.toString()) dragPressed = null; return; }
  const { node, at } = dragPressed; dragPressed = null;
  if (!node.isConnected) return;
  dragGesture = dragTile(node, at);
  if (!dragGesture) return;
  getSelection()?.removeAllRanges(); boardRoot.setPointerCapture(e.pointerId); boardRoot.dataset.gesture = "move"; dragGesture.move(e);
});
function endDrag(done) {
  dragPressed = null;
  if (!dragGesture) return;
  const ended = dragGesture; dragGesture = null; delete boardRoot.dataset.gesture;
  // The click that ends a drag does not open the card.
  dragJustEnded = true; setTimeout(() => { dragJustEnded = false; }, 0);
  ended.end(done);
}
boardRoot.addEventListener("pointerup", () => endDrag(true));
for (const type of ["pointercancel", "lostpointercapture"]) boardRoot.addEventListener(type, () => endDrag(false));
window.addEventListener("blur", () => endDrag(false));
window.addEventListener("click", (e) => { if (dragJustEnded) { e.preventDefault(); e.stopPropagation(); } }, true);
window.addEventListener("keydown", (e) => {
  if (dragGesture && e.key === "Escape") { e.preventDefault(); e.stopPropagation(); endDrag(false); return; }
  if (!partOn("keys.reorder") || !e.altKey || e.ctrlKey || e.metaKey || e.shiftKey || (e.key !== "ArrowUp" && e.key !== "ArrowDown")) return;
  const node = document.activeElement;
  if (openMenuEl || typingInBox(node)) return;
  const found = summaryAt(node);
  if (!found) return;
  e.preventDefault();
  moveBy(found.t, e.key === "ArrowUp" ? -1 : 1);
}, true);

// ---- How much a card in Lanes shows ----------------------------------------------------------------

// A roomy tile shows more of what its session last said, or its prompt before it has said anything.
function arrangeTile(tile, t) {
  if (partValue("card.size") !== "roomy" || t.said) return tile;
  const line = tile.querySelector(":scope > .ln"), first = (line?.textContent || "").trim(), text = (t.line || t.prompt || "").trim();
  const more = text.startsWith(first) ? text.slice(first.length).trim() : text;
  if (more && line) line.after(el("p", { className: "t-more", textContent: more }));
  return tile;
}

// ---- The parts of an open card ---------------------------------------------------------------------

// A part drawn as Settings sets it: as it is, folded under its heading until clicked, or not at all.
// A part that is already one fold, such as the prompt, stays as it is when collapsed.
const partsOpen = new Set();
function cardPart(id, sec, t) {
  if (!sec) return null;
  const how = partValue(id);
  if (how === "hidden") return null;
  if (how !== "collapsed") return sec;
  const h3 = sec.querySelector(":scope > h3"), rest = [...sec.childNodes].filter((n) => n !== h3);
  if (rest.length === 1 && rest[0].tagName === "DETAILS") return sec;
  const label = h3 || el("h3", { textContent: PARTS.get(id)?.name || id });
  sec.replaceChildren(withToggle(el("details", { className: "part-fold" }, el("summary", { title: "Expand or collapse this section of the card." }, label), ...rest), partsOpen, `${id}:${t.id}`));
  return sec;
}

// ---- Settings… and the menus of a lane's heading and a provider's pill ----------------------------

// Settings, at the parts of the board it is asked from (settings.js).
const settingsItem = (group, title) => button("Settings…", () => openSettings(group), title);
const laneMenuItems = () => [settingsItem("card", "How much a card shows, and in what order"),
  button("Parts of an open card…", () => openSettings("open"), "Show, collapse or hide each part of an open card")];
function pillMenuItems(key) {
  const name = PROVIDER_NAMES[key] || "Terminal", on = boardUi.provider === key, items = [];
  // A click on the pill opens Accounts on this provider (shell.js), so the board's filter is here.
  items.push(button(on ? "Show every provider" : `Show only ${name}`, () => setUi({ provider: on ? "" : key }),
    on ? "Show every provider’s tasks on the board again" : `Show only ${name}’s tasks on the board`));
  if (key !== "none") items.push(button("Accounts…", () => toggleAccounts(true, key), `${name}’s sign-ins, how much of each is used and the tasks running on each`),
    button("Usage meters…", () => openMeters(key), `Choose which of ${name}’s usage meters are shown`));
  items.push(settingsItem("strip", "What this strip shows, and its menus"));
  return items;
}
// The lane a heading, a folded lane or a lane's counter belongs to, in Lanes.
function laneKeyOf(node) {
  const hit = node?.closest?.(".col-h, .rail, .ctr");
  if (!hit || !hit.closest('.vs[data-look="lanes"]')) return "";
  const key = hit.closest("[data-lane]")?.dataset.lane || hit.dataset.tab || String(hit.dataset.focusKey || "").replace(/^(grp|tab):/, "");
  return STATUS_INFO[key] ? key : "";
}
// What a right-click, or the menu key, opens on something other than a task: a provider's pill or a
// lane's heading. Undefined elsewhere, which leaves the editor's own menu.
function boardMenuAt(node) {
  const pill = node?.closest?.(".up-pill[data-provider]");
  if (pill && partOn("strip.pillMenu") && !pill.classList.contains("slots-pill") && !pill.classList.contains("task-pill")) {
    const key = pill.dataset.provider;
    return { anchor: pill, items: pillMenuItems(key), label: `${PROVIDER_NAMES[key] || "Terminal"} menu` };
  }
  const key = laneKeyOf(node);
  if (key) return { anchor: node.closest(".col-h, .rail, .ctr"), items: laneMenuItems(), label: `${STATUS_INFO[key].word} menu` };
  return undefined;
}
