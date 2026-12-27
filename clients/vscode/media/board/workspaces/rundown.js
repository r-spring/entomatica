// Rundown · time runs down the page, sessions stand side by side: a day calendar of what each one did.
// New to this project. This file is GPLv3, as the rest of the page.
//
// Every row is an equal slice of time, or a stretch in which nothing worked, folded into one row. All rows are
// equally high, so a row's place is its number times the height, and only those near the window are on the page.
const RUNDOWN_SLICES = [[60000, "1 min"], [300000, "5 min"], [900000, "15 min"], [1800000, "30 min"]];
Entomatica.register({
  id: "rundown", name: "Rundown", description: "Time runs down, sessions stand side by side: what each did in every slice of the day.",
  mark: "M3 3h18v18H3zM8 3v18M14.5 3v18M3 8h18M10 11.5h2.5M10 15h2.5M17 11.5h2M17 18h2",
  colors: { background: "#11161c", surface: "#1a2129", ink: "#f3f6f8", muted: "#b4c0cc", accent: "#62dcc4", button: "#0d1716", "needs-input": "#ff9a62", review: "#7fe0a0", running: "#62bdff", queued: "#c4a8ff", done: "#a9b5c1", claude: "#ff9472", codex: "#62b9ff", grok: "#6ee2af", antigravity: "#cb9fff" },
  defaults: { density: "compact", composer: "bottom", inspector: "wide" },
  options: { rows: { label: "Row height", values: ["short", "tall"] } },
  key: BoardTime.key,
  mount(ui, main) {
    const T = BoardTime, { h, box, text, view, icon } = ui, narrow = ui.narrow, v = { rows: [], open: new Set(), wide: new Map(), heads: new Map(), cols: new Map(), tasks: [], order: [], places: new Map() };
    const PREF = `ws.rundown-cols${narrow ? "N" : ""}`, MIN = 44, OWN = narrow ? 116 : 156, CLOCK = narrow ? 52 : 72, tall = ui.profile.options.rows === "tall", H = tall ? 54 : 36, FOLD = 3;
    const nodeKey = (e) => e.target.closest?.(".rd-item");
    v.studio = box(`rd-studio${tall ? " rd-tall" : ""}`); v.scroll = box("rd-scroll ws-scroll"); v.head = box("tk-cols rd-head"); v.body = box("tk-cols rd-body"); v.clock = box("rd-clock"); v.folds = box("rd-folds");
    v.corner = box("rd-corner"); v.note = text("tk-note", "", "p"); v.read = h("output", { className: "rd-read tk-num" }); v.grid = box("rd-grid");
    v.studio.style.setProperty("--rd-h", `${H}px`); v.studio.style.setProperty("--rd-clock", `${CLOCK}px`);
    v.selected = ui.region("rd-selected", "selected"); v.steps = box("rd-steps"); v.info = box("rd-info"); v.selected.append(v.steps, v.info);
    v.follow = T.follow(ui, { go: () => v.pin(), onchange: (on) => { if (!on) { v.since = Date.now(); v.mark(); } v.draw(); } });
    v.legend = T.legend(ui, { onpick: () => v.draw() });
    v.asks = ui.btn("", () => v.nextAsk(), "rd-asks", T.swatch("ask"), "rd-asks"); v.askWords = v.asks.appendChild(h("span")); v.asks.title = "Go to the next session that needs your answer";
    const slice = () => (RUNDOWN_SLICES.some(([ms]) => ms === view.slice) ? view.slice : 300000);
    v.slice = T.choice(ui, "Time in one row", "slice", RUNDOWN_SLICES.map(([ms, w]) => [ms, `${w} a row`]), slice(), (x) => { v.mark(); v.open.clear(); ui.set({ slice: Number(x) }); });
    v.scope = T.choice(ui, "Which sessions", "scope", [["open", "Open tasks"], ["live", "Live sessions"], ["all", "Done tasks too"]], view.scope || "open", (x) => ui.set({ scope: x }), "Which sessions have a column. Live: at work, or waiting for you or for other work");
    v.menu = ui.btn("Columns", () => v.pickCols(), "tk-menu", icon("layout"), "rd-columns"); v.menu.title = "Show, hide or reset the sessions' columns. Drag a heading to move it, its edge to size it";
    v.scroll.append(v.head, v.body, v.note); v.grid.append(v.scroll, v.follow.jump);
    v.dock = T.dock(ui, [{ id: "grid", name: "Sessions", node: v.grid, flex: true, fixed: true, min: narrow ? 200 : 320 }, { id: "selected", name: "Selected session", node: v.selected, w: 380, min: narrow ? 110 : 240, h: 230 }], { onsize: () => v.sized() });
    v.dock.top("grid").append(v.read);
    v.studio.append(box("tk-bar", h("h1", {}, ui.shape(ui.def.mark), "Rundown"), v.follow.button, v.slice, v.scope, v.asks, box("tk-gap"), v.menu), box("rd-key", v.legend.node), v.dock.root);
    main.append(v.studio);

    // ---- The sessions' columns: order, widths and which are hidden. The set of them changes, so they are kept apart from the
    // shared tables, as "12:220" or "-12:220" when hidden. A width of 0 shares the room that is left.
    v.load = () => {
      const kept = JSON.stringify(boardPref(PREF, [])); if (kept === v.kept) return; v.kept = kept; v.places.clear(); v.order = [];
      const list = JSON.parse(kept); for (const word of Array.isArray(list) ? list : []) { const m = /^(-?)(.+):(\d+)$/.exec(word); if (m && !v.places.has(m[2])) { v.places.set(m[2], { w: Number(m[3]), hidden: !!m[1] }); v.order.push(m[2]); } }
    };
    v.save = () => { const here = new Set(ui.rows.map((t) => t.id)); if (v.order.length > 200) v.order = v.order.filter((id) => here.has(id)); const list = v.order.map((id) => { const p = place(id); return `${p.hidden ? "-" : ""}${id}:${Math.round(p.w)}`; }); v.kept = JSON.stringify(list); saveBoardPref(PREF, list); };
    const place = (id) => { let p = v.places.get(id); if (!p) v.places.set(id, p = { w: 0, hidden: false }); return p; };
    // At first: those that ask, those at work, those that wait, then the ended. A session new since then goes in by the
    // same order, but the others stay where they are, whatever becomes of them: a column must not walk off by itself.
    const rank = (t) => { const n = T.nowOf(t); return n.k === "ask" ? 0 : n.busy ? 1 : n.k === "queued" ? 3 : n.k === "off" ? 4 : 2; };
    v.arrange = (tasks) => {
      v.load(); const known = new Set(v.order), byId = new Map(tasks.map((t) => [t.id, t]));
      if (tasks.some((t) => !known.has(t.id))) tasks = tasks.map((t) => [t, rank(t)]).sort((a, b) => a[1] - b[1]).map(([t]) => t);
      tasks.forEach((t, i) => { if (known.has(t.id)) return; const next = tasks.slice(i + 1).find((x) => known.has(x.id)); v.order.splice(next ? v.order.indexOf(next.id) : v.order.length, 0, t.id); });
      return v.order.filter((id) => byId.has(id)).map((id) => byId.get(id));
    };
    v.measure = () => {
      const cols = `${CLOCK}px ${v.tasks.map((t) => { const w = place(t.id).w; return w ? `${Math.max(MIN, w)}px` : `minmax(${OWN}px, 1fr)`; }).join(" ")}`;
      if (v.tracks !== cols) { v.tracks = cols; v.studio.style.setProperty("--tk-cols", cols); v.geo = null; }
    };
    v.sized = () => { v.geo = null; v.draw(); };
    const changed = () => { v.save(); ui.redraw(); };
    v.moveCol = (id, to, after) => { if (id === to) return; v.order.splice(v.order.indexOf(id), 1); v.order.splice(v.order.indexOf(to) + (after ? 1 : 0), 0, id); changed(); };
    v.nudge = (id, by) => { const to = v.tasks[v.tasks.findIndex((t) => t.id === id) + by]; if (to) { v.moveCol(id, to.id, by > 0); v.reveal(id); v.heads.get(id)?._p.grip.focus({ preventScroll: true }); } };
    v.setWidth = (id, w) => { place(id).w = w && Math.min(900, Math.max(MIN, w)); v.measure(); v.draw(); };
    v.pickCols = () => {
      const all = v.arrange(v.scopeTasks), set = (id, on) => { place(id).hidden = !on; changed(); }, ticks = [];
      const act = (words, fn) => h("button", { type: "button", className: "ws-btn", text: words, onclick: () => { fn(); for (const [id, c] of ticks) c.checked = !place(id).hidden; } });
      const d = dialogBox("ws-dialog tk-pick", "Sessions with a column", [
        ...all.map((t) => { const c = h("input", { type: "checkbox", checked: !place(t.id).hidden, onchange: () => set(t.id, c.checked) }); ticks.push([t.id, c]); return h("label", { className: "tk-check" }, c, T.swatch(T.nowOf(t).k), `${t.title} · ${T.nowOf(t).words}`); }),
        box("ws-edit-actions", act("Show all", () => { for (const t of all) place(t.id).hidden = false; changed(); }), act("Reset order and widths", () => { v.places.clear(); v.order = []; v.save(); ui.redraw(); })),
      ], { onClose: () => { d.dlg.remove(); v.menu.focus(); } }); d.open();
    };
    // A pull with the page's zoom taken out. Escape calls it off.
    const pull = (node, { slack = 0, start, move, end, cancel }) => node.addEventListener("pointerdown", (e) => {
      if (e.button) return; const z = uiScale() || 1, x = e.clientX, y = e.clientY; let on = !slack; start(e); if (on) e.preventDefault();
      const stop = () => { for (const [n, f] of all) window.removeEventListener(n, f, true); document.body.classList.remove("tk-pulling"); };
      const all = [["pointermove", (ev) => { if (!on && Math.hypot(ev.clientX - x, ev.clientY - y) < slack) return; on = true; document.body.classList.add("tk-pulling"); ev.preventDefault(); move((ev.clientX - x) / z, ev); }],
        ["pointerup", () => { stop(); if (on) end(); }], ["pointercancel", () => { stop(); cancel(); }], ["keydown", (ev) => { if (ev.key === "Escape") { ev.preventDefault(); ev.stopPropagation(); stop(); cancel(); } }]];
      for (const [n, f] of all) window.addEventListener(n, f, true);
    });
    v.makeHead = (t) => {
      const id = t.id, words = text("", ""), name = text("", "", "strong"), by = text("rd-by", ""), swatch = T.swatch("off"); let pulled = false, to = null, from = 0, creep = 0;
      const grip = ui.title(t, () => { if (!pulled) ui.select(v.tasks.find((x) => x.id === id)); }, "rd-grip", box("rd-title", name, by, box("rd-now", swatch, words)));
      const node = ui.item(t, "tk-h rd-h", grip); node._p = { grip, name, by, words, swatch };
      const line = () => { for (const [k, n] of v.heads) { n.classList.toggle("tk-before", to?.id === k && !to.after); n.classList.toggle("tk-after", to?.id === k && to.after); } };
      const over = () => { node.classList.remove("tk-moving"); clearInterval(creep); const at = to; to = null; line(); setTimeout(() => { pulled = false; }); return at; };
      pull(grip, { slack: 5, start: () => { pulled = false; to = null; }, move: (_x, e) => {
        if (!pulled) { pulled = true; node.classList.add("tk-moving"); }
        const find = () => { to = null; for (const [k, n] of v.heads) { const r = n.getBoundingClientRect(); if (k !== id && e.clientX >= r.left && e.clientX < r.right) to = { id: k, after: e.clientX > r.left + r.width / 2 }; } line(); };
        // Held at a side of the window, the columns beyond it come in.
        const port = v.scroll.getBoundingClientRect(), way = e.clientX > port.right - 30 ? 1 : e.clientX < port.left + CLOCK + 10 ? -1 : 0;
        clearInterval(creep); if (way) creep = setInterval(() => { v.scroll.scrollLeft += way * 14; find(); }, 30); find();
      }, end: () => { const at = over(); if (at) v.moveCol(id, at.id, at.after); }, cancel: over });
      grip.addEventListener("keydown", (e) => { const by = e.altKey ? { ArrowLeft: -1, ArrowRight: 1 }[e.key] : 0; if (by) { e.preventDefault(); v.nudge(id, by); } });
      const edge = h("div", { className: "tk-edge tk-edge-x", tabIndex: 0, title: "Drag to size this column. Double-click for its own width", data: { focusKey: `rd-edge:${id}` }, attr: { role: "separator", "aria-orientation": "vertical", "aria-label": `Width of ${t.title}` } }), reset = () => { v.setWidth(id, 0); v.save(); };
      let was = 0; pull(edge, { start: () => { from = node.offsetWidth; was = place(id).w; }, move: (dx) => v.setWidth(id, from + dx), end: () => v.save(), cancel: () => v.setWidth(id, was) });
      edge.addEventListener("dblclick", reset);
      edge.addEventListener("keydown", (e) => { const by = { ArrowLeft: -16, ArrowRight: 16 }[e.key]; if (e.key === "Home") { e.preventDefault(); reset(); } else if (by) { e.preventDefault(); v.setWidth(id, node.offsetWidth + by); v.save(); } });
      node.append(edge); return node;
    };

    // ---- Rows -----------------------------------------------------------------------------------
    const slot = (ms, S) => { const off = new Date(ms).getTimezoneOffset() * 60000; return Math.floor((ms - off) / S) * S + off; };
    // The slices in which one session worked. Kept with its record, which is a new object whenever it changed.
    const worked = new WeakMap(), rowAt = (time) => { let lo = 0, hi = v.rows.length - 1; while (lo < hi) { const mid = (lo + hi + 1) >> 1; if (v.rows[mid].a <= time) lo = mid; else hi = mid - 1; } return lo; };
    function slicesOf(r, S) {
      let w = worked.get(r); if (w?.S === S) return w.set; const set = new Set();
      for (const s of r.segs) if (T.KINDS[s.k].group === "work") for (let a = slot(s.a, S); a < s.b; a += S) set.add(a);
      worked.set(r, { S, set }); return set;
    }
    v.layout = (now) => {
      const S = slice(), end = slot(now, S), recs = v.tasks.map((t) => T.of(t, now)), was = v.laid;
      if (was && was.S === S && was.end === end && was.opened === v.opened && was.recs.length === recs.length && recs.every((r, i) => r === was.recs[i])) return false;
      v.laid = { S, end, recs, opened: v.opened }; const busy = new Map([[end, 0]]); let first = end;
      for (const r of recs) {
        const all = slicesOf(r, S), tail = r.tail?.mode === "work" ? r.tail : null; if (r.from) first = Math.min(first, slot(r.from, S));
        for (const a of all) busy.set(a, (busy.get(a) || 0) + 1);
        if (tail) for (let a = slot(tail.a, S); a <= end; a += S) if (!all.has(a)) busy.set(a, (busy.get(a) || 0) + 1);
      }
      const rows = v.rows = []; let at = first;
      const gap = (to) => {
        const n = Math.round((to - at) / S); if (n <= 0) return;
        if (n >= FOLD && !v.open.has(at)) rows.push({ a: at, b: to, fold: true }); else for (let i = 0; i < n; i++) rows.push({ a: at + i * S, b: at + (i + 1) * S, n: 0, opened: i === 0 && n >= FOLD });
      };
      for (const a of [...busy.keys()].sort((x, y) => x - y)) { gap(a); rows.push({ a, b: a + S, n: busy.get(a) }); at = a + S; }
      // The run of slices between two folds that each row stands in: a block ends at a fold.
      let s = 0; rows.forEach((r, i) => { if (r.fold) s = i + 1; else r.s = s; }); let e = rows.length - 1; for (let i = e; i >= 0; i--) if (rows[i].fold) e = i - 1; else rows[i].e = e;
      const tallest = `${rows.length * H}px`; if (v.body.style.height !== tallest) v.body.style.height = tallest;
      return true;
    };
    v.unfold = (a, on) => { v.mark(); on ? v.open.add(a) : v.open.delete(a); v.opened = (v.opened || 0) + 1; v.follow.pause(); v.anchor = { a, off: v.scroll.scrollTop - rowAt(a) * H }; v.draw(); };

    // ---- Staying at the newest, or staying put --------------------------------------------------
    const lowest = () => v.scroll.scrollHeight - v.scroll.clientHeight;
    v.pin = () => { const top = lowest(); if (Math.abs(v.scroll.scrollTop - top) > 1) v.scroll.scrollTop = top; v.own = v.top = v.scroll.scrollTop; };
    // Held still, the row at the top of the window stays there, whatever comes in above it.
    v.mark = () => { const top = v.scroll.scrollTop, i = Math.min(v.rows.length - 1, Math.floor(top / H)); v.anchor = v.rows[i] ? { a: v.rows[i].a, off: top - i * H } : null; };
    v.hold = () => { if (!v.anchor || !v.scroll.clientHeight) return; const top = Math.min(lowest(), Math.max(0, rowAt(v.anchor.a) * H + v.anchor.off)); if (Math.abs(v.scroll.scrollTop - top) > 1) v.scroll.scrollTop = top; v.top = v.scroll.scrollTop; };
    v.scroll.addEventListener("scroll", () => {
      const top = v.scroll.scrollTop, was = v.top ?? top, low = lowest() - top <= 3; v.top = top;
      if (v.follow.on) { if (!low && top < (v.own ?? top) - 2) v.follow.pause(); }
      else if (low && top > was) v.follow.resume(); else v.mark();
      v.draw();
    }, { passive: true });
    v.scroll.addEventListener("wheel", (e) => { if (e.deltaY < 0 && !e.shiftKey && !e.ctrlKey && v.scroll.scrollTop > 0) v.follow.pause(); }, { passive: true });
    // The pill lies over the rows, beside them in the page: the wheel goes on through it.
    v.follow.jump.addEventListener("wheel", (e) => { v.scroll.scrollTop += e.deltaY; }, { passive: true });
    v.reveal = (id) => {
      const c = v.cols.get(id); if (!c?.isConnected) return; const left = c.offsetLeft - CLOCK, right = c.offsetLeft + c.offsetWidth - v.scroll.clientWidth;
      if (v.scroll.scrollLeft > left) v.scroll.scrollLeft = left; else if (v.scroll.scrollLeft < right) v.scroll.scrollLeft = Math.min(left, right);
    };

    // ---- What a session did in one slice ---------------------------------------------------------
    const first = (list, t) => { let lo = 0, hi = list.length; while (lo < hi) { const mid = (lo + hi) >> 1; if (list[mid].t < t) lo = mid + 1; else hi = mid; } return lo; };
    const FLAGS = { ask: "Asked you", fail: "failed", error: "Error", limit: "Limit", refused: "Refused", stop: "Stopped", merge: "Finished", checks: "Checks", prompt: "Prompt" };
    function sliceOf(r, a, b) {
      const c = { ms: {}, n: {}, open: 0, asks: false, flags: [] }, marks = {};
      T.eachSeg(r, a, b, (s) => { const d = Math.min(b, s.b) - Math.max(a, s.a); if (d <= 0) return; if (s.open && s.mode === "work") c.open += d; else c.ms[s.k] = (c.ms[s.k] || 0) + d; if (s.open && s.k === "ask") c.asks = true; });
      for (let i = first(r.tools, a); i < r.tools.length && r.tools[i].t < b; i++) { const k = r.tools[i].inner ? "inner" : r.tools[i].k; c.n[k] = (c.n[k] || 0) + 1; }
      for (let i = first(r.marks, a); i < r.marks.length && r.marks[i].t < b; i++) marks[r.marks[i].kind] = (marks[r.marks[i].kind] || 0) + 1;
      c.flags = Object.keys(marks).filter((k) => FLAGS[k]).sort((x, y) => T.MARKS[y].rank - T.MARKS[x].rank).map((k) => [k, k === "fail" ? `${marks[k]} failed` : FLAGS[k] + (marks[k] > 1 ? ` ×${marks[k]}` : "")]);
      const work = Object.keys(c.ms).filter((k) => T.KINDS[k].group === "work").sort((x, y) => c.ms[y] - c.ms[x]), rest = Object.keys(c.ms).filter((k) => !work.includes(k)).sort((x, y) => c.ms[y] - c.ms[x]);
      c.words = work.map((k) => T.KINDS[k].short + (c.n[k] > 1 ? ` ×${c.n[k]}` : ""));
      if (!work.length) c.words = c.asks ? ["Needs your answer"] : c.open ? ["Working"] : rest.length ? [T.KINDS[rest[0]].short] : [];
      c.quiet = !c.open && !work.length; return c;
    }
    // The blocks and cells of one column between two rows. A block is a run of slices spent in one state: waiting, or at
    // work with no report behind it yet.
    function itemsOf(r, i0, i1, now) {
      const out = [];
      for (let i = i0; i <= i1; i++) {
        const row = v.rows[i]; if (row.fold) continue; const to = Math.min(row.b, now); let one = null, any = false;
        T.eachSeg(r, row.a, Math.max(row.a + 1, to), (s) => { any = true; if (s.a <= row.a && s.b >= to) one = s; });
        if (!any) continue;
        if (one && (T.KINDS[one.k].group !== "work" || one.mode === "work")) {
          let from = rowAt(one.a); if (v.rows[from].a < one.a) from++; let till = one.b >= now ? v.rows.length - 1 : rowAt(one.b); if (v.rows[till].b > one.b && one.b < now) till--;
          from = Math.max(from, row.s); till = Math.max(i, Math.min(till, row.e)); out.push({ key: `b${one.a}:${v.rows[from].a}`, i: from, e: till, seg: one, a: one.a, b: one.b }); i = till; continue;
        }
        out.push({ key: `c${row.a}`, i, e: i, row, a: row.a, b: row.b });
      }
      return out;
    }
    const fade = (only, k) => (only && !only.has(k) ? " rd-dim" : "");
    function patch(n, t, r, it, only, picked) {
      if (it.seg) {
        const s = it.seg, ask = s.k === "ask", asked = ask && s.open && it.e - it.i > 1 ? ui.question(t) : "", took = T.dur(s.b - s.a), sig = `${it.i}|${it.e}|${s.k}|${s.quiet}|${took}|${asked}|${only ? [...only] : ""}|${picked}`; if (n._sig === sig) return; n._sig = sig;
        n.className = `rd-item rd-block${it.e === it.i ? " rd-one" : ""}${ask ? (s.open ? " rd-ask" : " rd-asked-then") : ""}${fade(only, s.k)}`; n.dataset.k = s.k; const name = s.mode === "work" ? (s.quiet ? "Nothing reported" : "Working") : it.e === it.i ? T.KINDS[s.k].short : s.k === "idle" ? "Waiting for you" : ask ? "Needs your answer" : T.KINDS[s.k].short;
        n.replaceChildren(box("rd-label", text("rd-what", "", "span"), asked ? text("rd-asked", asked) : null)); n.firstChild.firstChild.append(h("b", { text: name }), ` · ${took}`);
        n.setAttribute("aria-label", `${name}, ${took}, from ${T.at(s.a)}. ${t.title}`);
      } else {
        const c = sliceOf(r, it.a, it.b), S = it.b - it.a, parts = T.ORDER.filter((k) => c.ms[k]), sig = `${it.i}|${parts.map((k) => k + Math.round(c.ms[k] / S * 200))}|${Math.round(c.open / S * 200)}|${c.words}|${c.flags}|${c.asks}|${only ? [...only] : ""}|${picked}`; if (n._sig === sig) return; n._sig = sig;
        n.className = `rd-item rd-cell${c.asks ? " rd-ask" : ""}${c.quiet ? " rd-quiet" : ""}${only && !parts.some((k) => only.has(k)) ? " rd-dim" : ""}`;
        n.replaceChildren(box("rd-strip", ...parts.map((k) => h("i", { className: `tk-fill${fade(only, k)}`, data: { k }, style: { width: `${c.ms[k] / S * 100}%` } })), c.open ? h("i", { className: `tk-fill rd-open${fade(only, "think")}`, data: { k: "think" }, style: { width: `${c.open / S * 100}%` } }) : null),
          box("rd-words", h("span", { className: "rd-main" }, h("b", { text: c.words[0] || "" }), c.words.length > 1 ? ` · ${c.words.slice(1).join(" · ")}` : ""), c.flags.length ? box("rd-flags", ...c.flags.map(([k, w]) => h("span", { className: "rd-flag", data: { mark: k } }, h("i", { text: T.MARKS[k].glyph }), h("span", { text: w })))) : null));
        n.setAttribute("aria-label", `${T.at(it.a)}: ${[...c.words, ...c.flags.map((f) => f[1])].join(", ")}. ${t.title}`);
      }
      n.style.top = `${it.i * H}px`; n.style.height = `${(it.e - it.i + 1) * H}px`; n.setAttribute("aria-pressed", String(picked));
    }
    // Nodes stay as long as what they stand for is in sight, so one that is focused or pointed at is never swapped under the hand.
    function fill(host, items, make, change) {
      const had = host._nodes || new Map(), next = new Map();
      for (const it of items) { let n = had.get(it.key); if (!n) host.append(n = make(it)); had.delete(it.key); n._it = it; change(n, it); next.set(it.key, n); }
      for (const [k, n] of had) if (n === document.activeElement) next.set(k, n); else n.remove();
      host._nodes = next;
    }

    v.draw = () => {
      if (!v.ready) return; const now = Date.now(), same = v.seenH === v.scroll.clientHeight;
      // A pull on the wheel or bar that came just before this draw goes first.
      if (v.follow.on && same && v.own !== undefined && v.scroll.scrollTop < v.own - 2 && lowest() - v.scroll.scrollTop > 3) { v.follow.pause(); return; }
      v.seenH = v.scroll.clientHeight; const laid = v.layout(now); if (v.follow.on) v.pin(); else if (laid || !same) v.hold();
      const top = v.scroll.scrollTop, port = Math.max(0, v.scroll.clientHeight - v.head.offsetHeight), last = v.rows.length - 1, i0 = Math.max(0, Math.floor(top / H) - 4), i1 = Math.min(last, Math.ceil((top + port) / H) + 4), S = slice(), only = v.legend.only, pick = view.pick;
      if (!v.geo) { v.geo = new Map(v.tasks.map((t) => { const c = v.cols.get(t.id); return [t.id, [c.offsetLeft, c.offsetWidth]]; })); for (const t of v.tasks) { const w = v.geo.get(t.id)[1]; for (const n of [v.heads.get(t.id), v.cols.get(t.id)]) { n.classList.toggle("rd-thin", w < 84); n.classList.toggle("rd-slim", w < 200); } } v.studio.style.setProperty("--rd-top", `${v.head.offsetHeight}px`); v.studio.style.setProperty("--rd-port", `${v.scroll.clientWidth}px`); }
      const near = v.rows.slice(i0, i1 + 1).map((row, j) => ({ key: row.a, i: i0 + j, row })), left = v.scroll.scrollLeft, right = left + v.scroll.clientWidth;
      const day = (ms) => formatHostDate(ms, state, "toLocaleDateString", { month: "short", day: "numeric" }), topRow = v.rows[Math.min(last, Math.max(0, Math.floor(top / H)))], endRow = v.rows[Math.min(last, Math.max(0, Math.floor((top + port - 1) / H)))];
      setText(v.corner, day(topRow.a));
      fill(v.clock, near.filter((x) => !x.row.fold), () => box("rd-time"), (n, { row, i }) => {
        const live = i === last, sig = `${i}|${live}|${row.n}|${row.opened}`; if (n._sig === sig) return; n._sig = sig; n.style.top = `${i * H}px`; n.classList.toggle("rd-live", live);
        const fresh = i > 0 && day(v.rows[i - 1].a) !== day(row.a);
        n.replaceChildren(text("tk-num", T.at(row.a)), row.opened ? h("button", { type: "button", className: "rd-refold", title: "Fold this stretch again", ariaLabel: "Fold this stretch again", data: { focusKey: `fold:${row.a}` }, onclick: () => v.unfold(row.a, false) }, icon("right")) : text("rd-busy", live ? "now" : fresh ? day(row.a) : narrow || !row.n ? "" : `${row.n} busy`));
      });
      fill(v.folds, near.filter((x) => x.row.fold), ({ row }) => box("rd-fold", h("button", { type: "button", data: { focusKey: `fold:${row.a}` }, title: "Show these rows", onclick: () => v.unfold(row.a, true) }, text("rd-from tk-num", T.at(row.a)), icon("right"), text("rd-gap", ""))), (n, { row, i }) => {
        const sig = `${i}|${row.b}|${v.laid.recs.length}`; if (n._sig === sig) return; n._sig = sig; n.style.top = `${i * H}px`; let you = 0;
        for (const r of v.laid.recs) { let hit = false; T.eachSeg(r, row.a, row.b, (s) => { if (T.KINDS[s.k].group === "you") hit = true; }); if (hit) you++; }
        n.querySelector(".rd-gap").replaceChildren(h("b", { text: T.dur(row.b - row.a) }), `, nothing at work${you ? ` · ${you} waited for you` : ""}`);
      });
      const totals = {}, reach = i1 === last ? Math.floor(now / 1000) : 0;
      v.tasks.forEach((t, j) => {
        const col = v.cols.get(t.id), r = v.laid.recs[j], [x, w] = v.geo.get(t.id);
        T.eachSeg(r, topRow.a, Math.min(now, endRow.b), (s) => { totals[s.k] = (totals[s.k] || 0) + Math.min(now, endRow.b, s.b) - Math.max(topRow.a, s.a); });
        if (x + w < left || x > right) return;
        const mine = pick?.id === t.id ? pick.a : null, was = col._was, is = [r, v.laid, i0, i1, only ? [...only].join() : "", mine, r.tail ? reach : 0, t._sig]; if (was && is.every((q, i) => q === was[i])) return; col._was = is;
        fill(col, itemsOf(r, i0, i1, now), (it) => h("button", { type: "button", tabIndex: -1, data: { focusKey: `rd:${t.id}:${it.key}`, col: t.id } }), (n, it) => patch(n, t, r, it, only, mine === it.a));
      });
      v.legend.sync(totals); v.stop(); v.now();
      if (!v.follow.on) { let fresh = 0; for (const r of v.laid.recs) fresh += r.tools.length - first(r.tools, v.since || now); v.follow.sync(fresh ? `Back to now · ${fresh} new` : "Back to now"); }
      if (!v.pointed) setText(v.read, `${T.at(topRow.a, now - topRow.a)} – ${endRow === v.rows[last] ? "now" : T.at(endRow.b, now - topRow.a)}`);
    };
    // Tab reaches one cell, the picked or the newest of the selected session; the arrow keys go on from there.
    v.stop = () => {
      const col = v.t && v.cols.get(v.t.id), all = col?._nodes ? [...col._nodes.values()] : [], one = v.scroll.contains(document.activeElement) && document.activeElement.matches(".rd-item") ? document.activeElement : all.find((n) => n.getAttribute("aria-pressed") === "true") || all.reduce((m, n) => (!m || n._it.i > m._it.i ? n : m), null);
      if (one === v.stopAt) return; if (v.stopAt) v.stopAt.tabIndex = -1; if (one) one.tabIndex = 0; v.stopAt = one;
    };
    v.now = () => { for (const t of v.tasks) { const p = v.heads.get(t.id)._p, n = T.nowOf(t); if (p.swatch.dataset.k !== n.k) p.swatch.dataset.k = n.k; setText(p.words, n.busy ? n.words : `${n.words}${n.ms ? ` · ${T.dur(n.ms)}` : ""}`); p.words.parentNode.classList.toggle("rd-need", n.k === "ask"); } };
    v.goTo = (id, i) => {
      const top = i * H, port = v.scroll.clientHeight - v.head.offsetHeight; let s = v.scroll.scrollTop; if (top < s) s = top; else if (top + H > s + port) s = top + H - port;
      if (s !== v.scroll.scrollTop) { if (s < v.scroll.scrollTop) v.follow.pause(); v.scroll.scrollTop = s; if (!v.follow.on) v.mark(); }
      v.reveal(id); v.draw(); const n = [...(v.cols.get(id)?._nodes?.values() || [])].find((x) => x._it.i <= i && x._it.e >= i); if (n) n.focus({ preventScroll: true }); return !!n;
    };
    v.body.addEventListener("keydown", (e) => {
      const n = nodeKey(e), way = { ArrowUp: [0, -1], ArrowDown: [0, 1], ArrowLeft: [-1, 0], ArrowRight: [1, 0] }[e.key]; if (!n || !way || e.altKey || e.ctrlKey || e.metaKey) return; e.preventDefault();
      const port = Math.floor(v.scroll.scrollTop / H), at = Math.max(n._it.i, Math.min(n._it.e, port + 1)); let j = v.tasks.findIndex((t) => t.id === n.dataset.col), i = way[1] < 0 ? n._it.i : way[1] > 0 ? n._it.e : at;
      for (let k = 0; k < 400; k++) { j += way[0]; i += way[1]; if (!v.tasks[j] || !v.rows[i]) return; if (!v.rows[i].fold && v.goTo(v.tasks[j].id, i)) return; if (way[0] === 0 && v.rows[i].b <= T.of(v.tasks[j]).from) return; }
    });
    v.body.addEventListener("click", (e) => { const n = nodeKey(e), t = n && v.tasks.find((x) => x.id === n.dataset.col); if (!t) return; const { a, b, seg } = n._it, off = view.pick?.id === t.id && view.pick.a === a; view.pick = off ? null : { id: t.id, a, b: seg?.open ? 0 : b }; ui.select(t); if (!off) v.selected.scrollTop = v.selected.classList.contains("rd-asking") ? v.steps.offsetTop - v.selected.offsetTop : 0; });
    const read = (e) => {
      const n = e && nodeKey(e), t = n && v.tasks.find((x) => x.id === n.dataset.col); v.pointed = !!t; if (!t) return;
      const it = n._it, c = it.seg ? null : sliceOf(T.of(t), it.a, it.b), words = [`${T.at(it.a)} – ${it.seg?.open ? "now" : T.at(it.b)}`, `#${t.id} ${t.title}`, ...(c ? [...T.ORDER.filter((k) => c.ms[k]).map((k) => `${T.KINDS[k].short} ${T.dur(c.ms[k])}`), c.open ? `Working, next report not in yet ${T.dur(c.open)}` : "", ...c.flags.map((f) => f[1])] : [T.say(it.seg)])].filter(Boolean).join(" · ");
      setText(v.read, words); if (n.title !== words) n.title = words;
    };
    v.body.addEventListener("pointerover", read); v.body.addEventListener("focusin", read); v.body.addEventListener("pointerleave", () => { read(null); v.draw(); });
    v.nextAsk = () => { const all = v.arrange(v.scopeTasks).filter((t) => T.nowOf(t).k === "ask"), t = all[(all.indexOf(v.t) + 1) % all.length]; if (!t) return; if (place(t.id).hidden) { place(t.id).hidden = false; v.save(); } ui.select(t); v.reveal(t.id); };

    // The steps of the slice that was picked, over what can be done with the session.
    v.list = () => {
      const t = v.t, p = t && view.pick?.id === t.id ? view.pick : null, all = p ? T.steps(t, p.a, (p.b || Date.now()) - 1) : [], sig = p ? `${t.id}|${p.a}|${p.b}|${all.length}|${all.at(-1)?.seg?.b || 0}` : ""; v.steps.hidden = !p; if (v.steps._sig === sig) return; v.steps._sig = sig;
      if (!p) { v.steps.replaceChildren(); return; }
      if (!v.stepTop) { v.stepWords = text("", "", "strong"); v.stepTop = box("rd-steps-top", v.stepWords, ui.tool("Close these steps", icon("x"), () => { view.pick = null; ui.save(); ui.redraw(); }, "rd-close")); v.stepList = box("rd-list"); }
      setText(v.stepWords, `${T.at(p.a)} – ${p.b ? T.at(p.b) : "now"}`); if (v.stepTop.parentNode !== v.steps) v.steps.replaceChildren(v.stepTop, v.stepList);
      v.stepList.replaceChildren(...all.slice(-150).map((s) => { const names = s.seg ? T.namesOf(s.seg, 2) : "", words = s.seg ? `${T.what(s.seg)}${names ? ` · ${names}` : ""}${s.seg.fails ? ` · ${s.seg.fails} failed` : ""}` : s.text; return h("div", { className: "rd-step", title: words }, text("tk-num", T.at(s.t, 300000)), s.seg ? T.swatch(s.seg.k) : h("i", { className: "rd-glyph", data: { mark: s.mark }, text: T.MARKS[s.mark].glyph }), text("rd-said", words), text("tk-num", s.seg ? T.dur(s.seg.b - s.seg.a) : "")); }));
    };
    const seen = new ResizeObserver(() => v.sized()); seen.observe(v.scroll); ui.signal.addEventListener("abort", () => seen.disconnect());
    T.every(ui, () => { v.draw(); if (view.pick && !view.pick.b) v.list(); });
    return v;
  },
  render(ui, v) {
    const T = BoardTime, { view } = ui; let tasks = T.scoped(ui); if (view.scope === "live") tasks = tasks.filter((t) => !["off", "queued"].includes(T.nowOf(t).k));
    const t = tasks.includes(ui.selected) ? ui.selected : tasks[0] || null;
    v.scopeTasks = tasks; v.t = t; T.want(tasks); v.dock.sync(); v.follow.sync();
    const cols = v.tasks = v.arrange(tasks).filter((x) => !v.places.get(x.id)?.hidden); ui.scope(cols, t);
    const ids = new Set(cols.map((x) => x.id)); for (const m of [v.heads, v.cols]) for (const id of [...m.keys()]) if (!ids.has(id)) m.delete(id);
    for (const x of cols) {
      if (!v.heads.has(x.id)) { v.heads.set(x.id, v.makeHead(x)); v.cols.set(x.id, ui.box("rd-col")); }
      const n = v.heads.get(x.id), p = n._p; ui.tint(n, x); n.dataset.status = ui.phase(x); setText(p.name, x.title); setText(p.by, `#${x.id} · ${ui.providerName(x)}`); p.grip.title = `${x.title}. Click to select, drag to move the column. Alt with an arrow key moves it too`;
      for (const q of [n, v.cols.get(x.id)]) q.classList.toggle("rd-on", x === t);
    }
    ui.place(v.head, [v.corner, ...cols.map((x) => v.heads.get(x.id))]); ui.place(v.body, [v.clock, ...cols.map((x) => v.cols.get(x.id)), v.folds]);
    const sig = cols.map((x) => x.id).join(); if (v.colSig !== sig) { v.colSig = sig; v.geo = null; } v.measure();
    const asks = tasks.filter((x) => T.nowOf(x).k === "ask").length; v.asks.hidden = !asks; setText(v.askWords, asks === 1 ? "1 asks you" : `${asks} ask you`);
    const hidden = tasks.length - cols.length; v.dock.name("grid", `${cols.length} session${cols.length === 1 ? "" : "s"}${hidden ? `, ${hidden} hidden` : ""}`);
    v.note.hidden = cols.length > 0 && !T.loading(tasks); setText(v.note, cols.length ? "Reading the record…" : tasks.length ? "All columns are hidden. “Columns” shows them." : view.scope === "live" ? "No live sessions." : "No open tasks. Choose “Done tasks too” to see finished work.");
    v.head.hidden = v.body.hidden = !cols.length; v.ready = cols.length > 0;
    T.inspect(ui, v.info, t); v.selected.classList.toggle("rd-asking", !!(t && ui.question(t))); v.list(); v.draw();
    if (v.shown !== t?.id) { const first = v.shown === undefined; v.shown = t?.id; if (!first && t) v.reveal(t.id); }
  },
});
