// Timesheet · where the time went: one row per session over a chosen period, to sort, compare and read turn by turn.
// New to this project. This file is GPLv3, as the rest of the page.
const SHEET_PERIODS = [["1h", "Last hour", 3600000], ["4h", "Last 4 hours", 14400000], ["today", "Today"], ["24h", "Last 24 hours", 86400000], ["7d", "Last 7 days", 604800000], ["all", "Everything"]];
const BoardSheet = (() => {
  const T = BoardTime, isWork = (k) => T.KINDS[k].group === "work", isYou = (k) => T.KINDS[k].group === "you", BLIP = 1000;
  const add = (ms, k, d) => { if (d > 0) ms[k] = (ms[k] || 0) + d; };
  const total = (ms, test) => { let n = 0; for (const k in ms) if (test(k)) n += ms[k]; return n; };
  const clip = (rec, a, b, test) => { const ms = {}; T.eachSeg(rec, a, b, (s) => { if (test(s.k)) add(ms, s.k, Math.min(b, s.b) - Math.max(a, s.a)); }); return ms; };
  // A turn is one go at work without a stop; a gap is what lies between two. Made once for each state of a record,
  // from its closed stretches: the open one grows with the clock and is put on in `read`.
  const whole = new WeakMap();
  function turnsOf(rec) {
    let out = whole.get(rec); if (out) return out;
    const list = []; let cur = null, gap = null;
    for (const s of rec.segs) {
      const d = s.b - s.a;
      if (isWork(s.k)) { if (!cur) { list.push(cur = { id: s.a, a: s.a, b: s.b, ms: {}, gap }); gap = null; } cur.b = s.b; add(cur.ms, s.k, d); }
      else { if (cur && d < BLIP) continue; cur = null; gap ||= { a: s.a, ms: {} }; gap.b = s.b; gap.k = s.k; add(gap.ms, s.k, d); }
    }
    whole.set(rec, out = { list, cur, gap }); return out;
  }
  // One session from `a` to `b`: its figures, and its turns cut to that time.
  function read(t, rec, a, b) {
    const base = turnsOf(rec), tail = rec.tail, turns = [], sum = T.sum(t, a, b); let gap = base.gap && base.gap.b > a ? { ...base.gap } : null;
    for (const x of base.list) if (x.b > a && x.a < b) turns.push({ ...x, open: 0, tools: 0, fails: 0 });
    if (tail && tail.b > a && tail.a < b) {
      const from = Math.max(a, tail.a), d = tail.b - from;
      if (tail.mode === "work") {
        let x = turns[turns.length - 1];
        if (!x || x.id !== base.cur?.id) { x = { id: tail.a, a: from, b: tail.b, ms: {}, gap, open: 0, tools: 0, fails: 0 }; turns.push(x); gap = null; } else x.ms = { ...x.ms };
        x.b = tail.b; x.open = d; x.live = true; add(x.ms, "think", d);
      } else { gap = gap ? { ...gap, ms: { ...gap.ms } } : { a: tail.a, ms: {} }; gap.b = tail.b; gap.k = tail.k; gap.live = true; add(gap.ms, tail.k, tail.b - tail.a); }
    }
    const cut = (g) => (g && g.a < a ? (g.b > a ? { ...g, a, ms: clip(rec, a, g.b, (k) => !isWork(k)) } : null) : g);
    if (turns[0]) { const x = turns[0]; if (x.a < a) { x.a = a; x.ms = clip(rec, a, x.b, isWork); x.gap = null; } else x.gap = cut(x.gap); }
    gap = cut(gap);
    let i = 0; for (const e of rec.tools) { while (i < turns.length && turns[i].b < e.t) i++; if (i === turns.length) break; if (e.t >= turns[i].a) { turns[i].tools++; turns[i].about = e.name || ""; if (e.fail) turns[i].fails++; } }
    const prompts = rec.marks.filter((m) => m.kind === "prompt" && m.t >= a); let p = 0, longest = 0, longestAt = null, best = 0;
    for (const x of turns) {
      x.work = total(x.ms, isWork); best = Math.max(best, x.work); if (!x.gap) continue;
      while (p < prompts.length && prompts[p].t < x.gap.a) p++;
      x.gap.you = total(x.gap.ms, isYou); x.gap.answered = isYou(x.gap.k) && (x.gap.k === "ask" || (p < prompts.length && prompts[p].t <= x.a + 2000));
      if (x.gap.you > longest) { longest = x.gap.you; longestAt = x.id; }
    }
    if (gap) { gap.you = total(gap.ms, isYou); if (gap.you > longest) { longest = gap.you; longestAt = "after"; } }
    const end = tail || rec.segs[rec.segs.length - 1], live = !!turns[turns.length - 1]?.live;
    // Sessions at work stand first by when their turn began, so their reports do not make them trade places.
    return { ...sum, turns, gap, longest, longestAt, best, live, last: live ? 1e15 + turns[turns.length - 1].id : end ? (tail ? tail.a : end.b) : 0 };
  }
  const waitWords = (g) => {
    if (!g) return ""; const d = T.dur;
    if (g.you >= BLIP) return g.live ? (g.k === "ask" ? `waiting for your answer, ${d(g.you)} so far` : `waiting for you, ${d(g.you)} so far`) : g.answered ? `you answered after ${d(g.you)}` : `waited ${d(g.you)} for you`;
    const [k, ms] = Object.entries(g.ms).sort((x, y) => y[1] - x[1])[0] || []; if (!k || ms < BLIP) return "";
    return `${k === "back" ? "background work" : k === "queued" ? "queued" : "no session"} ${g.live ? "for " : ""}${d(ms)}`;
  };
  // A stacked bar kept from one drawing to the next: only the lengths change. Picked kinds stand first, so they compare from one edge.
  function fill(bar, ms, open, only) {
    const parts = bar._parts ||= new Map(), words = [];
    const put = (id, k, d, name, hollow) => {
      let n = parts.get(id); const s = Math.round(d / 1000);
      if (!s) { if (n) n.hidden = true; return; }
      if (!n) { parts.set(id, n = el("i", { cls: `tk-fill${hollow ? " ts-hollow" : ""}`, data: { k } })); bar.append(n); }
      n.hidden = false; const far = only && !only.has(k), sig = `${s}|${far ? 1 : 0}`; words.push(`${name} ${T.dur(d)}`); if (n._sig === sig) return;
      n._sig = sig; n.style.flex = `${s} 1 0`; n.style.opacity = far ? ".16" : ""; n.style.order = String(T.ORDER.indexOf(k) + (hollow ? .5 : 0) + (far ? 50 : 0) | 0); n.title = `${name}: ${T.dur(d)}`;
    };
    for (const k of T.ORDER) if (k !== "off" || only?.has("off")) put(k, k, (ms[k] || 0) - (k === "think" ? open : 0), T.KINDS[k].name); else put(k, k, 0);
    put("open", "think", open, "Working, not reported yet", true);
    const say = words.join(", "); if (bar._say !== say) bar.setAttribute("aria-label", bar._say = say);
  }
  const newBar = (cls = "") => el("div", { cls: `tk-shares ts-bar ${cls}`, role: "img" });
  return { read, waitWords, fill, newBar, total, isYou };
})();
Entomatica.register({
  id: "timesheet", name: "Timesheet", description: "Where the time went: a table to sort, with every session's turns, waits and totals over a period.",
  mark: "M3 4h18v16H3zM3 9h18M9 9v11M12 13h6M12 16.5h4",
  colors: { background: "#12161a", surface: "#1b2126", ink: "#f2f5f4", muted: "#b3bfc4", accent: "#5fd6c0", button: "#0d1a17", "needs-input": "#ff9d6b", review: "#7de3a1", running: "#62bdff", queued: "#c4a8ff", done: "#a9b5ba", claude: "#ff9b78", codex: "#6cbcff", grok: "#78e0b4", antigravity: "#cda6ff" },
  defaults: { density: "compact", composer: "bottom", inspector: "wide" },
  options: { heights: { label: "Height of turns", values: ["board", "session"] } },
  key: BoardTime.key,
  mount(ui, main) {
    const T = BoardTime, B = BoardSheet, { box, text, h, view } = ui, v = { at: new Map(), stats: new Map(), order: [], tasks: [], most: 200 };
    v.sheet = box("ts-sheet"); v.table = ui.region("ts-table", "sheet"); v.body = box("ts-rows"); v.note = text("tk-note", "", "p");
    v.list = ui.region("ts-list", "turns"); v.turnsBox = box("ts-turns", v.list); v.selected = ui.region("ts-selected", "selected");
    const num = (id, name, w, tip, more) => ({ id, name, w, min: 44, tip, sort: v.sortBy, ...more });
    v.sortBy = (id) => {
      const first = id === "session" ? 1 : -1, was = view.sort === id ? view.dir : 0;
      // A third click goes back to the latest activity.
      if (was === -first) { view.sort = ""; view.dir = 0; } else { view.sort = id; view.dir = was ? -was : first; }
      ui.save(); v.settle(true); v.heads();
    };
    v.cols = T.columns(ui, { host: v.sheet, onsize: () => v.draw?.(), onmove: () => { v.body.replaceChildren(); ui.redraw(); }, defs: [
      { id: "session", name: "Session", w: ui.narrow ? 124 : 230, min: 70, fixed: true, sort: (id) => v.sortBy(id), tip: "Click to sort by name" },
      { id: "now", name: "Now", w: 172, min: 60, narrow: false, sort: () => { view.sort = ""; ui.save(); v.settle(true); v.heads(); }, tip: "What it is at, and for how long. Click to sort by the latest activity: those at work first" },
      { id: "share", name: "Share", w: ui.narrow ? 76 : 210, min: 50, sort: (id) => v.sortBy(id), tip: "Where its time went, by kind. Time with no session running is left out. Click to sort by the part at work, or by length when compared" },
      { id: "turns", name: "Turns", min: ui.narrow ? 90 : 140, flex: true, sort: (id) => v.sortBy(id), tip: "One bar for each go at work: the higher, the longer it worked. Between them how long it waited, hatched. A red line: a tool failed. Newest at the right. Click to sort by how many" },
      ...[["worked", "Worked", 74, "Time at work"], ["waited", "Waited for you", 112, "Time it waited for your answer or your next prompt"], ["other", "Other waits", 92, "Queued, or waiting on background work", { hidden: true }],
        ["prompts", "Prompts", 74, "Prompts sent to it", { narrow: false }], ["tools", "Tools", 64, "Tool calls it reported, its sub-agents' too", { narrow: false }], ["fails", "Failed", 66, "Tool calls that failed", { narrow: false }],
        ["longest", "Longest wait", 100, "The longest it waited for you in one go", { hidden: true }]].map(([id, name, w, tip, more]) => num(id, name, ui.narrow ? 62 : w, `${tip}. Click to sort`, { sort: (x) => v.sortBy(x), ...more, ...(ui.narrow && id === "waited" ? { name: "Waited" } : {}) })),
    ] });
    v.follow = T.follow(ui, { go: () => {}, onchange: (on) => { if (on) { v.at.clear(); v.first = null; } v.draw?.(); v.turns?.(); } });
    v.legend = T.legend(ui, { onpick: () => { v.settle(true); v.heads(); v.turns(); } });
    v.period = T.choice(ui, "Period", "period", SHEET_PERIODS, view.period || "today", (x) => { view.period = x; ui.save(); v.at.clear(); v.first = null; v.settle(true); v.turns(); }, "The period all figures are about");
    v.compare = T.choice(ui, "Length of the Share bars", "compare", [["own", "Own share"], ["all", "Compared"]], view.compare || "own", (x) => { view.compare = x; ui.save(); v.settle(true); }, "Share bars: each at full width, or as long as its time is beside the others");
    v.read = h("output", { className: "ts-read tk-num" });
    // The summary: totals, how many were at work over the period, and where the board's time went.
    v.figures = new Map(); const figs = box("ts-figs");
    for (const [id, name, tip] of [["work", "Worked", "All sessions added up"], ["wall", "Any at work", "Time by the clock in which at least one session worked"], ["peak", "At once", "The most sessions at work at the same moment"], ["you", ui.narrow ? "Waited" : "Waited for you", "Time sessions waited for you, all added up"], ["longest", "Longest wait", "Click to go to that session"], ["fails", "Failed", "Tool calls that failed"]]) {
      const b = h("b", { className: "tk-num" }), n = id === "longest" ? h("button", { type: "button", className: "ts-fig", data: { focusKey: "ts-longest" }, onclick: () => { if (v.worst) v.pick(v.worst.id, v.worst.at); } }) : box("ts-fig");
      n.append(text("", name), b); n.title = tip; v.figures.set(id, { b, n }); figs.append(n);
    }
    v.chart = h("canvas", { className: "ts-chart", attr: { role: "img" } }); v.all = B.newBar("ts-all");
    v.fold = h("button", { type: "button", className: "tk-fold", data: { focusKey: "ts-fold" }, onclick: () => { view.brief = !view.brief; ui.save(); v.foldSum(); v.draw(); } }, ui.icon("right"));
    v.summary = box("ts-sum", v.fold, figs, box("ts-graph", v.chart, v.all));
    v.sumSplit = T.split(ui, { host: v.sheet, id: "sum", name: "the summary", prop: "--ts-sum", w: 92, min: ui.narrow ? 76 : 72, max: 320, sign: 1, node: v.summary, onsize: () => v.draw?.() });
    v.foldSum = () => { v.sheet.classList.toggle("ts-brief", !!view.brief); v.fold.setAttribute("aria-expanded", String(!view.brief)); v.fold.title = view.brief ? "Unfold the summary" : "Fold the summary to one line"; v.fold.setAttribute("aria-label", v.fold.title); };
    v.foldSum();
    v.dock = T.dock(ui, [{ id: "turns", name: "Turns", node: v.turnsBox, flex: true, min: ui.narrow ? 100 : 220, h: 160, folded: ui.narrow }, { id: "selected", name: "Selected session", node: v.selected, w: 430, min: 240, h: 200 }]);
    v.tableBox = box("ts-tablebox", v.table); v.table.append(v.cols.head, v.body, v.note);
    v.split = T.split(ui, { host: v.sheet, id: "console", name: "the panes below", prop: "--ts-dock", w: 280, min: 90, max: 1100, node: v.dock.root, onsize: () => v.draw?.() });
    v.sheet.append(box("tk-bar", h("h1", {}, ui.shape(ui.def.mark), "Timesheet"), v.follow.button, v.period, v.compare, box("tk-gap"), T.scopeChoice(ui), v.cols.menu), box("ts-key", v.legend.node, v.read), v.summary, v.sumSplit.bar, v.tableBox, v.split.bar, v.dock.root);
    main.append(v.sheet);

    v.range = () => {
      const b = Math.ceil(Date.now() / 1000) * 1000, id = view.period || "today", span = SHEET_PERIODS.find((p) => p[0] === id)?.[2], from = () => Math.min(b, ...v.tasks.map((t) => T.of(t).from || b));
      const a = Math.min(b - 60000, span ? b - span : id === "all" ? from() : new Date(b).setHours(0, 0, 0, 0)); return { a, b, span: b - a };
    };
    v.stat = (t, r) => {
      const rec = T.of(t, r.b), isLive = t.status !== "done" && (t.state === "running" || t.state === "starting"), bKey = isLive ? r.b : rec.lastTs;
      const c = v.stats.get(t.id); if (c && c.rec === rec && c.a === r.a && c.bKey === bKey) return c;
      const s = B.read(t, rec, r.a, r.b); Object.assign(s, { rec, a: r.a, b: r.b, bKey, all: B.total(s.ms, (k) => k !== "off") }); v.stats.set(t.id, s); return s;
    };
    v.picked = (s) => { const only = v.legend.only; return only ? B.total(s.ms, (k) => only.has(k)) : s.work; };
    // Rows hold their places while a person is at them, and take the new ones when the pointer has left.
    v.held = () => v.over || v.down || !!v.body.querySelector(":focus-visible");
    v.sorted = () => {
      const r = v.range(), only = v.legend.only, id = view.sort || "", dir = id ? view.dir || -1 : -1;
      const worth = { share: (s) => (view.compare === "all" ? (only ? v.picked(s) : s.all) : s.all ? v.picked(s) / s.all : 0), turns: (s) => s.turns.length, worked: v.picked, waited: (s) => s.you, other: (s) => s.machine, prompts: (s) => s.prompts, tools: (s) => s.tools, fails: (s) => s.fails, longest: (s) => s.longest }[id];
      const list = v.tasks.map((t) => { const s = v.stat(t, r); return { t, n: worth ? worth(s) : s.last, last: s.last }; });
      return list.sort((x, y) => (id === "session" ? dir * x.t.title.localeCompare(y.t.title) : dir * (x.n - y.n)) || y.last - x.last || (x.t.id < y.t.id ? -1 : 1)).map((x) => x.t);
    };
    v.arrange = (force) => {
      let list = v.sorted();
      if (!force && v.held()) { const at = new Map(v.order.map((id, i) => [id, i])); list = list.map((t, i) => [t, at.get(t.id) ?? 1e6 + i]).sort((x, y) => x[1] - y[1]).map((x) => x[0]); }
      v.order = list.map((t) => t.id); return list;
    };
    v.settle = (force) => {
      const was = v.order.join(), list = v.arrange(force);
      if (v.order.join() !== was && v.rows) { const f = document.activeElement; v.rows(list); if (f !== document.activeElement && f?.isConnected) f.focus({ preventScroll: true }); ui.sequence = list; }
      v.draw?.();
    };
    v.heads = () => {
      const only = v.legend.only, id = view.sort || "now";
      for (const c of v.cols.head.children) {
        const col = c.dataset.col, grip = c.querySelector(".tk-grip"), name = grip._name ||= grip.textContent, on = col === id, dir = view.sort ? view.dir : -1;
        const words = col === "worked" && only ? [...only].map((k) => T.KINDS[k].short).join(" + ") : name;
        setText(grip, on ? `${dir < 0 ? "↓" : "↑"} ${words}` : words); c.classList.toggle("ts-by", on); grip.setAttribute("aria-label", `${words}${on ? `, sorted, ${dir < 0 ? "most first" : "least first"}` : ""}`);
      }
    };
    v.pick = (id, turn) => { v.turn = turn ? `${id}:${turn}` : ""; v.reveal = !!turn; ui.select(ui.tasks.find((t) => t.id === id)); };

    v.table.addEventListener("pointerenter", (e) => { if (e.pointerType === "mouse") v.over = true; });
    v.table.addEventListener("pointerleave", () => { v.over = false; v.point(null); if (!v.down) v.settle(); });
    v.table.addEventListener("pointermove", (e) => v.point(e));
    v.table.addEventListener("scroll", () => v.draw?.(), { passive: true });
    v.table.addEventListener("wheel", (e) => { const s = e.target.closest?.(".ts-strip"), by = e.shiftKey ? e.deltaY || e.deltaX : e.deltaX; if (!s || e.ctrlKey || (!e.shiftKey && Math.abs(e.deltaX) <= Math.abs(e.deltaY))) return; e.preventDefault(); v.slide(s.dataset.strip, by); }, { passive: false });
    // A pull on the turns moves along them; a click picks one.
    v.table.addEventListener("pointerdown", (e) => {
      const strip = e.target.closest?.(".ts-strip"); if (e.button) return; let x = e.clientX, moved = false; v.down = true;
      const go = (ev) => { if (!strip || (!moved && Math.abs(ev.clientX - x) < 5)) return; moved = true; v.slide(strip.dataset.strip, (x - ev.clientX) / uiScale(), true); x = ev.clientX; };
      const up = () => { for (const [n, f] of [["pointermove", go], ["pointerup", up], ["pointercancel", up]]) window.removeEventListener(n, f); v.pulled = moved; setTimeout(() => { v.pulled = v.down = false; if (moved && !v.over) v.settle(); }); };
      for (const [n, f] of [["pointermove", go], ["pointerup", up], ["pointercancel", up]]) window.addEventListener(n, f);
    });
    v.chart.addEventListener("pointermove", (e) => v.pointChart(e)); v.chart.addEventListener("pointerleave", () => v.pointChart(null));

    // Only a person's own scrolling holds the list still; the page's never does.
    const mine = () => { v.byHand = Date.now(); };
    for (const n of ["wheel", "touchmove", "keydown"]) v.list.addEventListener(n, mine, { passive: true });
    v.list.addEventListener("pointerdown", (e) => { if (e.target !== v.list) return; v.grab = true; window.addEventListener("pointerup", () => { v.grab = false; mine(); }, { once: true }); });
    v.list.addEventListener("scroll", () => {
      if (!v.grab && Date.now() - (v.byHand || 0) > 700) return;
      if (v.list.scrollHeight - v.list.clientHeight - v.list.scrollTop > 16) v.follow.pause(); else if (!v.follow.on) v.follow.resume();
    }, { passive: true });
    v.pin = () => { const n = v.list, end = n.scrollHeight - n.clientHeight; if (n.scrollTop < end - 1) n.scrollTop = end; n._scrollTop = n.scrollTop; };
    const seen = new ResizeObserver(() => { v.draw?.(); if (v.follow.on) v.pin(); }); for (const n of [v.table, v.chart, v.list]) seen.observe(n); ui.signal.addEventListener("abort", () => seen.disconnect());
    T.every(ui, () => { if (!v.draw) return; v.settle(); v.turns(); });
    return v;
  },
  render(ui, v) {
    const T = BoardTime, B = BoardSheet, { h, box, text, view, profile } = ui, tasks = T.scoped(ui);
    const byId = new Map(tasks.map((x) => [x.id, x])); v.tasks = tasks; v.byId = byId; v.rowById ||= new Map(); T.want(tasks);
    for (const m of [v.stats, v.at]) for (const id of [...m.keys()]) if (!byId.has(id)) m.delete(id);
    v.cols.sync(); v.heads(); v.dock.sync(); v.split.sync(); v.sumSplit.sync(); v.follow.sync();
    const pickRow = (id) => { if (!v.pulled && !String(getSelection())) v.pick(id); };
    v.rows = (list) => {
      reconcileKeyed(v.body, list, (x) => x.id, (x) => `${x.title}|${ui.phase(x)}|${ui.agent(x)}|${v.cols.sig()}`, (x) => {
        const withNow = v.cols.ids().includes("now"), p = { swatch: T.swatch("off"), words: text("ts-words", ""), bar: B.newBar(), nums: {} }, canvas = p.canvas = h("canvas", { className: "ts-canvas" });
        const under = withNow ? text("ts-under", `#${x.id} · ${ui.providerName(x)} · ${ui.names[ui.phase(x)]}`) : box("ts-under ts-now", p.swatch, p.words);
        p.strip = h("button", { type: "button", className: "ts-strip", ariaLabel: `Turns of ${x.title}. Arrow keys go from one to the next`, data: { focusKey: `turns:${x.id}`, strip: x.id }, onclick: (e) => { e.stopPropagation(); if (v.pulled) return; const at = e.detail ? v.itemAt(x.id, e.clientX) : null; v.pick(x.id, at?.turn?.id || (at?.after ? "after" : 0)); } }, canvas);
        p.strip.addEventListener("keydown", (e) => { const by = { ArrowLeft: -1, ArrowRight: 1 }[e.key]; if (!by || e.altKey) return; e.preventDefault(); e.stopPropagation(); const all = v.stat(v.byId.get(x.id), v.range()).turns; if (!all.length) return; const i = all.findIndex((q) => v.turn === `${x.id}:${q.id}`); v.pick(x.id, all[i < 0 ? all.length - 1 : Math.max(0, Math.min(all.length - 1, i + by))].id); });
        const cells = { session: box("", ui.title(x, () => v.pick(x.id), "ts-task", box("ts-label", text("", x.title, "strong"), under))), now: withNow ? box("ts-now", p.swatch, p.words) : box(""), share: box("ts-share", p.bar), turns: box("", p.strip) };
        for (const id of ["worked", "waited", "other", "prompts", "tools", "fails", "longest"]) cells[id] = p.nums[id] = text("ts-n tk-num", "");
        const row = ui.item(x, "ts-row tk-cols", v.cols.cells(cells)); row.addEventListener("click", (e) => { if (!e.target.closest("button")) pickRow(x.id); }); row._p = p; return row;
      });
      v.rowById = new Map(); for (const row of v.body.children) v.rowById.set(row.dataset.id, row._p);
    };
    const byIdNow = (id) => v.byId.get(id);
    const list = v.arrange(v.sortedBy !== `${view.scope}|${ui.filter}`); v.sortedBy = `${view.scope}|${ui.filter}`; v.rows(list);
    // Nobody picked one yet: the first row, and it stays that one when the order changes.
    const chosen = tasks.includes(ui.selected) && ui.selected.id === ui.inspected ? ui.selected : byId.get(v.auto) || list[0] || null; v.auto = chosen?.id; v.chosen = chosen; ui.scope(list, chosen);
    v.note.hidden = !!tasks.length && !T.loading(tasks); setText(v.note, tasks.length ? "Reading the record…" : "No open tasks. Choose “Done tasks too” to see finished work.");

    v.draw = () => {
      const r = v.range(), only = v.legend.only, ink = T.inks(ui.root), port = v.table.getBoundingClientRect(), rows = [], sums = {}, big = { all: 1, best: 1 };
      let work = 0, you = 0, fails = 0, open = 0; v.worst = null; v.shown = r;
      // Batch all geometry reads before any DOM write to prevent per-row forced reflow.
      const rowNodes = [...v.body.children], rects = rowNodes.map((row) => row.getBoundingClientRect()), sizes = rowNodes.map((row) => [row._p.canvas.clientWidth, row._p.canvas.clientHeight]);
      for (let i = 0; i < rowNodes.length; i++) {
        const row = rowNodes[i], x = byIdNow(row.dataset.id); if (!x) continue; const s = v.stat(x, r); rows.push([row, x, s, rects[i], sizes[i][0], sizes[i][1]]);
        for (const k in s.ms) sums[k] = (sums[k] || 0) + s.ms[k];
        work += s.work; you += s.you; fails += s.fails; if (s.live) open += s.turns[s.turns.length - 1].open; big.all = Math.max(big.all, s.all); big.best = Math.max(big.best, s.best);
        if (s.longest > (v.worst?.ms || 0)) v.worst = { id: x.id, at: s.longestAt, ms: s.longest, title: x.title };
      }
      // Bars grow when there is room, by one measure for all rows, so that widths still compare.
      const wide = rows[0]?.[4] || 0, most = Math.max(1, ...rows.map(([, , s]) => v.lay(s, 1).wide)), scale = Math.max(1, Math.min(2.5, Math.floor(wide / most * 2) / 2));
      for (const [row, x, s, b, cw, ch] of rows) {
        const p = row._p, st = T.nowStatus(x), dash = (ms) => (ms >= 500 ? T.dur(ms) : "–"), some = (c) => (c ? String(c) : "–");
        row.classList.toggle("ts-on", x === v.chosen);
        if (p.swatch.dataset.k !== st.n.k) p.swatch.dataset.k = st.n.k;
        setText(p.words, st.text); p.words.classList.toggle("ts-calls", st.quiet);
        const vals = { worked: dash(v.picked(s)), waited: dash(s.you), other: dash(s.machine), prompts: some(s.prompts), tools: some(s.tools), fails: some(s.fails), longest: dash(s.longest) };
        for (const id in vals) setText(p.nums[id], vals[id]);
        if (b.bottom < port.top || b.top > port.bottom) continue;
        B.fill(p.bar, s.ms, s.live ? s.turns[s.turns.length - 1].open : 0, only);
        const len = `${view.compare === "all" ? Math.max(1, Math.round(1000 * s.all / big.all) / 10) : 100}%`; if (p.bar.style.width !== len) p.bar.style.width = len;
        v.strip(p, x, s, scale, big.best, ink, only, cw, ch);
      }
      v.legend.sync(sums); B.fill(v.all, sums, open, only);
      const c = v.count(rows, r); v.counted = c;
      const put = (id, words) => setText(v.figures.get(id).b, words);
      put("work", T.dur(work)); put("wall", T.dur(c.any)); put("peak", c.peak ? `up to ${c.peak}` : "–"); put("you", T.dur(you)); put("longest", v.worst ? T.dur(v.worst.ms) : "–"); put("fails", String(fails));
      const tip = v.worst ? `${v.worst.title}. Click to go to it` : "Nothing waited for you"; const ln = v.figures.get("longest").n; if (ln.title !== tip) ln.title = tip;
      v.plot(c, r, ink); if (!v.pointed) v.idle();
      const home = v.turnsBox.hidden ? v.tableBox : v.turnsBox; if (v.follow.jump.parentNode !== home) home.append(v.follow.jump);
    };
    v.idle = () => { const r = v.shown; setText(v.read, `${T.at(r.a, r.span)} – now`); };

    // How many sessions were at work, as steps in time.
    v.count = (rows, r) => {
      const ev = []; for (const [, , s] of rows) for (const x of s.turns) ev.push([x.a, 1], [x.b, -1]);
      ev.sort((x, y) => x[0] - y[0] || x[1] - y[1]); const steps = [[r.a, 0]]; let n = 0, any = 0, peak = 0, was = r.a;
      for (const [at, by] of ev) { if (n) any += at - was; was = at; n += by; peak = Math.max(peak, n); const last = steps[steps.length - 1]; if (last[0] === at) last[1] = n; else steps.push([at, n]); }
      return { steps, any, peak };
    };
    const fit = T.fitCanvas;
    v.plot = (c, r, ink) => {
      const f = fit(v.chart); if (!f) return; const { g, w } = f, foot = 15, base = f.h - foot, top = 5, px = (time) => (time - r.a) / r.span * w, y = (n) => base - n / Math.max(1, c.peak) * (base - top);
      g.font = "500 11px system-ui, sans-serif"; g.textBaseline = "middle";
      const room = r.span > 86400000 ? 100 : 56, step = [6e4, 3e5, 6e5, 9e5, 18e5, 36e5, 72e5, 108e5, 216e5, 432e5, 864e5, 1728e5, 6048e5].find((s) => s / r.span * w >= room) || 6048e5, off = new Date(r.b).getTimezoneOffset() * 60000;
      for (let x = Math.ceil((r.a - off) / step) * step + off; x < r.b; x += step) { const at = Math.round(px(x)); g.fillStyle = ink.muted; g.globalAlpha = .22; g.fillRect(at, top, 1, base - top); g.globalAlpha = 1; const words = T.at(x, r.span); if (at + g.measureText(words).width / 2 < w && at > 14) { g.textAlign = "center"; g.fillText(words, at, f.h - foot / 2 + 1); } }
      // The most in each dot of width, so a short peak is not lost on a long period.
      const cols = new Uint16Array(Math.ceil(w)); c.steps.forEach(([at, n], i) => { const to = Math.min(cols.length - 1, Math.floor(px(c.steps[i + 1]?.[0] ?? r.b))); for (let x = Math.max(0, Math.floor(px(at))); x <= to; x++) if (cols[x] < n) cols[x] = n; });
      const path = () => { g.beginPath(); g.moveTo(0, y(cols[0])); for (let x = 1; x < cols.length; x++) if (cols[x] !== cols[x - 1]) { g.lineTo(x, y(cols[x - 1])); g.lineTo(x, y(cols[x])); } g.lineTo(w, y(cols[cols.length - 1])); };
      path(); g.lineTo(w, base); g.lineTo(0, base); g.closePath(); g.fillStyle = ink.accent; g.globalAlpha = .25; g.fill(); g.globalAlpha = 1; path(); g.strokeStyle = ink.accent; g.lineWidth = 1.5; g.stroke();
      g.fillStyle = ink.muted; g.globalAlpha = .5; g.fillRect(0, base, w, 1); g.globalAlpha = 1;
      if (v.chartAt != null) { g.fillStyle = ink.ink; g.fillRect(Math.round(px(v.chartAt)), 0, 1, base); }
      const say = `Sessions at work over the period, at most ${c.peak} at once`; if (v.chart.getAttribute("aria-label") !== say) v.chart.setAttribute("aria-label", say);
    };
    v.pointChart = (e) => {
      if (!e) { v.pointed = false; v.chartAt = null; v.draw(); return; }
      const b = v.chart.getBoundingClientRect(), r = v.shown, time = r.a + (e.clientX - b.left) / b.width * r.span; v.pointed = true; v.chartAt = time;
      const at = v.tasks.filter((x) => v.stat(x, r).turns.some((q) => q.a <= time && q.b > time)); v.plot(v.counted, r, T.inks(ui.root));
      setText(v.read, `${T.at(time, r.span)} · ${at.length ? `${at.length} at work: ${at.slice(0, 8).map((x) => `#${x.id}`).join(" ")}${at.length > 8 ? " …" : ""}` : "none at work"}`);
    };

    // The turns of one session side by side. Made once for each reading and scale.
    v.lay = (s, scale) => {
      const kept = s.laid ||= new Map(); let out = kept.get(scale); if (out) return out;
      const items = []; let x = 0; const wait = (g, turn) => { if (!g) return; for (const k of ["queued", "back", "off", "idle", "ask"]) { const ms = g.ms[k]; if (!(ms >= 1500)) continue; const w = scale * (B.isYou(k) || k === "back" ? Math.min(20, 3 + 2 * Math.sqrt(ms / 60000)) : 5); items.push({ x, w, k, gap: g, turn, after: !turn }); x += w + 1; } };
      for (const q of s.turns) { wait(q.gap, q); items.push({ x, w: 9 * scale, turn: q, bar: true }); x += 9 * scale + 1.5; }
      wait(s.gap, null); kept.set(scale, out = { items, wide: x }); return out;
    };
    const stack = T.ORDER.filter((k) => T.KINDS[k].group === "work").sort((x, y) => T.KINDS[y].level - T.KINDS[x].level);
    v.strip = (p, x, s, scale, best, ink, only, w = p.canvas.clientWidth, hgt = p.canvas.clientHeight) => {
      const { items, wide } = v.lay(s, scale); if (!w || !hgt) return;
      const end = wide - w, held = !v.follow.on && v.at.get(x.id), from = held && items.find((i) => (i.turn?.id || 0) === held.id && !!i.bar === held.bar);
      const left = from ? Math.max(Math.min(0, end), Math.min(end, from.x + held.dx)) : end; p.left = left; p.laid = items; p.end = end;
      if (!from) v.hold(x.id, p);
      const sel = v.turn?.startsWith(`${x.id}:`) ? v.turn.slice(x.id.length + 1) : "", sig = `${s.bKey}|${s.a}|${w}|${hgt}|${left}|${scale}|${best}|${sel}|${only ? [...only] : ""}|${ink.bg}${ink.edit}${ink.accent}|${window.devicePixelRatio}`;
      if (p.rec === s.rec && p.sig === sig) return; p.rec = s.rec; p.sig = sig;
      const picksFirst = only && [...stack.filter((k) => only.has(k)), ...stack.filter((k) => !only.has(k))], { g, dpr } = fit(p.canvas, w, hgt), base = hgt - 4, tall = base - 2, top = profile.options.heights === "session" ? s.best || 1 : best, paleOf = (k) => (only && !only.has(k) ? .14 : 1);
      const hatched = (k, x0, y, wd, ht, solid) => {
        g.globalAlpha = (solid ? 1 : .2) * paleOf(k); g.fillStyle = ink[k]; g.fillRect(x0, y, wd, ht);
        g.globalAlpha = paleOf(k); g.fillStyle = T.hatch(g, solid ? ink.bg : ink[k], dpr);
        g.save(); g.setTransform(1, 0, 0, 1, 0, 0); g.fillRect(x0 * dpr, y * dpr, wd * dpr, ht * dpr); g.restore(); g.globalAlpha = 1;
      };
      for (const i of items) {
        const x0 = i.x - left; if (x0 + i.w < 0) continue; if (x0 > w) break;
        const on = sel && (i.bar ? String(i.turn.id) === sel : i.after && sel === "after"); if (on) { g.globalAlpha = .3; g.fillStyle = ink.accent; g.fillRect(x0 - 1, 0, i.w + 2, hgt); g.globalAlpha = 1; g.fillRect(x0 - 1, hgt - 2, i.w + 2, 2); }
        if (!i.bar) {
          if (i.k === "off" || i.k === "queued") { g.globalAlpha = .6 * paleOf(i.k); g.fillStyle = ink[i.k]; g.fillRect(x0, base - 1.5, i.w, 1.5); g.globalAlpha = 1; } else { const ht = Math.round(tall * (i.k === "back" ? .14 : .24)); hatched(i.k, x0, base - ht, i.w, ht); }
          continue;
        }
        const q = i.turn, full = Math.max(3, Math.sqrt(q.work / top) * tall); let y = base, done = 0;
        for (const k of only ? picksFirst : stack) { const ms = (q.ms[k] || 0) - (k === "think" ? q.open : 0); if (ms <= 0) continue; done += ms; const to = Math.round(base - full * done / q.work); if (to < y) { if (k === "test") hatched(k, x0, to, i.w, y - to, true); else { g.globalAlpha = paleOf(k); g.fillStyle = ink[k]; g.fillRect(x0, to, i.w, y - to); } y = to; } }
        const to = Math.round(base - full); if (q.open && y > to) hatched("think", x0, to, i.w, y - to); g.globalAlpha = 1;
        if (q.fails && !on) { g.fillStyle = ink.bad; g.fillRect(x0, hgt - 2, i.w, 2); }
      }
    };
    // Where the left edge stands, by the turn that is there: turns that come in at the right do not move it.
    v.hold = (id, p) => { const i = p.laid.find((q) => q.x + q.w > p.left) || p.laid[0]; if (i) v.at.set(id, { id: i.turn?.id || 0, bar: !!i.bar, dx: p.left - i.x }); };
    const partsOf = (id) => v.rowById?.get(id);
    v.slide = (id, by) => {
      const p = partsOf(id); if (!p?.laid || p.end <= 0) return; const to = Math.max(0, Math.min(p.end, p.left + by));
      if (to >= p.end - 1) { if (by > 0) v.follow.resume(); return; }
      v.follow.pause(); p.left = to; v.hold(id, p); v.draw();
    };
    v.itemAt = (id, clientX) => { const p = partsOf(id); if (!p?.laid) return null; const x = (clientX - p.canvas.getBoundingClientRect().left) / uiScale() + p.left; return p.laid.find((i) => x >= i.x - 1 && x <= i.x + i.w + 1) || null; };
    v.say = (q) => `${T.at(q.a, v.shown.span)} – ${q.live ? "now" : T.at(q.b, v.shown.span)} · worked ${T.dur(q.work)}${q.tools ? ` · ${q.tools} ${q.tools === 1 ? "tool" : "tools"}` : ""}${q.fails ? `, ${q.fails} failed` : ""}`;
    v.point = (e) => {
      const strip = e?.target.closest?.(".ts-strip"), i = strip && v.itemAt(strip.dataset.strip, e.clientX); if (!i) { if (v.pointed) { v.pointed = false; v.idle(); } if (strip) strip.title = ""; return; }
      v.pointed = true; const wait = B.waitWords(i.gap || i.turn?.gap), words = `#${strip.dataset.strip} · ${i.bar ? v.say(i.turn) + (wait ? ` · ${wait}` : "") : wait}`; setText(v.read, words); if (strip.title !== words) strip.title = words;
    };

    // The turns of the selected session, newest last.
    v.turns = () => {
      const x = v.chosen && byIdNow(v.chosen.id), r = v.range(); if (!x) { reconcileKeyed(v.list, [], String, String, String); return; }
      const s = v.stat(x, r), all = s.turns, only = v.legend.only, fresh = v.listed !== x.id; if (fresh) { v.first = null; v.most = 200; }
      let from = Math.max(0, all.length - v.most); const at = v.first && !v.follow.on ? all.findIndex((q) => q.id === v.first) : -1; if (at >= 0) from = Math.min(from, at); v.listed = x.id;
      const want = v.reveal && v.turn?.startsWith(`${x.id}:`) ? all.findIndex((q) => `${x.id}:${q.id}` === v.turn) : -1; if (want >= 0) from = Math.min(from, want);
      const items = all.slice(from).map((turn) => ({ key: `${x.id}:${turn.id}`, turn, gap: turn.gap })); v.first = all[from]?.id || null;
      if (from) items.unshift({ key: `${x.id}:more`, more: from }); if (s.gap && Object.values(s.gap.ms).some((ms) => ms >= 1000)) items.push({ key: `${x.id}:after`, gap: s.gap, after: true });
      if (!items.length) items.push({ key: "none", none: true });
      reconcileKeyed(v.list, items, (i) => i.key, (i) => (i.none ? "none" : i.more ? "more" : "turn"), (i) => {
        if (i.none) return text("tk-note", "No work and no waits recorded in this period", "p");
        if (i.more) return ui.btn("Show earlier turns", () => { v.follow.pause(); v.first = null; v.most += 200; v.turns(); }, "ts-more", null, "ts-more");
        const n = { time: text("ts-time tk-num", ""), took: text("ts-took tk-num", ""), bar: B.newBar(), tools: text("ts-tools tk-num", ""), mark: T.swatch("idle"), wait: text("ts-waits", "") };
        const b = h("button", { type: "button", className: "ts-turn", data: { focusKey: `turn:${i.key}` }, onclick: () => { if (!String(getSelection())) v.pick(x.id, i.after ? "after" : i.turn.id); } }, n.time, n.took, box("ts-size", n.bar), n.tools, box("ts-wait", n.mark, n.wait)); b._n = n; return b;
      });
      [...v.list.children].forEach((b, k) => {
        const n = b._n, i = items[k]; if (!n || !i) return; const q = i.turn, wait = B.waitWords(i.gap);
        setText(n.time, T.at(q ? q.a : i.gap.a, r.span)); setText(n.took, q ? T.dur(q.work) : ""); setText(n.tools, q ? [q.tools ? `${q.tools} ${q.tools === 1 ? "tool" : "tools"}` : "", q.fails ? `${q.fails} failed` : ""].filter(Boolean).join(", ") : "");
        if (q) { B.fill(n.bar, q.ms, q.open, only); const len = `${Math.max(2, Math.round(1000 * Math.sqrt(q.work / (s.best || 1))) / 10)}%`; if (n.bar.style.width !== len) n.bar.style.width = len; }
        const mark = i.gap && (i.gap.you >= 1000 ? (i.gap.k === "ask" ? "ask" : "idle") : Object.entries(i.gap.ms).sort((x1, y1) => y1[1] - x1[1])[0]?.[0]); n.mark.style.visibility = wait ? "" : "hidden"; if (mark && n.mark.dataset.k !== mark) n.mark.dataset.k = mark;
        setText(n.wait, wait); b.setAttribute("aria-pressed", String(v.turn === i.key)); const tip = q ? `${v.say(q)}${q.about ? ` · last: ${q.about}` : ""}` : wait; if (b.title !== tip) b.title = tip; b.classList.toggle("ts-after", !q);
      });
      v.list.classList.toggle("ts-long", r.span > 86400000);
      const place = () => {
        if (v.reveal) { v.reveal = false; const b = [...v.list.children].find((n) => n.getAttribute("aria-pressed") === "true"); if (b) { b.scrollIntoView({ block: "nearest" }); const n = v.list; n._scrollTop = n.scrollTop; if (n.scrollHeight - n.clientHeight - n.scrollTop > 16) v.follow.pause(); return; } }
        if (v.follow.on || fresh) v.pin();
      };
      // After the page has put scrolling back where it was, which would undo it.
      place(); if (v.drawing) queueMicrotask(() => { if (v.follow.on || fresh) v.pin(); });
    };
    v.drawing = true; v.dock.name("turns", chosen ? `Turns · ${chosen.title}` : "Turns");
    v.draw(); v.turns(); v.drawing = false;
    const s = chosen && v.stat(chosen, v.range()), turn = s && s.turns.find((q) => v.turn === `${chosen.id}:${q.id}`);
    T.inspect(ui, v.selected, chosen, { fact: turn && !turn.live ? v.say(turn) : turn ? `At work since ${T.at(turn.a, v.shown.span)}` : "" });
  },
});
