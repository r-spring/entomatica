// Entomatica board page, arranging the board by hand: dragging a card up or down its list (or Alt with
// the up or down arrow on it), how much a card in Lanes shows, which parts an open card shows, and the
// menus of a lane's heading and a provider's pill, each ending with Settings….
//
// Adapted from Robert's own Entomatical board (r-spring/entomatical, the reference snapshot in this
// repository, imported from development/entomatica at 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee,
// GNU GPL version 3 by its LICENSE file):
//   media/board/arrange.js  (F197: laneBlocks, placeTile, dragTile and the
//                                                  pointer and key handlers)
//   src/extension.ts        (F198: featureSettingsQuery, as Settings… here)
// Changed: the order is a board pref kept by the command (order.js), with no time a card entered its
// lane; a tile's height, a lane's width, the open card's width and the New task window are not
// dragged, and a card's size is one choice in Controls (compact, normal or roomy) instead. The parts
// of an open card (F130 there, ten settings in VS Code) are one choice each in Controls, kept for
// this board: shown, collapsed or hidden. Alt+Up and Alt+Down work in every look, and dragging in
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
  const blocks = laneBlocks(tile), mine = blocks.findIndex((b) => b[0] === tile);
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
  if (!e.altKey || e.ctrlKey || e.metaKey || e.shiftKey || (e.key !== "ArrowUp" && e.key !== "ArrowDown")) return;
  const node = document.activeElement;
  if (openMenuEl || typingInBox(node)) return;
  const found = summaryAt(node);
  if (!found) return;
  e.preventDefault();
  moveBy(found.t, e.key === "ArrowUp" ? -1 : 1);
}, true);

// ---- How much a card in Lanes shows ----------------------------------------------------------------

const CARD_SIZES = [["compact", "Compact · its title, one line and its buttons"], ["normal", "Normal"], ["roomy", "Roomy · more of what it last said, or its prompt"]];
function takeCardSize(value) {
  boardUi.cardSize = value === "compact" || value === "roomy" ? value : "";
  boardRoot.dataset.cardSize = boardUi.cardSize || "normal";
}
function setCardSize(value) {
  takeCardSize(value);
  saveBoardPref("card-size", boardUi.cardSize || "normal");
  render();
}
// A roomy tile shows more of what its session last said, or its prompt before it has said anything.
function arrangeTile(tile, t) {
  if (boardUi.cardSize !== "roomy" || t.said) return tile;
  const line = tile.querySelector(":scope > .ln"), first = (line?.textContent || "").trim(), text = (t.line || t.prompt || "").trim();
  const more = text.startsWith(first) ? text.slice(first.length).trim() : text;
  if (more && line) line.after(el("p", { className: "t-more", textContent: more }));
  return tile;
}

// ---- The parts of an open card ---------------------------------------------------------------------

// Each part, the words Controls shows for it, and what it holds. The Screen part is the screen of a
// session the command keeps running; the box to type into that session stays with every choice.
const CARD_PARTS = [
  ["prompts", "Prompts", "Its prompt, and each prompt with the start of its answer"],
  ["work", "What changed", "The files a task in its own worktree changed"],
  ["checks", "Checks", "Its checks, and how they went the last time"],
  ["subtasks", "Agents and subtasks", "Every agent its session started and every subtask, in one tree"],
  ["activity", "Activity", "What its session did, step by step"],
  ["timeline", "Timeline", "What its sessions did, as the command keeps it"],
  ["screen", "Screen", "The screen of a session the command keeps running. The box to type into it stays."],
  ["todos", "Its own list", "The to-do list its session keeps"],
  ["details", "Details", "Its number, agent, folder and times"],
];
const PART_CHOICES = [["shown", "Shown"], ["collapsed", "Collapsed"], ["hidden", "Hidden"]];
function takeCardParts(value) {
  const out = {};
  if (value && typeof value === "object" && !Array.isArray(value)) {
    for (const [part] of CARD_PARTS) if (value[part] === "collapsed" || value[part] === "hidden") out[part] = value[part];
  }
  return out;
}
const cardPartMode = (part) => boardUi.cardParts[part] || "shown";
function setCardPart(part, how) {
  const next = { ...boardUi.cardParts };
  if (how === "collapsed" || how === "hidden") next[part] = how; else delete next[part];
  boardUi.cardParts = next;
  saveBoardPref("card-parts", next);
  render();
}
// A part drawn as Controls sets it: as it is, folded under its heading until clicked, or not at all.
// A part that is already one fold, such as the prompt, stays as it is when collapsed.
const partsOpen = new Set();
function cardPart(part, sec, t) {
  if (!sec) return null;
  const how = cardPartMode(part);
  if (how === "hidden") return null;
  if (how !== "collapsed") return sec;
  const h3 = sec.querySelector(":scope > h3"), rest = [...sec.childNodes].filter((n) => n !== h3);
  if (rest.length === 1 && rest[0].tagName === "DETAILS") return sec;
  const label = h3 || el("h3", { textContent: CARD_PARTS.find(([k]) => k === part)?.[1] || part });
  sec.replaceChildren(withToggle(el("details", { className: "part-fold" }, el("summary", { title: "Expand or collapse this section of the card." }, label), ...rest), partsOpen, `${part}:${t.id}`));
  return sec;
}

// ---- Settings… and the menus of a lane's heading and a provider's pill ----------------------------

// VS Code Settings, narrowed by the editor to what governs that part of the board.
const settingsItem = (about, title) => button("Settings…", () => send("openSettings", { about }), title);
const LANE_SETTINGS = { "needs-input": ["notifications", "Whether a message says so when a task needs you, is ready for review or failed"],
  review: ["notifications", "Whether a message says so when a task needs you, is ready for review or failed"],
  running: ["terminal", "Where a task’s terminal opens"], queued: ["programs", "The programs offered when you start a task with no agent"],
  done: ["all", "This extension’s settings"] };
function laneMenuItems(key) {
  const items = [];
  items.push(button("Card size and parts…", () => eaShowControls(), "Controls: how much a card shows, and which parts an open card shows, on this board"));
  const [about, title] = LANE_SETTINGS[key] || LANE_SETTINGS.done;
  items.push(settingsItem(about, `Open VS Code Settings at: ${title}`));
  return items;
}
function pillMenuItems(key) {
  const name = PROVIDER_NAMES[key] || "Terminal", on = boardUi.provider === key, items = [];
  // A click on the pill opens Accounts on this provider (shell.js), so the board's filter is here.
  items.push(button(on ? "Show every provider" : `Show only ${name}`, () => setUi({ provider: on ? "" : key }),
    on ? "Show every provider’s tasks on the board again" : `Show only ${name}’s tasks on the board`));
  if (key !== "none") items.push(button("Accounts…", () => toggleAccounts(true, key), `${name}’s sign-ins, how much of each is used and the tasks running on each`),
    button("Usage meters…", () => openMeters(key), `Choose which of ${name}’s usage meters are shown`));
  items.push(key === "none" ? settingsItem("programs", "Open VS Code Settings at: the programs offered when you start a task with no agent")
    : settingsItem("usage", "Open VS Code Settings at: how often sign-ins are asked how much is used, and what happens at a usage limit"));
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
  if (pill && !pill.classList.contains("slots-pill") && !pill.classList.contains("task-pill")) {
    const key = pill.dataset.provider;
    return { anchor: pill, items: pillMenuItems(key), label: `${PROVIDER_NAMES[key] || "Terminal"} menu` };
  }
  const key = laneKeyOf(node);
  if (key) return { anchor: node.closest(".col-h, .rail, .ctr"), items: laneMenuItems(key), label: `${STATUS_INFO[key].word} menu` };
  return undefined;
}

// ---- Controls -----------------------------------------------------------------------------------

// The cards part of Controls: size, the order you set, and the parts of an open card.
function cardsControls() {
  const size = choose("Card size in Lanes", CARD_SIZES, "Choose how much detail each card shows in Lanes: Compact (one line), Normal, or Roomy (more prompt and reply text).");
  size.value = boardUi.cardSize || "normal";
  size.onchange = () => setCardSize(size.value);
  const putBack = button("Put every lane back in its own order", () => {
    saveLayout({ order: Object.fromEntries(BoardOrder.LANES.map((k) => [k, null])) });
    putBack.disabled = true;
  }, "Forget the order you set in every lane. Only the order shown changes.", "b-sec");
  putBack.disabled = !Object.keys(boardUi.order).length;
  const parts = CARD_PARTS.map(([part, label, title]) => {
    const pick = choose(label, PART_CHOICES);
    pick.value = cardPartMode(part); pick.title = title;
    pick.onchange = () => setCardPart(part, pick.value);
    return field(label, pick);
  });
  return [el("h3", { textContent: "Cards on this board" }),
    el("div", { className: "form" }, el("div", { className: "cmp-grid" }, field("Card size in Lanes", size))),
    el("p", { className: "muted", textContent: "Drag a card up or down its list, or press Alt+Up or Alt+Down on it, to set the order. Only the order shown changes: nothing starts, stops or moves to another lane." }),
    el("div", { className: "row" }, putBack),
    el("h3", { textContent: "Parts of an open card" }),
    el("div", { className: "form" }, el("div", { className: "cmp-grid parts-grid" }, ...parts)),
    el("p", { className: "muted", textContent: "Everyday also leaves out the Timeline, and the shared look can leave out What changed and Checks." })];
}
