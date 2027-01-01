// The theme editor: the board with sample tasks in the middle, its parts on the left and what the picked part is like
// on the right. What is drawn is the board's own page (canvas.js); this page lies over it, takes the pointer and
// changes the theme (model.js), and the board is drawn again with it. The host keeps the look (extension.js).
(() => {
  const vscode = acquireVsCodeApi(), send = (type, extra) => vscode.postMessage({ type, ...extra }), nonce = document.currentScript?.nonce || "";
  const Design = BoardDesign, $ = (sel) => document.querySelector(sel);
  let model = null, canvas = null, Theme = null, frameDoc = null, drawing = 0, tab = "part", chosen = null, stateOf = "", hovered = null, drag = null, sources = null;
  const show = { layout: "control", view: "board", width: 1180, fill: false, sized: false, zoom: 0, trying: false };
  const templates = new Map();
  let template = null;

  // ---- Making nodes ---------------------------------------------------------------------------------
  function h(tag, props = {}, ...kids) {
    const n = document.createElement(tag);
    for (const [k, v] of Object.entries(props)) {
      if (v === undefined || v === false) continue;
      if (k === "cls") n.className = v; else if (k === "text") n.textContent = v; else if (k === "data") Object.assign(n.dataset, v);
      else if (k.startsWith("on")) n.addEventListener(k.slice(2), v); else if (k in n && !k.startsWith("aria") && k !== "list") n[k] = v; else n.setAttribute(k, v === true ? "" : v);
    }
    n.append(...kids.flat().filter((x) => x !== null && x !== undefined && x !== false));
    return n;
  }
  const ICONS = { eye: "M1 8s2.5-4.5 7-4.5S15 8 15 8s-2.5 4.5-7 4.5S1 8 1 8zM8 6a2 2 0 1 0 0 4 2 2 0 0 0 0-4z", off: "M1 8s2.5-4.5 7-4.5S15 8 15 8s-2.5 4.5-7 4.5S1 8 1 8zM2.5 13.5l11-11", lock: "M4 7.5h8v6H4zM5.5 7.5V5a2.5 2.5 0 0 1 5 0v2.5",
    undo: "M3 6.5h7a3.5 3.5 0 0 1 0 7H7M6 3.5l-3 3 3 3", redo: "M13 6.5H6a3.5 3.5 0 0 0 0 7h3M10 3.5l3 3-3 3", reset: "M4 4l8 8M12 4l-8 8", left: "M10 3L5 8l5 5", right: "M6 3l5 5-5 5", up: "M3 10l5-5 5 5", down: "M3 6l5 5 5-5" };
  function icon(name) {
    const NS = "http://www.w3.org/2000/svg", svg = document.createElementNS(NS, "svg"), path = document.createElementNS(NS, "path");
    svg.setAttribute("viewBox", "0 0 16 16"); svg.setAttribute("aria-hidden", "true"); path.setAttribute("d", ICONS[name]); svg.append(path);
    return svg;
  }
  const btn = (text, onclick, title, cls = "") => h("button", { type: "button", cls: "te-b " + cls, text, title, onclick });
  const iconBtn = (name, onclick, title, cls = "") => h("button", { type: "button", cls: "te-i " + cls, title, "aria-label": title, onclick }, icon(name));
  const options = (select, list, value) => { select.replaceChildren(...list.map(([v, text]) => (Array.isArray(text) ? h("optgroup", { label: v }, text.map(([w, t]) => h("option", { value: w, text: t }))) : h("option", { value: v, text })))); if (value !== undefined) select.value = value; };

  // ---- The bar --------------------------------------------------------------------------------------
  const themePick = h("select", { id: "te-theme", title: "The theme you are changing, or a new one that starts from a built-in one", onchange: () => { const to = themePick.value; themePick.value = "now"; leave(() => begin(to)); } });
  const nameBox = h("input", { id: "te-name", type: "text", title: "The theme’s name", "aria-label": "Theme name", oninput: () => model.rename(nameBox.value), onchange: () => model.settle() });
  const copyBtn = btn("Duplicate", () => leave(() => { selectTemplate(null); model.adopt({ ...model.draft, name: model.draft.name || "My theme" }); say("A copy. Save it to keep it."); }), "Make a new theme that starts as this one is");
  const deleteBtn = btn("Delete", () => ask(`Delete “${model.draft.name}”? A board that uses it goes back to VS Code’s colors.`, [["Delete", () => { selectTemplate(null); const look = model.remove(); if (look) send("look", { look }); pick(null); say("Deleted."); }], ["Keep", null]]), "Delete this saved theme");
  const importBtn = btn("Import", () => leave(() => send("importTheme")), "Open a theme from a file");
  const exportBtn = btn("Export", () => attempt(() => { const { name, text } = model.file(); send("exportTheme", { name, text }); }), "Save this theme to a file, to share it or to keep it");
  const undoBtn = iconBtn("undo", () => model.undo(), "Undo (Ctrl+Z)"), redoBtn = iconBtn("redo", () => model.redo(), "Redo (Ctrl+Y)");
  const layoutToo = h("input", { type: "checkbox", id: "te-layout-too" });
  const saveBtn = btn("Save and use", () => save(), "Save this theme and use it on your boards. A value in Settings for a part this theme sets is cleared, so your board looks as it does here. (Ctrl+S)", "te-main-b");
  const layoutPick = h("select", { id: "te-layout", title: "Which of the board’s layouts to work on. A theme goes with all of them.", onchange: () => { show.layout = layoutPick.value; draw(); } });
  const viewPick = h("select", { id: "te-view", title: "What is open on the board", onchange: () => { show.view = viewPick.value; draw(); } });
  options(viewPick, [["board", "Board"], ["card", "Open card"], ["form", "New task form"]]);
  const SIZES = [["340", "Side bar"], ["1180", "Tab"], ["1600", "Wide tab"], ["fill", "As wide as here"]];
  const sizePick = h("select", { id: "te-size", title: "How wide the board is", onchange: () => { show.fill = sizePick.value === "fill"; if (!show.fill && sizePick.value !== "own") show.width = Number(sizePick.value); fit(); } });
  const widthBox = h("input", { id: "te-width", type: "number", min: "240", max: "3000", step: "10", title: "Width in pixels", "aria-label": "Width in pixels", onchange: () => { const n = Number(widthBox.value); if (n) { show.fill = false; show.width = Math.max(240, Math.min(3000, Math.round(n))); } fit(); } });
  const zoomPick = h("select", { id: "te-zoom", title: "How large it is drawn here", onchange: () => { show.zoom = Number(zoomPick.value); fit(); } });
  for (const input of [sizePick, widthBox, zoomPick]) input.addEventListener("change", () => { show.sized = true; });
  options(zoomPick, [["0", "Fit"], ["50", "50%"], ["75", "75%"], ["100", "100%"], ["125", "125%"], ["150", "150%"]], "0");
  const editBtn = btn("Edit", () => tryIt(false), "Click a part to change it"), tryBtn = btn("Try it", () => tryIt(true), "Use the sample board: open a card, point at a button. Nothing here reaches your tasks.");
  const status = h("span", { cls: "te-status", role: "status" }), asking = h("div", { cls: "te-ask", hidden: true, role: "alert" });
  const label = (text, control) => h("label", { cls: "te-l" }, h("span", { text }), control);
  const bar = h("header", { cls: "te-bar" },
    h("div", { cls: "te-row" }, label("Theme", themePick), nameBox, copyBtn, deleteBtn, importBtn, exportBtn, h("span", { cls: "te-sp" }), status, undoBtn, redoBtn, h("label", { cls: "te-check", title: "Also show your board in the layout you have here" }, layoutToo, h("span", { text: "Use this layout too" })), saveBtn),
    h("div", { cls: "te-row" }, h("span", { cls: "te-seg" }, editBtn, tryBtn), label("Layout", layoutPick), label("Showing", viewPick), label("Size", sizePick), widthBox, label("Zoom", zoomPick)), asking);
  function say(text, bad = false) { status.textContent = text; status.classList.toggle("te-bad", bad); }
  function attempt(fn) { try { return fn(); } catch (e) { say(e.message, true); return undefined; } }
  function ask(text, choices) {
    const done = (fn) => { asking.hidden = true; if (fn) fn(); };
    asking.replaceChildren(h("span", { text }), ...choices.map(([name, fn], i) => btn(name, () => done(fn), "", i ? "" : "te-main-b")));
    asking.hidden = false; asking.querySelector("button").focus();
  }
  // Another theme in place of this one: what is not saved is asked about first.
  function leave(next) {
    if (!model.dirty()) return next();
    return ask(`“${model.draft.name}” has changes that are not saved.`, [["Save it first", () => { if (save()) next(); }], ["Discard them", next], ["Go back", null]]);
  }
  function selectTemplate(next) {
    if (template || next) layoutToo.checked = !!next;
    template = next;
  }
  function begin(choice) {
    selectTemplate(templates.get(choice));
    if (template) {
      show.layout = template.layout; show.view = template.view || "board";
      // Readable at actual size, unless the person previewing has already chosen a particular width or zoom.
      if (!show.sized) { show.fill = true; fit(); }
      model.adopt(template.theme, { template: true });
    } else model.start(choice === "editor" ? "" : choice);
    pick(null); say("");
  }
  function save() {
    return attempt(() => { const look = model.save(layoutToo.checked ? show.layout : ""); send("look", { look }); say("Saved, and on your boards."); return true; });
  }

  // ---- The parts, on the left -----------------------------------------------------------------------
  const search = h("input", { type: "search", id: "te-find", placeholder: "Find a part", "aria-label": "Find a part", oninput: () => listParts() }), partsBox = h("div", { cls: "te-parts" }), rows = new Map(), groups = [];
  function buildParts() {
    for (const g of Design.GROUPS) {
      const kids = g.ids.map((id) => {
        const e = Design.get(id), eye = iconBtn("eye", () => toggle(id), "", "te-eye"), name = h("button", { type: "button", cls: "te-part", text: e.title, onclick: () => find(id) });
        const row = h("div", { cls: "te-item" + (e.of ? " te-sub" : ""), data: { id } }, eye, name);
        rows.set(id, { row, eye, name, e });
        return row;
      });
      const box = h("details", { open: ["Whole board", "Top bar", "Cards"].includes(g.title) }, h("summary", { text: g.title }), ...kids);
      groups.push({ box, ids: g.ids, was: box.open }); partsBox.append(box);
    }
  }
  function listParts() {
    const q = search.value.trim().toLowerCase();
    for (const g of groups) {
      let any = false;
      for (const id of g.ids) {
        const entry = rows.get(id), { row, eye, name, e } = entry, hit = !q || e.title.toLowerCase().includes(q) || e.group.toLowerCase().includes(q), keep = model.kept(id), on = model.shown(id), here = !!canvas && seen(id).length > 0;
        row.hidden = !hit; any ||= hit;
        const nextIcon = keep ? "lock" : on ? "eye" : "off";
        if (entry.lastIcon !== nextIcon) { entry.lastIcon = nextIcon; eye.replaceChildren(icon(nextIcon)); }
        eye.title = keep ? `Always shown. ${keep}` : on ? `Hide ${e.title}` : `Show ${e.title}`; eye.setAttribute("aria-label", eye.title); eye.disabled = !!keep; eye.setAttribute("aria-pressed", String(on));
        row.classList.toggle("te-hid", !on); row.classList.toggle("te-away", on && !here); row.classList.toggle("te-on", chosen?.id === id); row.classList.toggle("te-changed", model.touched(id));
        name.title = !on ? "Hidden by this theme or by Settings" : here ? "Show it on the board" : "Not on the board as it is drawn now";
      }
      g.box.hidden = !any;
      if (q) g.box.open = any;
    }
  }
  function toggle(id) {
    const on = !model.shown(id);
    if (model.show(id, on) && !on) say(Design.get(id).warn || `${Design.get(id).title} is hidden. Its eye on the left brings it back.`);
  }
  // Picks a part by name, with the layout and view that show it when this one does not.
  const LAYOUT_OF = { inbox: "inbox", focus: "focus", table: "table", tcol: "table", orbit: "orbit", time: "tracks", tracks: "tracks", rundown: "rundown", rails: "rails", timesheet: "timesheet", edition: "edition", deck: "deck", op: "operator", role: "starter", ws: "orbit", tile: "lanes", lane: "lanes", agent: "control", decision: "control", recipe: "control", recipes: "control", agents: "control", decisions: "control" };
  function find(id) {
    if (!seen(id).length) {
      const { group } = Design.get(id), layout = LAYOUT_OF[id.split(".")[0]];
      if (group === "Open card" || group === "New task form") { show.view = group === "Open card" ? "card" : "form"; drawNow(); }
      else {
        // Its own layout, else the first that has it. One that no layout shows now leaves the board as it was.
        const was = [show.layout, show.view], here = (l) => { [show.layout, show.view] = [l, "board"]; canvas.draw(model.preview(l), { view: "board" }); invalidateSeen(); return seen(id).length > 0; };
        if (![...new Set([layout, show.layout, "control", "lanes", ...[...layoutPick.options].map((o) => o.value)])].filter(Boolean).some(here)) [show.layout, show.view] = was;
        if (template && show.layout !== was[0]) layoutToo.checked = false;
        drawNow();
      }
    }
    pick(id);
    chosen.node?.scrollIntoView({ block: "nearest", inline: "nearest" });
    outline();
  }

  // ---- The board, in the middle ---------------------------------------------------------------------
  const frame = h("iframe", { cls: "te-frame", title: "The board with sample tasks" }), over = h("div", { cls: "te-over" }), marks = h("div", { cls: "te-marks" });
  const sizer = h("div", { cls: "te-sizer" }, frame, over, marks), stage = h("div", { cls: "te-stage", tabIndex: 0, "aria-label": "The board. Click a part to change it." }, sizer);
  let scale = 1, seenRev = 0, seenCacheKey = "";
  const seenCache = new Map();
  const invalidateSeen = () => { seenRev++; seenCache.clear(); };
  const visible = (n) => { const r = n.getBoundingClientRect(); return r.width > 0 && r.height > 0 && frame.contentWindow.getComputedStyle(n).visibility !== "hidden"; };
  const all = (sel, home = frameDoc) => [...home.querySelectorAll(sel)];
  function seen(id) {
    if (!frameDoc) return [];
    const key = `${seenRev}|${show.layout}|${show.view}|${show.width}`;
    if (key !== seenCacheKey) { seenCacheKey = key; seenCache.clear(); }
    if (seenCache.has(id)) return seenCache.get(id);
    const list = all(Design.get(id).sel).filter(visible);
    seenCache.set(id, list);
    return list;
  }
  function fit() {
    invalidateSeen();
    const room = Math.max(1, stage.clientWidth - 24);
    if (show.fill) show.width = Math.max(240, room);
    scale = show.zoom ? show.zoom / 100 : Math.min(1, room / show.width);
    const height = Math.max(480, Math.floor((stage.clientHeight - 24) / scale));
    Object.assign(frame.style, { width: show.width + "px", height: height + "px", transform: `scale(${scale})` });
    Object.assign(sizer.style, { width: show.width * scale + "px", height: height * scale + "px" });
    widthBox.value = show.width;
    const size = show.fill ? "fill" : SIZES.some(([v]) => v === String(show.width)) ? String(show.width) : "own";
    options(sizePick, size === "own" ? [...SIZES, ["own", "Your own"]] : SIZES, size);
    frame.classList.toggle("te-side", show.width < 720);
    later();
  }
  // VS Code's own colors and kind of theme, given to the board as they are here and as they change.
  function dress() {
    const from = document.documentElement.style, to = frameDoc.documentElement.style, names = [...from].filter((n) => n.startsWith("--"));
    for (const n of [...to]) if (n.startsWith("--vscode") && !names.includes(n)) to.removeProperty(n);
    for (const n of names) to.setProperty(n, from.getPropertyValue(n));
    canvas.kind([...document.body.classList].filter((c) => c.startsWith("vscode-")));
  }
  function load(then) {
    const plain = document.getElementById("_defaultStyles")?.textContent;
    frame.addEventListener("load", () => {
      const win = frame.contentWindow, wait = (left) => {
        if (win.ThemeCanvas?.ready()) { canvas = win.ThemeCanvas; Theme = canvas.BoardTheme; frameDoc = win.document; then(); return; }
        if (left) setTimeout(() => wait(left - 1), 50); else say("The board could not be drawn here. Close this tab and open the theme editor again.", true);
      };
      wait(200);
    }, { once: true });
    frame.srcdoc = ThemeCanvasPage.build({ ...sources, styles: [...(plain ? [["VS Code", plain]] : []), ...sources.styles], nonce, bodyClass: [...document.body.classList].filter((c) => c.startsWith("vscode-")).join(" ") || "vscode-dark" });
  }
  function drawNow() {
    cancelAnimationFrame(drawing); drawing = 0;
    if (!canvas) return;
    invalidateSeen();
    try { canvas.draw(model.preview(show.layout), { view: show.view }); } catch (e) { say("The board could not be drawn with this. Undo brings the last one back. " + e.message, true); }
    // A form or a card takes the caret as it opens, which here would take the keys away from the editor.
    if (!show.trying && document.activeElement === frame) stage.focus({ preventScroll: true });
    refresh();
  }
  const draw = () => { if (!drawing) drawing = requestAnimationFrame(drawNow); };
  function refresh() {
    if (chosen) chosen.node = nodeOf(chosen);
    const lib = Theme.readThemes(model.look), now = model.draft;
    options(themePick, [
      ["now", now.id ? now.name || "No name" : `${now.name || "No name"} (new)`],
      ["Your themes", lib.filter((r) => r.id !== now.id).map((r) => ["theme:" + r.id, r.theme.name])],
      ["Beginner themes", Array.from(templates, ([key, t]) => [key, t.theme.name])],
      ["New theme from", Theme.PALETTES.map(([id, name]) => [id, id === "editor" ? "VS Code’s colors" : name])],
    ].filter(([, l]) => l.length), "now");
    if (document.activeElement !== nameBox) nameBox.value = now.name;
    deleteBtn.hidden = !now.id; undoBtn.disabled = !model.canUndo; redoBtn.disabled = !model.canRedo;
    saveBtn.textContent = model.dirty() || !now.id ? "Save and use" : "Use"; if (now.id && !model.dirty() && model.look.palette === "theme:" + now.id) saveBtn.textContent = "Saved";
    layoutPick.value = show.layout; viewPick.value = show.view;
    listParts(); inspect(); outline();
  }
  let outlining = 0;
  const later = () => { if (!outlining) outlining = requestAnimationFrame(() => { outlining = 0; if (canvas) { if (chosen && !chosen.node?.isConnected) { chosen.node = nodeOf(chosen); if (chosen.node) refresh(); } outline(); } }); };

  // ---- Which part is where --------------------------------------------------------------------------
  // The parts at a point, deepest first, each with the element that is it. On one element, one of a kind goes
  // before its kind, and the kinds found everywhere are only named where nothing else is.
  const ORDER = [...Design.ELEMENTS.values()].sort((a, b) => (a.group === "Everywhere") - (b.group === "Everywhere") || !!b.of - !!a.of);
  function pathFrom(node) {
    const out = [], had = new Set();
    for (let n = node; n && n !== frameDoc.documentElement; n = n.parentElement) {
      const e = ORDER.find((x) => !had.has(x.id) && !(x.of && had.has(x.of)) && n.matches(x.sel));
      if (e) { had.add(e.id); if (e.of) had.add(e.of); out.push({ id: e.id, node: n }); }
    }
    return out;
  }
  const at = (ev) => { const r = sizer.getBoundingClientRect(); return [(ev.clientX - r.left) / scale, (ev.clientY - r.top) / scale]; };
  // Down to the innermost element there: a card answers the pointer for the texts in it, which do not themselves.
  function inmost(n, x, y) {
    const over = (k) => { const s = frame.contentWindow.getComputedStyle(k); if (s.display === "contents") return [...k.children].reverse().map(over).find(Boolean); const r = k.getBoundingClientRect(); return r.width && r.height && x >= r.left && x < r.right && y >= r.top && y < r.bottom && s.visibility !== "hidden" && s.opacity !== "0" ? k : null; };
    for (let next = n; next; n = next || n) next = [...n.children].reverse().map(over).find(Boolean);
    return n;
  }
  const pathAt = (ev) => { const [x, y] = at(ev), n = frameDoc.elementFromPoint(x, y); return n ? pathFrom(inmost(n, x, y)) : []; };
  // The same one of several, once the board has been drawn again.
  const nodeOf = ({ id, nth }) => { const list = seen(id); return list[Math.min(nth, list.length - 1)] || null; };
  function pick(id, node) {
    if (id && !node) node = seen(id)[0];
    const was = chosen?.id;
    chosen = id ? { id, node: node || null, nth: Math.max(0, seen(id).indexOf(node)) } : null;
    if (was !== chosen?.id) stateOf = "";
    if (chosen) { tab = "part"; const r = rows.get(id); r.row.closest("details").open = true; r.row.scrollIntoView({ block: "nearest" }); }
    listParts(); inspect(); outline();
  }

  // ---- Outlines and handles -------------------------------------------------------------------------
  const box = (cls, r, ...kids) => { const n = h("div", { cls }, ...kids); Object.assign(n.style, { left: r.left * scale + "px", top: r.top * scale + "px", width: r.width * scale + "px", height: r.height * scale + "px" }); return n; };
  const union = (nodes) => { const rs = nodes.map((n) => n.getBoundingClientRect()), left = Math.min(...rs.map((r) => r.left)), top = Math.min(...rs.map((r) => r.top)), right = Math.max(...rs.map((r) => r.right)), bottom = Math.max(...rs.map((r) => r.bottom)); return { left, top, right, bottom, width: right - left, height: bottom - top }; };
  const TYPE = ["size", "icon", "zoom"];
  // What the handles of a part change: its width on both sides, its height below and the size of its text or icon at the corner.
  function handlesOf(id) {
    const has = (p) => model.allows(id, p);
    return { x: has("width") ? "width" : has("share") ? "share" : "", y: has("height") ? "height" : "", corner: TYPE.find(has) || "" };
  }
  function outline() {
    if (show.trying || !canvas) { marks.replaceChildren(); return; }
    const out = [];
    if (chosen?.node) {
      const r = chosen.node.getBoundingClientRect(), hs = handlesOf(chosen.id), handle = (side, prop, title) => prop && h("i", { cls: "te-h te-h-" + side, title, data: { side, prop } });
      for (const n of seen(chosen.id).slice(0, 60)) if (n !== chosen.node) out.push(box("te-same", n.getBoundingClientRect()));
      const words = { width: "Drag to change the width", share: "Drag to share out the width", height: "Drag to change the height", size: "Drag to change the text size", icon: "Drag to change the icon size", zoom: "Drag to scale it" };
      out.push(box("te-sel", r, h("b", { text: Design.get(chosen.id).title }), ...["w", "e"].map((s) => handle(s, hs.x, words[hs.x])), handle("s", hs.y, words[hs.y]), handle("se", hs.corner, words[hs.corner])));
    }
    if (hovered?.node.isConnected && hovered.node !== chosen?.node && !drag) out.push(box("te-hover", hovered.node.getBoundingClientRect(), h("b", { text: Design.get(hovered.id).title })));
    if (drag?.mark) out.push(box("te-drop", drag.mark));
    marks.replaceChildren(...out);
  }

  // ---- Where a part can go --------------------------------------------------------------------------
  // The place a part is in, on the board as it is drawn, with the element that is the box of it.
  function homeOf(id, node) {
    let best = null;
    if (!node) return best;
    for (const place of Object.values(Design.PLACES)) {
      if (!place.ids.includes(id)) continue;
      const found = place.kind === "rows" ? node.closest(place.root) : place.kind === "cells" ? node.closest(".tb") : node.parentElement?.closest(place.box);
      if (found && (!best || best.box.contains(found))) best = { place, box: found };
    }
    return best;
  }
  const itemsOf = ({ place, box: home }) => new Map(place.ids.filter((id) => id !== "|").map((id) => [id, all(Design.get(id).sel, home).filter(visible)]).filter(([, nodes]) => nodes.length).map(([id, nodes]) => [id, union(place.kind === "cells" || nodes.length < 9 ? nodes : nodes.slice(0, 1))]));
  const away = (r, x, y) => Math.hypot(Math.max(r.left - x, 0, x - r.right), Math.max(r.top - y, 0, y - r.bottom));
  const line = (left, top, width, height) => ({ left, top, width, height });
  // What dropping `id` at this point does ({ to } for BoardDesign.move), and the mark that shows it.
  function dropAt(home, id, x, y) {
    const { place } = home, items = itemsOf(home), outer = home.box.getBoundingClientRect(), THIN = 3 / scale;
    items.delete(id);
    if (place.kind === "zones") {
      const body = home.box.querySelector(place.body)?.getBoundingClientRect();
      if (!body) return null;
      const zone = x < body.left + body.width * 0.18 ? "left" : x > body.right - body.width * 0.18 ? "right" : y > body.top + body.height * 0.6 ? "bottom" : "top";
      const there = model.place(place.id)[zone].filter((other) => items.has(other)), count = there.filter((other) => { const r = items.get(other); return r.top + r.height / 2 < y; }).length, next = items.get(there[count]), last = items.get(there.at(-1)), W = 24 / scale;
      const mark = next ? line(next.left, next.top, next.width, THIN) : last ? line(last.left, last.bottom, last.width, THIN) : zone === "left" ? line(body.left, body.top, W, body.height) : zone === "right" ? line(body.right - W, body.top, W, body.height) : zone === "top" ? line(body.left, body.top, body.width, THIN) : line(body.left, body.bottom - W, body.width, W);
      const list = model.place(place.id)[zone].filter((other) => other !== id);
      return { to: { zone, at: next ? list.indexOf(there[count]) : list.length }, mark };
    }
    if (!items.size) return null;
    const near = (list) => list.reduce((a, b) => (away(items.get(b), x, y) < away(items.get(a), x, y) ? b : a));
    const beside = (other, across) => {
      const r = items.get(other), after = across ? x > r.left + r.width / 2 : y > r.top + r.height / 2;
      return { to: { beside: other, side: after ? "after" : "before" }, mark: across ? line(after ? r.right : r.left, r.top, THIN, r.height) : line(r.left, after ? r.bottom : r.top, r.width, THIN) };
    };
    if (place.kind === "rows") {
      const lines = model.place(place.id).map((row) => row.filter((other) => items.has(other))).filter((row) => row.length).map((row) => ({ row, top: Math.min(...row.map((o) => items.get(o).top)), bottom: Math.max(...row.map((o) => items.get(o).bottom)) }));
      const dist = (l) => Math.max(l.top - y, 0, y - l.bottom), one = lines.reduce((a, b) => (dist(b) < dist(a) ? b : a)), edge = Math.min(6, (one.bottom - one.top) * 0.28);
      if (y < one.top + edge || y > one.bottom - edge) { const side = y < one.top + edge ? "above" : "below"; return { to: { beside: one.row[0], side }, mark: line(outer.left, side === "above" ? one.top : one.bottom, outer.width, THIN) }; }
      const last = one.row.reduce((a, b) => (items.get(b).right > items.get(a).right ? b : a)), end = items.get(last).right;
      if (x > end + 28) return { to: { far: "end", in: last }, mark: line(outer.right - 8, one.top, THIN, one.bottom - one.top) };
      return beside(near(one.row), true);
    }
    const other = near([...items.keys()]), r = items.get(other);
    return beside(other, place.kind === "cells" || (!place.down && place.kind !== "stack" && [...items].some(([o, q]) => o !== other && q.top < r.bottom - 2 && q.bottom > r.top + 2)));
  }
  // One step with the keys or the buttons, along what is drawn.
  function stepTo(dir) {
    const home = homeOf(chosen?.id, chosen?.node);
    if (!home) return;
    const { place } = home, { id } = chosen, now = model.place(place.id), here = itemsOf(home), back = dir === "left" || dir === "up", side = back ? "before" : "after";
    if (place.kind === "zones") { model.move(place.id, id, { zone: { left: "left", right: "right", up: "top", down: "bottom" }[dir] }); return; }
    if (place.kind !== "rows") { const list = now.filter((o) => here.has(o)), other = list[list.indexOf(id) + (back ? -1 : 1)]; if (other) model.move(place.id, id, { beside: other, side }); return; }
    const lines = now.map((row) => row.filter((o) => here.has(o))).filter((row) => row.length), r = lines.findIndex((row) => row.includes(id)), row = lines[r], i = row.indexOf(id);
    if (dir === "left" || dir === "right") { if (row[i + (back ? -1 : 1)]) model.move(place.id, id, { beside: row[i + (back ? -1 : 1)], side }); return; }
    const other = row.length > 1 ? row[i ? 0 : 1] : lines[r + (back ? -1 : 1)]?.[0];
    if (other) model.move(place.id, id, { beside: other, side: back ? "above" : "below" });
  }

  // ---- The pointer and the keys ---------------------------------------------------------------------
  const drawnSize = (id, prop, node) => model.value(id, prop) ?? drawnAs(node, prop);
  const shareOf = (place, id) => model.value(id, "share") ?? place.items.find(([item]) => item === id)?.[4] ?? 100;
  function resizeBy(d, dx, dy) {
    const { id, prop, side, from, rect } = d, wide = rect.width + (side === "w" ? -dx : dx);
    if (prop === "width") return { width: wide };
    if (prop === "height") return { height: rect.height + dy };
    if (prop !== "share") return { [prop]: from + (dx + dy) / (prop === "zoom" ? 2 : 6) };
    // The rest of the panes keep their shares, so this one takes what makes its part of the whole this wide.
    const others = d.home.place.items.filter(([item, , size]) => item !== id && size === "fr" && d.items.has(item)), sum = others.reduce((n, [item]) => n + shareOf(d.home.place, item), 0), room = rect.width + others.reduce((n, [item]) => n + d.items.get(item).width, 0), part = Math.max(0.05, Math.min(0.95, wide / room));
    return sum ? { share: (part * sum) / (1 - part) } : {};
  }
  const chip = h("div", { cls: "te-chip", hidden: true });
  function pointerDown(ev) {
    if (ev.button || !canvas) return;
    stage.focus({ preventScroll: true });
    const handle = ev.target.dataset?.side, [x, y] = at(ev);
    if (handle) {
      const { prop } = ev.target.dataset, home = homeOf(chosen.id, chosen.node);
      drag = { kind: "size", side: handle, prop, id: chosen.id, x, y, rect: chosen.node.getBoundingClientRect(), from: drawnSize(chosen.id, prop, chosen.node) ?? 14, home, items: home && itemsOf(home), key: "size" + Date.now() };
    } else {
      const path = pathAt(ev);
      if (!path.length) { pick(null); return; }
      // What is already picked is what moves; else the innermost part that has somewhere to go.
      const held = chosen && path.find((p) => p.id === chosen.id && p.node === chosen.node);
      drag = { kind: "wait", path, held, x, y, nudge: ev.altKey || ev.shiftKey, key: "nudge" + Date.now() };
    }
    marks.setPointerCapture?.(ev.pointerId);
    ev.preventDefault();
  }
  function pointerMove(ev) {
    if (!canvas || show.trying) return;
    if (!drag) { if (ev.target.dataset?.side) return; const top = pathAt(ev)[0] || null; if (top?.node !== hovered?.node) { hovered = top; later(); } return; }
    const [x, y] = at(ev), dx = x - drag.x, dy = y - drag.y;
    if (drag.kind === "size") {
      model.set(drag.id, resizeBy(drag, dx, dy), { merge: drag.key });
      return tag(ev, `${model.spec(drag.id, drag.prop).title} ${model.value(drag.id, drag.prop) ?? ""}${model.spec(drag.id, drag.prop).unit || ""}`);
    }
    if (drag.kind === "wait") {
      if (Math.hypot(dx, dy) * scale < 5) return;
      const goes = (p) => homeOf(p.id, p.node), item = drag.held || drag.path.find((p) => (drag.nudge ? model.allows(p.id, "x") : goes(p))) || drag.path[0];
      const home = drag.nudge ? null : goes(item);
      if (!home && !model.allows(item.id, "x")) { say(`${Design.get(item.id).title} stays where it is.`); drag = null; return; }
      pick(item.id, item.node);
      Object.assign(drag, home ? { kind: "move", item, home } : { kind: "nudge", item, fromX: model.value(item.id, "x") || 0, fromY: model.value(item.id, "y") || 0 });
    }
    if (drag.kind === "nudge") { model.set(drag.item.id, { x: Math.round(drag.fromX + dx) || undefined, y: Math.round(drag.fromY + dy) || undefined }, { merge: drag.key }); return tag(ev, `${Math.round(drag.fromX + dx)}, ${Math.round(drag.fromY + dy)} px`); }
    drag.drop = dropAt(drag.home, drag.item.id, x, y); drag.mark = drag.drop?.mark;
    tag(ev, Design.get(drag.item.id).title); later();
    return undefined;
  }
  function tag(ev, text) { chip.hidden = false; chip.textContent = text; chip.style.left = ev.clientX + 14 + "px"; chip.style.top = ev.clientY + 14 + "px"; }
  function pointerUp() {
    const d = drag;
    drag = null; chip.hidden = true;
    if (!d) return;
    if (d.kind === "wait") pick(d.path[0].id, d.path[0].node);
    if (d.kind === "move" && d.drop) model.move(d.home.place.id, d.item.id, d.drop.to);
    model.settle(); later();
  }
  function cancelDrag() { const d = drag; drag = null; chip.hidden = true; if (d && ["size", "nudge"].includes(d.kind) && model.canUndo) model.undo(); later(); }
  for (const n of [over, marks]) { n.addEventListener("pointerdown", pointerDown); n.addEventListener("pointerleave", () => { if (!drag) { hovered = null; later(); } }); }
  window.addEventListener("pointermove", (ev) => { if (drag || ev.target === over || marks.contains(ev.target)) pointerMove(ev); });
  window.addEventListener("pointerup", pointerUp);
  window.addEventListener("pointercancel", cancelDrag);
  // The wheel scrolls what is under it on the board, and the page around it when nothing there can.
  stage.addEventListener("wheel", (ev) => {
    if (!canvas || show.trying || ev.ctrlKey) return;
    for (let n = frameDoc.elementFromPoint(...at(ev)); n; n = n.parentElement) {
      const style = frame.contentWindow.getComputedStyle(n), can = (o, a, b) => ["auto", "scroll"].includes(o) && a > b + 1, was = [n.scrollTop, n.scrollLeft];
      if (!can(style.overflowY, n.scrollHeight, n.clientHeight) && !can(style.overflowX, n.scrollWidth, n.clientWidth)) continue;
      n.scrollBy({ left: ev.shiftKey ? ev.deltaY : ev.deltaX, top: ev.shiftKey ? 0 : ev.deltaY, behavior: "instant" });
      if (n.scrollTop !== was[0] || n.scrollLeft !== was[1]) { ev.preventDefault(); later(); return; }
    }
  }, { passive: false });
  const DIRS = { ArrowLeft: ["left", -1, 0], ArrowRight: ["right", 1, 0], ArrowUp: ["up", 0, -1], ArrowDown: ["down", 0, 1] };
  window.addEventListener("keydown", (ev) => {
    if (!model || !canvas) return;
    const mod = ev.ctrlKey || ev.metaKey, key = ev.key.toLowerCase(), typing = ev.target.matches?.("input:not([type=checkbox], [type=color]), select, textarea");
    if (mod && key === "s") { ev.preventDefault(); save(); return; }
    if (mod && !typing && (key === "z" || key === "y")) { ev.preventDefault(); if (key === "y" || ev.shiftKey) model.redo(); else model.undo(); return; }
    if (ev.key === "Escape" && drag) { cancelDrag(); return; }
    if (typing || show.trying || !chosen || !stage.contains(ev.target)) return;
    if (ev.key === "Escape") { const up = chosen.node && pathFrom(chosen.node).find((p) => p.node !== chosen.node && p.node.contains(chosen.node)); pick(up?.id || null, up?.node); return; }
    if (ev.key === "Delete" || ev.key === "Backspace") { ev.preventDefault(); if (model.kept(chosen.id)) say(`${Design.get(chosen.id).title} is always shown. ${model.kept(chosen.id)}`); else if (model.shown(chosen.id)) toggle(chosen.id); return; }
    const dir = DIRS[ev.key];
    if (!dir) return;
    ev.preventDefault();
    if (ev.altKey) { stepTo(dir[0]); return; }
    const by = ev.shiftKey ? 10 : 1, { id } = chosen;
    if (model.allows(id, "x")) model.set(id, { x: (model.value(id, "x") || 0) + dir[1] * by || undefined, y: (model.value(id, "y") || 0) + dir[2] * by || undefined }, { merge: "keys" + id });
  });
  function tryIt(on) {
    show.trying = on; hovered = null;
    stage.classList.toggle("te-trying", on); editBtn.setAttribute("aria-pressed", String(!on)); tryBtn.setAttribute("aria-pressed", String(on));
    if (canvas && !on) drawNow(); else outline();
  }

  // ---- Colors and what is drawn ---------------------------------------------------------------------
  function rgba(css) {
    const n = (css || "").match(/-?[\d.]+(?:e-?\d+)?/g)?.map(Number);
    if (!n || n.length < 3) return null;
    const by = css.startsWith("color(srgb") ? 255 : 1;
    return { r: n[0] * by, g: n[1] * by, b: n[2] * by, a: n[3] ?? 1 };
  }
  const hex = (c) => "#" + [c.r, c.g, c.b].map((v) => Math.max(0, Math.min(255, Math.round(v))).toString(16).padStart(2, "0")).join("");
  const mix = (top, under) => ({ r: top.r * top.a + under.r * (1 - top.a), g: top.g * top.a + under.g * (1 - top.a), b: top.b * top.a + under.b * (1 - top.a), a: 1 });
  function ground(node) {
    const layers = [];
    for (let n = node; n; n = n.parentElement) { const c = rgba(frame.contentWindow.getComputedStyle(n).backgroundColor); if (c?.a) { layers.push(c); if (c.a >= 1) break; } }
    return layers.reverse().reduce((under, c) => mix(c, under), rgba(getComputedStyle(frame).backgroundColor) || { r: 30, g: 30, b: 30, a: 1 });
  }
  function contrastOf(node) {
    const bg = ground(node), style = frame.contentWindow.getComputedStyle(node), fg = rgba(style.color);
    if (!fg || !node.textContent.trim()) return null;
    const lum = (c) => [c.r, c.g, c.b].map((v) => { const s = Math.max(0, v) / 255; return s <= 0.04045 ? s / 12.92 : ((s + 0.055) / 1.055) ** 2.4; }).reduce((sum, v, i) => sum + v * [0.2126, 0.7152, 0.0722][i], 0);
    const [a, b] = [lum(mix(fg, bg)), lum(bg)], size = parseFloat(style.fontSize), large = size >= 24 || (size >= 18.6 && Number(style.fontWeight) >= 700);
    return { ratio: (Math.max(a, b) + 0.05) / (Math.min(a, b) + 0.05), need: large ? 3 : 4.5 };
  }
  // What the board draws where the theme says nothing, shown as a hint in the field.
  function drawnAs(node, prop) {
    if (!node?.isConnected) return undefined;
    const s = frame.contentWindow.getComputedStyle(node), px = (v) => { const n = parseFloat(v); return Number.isFinite(n) ? Math.round(n) : undefined; };
    const color = (v) => { const c = rgba(v); return c?.a ? hex(c) : undefined; };
    switch (prop) {
      case "text": return color(s.color); case "fill": return color(s.backgroundColor); case "border": return px(s.borderTopWidth) || px(s.borderBottomWidth) || px(s.borderLeftWidth) ? color(px(s.borderTopWidth) ? s.borderTopColor : px(s.borderBottomWidth) ? s.borderBottomColor : s.borderLeftColor) : undefined;
      case "font": return s.fontFamily; case "size": return px(s.fontSize); case "weight": return Number(s.fontWeight) || undefined; case "leading": return parseFloat(s.lineHeight) ? Math.round((parseFloat(s.lineHeight) / parseFloat(s.fontSize)) * 100) : undefined;
      case "borderWidth": return Math.max(px(s.borderTopWidth), px(s.borderBottomWidth), px(s.borderLeftWidth)); case "radius": return px(s.borderTopLeftRadius); case "opacity": return Math.round(Number(s.opacity) * 100);
      case "padX": return px(s.paddingLeft); case "padY": return px(s.paddingTop); case "gap": return px(s.columnGap) ?? 0; case "width": return Math.round(node.getBoundingClientRect().width); case "height": return Math.round(node.getBoundingClientRect().height);
      case "icon": { const i = node.matches("svg, .ic, .cd-dot") ? node : node.querySelector(".ic"); return i ? Math.round(i.getBoundingClientRect().width) : undefined; }
      case "zoom": case "share": return 100; case "x": case "y": case "spacing": case "lines": return 0;
      default: return undefined;
    }
  }

  // ---- One field ------------------------------------------------------------------------------------
  // Each is { node, sync }: sync puts in it what the theme now says, unless it is being typed in.
  const busy = (n) => document.activeElement === n, FONTS = [
    "system-ui, sans-serif", "Ubuntu, sans-serif", "Cantarell, sans-serif", "Noto Sans, sans-serif", "Liberation Sans, sans-serif", "DejaVu Sans, sans-serif",
    "Segoe UI, sans-serif", "Inter, sans-serif", "Arial, sans-serif", "Verdana, sans-serif", "Trebuchet MS, sans-serif",
    "Georgia, Liberation Serif, DejaVu Serif, Noto Serif, serif", "Palatino, serif", "Times New Roman, Liberation Serif, serif",
    "JetBrains Mono, monospace", "Ubuntu Mono, monospace", "DejaVu Sans Mono, monospace", "Liberation Mono, monospace",
    "Cascadia Code, monospace", "Consolas, monospace", "Courier New, monospace",
  ];
  const fontList = h("datalist", { id: "te-fonts" }, FONTS.map((f) => h("option", { value: f })));
  function field(title, control, get, set, hint) {
    const clear = iconBtn("reset", () => { set(undefined); model.settle(); }, `Reset ${title}`, "te-clear"), row = h("div", { cls: "te-f" }, h("label", { text: title, title: hint || title }), control.node, clear);
    const first = control.node.matches("input, select") ? control.node : control.node.querySelector("input, select");
    if (first) { first.id = "f" + Math.random().toString(36).slice(2); row.firstChild.htmlFor = first.id; }
    return { node: row, sync() { const v = get(); control.sync(v); row.classList.toggle("te-set", v !== undefined); clear.disabled = v === undefined; } };
  }
  function intInput(spec, set, drawn) {
    const node = h("input", { type: "number", min: String(spec.min), max: String(spec.max), step: String(spec.step || 1), title: `${spec.min} to ${spec.max}${spec.unit ? " " + spec.unit : ""}`,
      oninput: () => { const n = Number(node.value); if (node.value === "") set(undefined); else if (n >= spec.min && n <= spec.max) set(Math.round(n)); node.toggleAttribute("aria-invalid", node.value !== "" && !(n >= spec.min && n <= spec.max)); }, onchange: () => model.settle(), onblur: () => { node.removeAttribute("aria-invalid"); refresh(); } });
    return { node: spec.unit ? h("span", { cls: "te-unit", "data-unit": spec.unit }, node) : node, sync(v) { if (!busy(node)) node.value = v ?? ""; node.placeholder = drawn?.() ?? ""; } };
  }
  function pickInput(choices, set) {
    const node = h("select", { onchange: () => { set(node.value === "" ? undefined : node.value); model.settle(); } });
    options(node, [["", "As it is"], ...choices]);
    return { node, sync(v) { node.value = v ?? ""; } };
  }
  function flagInput(set, off) { const node = h("input", { type: "checkbox", onchange: () => { set(node.checked || off); model.settle(); } }); return { node, sync(v) { node.checked = v === true; } }; }
  function fontInput(set, drawn) {
    const node = h("input", { type: "text", list: "te-fonts", title: "One font, or several with commas between them: the first one this computer has is used", oninput: () => { const v = node.value.trim(), ok = !v || Design.PROPS.font.ok(v); node.toggleAttribute("aria-invalid", !ok); if (ok) set(v || undefined); }, onchange: () => model.settle() });
    return { node, sync(v) { if (!busy(node)) node.value = v ?? ""; node.placeholder = drawn?.() ?? ""; } };
  }
  // A color of its own as #RRGGBB, or one of the board's by name, which follows the theme's colors. Both with an opacity.
  const NAMES = [["Its own", [["", "As it is"], ["own", "Own color"]]], ["The board’s", Object.entries(Design.COLORS).map(([k, [, t]]) => ["@" + k, t])], ["The card’s", Object.entries(Design.LIVE_COLORS).map(([k, [, t]]) => ["@" + k, t])]];
  function readColor(v) {
    if (!v) return { name: "", alpha: 100 };
    if (v.startsWith("@")) { const [name, a] = v.split("/"); return { name, alpha: a === undefined ? 100 : Number(a) }; }
    return { name: "own", hex: v.slice(0, 7), alpha: v.length === 9 ? Math.round((parseInt(v.slice(7), 16) / 255) * 100) : 100 };
  }
  const writeColor = ({ name, hex: own, alpha }) => (!name ? undefined : name === "own" ? own + (alpha < 100 ? Math.round((alpha / 100) * 255).toString(16).padStart(2, "0") : "") : name + (alpha < 100 && name !== "@none" ? "/" + alpha : ""));
  function colorInput(set, drawn, named = true) {
    let now = readColor();
    const put = (next, done) => { now = { ...now, ...next }; if (now.name === "own") now.hex ||= drawn?.() || "#808080"; set(writeColor(now)); if (done) model.settle(); };
    const swatch = h("input", { type: "color", title: "Pick a color", oninput: () => put({ name: "own", hex: swatch.value }), onchange: () => model.settle() });
    const names = named && h("select", { title: "A color of its own, or one of the board’s, which follows the theme", onchange: () => put({ name: names.value }, true) });
    if (names) options(names, NAMES);
    const code = h("input", { type: "text", maxLength: 9, cls: "te-code", title: "As #RRGGBB", "aria-label": "Color as #RRGGBB", oninput: () => { const v = code.value.trim(), full = /^#?[0-9a-f]{6}$/i.test(v); code.toggleAttribute("aria-invalid", !!v && !full); if (full) put({ name: "own", hex: "#" + v.replace("#", "").toLowerCase() }); }, onchange: () => model.settle() });
    const alpha = h("input", { type: "number", min: "0", max: "100", title: "Opacity, in percent", "aria-label": "Opacity in percent", oninput: () => { const n = Number(alpha.value); if (alpha.value !== "" && n >= 0 && n <= 100) put({ alpha: Math.round(n), ...(now.name ? {} : { name: "own" }) }); }, onchange: () => model.settle() });
    const node = h("span", { cls: "te-color" }, swatch, names, code, h("span", { cls: "te-unit", "data-unit": "%" }, alpha));
    return { node, sync(v) {
      now = readColor(v);
      const css = now.hex || (now.name.startsWith("@") && canvas ? hex(resolved(Design.colorCss(now.name)) || { r: 128, g: 128, b: 128 }) : drawn?.());
      if (!busy(swatch) && css) swatch.value = css;
      node.classList.toggle("te-none", !css);
      if (names) names.value = now.name;
      if (!busy(code)) code.value = now.hex || ""; code.placeholder = css || "none"; code.hidden = named && now.name.startsWith("@");
      if (!busy(alpha)) alpha.value = v ? now.alpha : ""; alpha.disabled = now.name === "@none";
    } };
  }
  // A color of the board as the board has it now, read from a node of its own that is never seen.
  let probe = null;
  function resolved(css) {
    const host = frameDoc?.querySelector(".vs") || frameDoc?.body;
    if (!host) return null;
    if (!probe?.isConnected || probe.ownerDocument !== frameDoc) { probe = frameDoc.createElement("i"); probe.hidden = true; host.append(probe); }
    probe.style.color = css;
    return rgba(frame.contentWindow.getComputedStyle(probe).color);
  }
  const SHADOWS = [["none", "None"], ["soft", "Soft"], ["raised", "Raised"], ["deep", "Deep"], ["glow", "Glow"], ["inner", "Inner"], ["own", "Your own"]];
  const PRESET = { soft: { x: 0, y: 1, blur: 4, spread: 0, color: "#00000040" }, raised: { x: 0, y: 4, blur: 12, spread: 0, color: "#00000059" }, deep: { x: 0, y: 12, blur: 32, spread: 0, color: "#00000080" }, glow: { x: 0, y: 0, blur: 14, spread: 1, color: "@accent/60" }, inner: { x: 0, y: 1, blur: 4, spread: 0, color: "#00000059", inset: true } };
  function shadowInput(set) {
    let now, open = false;
    const kindPick = h("select", { onchange: () => { const v = kindPick.value; open = v === "own"; set(v === "" ? undefined : v === "none" ? "none" : v === "own" ? (now && now !== "none" ? now : { ...PRESET.raised }) : { ...PRESET[v] }); model.settle(); refresh(); } });
    options(kindPick, [["", "As it is"], ...SHADOWS]);
    const put = (next) => set({ ...now, ...next });
    const nums = Object.entries(Design.SHADOW).map(([k, [min, max]]) => { const f = intInput({ min, max, unit: "px" }, (v) => put({ [k]: v ?? 0 })); return { k, f, node: h("label", { cls: "te-mini" }, h("span", { text: { x: "Across", y: "Down", blur: "Blur", spread: "Spread" }[k] }), f.node) }; });
    const color = colorInput((v) => put({ color: v || "#00000059" })), inside = flagInput((v) => { const { inset: _inset, ...rest } = now; set(v ? { ...rest, inset: true } : rest); });
    const more = h("div", { cls: "te-shadow" }, h("div", { cls: "te-minis" }, nums.map((n) => n.node)), color.node, h("label", { cls: "te-check" }, inside.node, h("span", { text: "Inside" })));
    return { node: h("span", { cls: "te-stack" }, kindPick, more), sync(v) {
      now = v;
      const own = v && v !== "none", preset = own && Object.entries(PRESET).find(([, p]) => Design.same(Object.entries(p).sort(), Object.entries(v).sort()))?.[0];
      kindPick.value = !v ? "" : v === "none" ? "none" : preset && !open ? preset : "own";
      more.hidden = !own || (!!preset && !open);
      if (own) { for (const n of nums) n.f.sync(v[n.k]); color.sync(v.color); inside.sync(v.inset); }
    } };
  }

  // ---- What the picked part is like, on the right ---------------------------------------------------
  const side = h("aside", { cls: "te-side-r", "aria-label": "Settings of the picked part" }), body = h("div", { cls: "te-insp" });
  const tabs = [["part", "Selected part"], ["board", "Whole board"]].map(([id, text]) => h("button", { type: "button", role: "tab", cls: "te-tab", text, data: { tab: id }, onclick: () => { tab = id; inspect(); } }));
  side.append(h("div", { cls: "te-tabs", role: "tablist" }, tabs), body);
  const SECTIONS = [["Text", ["text", "font", "size", "weight", "italic", "caps", "spacing", "leading", "align", "lines"]], ["Background", ["fill", "fill2", "angle"]], ["Border", ["border", "borderWidth", "borderStyle", "sides", "radius"]], ["Shadow", ["shadow"]],
    ["Size and space", ["width", "share", "height", "icon", "zoom", "padX", "padY", "gap", "opacity"]], ["Nudge", ["x", "y"]]];
  const contrast = () => (Theme.kind() === "hc" ? [h("p", { cls: "te-hint", text: "High contrast keeps VS Code’s own colors, so colors and shadows set here show only in its other themes." })] : []);
  let drawnFor = "", syncs = [];
  function inspect() {
    if (!model?.draft || !canvas) return;
    for (const t of tabs) t.setAttribute("aria-selected", String(t.dataset.tab === tab));
    const key = tab === "part" ? `part ${chosen?.id} ${stateOf} ${!!chosen?.node} ${homeOf(chosen?.id, chosen?.node)?.place.id} ${Theme.kind()}` : "board " + Theme.kind();
    if (key !== drawnFor) { drawnFor = key; syncs = []; body.replaceChildren(...(tab === "part" ? partPage() : boardPage())); body.scrollTop = 0; }
    for (const s of syncs) s();
  }
  const add = (f) => { syncs.push(f.sync); return f.node; };
  const section = (title, ...kids) => h("section", {}, h("h3", { text: title }), ...kids);
  function partField(id, prop, state) {
    const spec = model.spec(id, prop), set = (v) => model.set(id, { [prop]: v }, { state, merge: `field ${id} ${state} ${prop}` }), drawn = () => (state ? undefined : drawnAs(chosen?.node, prop));
    const control = spec.kind === "int" ? intInput(spec, set, drawn) : spec.kind === "color" ? colorInput(set, drawn) : spec.kind === "pick" ? pickInput(spec.choices, set) : spec.kind === "flag" ? flagInput(set, undefined) : spec.kind === "font" ? fontInput(set, drawn) : shadowInput(set);
    return add(field(spec.title, control, () => model.value(id, prop, state), set, prop === "lines" ? "0 shows all of it" : undefined));
  }
  function gallery() {
    const cards = Array.from(templates, ([key, t]) => {
      const swatch = h("span", { cls: "te-swatch", "aria-hidden": "true" });
      for (const color of ["boardBackground", "accent", "needsYou", "review"]) {
        const stripe = h("i"); stripe.style.backgroundColor = t.theme.properties[color]; swatch.append(stripe);
      }
      const hint = h("span", { text: t.description, "aria-live": "polite" });
      const card = h("button", { type: "button", cls: "te-template", onclick: () => leave(() => begin(key)) },
        swatch, h("strong", { text: t.theme.name }), h("span", { cls: "te-hint", text: t.layoutName }), hint);
      syncs.push(() => {
        const current = template === t && !model.draft.id;
        card.setAttribute("aria-current", String(current));
        const text = current && show.layout === t.layout && show.view === (t.view || "board") ? t.practice : t.description;
        if (hint.textContent !== text) hint.textContent = text;
      });
      return card;
    });
    return section("Beginner themes", ...cards, h("p", { cls: "te-hint", text: "Practice on sample tasks. No agent runs here. “Save and use” keeps a copy. Clear “Use this layout too” to keep your current layout." }), ...contrast());
  }
  function partPage() {
    if (!chosen) return [
      ...(templates.size ? [gallery()] : []),
      h("p", { cls: "te-hint", text: "Click a part of the board to change it." }),
      h("ul", { cls: "te-hint" }, ["Drag a part to where you want it.", "Drag the squares on its edge to resize it. The one at the corner changes its text.", "Hold Shift or Alt and drag to nudge it out of its place.", "Delete hides it, and the eye on the left brings it back.", "Esc picks what it is in."].map((text) => h("li", { text }))),
    ];
    const { id, node } = chosen, e = Design.get(id), out = [], up = node ? pathFrom(node).slice(1).reverse() : [];
    if (up.length) out.push(h("nav", { cls: "te-crumbs", "aria-label": "What it is in" }, up.map((p) => btn(Design.get(p.id).title, () => pick(p.id, p.node), "Pick this instead"))));
    const eye = btn("", () => toggle(id), ""), clear = btn("Reset", () => model.reset(id), "Take away all this theme says about this part, other than where it is");
    syncs.push(() => { const keep = model.kept(id), on = model.shown(id); eye.textContent = on ? "Hide" : "Show"; eye.disabled = !!keep; eye.title = keep ? `Always shown. ${keep}` : on ? "Hide this part" : "Show this part"; clear.disabled = !model.touched(id); });
    out.push(h("div", { cls: "te-head" }, h("h2", { text: e.title }), eye, clear), ...contrast());
    const kids = e.kind === true ? [...Design.ELEMENTS.values()].filter((x) => x.of === id && node?.matches(x.sel)) : [];
    if (e.of || kids.length) out.push(h("div", { cls: "te-seg" }, h("button", { type: "button", cls: "te-b", text: "This one", "aria-pressed": String(!!e.of), onclick: () => { if (kids[0]) pick(kids[0].id, node); } }), h("button", { type: "button", cls: "te-b", text: "All of its kind", title: Design.get(e.of || id).title, "aria-pressed": String(!e.of), onclick: () => { if (e.of) pick(e.of, node); } })));
    if (!node) out.push(h("p", { cls: "te-hint", text: model.shown(id) ? "It is not on the board as drawn now. What you set still holds where it is." : "It is hidden." }));
    if (e.states.length) {
      const states = h("select", { onchange: () => { stateOf = states.value; inspect(); } });
      options(states, [["", "Always"], ...e.states.map((s) => [s, Design.STATES[s][0]])], stateOf);
      out.push(h("div", { cls: "te-f" }, h("label", { text: "When" }), states));
    }
    const warn = h("p", { cls: "te-warn", hidden: true });
    if (e.can.has("text") && !stateOf) { out.push(warn); syncs.push(() => { const c = chosen?.node?.isConnected && contrastOf(chosen.node); warn.hidden = !c || c.ratio >= c.need; if (c) warn.textContent = `Hard to read: its contrast is ${c.ratio.toFixed(1)} to 1. Aim for ${c.need} to 1 or more.`; }); }
    const home = homeOf(id, node);
    if (!stateOf && home) {
      const { place } = home, both = ["rows", "zones"].includes(place.kind), dirs = both ? ["left", "up", "down", "right"] : place.down || place.kind === "stack" ? ["up", "down"] : ["left", "right"], back = btn("Usual order", () => model.unplace(place.id), "Put everything in it back where the board has it");
      syncs.push(() => { back.disabled = model.draft.design.place[place.id] === undefined; });
      out.push(section("Place: " + place.title, h("div", { cls: "te-place" }, dirs.map((d) => iconBtn(d, () => stepTo(d), `Move it ${d} (Alt+arrow)`)), back)));
    }
    for (const [title, props] of SECTIONS) {
      const own = props.filter((p) => model.allows(id, p, stateOf));
      if (own.length) out.push(section(title, ...own.map((p) => partField(id, p, stateOf))));
    }
    return out;
  }
  function boardField(key, spec) {
    const set = (v) => model.setBoard(key, v, "board " + key), base = () => Theme.source({ palette: model.draft.design.base || "editor" }, Theme.kind() === "light" ? "light" : "dark")[0][key];
    const token = Theme.TOKENS[key], drawn = spec["x-control"] === "color" ? () => base()?.slice(0, 7) || (token && hexOf(token)) : () => base();
    const control = spec.type === "integer" ? intInput({ min: spec.minimum, max: spec.maximum }, set, drawn) : spec["x-control"] === "color" ? colorInput(set, drawn, false) : spec.enum ? pickInput(spec.options || spec.enum.map((v) => [v, v[0].toUpperCase() + v.slice(1)]), set) : fontInput(set, drawn);
    return add(field(spec.title, control, () => model.draft.properties[key], set));
  }
  const hexOf = (token) => { const c = resolved(`var(${token}, transparent)`); return c?.a ? hex(c) : undefined; };
  function boardPage() {
    const base = h("select", { title: "This theme follows it, dark and light, in all it does not say itself", onchange: () => model.setBase(base.value) });
    options(base, [["", "VS Code’s colors"], ...Theme.PALETTES.filter(([id]) => id !== "editor")]);
    syncs.push(() => { base.value = model.draft.design.base || ""; });
    const out = [...contrast(), h("div", { cls: "te-f" }, h("label", { text: "Starts from" }), base)], byGroup = new Map(), linked = new Set();
    for (const e of Design.ELEMENTS.values()) { if (e.part) linked.add("part." + e.part); for (const row of Object.values(e.links || {})) linked.add("part." + row); }
    for (const [key, spec] of Object.entries(Theme.CONTROLS)) { if (linked.has(key)) continue; const g = (key.startsWith("part.") ? "More: " : "") + spec["x-group"]; byGroup.set(g, [...(byGroup.get(g) || []), [key, spec]]); }
    // The fields of a group are made when it is first opened: there are more than a hundred in all.
    for (const [title, list] of byGroup) {
      const box = h("details", { ontoggle: () => { if (box.open && box.childElementCount === 1) { const from = syncs.length; box.append(...list.map(([key, spec]) => boardField(key, spec))); for (const s of syncs.slice(from)) s(); } } }, h("summary", { text: title }));
      const mark = () => box.classList.toggle("te-changed", list.some(([key]) => Object.hasOwn(model.draft.properties, key)));
      syncs.push(mark); out.push(box);
      if (title === "Colors") box.open = true;
    }
    const old = h("p", { cls: "te-hint" }), clear = btn("Clear them", () => model.clearOlder(), "Take away what the Appearance dialog set for single parts"), olds = h("div", {}, old, clear);
    syncs.push(() => { const n = model.older().length; olds.hidden = !n; old.textContent = `${n} ${n === 1 ? "setting" : "settings"} of single parts from the Appearance dialog ${n === 1 ? "goes" : "go"} before what you do here.`; });
    return [...out, olds];
  }

  // ---- Starting, and the host -----------------------------------------------------------------------
  const left = h("aside", { cls: "te-side-l", "aria-label": "The board’s parts" }, search, partsBox);
  document.body.append(bar, h("main", { cls: "te-main" }, left, stage, side), chip, fontList);
  buildParts(); tryIt(false);
  // The size it will have, before it is filled: the board draws itself for the width it finds.
  fit();
  let keeping = 0;
  // What is not saved yet is given to the host, which has it again when the editor is next opened.
  function keepDraft() { clearTimeout(keeping); keeping = setTimeout(() => send("themeDraft", { draft: model.dirty() ? { ...model.draft, layout: show.layout } : null }), 400); }
  function startWith(m) {
    const look = m.look || {}, layouts = canvas.layouts(), known = (l) => layouts.some(([id]) => id === l);
    options(layoutPick, layouts);
    for (const t of sources.templates || []) {
      const layoutName = layouts.find(([id]) => id === t.layout)?.[1];
      const theme = layoutName && attempt(() => Theme.readFile(t.text));
      if (theme) templates.set("template:" + t.id, { ...t, layoutName, theme });
    }
    show.layout = [m.draft?.layout, m.layout, look.layout].find(known) || "control";
    model = createThemeModel({ Design, Theme, list: canvas.PART_LIST, changed: () => { draw(); if (model) keepDraft(); } });
    model.takeLook(look);
    dress(); fit();
    if (m.draft && model.restore(m.draft)) ask(`Your changes to “${model.draft.name}” from last time are here, not saved yet.`, [["Keep on", null], ["Discard them", () => begin(model.draft.id ? "theme:" + model.draft.id : look.palette || "editor")]]);
    else model.start(look.palette || "editor");
    drawNow();
    frameDoc.addEventListener("scroll", later, true);
    new frame.contentWindow.MutationObserver(() => { invalidateSeen(); later(); }).observe(frameDoc.body, { childList: true, subtree: true, attributes: true, attributeFilter: ["class", "hidden", "open"] });
    new MutationObserver(() => { dress(); draw(); }).observe(document.documentElement, { attributes: true, attributeFilter: ["style"] });
    new MutationObserver(() => { dress(); draw(); }).observe(document.body, { attributes: true, attributeFilter: ["class"] });
    new ResizeObserver(fit).observe(stage);
    document.body.dataset.ready = "1";
  }
  window.addEventListener("message", (ev) => {
    const m = ev.data;
    if (m?.type === "start" && !sources) { sources = m.sources; load(() => startWith(m)); }
    if (m?.type === "look" && model) model.takeLook(m.look);
    if (m?.type === "importedTheme" && model) {
      if (m.error) say(String(m.error), true);
      else attempt(() => { const { dropped, hidden, ...theme } = Theme.readFile(m.text); selectTemplate(null); model.adopt(theme); pick(null); drawNow(); say(["Imported. Save it to keep it.", hidden.length ? `It hides ${hidden.length} ${hidden.length === 1 ? "part" : "parts"}.` : "", dropped ? `${dropped} ${dropped === 1 ? "setting" : "settings"} this version cannot draw were left out.` : ""].filter(Boolean).join(" ")); });
    }
  });
  send("ready");
})();
