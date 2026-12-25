// Entomatica board page, arranging by hand: dragging cards / Alt+Up/Down, Lanes card size, open-card
// parts, and lane/provider context menus.
// Adapted from r-spring/entomatical (development/entomatica at 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee,
// GNU GPL version 3): media/board/arrange.js (F197) & src/extension.ts (F198).
function saveLayout(change) {
  if (!change?.order) return;
  const next = { ...boardUi.order };
  for (const [k, list] of Object.entries(change.order)) { if (Array.isArray(list) && list.length) next[k] = list; else delete next[k]; }
  boardUi.order = BoardOrder.take(next); saveBoardPref("order", boardUi.order); render();
}
function laneNeighbours(t) {
  const cards = cachedBoardModel?.byKey?.[columnOf(t)]?.cards || [], ids = new Set(cards.map((c) => c.id));
  const parentIn = (x) => (x.parentId && ids.has(x.parentId) ? x.parentId : ""), mine = parentIn(t);
  return cards.filter((x) => parentIn(x) === mine);
}
function moveCard(t, beside, after, to, of) {
  const key = columnOf(t), list = BoardOrder.move(orderedCards(key, (state.tasks || []).filter((x) => columnOf(x) === key)), t, beside.n, after);
  if (!list) return;
  if (typeof clearLaneAnchor === "function") clearLaneAnchor(key);
  saveLayout({ order: { [key]: list } }); announce(`Moved ${t.title} to place ${to + 1} of ${of}`);
}
function moveBy(t, by) {
  const list = laneNeighbours(t), i = list.findIndex((x) => x.id === t.id), to = i + by;
  if (i < 0 || !list[to]) return false;
  moveCard(t, list[to], by > 0, to, list.length); return true;
}

const DRAG_CARD = ":is(.col > .tile, .cd-col-list > .cd-card, .cd-col-list > .cd-pod, ul > .srow, tbody > tr.r)[data-id]";
function laneBlocks(tile) {
  const lane = tile.dataset.status, tiles = [...tile.parentElement.children].filter((n) => n.matches(DRAG_CARD) && n.dataset.status === lane);
  const ids = new Set(tiles.map((n) => n.dataset.id)), parentOf = (n) => { const p = renderTasksById.get(n.dataset.id)?.parentId; return p && ids.has(p) ? p : ""; };
  const blocks = [], own = parentOf(tile); let under = new Set();
  for (const n of tiles) {
    const id = n.dataset.id, p = parentOf(n);
    if (p === own) { blocks.push([n]); under = new Set([id]); } else if (p && under.has(p) && blocks.length) { blocks.at(-1).push(n); under.add(id); }
  }
  return blocks;
}
function placeTile(blocks, from, to) {
  const t = renderTasksById.get(blocks[from]?.[0]?.dataset.id), beside = renderTasksById.get(blocks[to]?.[0]?.dataset.id);
  if (t && beside && from !== to) moveCard(t, beside, to > from, to, blocks.length);
}
function dragTile(tile, from) {
  const blocks = laneBlocks(tile), mine = blocks.findIndex((b) => b[0] === tile), docks = typeof dockTargets === "function" ? dockTargets(tile) : null;
  if (mine < 0 || (blocks.length < 2 && !docks)) return null;
  const lane = tile.parentElement, scroller = tile.closest("[data-scroll]"), scale = uiScale(), scrolled = scroller ? scroller.scrollTop : 0;
  lane.classList.add("arranging");
  const boxes = blocks.map((b) => ({ top: b[0].getBoundingClientRect().top, bottom: b.at(-1).getBoundingClientRect().bottom }));
  const own = boxes[mine], span = own.bottom - own.top + (boxes.length > 1 ? boxes[1].top - boxes[0].bottom : 0), side = lane.getBoundingClientRect();
  const slide = (block, by, across = 0) => { for (const n of block) n.style.transform = by || across ? `translate(${across / scale}px, ${by / scale}px)` : ""; };
  for (const n of blocks[mine]) n.classList.add("lifted");
  let x = from.x, y = from.y, to = mine, frame;
  const place = () => {
    if (docks && (docks.over(x, y) || x < side.left || x > side.right || y < boxes[0].top || y > boxes.at(-1).bottom)) {
      to = mine; blocks.forEach((b, i) => slide(b, i === mine ? y - from.y : 0, i === mine ? x - from.x : 0)); return;
    }
    const by = Math.max(boxes[0].top - own.top, Math.min(boxes.at(-1).bottom - own.bottom, y - from.y + ((scroller ? scroller.scrollTop : 0) - scrolled) * scale));
    to = mine;
    boxes.forEach((box, i) => {
      if (i === mine) { slide(blocks[i], by); return; }
      const mid = (box.top + box.bottom) / 2, up = i > mine && own.bottom + by > mid, down = i < mine && own.top + by < mid;
      to += up ? 1 : down ? -1 : 0; slide(blocks[i], up ? -span : down ? span : 0);
    });
  };
  const creep = () => { frame = requestAnimationFrame(creep); if (!scroller) return; const v = scroller.getBoundingClientRect(), was = scroller.scrollTop; if (y < v.top + 32) scroller.scrollTop -= 8; else if (y > v.bottom - 32) scroller.scrollTop += 8; if (scroller.scrollTop !== was) place(); };
  frame = requestAnimationFrame(creep);
  return {
    move: (e) => { x = e.clientX; y = e.clientY; place(); },
    end: (done) => { const dropped = docks?.end(done, x, y); cancelAnimationFrame(frame); lane.classList.remove("arranging"); for (const b of blocks) { slide(b, 0); for (const n of b) n.classList.remove("lifted"); } if (done && !dropped) placeTile(blocks, mine, to); },
  };
}

let dragPressed = null, dragGesture = null, dragJustEnded = false;
boardRoot.addEventListener("pointerdown", (e) => {
  dragPressed = null;
  if (e.button !== 0 || e.pointerType === "touch" || openMenuEl) return;
  const tile = e.target.closest?.(DRAG_CARD);
  if (tile && !e.target.closest("button:not(.tt), select, input, textarea, label, summary, a, pre, .card[data-task], .cd-pod-kids")) dragPressed = { node: tile, at: { x: e.clientX, y: e.clientY } };
});
boardRoot.addEventListener("pointermove", (e) => {
  if (dragGesture) { dragGesture.move(e); return; }
  if (!dragPressed) return;
  if (!(e.buttons & 1)) { dragPressed = null; return; }
  const dx = Math.abs(e.clientX - dragPressed.at.x), dy = Math.abs(e.clientY - dragPressed.at.y);
  if (typeof dockable === "function" && dockable(dragPressed.node) ? Math.max(dx, dy) < 6 : dy < 6 || dy <= dx) { if (dx >= 6 && getSelection()?.toString()) dragPressed = null; return; }
  const { node, at } = dragPressed; dragPressed = null;
  if (!node.isConnected || !(dragGesture = dragTile(node, at))) return;
  getSelection()?.removeAllRanges(); boardRoot.setPointerCapture(e.pointerId); boardRoot.dataset.gesture = "move"; dragGesture.move(e);
});
function endDrag(done) {
  dragPressed = null; if (!dragGesture) return;
  const ended = dragGesture; dragGesture = null; delete boardRoot.dataset.gesture;
  dragJustEnded = true; setTimeout(() => { dragJustEnded = false; }, 0); ended.end(done);
}
boardRoot.addEventListener("pointerup", () => endDrag(true));
for (const type of ["pointercancel", "lostpointercapture"]) boardRoot.addEventListener(type, () => endDrag(false));
window.addEventListener("blur", () => endDrag(false));
window.addEventListener("click", (e) => { if (dragJustEnded) { e.preventDefault(); e.stopPropagation(); } }, true);
window.addEventListener("keydown", (e) => {
  if (dragGesture && e.key === "Escape") { e.preventDefault(); e.stopPropagation(); endDrag(false); return; }
  if (!e.altKey || e.ctrlKey || e.metaKey || e.shiftKey || (e.key !== "ArrowUp" && e.key !== "ArrowDown")) return;
  const node = document.activeElement, found = !openMenuEl && !typingInBox(node) && summaryAt(node);
  if (found) { e.preventDefault(); moveBy(found.t, e.key === "ArrowUp" ? -1 : 1); }
}, true);

const CARD_SIZES = [["compact", "Compact · its title, one line and its buttons"], ["normal", "Normal"], ["roomy", "Roomy · more of what it last said, or its prompt"]];
const takeCardSize = (v) => { boardUi.cardSize = v === "compact" || v === "roomy" ? v : ""; boardRoot.dataset.cardSize = boardUi.cardSize || "normal"; };
const setCardSize = (v) => { takeCardSize(v); saveBoardPref("card-size", boardUi.cardSize || "normal"); render(); };
function arrangeTile(tile, t) {
  if (boardUi.cardSize !== "roomy" || t.said) return tile;
  const line = tile.querySelector(":scope > .ln"), first = (line?.textContent || "").trim(), text = (t.line || t.prompt || "").trim();
  const more = text.startsWith(first) ? text.slice(first.length).trim() : text;
  if (more && line) line.after(el("p", { cls: "t-more", text: more }));
  return tile;
}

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
const takeCardParts = (v) => { const out = {}; if (v && typeof v === "object" && !Array.isArray(v)) for (const [p] of CARD_PARTS) if (v[p] === "collapsed" || v[p] === "hidden") out[p] = v[p]; return out; };
const cardPartMode = (p) => boardUi.cardParts[p] || "shown";
function setCardPart(p, how) { const next = { ...boardUi.cardParts }; if (how === "collapsed" || how === "hidden") next[p] = how; else delete next[p]; boardUi.cardParts = next; saveBoardPref("card-parts", next); render(); }
const partsOpen = new Set();
function cardPart(part, sec, t) {
  if (!sec) return null;
  const how = cardPartMode(part);
  if (how === "hidden") return null;
  if (how !== "collapsed") return sec;
  const h3 = sec.querySelector(":scope > h3"), rest = [...sec.childNodes].filter((n) => n !== h3);
  if (rest.length === 1 && rest[0].tagName === "DETAILS") return sec;
  sec.replaceChildren(withToggle(el("details", { cls: "part-fold" }, el("summary", { title: "Expand or collapse this section of the card." }, h3 || el("h3", { text: CARD_PARTS.find(([k]) => k === part)?.[1] || part })), rest), partsOpen, `${part}:${t.id}`));
  return sec;
}

const settingsItem = (about, title) => button("Settings…", () => send("openSettings", { about }), title);
const LANE_SETTINGS = {
  "needs-input": ["notifications", "Whether a message says so when a task needs you, is ready for review or failed"],
  review: ["notifications", "Whether a message says so when a task needs you, is ready for review or failed"],
  running: ["terminal", "Where a task’s terminal opens"], queued: ["programs", "The programs offered when you start a task with no agent"],
  done: ["all", "This extension’s settings"],
};
const laneMenuItems = (key) => { const [about, title] = LANE_SETTINGS[key] || LANE_SETTINGS.done; return [button("Card size and parts…", () => eaShowControls(), "Controls: how much a card shows, and which parts an open card shows, on this board"), settingsItem(about, `Open VS Code Settings at: ${title}`)]; };
function pillMenuItems(key) {
  const name = PROVIDER_NAMES[key] || "Terminal", on = boardUi.provider === key;
  return [
    button(on ? "Show every provider" : `Show only ${name}`, () => setUi({ provider: on ? "" : key }), on ? "Show every provider’s tasks on the board again" : `Show only ${name}’s tasks on the board`),
    ...(key !== "none" ? [button("Accounts…", () => toggleAccounts(true, key), `${name}’s sign-ins, how much of each is used and the tasks running on each`), button("Usage meters…", () => openMeters(key), `Choose which of ${name}’s usage meters are shown`)] : []),
    key === "none" ? settingsItem("programs", "Open VS Code Settings at: the programs offered when you start a task with no agent") : settingsItem("usage", "Open VS Code Settings at: how often sign-ins are asked how much is used, and what happens at a usage limit"),
  ];
}
function laneKeyOf(node) {
  const hit = node?.closest?.(".col-h, .rail, .ctr");
  if (!hit?.closest('.vs[data-look="lanes"]')) return "";
  const key = hit.closest("[data-lane]")?.dataset.lane || hit.dataset.tab || String(hit.dataset.focusKey || "").replace(/^(grp|tab):/, "");
  return STATUS_INFO[key] ? key : "";
}
function boardMenuAt(node) {
  const pill = node?.closest?.(".up-pill[data-provider]");
  if (pill && !pill.classList.contains("slots-pill") && !pill.classList.contains("task-pill")) { const k = pill.dataset.provider; return { anchor: pill, items: pillMenuItems(k), label: `${PROVIDER_NAMES[k] || "Terminal"} menu` }; }
  const key = laneKeyOf(node);
  return key ? { anchor: node.closest(".col-h, .rail, .ctr"), items: laneMenuItems(key), label: `${STATUS_INFO[key].word} menu` } : undefined;
}
function cardsControls() {
  const size = choose("Card size in Lanes", CARD_SIZES, "Choose how much detail each card shows in Lanes: Compact (one line), Normal, or Roomy (more prompt and reply text).");
  size.value = boardUi.cardSize || "normal"; size.onchange = () => setCardSize(size.value);
  const putBack = button("Put every lane back in its own order", () => { saveLayout({ order: Object.fromEntries(BoardOrder.LANES.map((k) => [k, null])) }); putBack.disabled = true; }, "Forget the order you set in every lane. Only the order shown changes.", "b-sec");
  putBack.disabled = !Object.keys(boardUi.order).length;
  const parts = CARD_PARTS.map(([p, label, title]) => { const pick = choose(label, PART_CHOICES, title); pick.value = cardPartMode(p); pick.onchange = () => setCardPart(p, pick.value); return field(label, pick); });
  return [
    el("h3", { text: "Cards on this board" }), el("div", { cls: "form" }, el("div", { cls: "cmp-grid" }, field("Card size in Lanes", size))),
    el("p", { cls: "muted", text: "Drag a card up or down its list, or press Alt+Up or Alt+Down on it, to set the order. Only the order shown changes: nothing starts, stops or moves to another lane." }),
    el("div", { cls: "row" }, putBack), el("h3", { text: "Parts of an open card" }), el("div", { cls: "form" }, el("div", { cls: "cmp-grid parts-grid" }, parts)),
    el("p", { cls: "muted", text: "Everyday also leaves out the Timeline, and the shared look can leave out What changed and Checks." }),
  ];
}
