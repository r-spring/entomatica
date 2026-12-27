// Rails · one live log of every session, newest at the bottom, with a rail for each session at its side.
// New to this project. This file is GPLv3, as the rest of the page.
//
// A row is something that began: a turn, a step, a wait, or a mark such as a question. Rows are all one height,
// so a log of thousands keeps only those near the view on the page, and one canvas under them draws the rails.
Entomatica.register({
  id: "rails", name: "Rails", description: "One live log of every session, with a rail for each at its side, so what ran together can be seen.",
  mark: "M6 3v18M12 3v4m0 5v9M18 14v7M12 12c0-4-6-2-6-6M18 14c0-4-6-2-6-6",
  colors: { background: "#12161a", surface: "#1b2127", ink: "#f1f5f6", muted: "#aebac2", accent: "#7fe3d4", button: "#0d1f1c", "needs-input": "#ff9a62", review: "#79dfa5", running: "#63bfff", queued: "#c3a9ff", done: "#a9b5bd", claude: "#ff9d7d", codex: "#6cbcff", grok: "#74e0b2", antigravity: "#cda6ff" },
  defaults: { density: "compact", composer: "bottom", inspector: "wide" },
  options: { rails: { label: "Rail color", values: ["plain", "provider"] } },
  key: BoardTime.key,
  mount(ui, main) {
    const T = BoardTime, { box, text, h, view } = ui, v = { rows: [], lists: [], top: 0, start: 0, end: 0, most: 4000, pos: new Map(), lanes: 1 };
    const QUIET = 20 * 60000, HEAD = 28, BAD = new Set(["fail", "error", "limit", "refused"]);
    v.H = { compact: 24, roomy: 30 }[ui.profile.density] || 26;
    v.studio = box("ra-studio"); v.studio.style.setProperty("--ra-h", `${v.H}px`);
    // Not a [data-scroll] region: the page would put back the place it had before a line came in, and following would lose its end.
    v.scroll = h("div", { className: "ra-scroll ws-scroll", tabIndex: 0, ariaLabel: "Log of every session", attr: { role: "region" }, data: { focusKey: "ra-log" } });
    v.body = box("ra-body"); v.win = box("ra-win"); v.canvas = h("canvas", { className: "ra-rails", attr: { "aria-hidden": "true" } }); v.note = text("tk-note", "", "p"); v.body.append(v.win, v.canvas);
    v.cols = T.columns(ui, { host: v.studio, onsize: () => v.paint?.(), onmove: () => v.window?.(), defs: [
      { id: "time", name: "Time", w: 52, min: 44, tip: "When it began" },
      { id: "rails", name: "Rails", w: ui.narrow ? 84 : 190, min: 40, max: 500, tip: "One line for each session. Solid: at work. Dashed: waiting for you. Thin: background work or not running" },
      { id: "session", name: "Session", w: ui.narrow ? 104 : 210, min: 50 },
      { id: "what", name: "What", min: ui.narrow ? 90 : 150, fixed: true, flex: true, tip: "What it did or what happened" },
      { id: "spent", name: "Spent on", w: 130, min: 40, narrow: false, tip: "What the time went to. A longer bar is a longer time" },
      { id: "took", name: "Took", w: 62, min: 44 },
      { id: "details", name: "Details", w: 190, min: 60, hidden: true, tip: "The tools it used" },
    ] });
    v.follow = T.follow(ui, { go: () => v.pin?.(), onchange: (on) => { v.held = on ? 0 : v.rows.at(-1)?.t || 1; v.words(); } });
    v.legend = T.legend(ui, { onpick: () => ui.redraw() });
    v.level = T.choice(ui, "How much detail", "level", [["turns", "Turns"], ["steps", "Every step"], ["key", "Key moments"]], view.level || "turns", (x) => ui.set({ level: x }), "How much detail. Turns: one row for each turn. Key moments: prompts, questions, errors, merges and long waits");
    v.read = h("output", { className: "ra-read tk-num" }); v.count = text("ra-count tk-num", "");
    v.solo = ui.btn("", () => ui.set({ railSolo: !view.railSolo }), "ra-solo", null, "ra-solo"); v.soloWords = v.solo.appendChild(h("span"));
    v.nowList = ui.region("ra-now-list", "now"); v.nowSum = text("ra-now-sum", "");
    v.nowBox = h("section", { className: "ra-now", ariaLabel: "At work now" }, box("ra-now-top", text("ra-now-name", "Now", "strong"), v.nowSum), v.nowList);
    v.selected = ui.region("ra-selected", "selected"); v.logBox = box("ra-log"); v.view = box("ra-view");
    v.split = T.split(ui, { host: v.logBox, id: "railsnow", name: "Now", prop: "--ra-now", w: 180, min: 56, max: 900, node: v.nowBox, onsize: () => v.window?.() });
    v.scroll.append(v.cols.head, v.body, v.note); v.view.append(v.scroll, v.follow.jump); v.follow.jump.addEventListener("wheel", (e) => { v.scroll.scrollTop += e.deltaY; }, { passive: true }); v.logBox.append(v.view, v.split.bar, v.nowBox);
    v.dock = T.dock(ui, [{ id: "log", name: "Log", node: v.logBox, flex: true, min: ui.narrow ? 260 : 380 }, { id: "selected", name: "Selected session", node: v.selected, w: 360, min: ui.narrow ? 90 : 240, h: 180 }]);
    v.dock.top("log").append(v.count, v.solo);
    v.studio.append(box("tk-bar", h("h1", {}, ui.shape(ui.def.mark), "Rails"), v.follow.button, v.level, T.scopeChoice(ui), v.read, v.cols.menu), box("ra-key", v.legend.node), v.dock.root);
    main.append(v.studio);

    // ---- Rows. One list for each session, made again only when its record changed.
    const made = new WeakMap(), days = new Map();
    const listOf = (t, level) => {
      const r = T.of(t); let by = made.get(r); if (!by) made.set(r, by = {});
      if (by[level]) return by[level];
      const out = [], seen = new Set(), toolFails = new Set(), asks = []; let turn = null;
      const put = (o) => { o.id = t.id; o.key = `${t.id}:${o.type}:${o.t}:${o.mark || o.k}`; if (!seen.has(o.key)) { seen.add(o.key); out.push(o); } return o; };
      for (const s of r.tail ? [...r.segs, r.tail] : r.segs) {
        const g = T.KINDS[s.k].group, work = g === "work", long = s.b - s.a;
        if (s.k === "ask") { asks.push(s.a); put({ type: "seg", t: s.a, k: "ask", seg: s, mark: "ask" }); if (turn) turn.asked += long; continue; }
        if (level === "steps") { if (!(s.open && work)) put({ type: "seg", t: s.a, k: s.k, seg: s }); continue; }
        if (level === "turns" && work) {
          turn ||= put({ type: "turn", t: s.a, k: "think", ms: {}, work: 0, asked: 0, n: 0, fails: 0, names: new Map(), tail: null });
          if (s.open) { turn.tail = s; continue; }
          turn.ms[s.k] = (turn.ms[s.k] || 0) + long; turn.work += long; turn.n += s.n; turn.fails += s.fails;
          for (const [n, c] of s.names || []) { const had = turn.names.get(n) || 0; turn.names.delete(n); turn.names.set(n, had + c); }
          continue;
        }
        if (work) continue;
        turn = null;
        if (level === "turns" ? s.open || long >= 5000 : (s.k === "idle" || s.k === "back") && (s.open || long >= T.QUIET_MS)) put({ type: "seg", t: s.a, k: s.k, seg: s });
      }
      for (const o of out) if (o.type === "turn") o.k = Object.keys(o.ms).sort((a, b) => o.ms[b] - o.ms[a])[0] || "think";
      for (const x of r.tools) if (x.fail && !x.inner) toolFails.add(x.t);
      for (const m of r.marks) {
        const slip = m.kind === "fail" && toolFails.has(m.t);
        if (m.kind === "ask" && asks.some((a) => Math.abs(a - m.t) < 2000)) continue;
        if (m.kind === "note" && (m.text === "Added" || level === "key")) continue;
        if ((level !== "steps" && slip) || (level === "turns" && m.kind === "prompt")) continue;
        put({ type: "mark", t: m.t, mark: m.kind, text: m.text, k: m.kind === "ask" ? "ask" : "" });
      }
      return by[level] = out.sort((a, b) => a.t - b.t || (b.mark === "prompt") - (a.mark === "prompt"));
    };
    // The day a time falls on, by the clock the board shows. Asked for each row, so kept by the quarter hour.
    const dayOf = (ms) => { const q = Math.floor(ms / 900000); let d = days.get(q); if (!d) { if (days.size > 3000) days.clear(); days.set(q, d = formatHostDate(ms, state, "toLocaleString", { weekday: "long", month: "long", day: "numeric" })); } return d; };
    // The longest time between two rows in which no session shown was at work.
    const quietIn = (a, b) => {
      const busy = []; for (const x of v.from) T.eachSeg(T.of(x), a, b, (s) => { if (T.KINDS[s.k].group === "work") busy.push(s); });
      busy.sort((x, y) => x.a - y.a); let at = a, most = 0, from = a;
      for (const s of [...busy, { a: b, b }]) { if (s.a - at > most) { most = s.a - at; from = at; } at = Math.max(at, s.b); }
      return { most, from };
    };
    const passes = (o, only) => (o.type === "turn" ? Object.keys(o.ms).some((k) => only.has(k)) || (!o.work && only.has("think")) : only.has(o.k));
    v.gather = () => {
      const level = view.level || "turns", only = v.legend.only, lists = v.from.map((x) => listOf(x, level)), key = `${level}|${only ? [...only] : ""}|${v.most}`;
      if (key === v.key && lists.length === v.lists.length && lists.every((l, i) => l === v.lists[i])) return false;
      v.key = key; v.lists = lists;
      const src = only ? lists.map((l) => l.filter((o) => passes(o, only))) : lists, at = src.map((l) => l.length - 1), found = [];
      // From the newest back, as many as are wanted.
      while (found.length < v.most) { let best = -1; for (let i = 0; i < src.length; i++) if (at[i] >= 0 && (best < 0 || src[i][at[i]].t > src[best][at[best]].t)) best = i; if (best < 0) break; found.push(src[best][at[best]--]); }
      const older = at.reduce((n, i) => n + i + 1, 0), rows = [], first = new Map(), last = new Map(); let was = null, day = dayOf(Date.now());
      if (older) rows.push({ type: "more", key: "more", t: 0, n: older });
      for (let i = found.length - 1; i >= 0; i--) {
        const o = found[i], d = dayOf(o.t);
        if (was && o.t - was.t > QUIET) { const q = quietIn(was.t, o.t); if (q.most > QUIET) rows.push({ type: "gap", key: `gap:${q.from}`, t: q.from, ms: q.most }); }
        if (d !== (was ? dayOf(was.t) : day)) rows.push({ type: "day", key: `day:${d}:${o.t}`, t: was ? Math.max(was.t, o.t - 1) : o.t, text: d });
        if (!first.has(o.id)) first.set(o.id, rows.length); last.set(o.id, rows.length);
        rows.push(o); was = o;
      }
      // A rail runs from a session's first row to its last, or on to the end while it is open. Its place is then free again.
      const ends = []; v.pos = new Map();
      for (const [id, a] of first) {
        const n = T.now(v.byId.get(id)), open = !!n?.open && n.k !== "off" && n.k !== "queued", b = open ? Infinity : last.get(id); let p = ends.findIndex((e) => e < a - 1);
        if (p < 0) p = ends.length; ends[p] = b; v.pos.set(id, { p, a, b });
      }
      v.lanes = Math.max(1, ends.length);
      const old = v.follow.on ? null : v.rows[Math.floor(v.scroll.scrollTop / v.H)], off = v.scroll.scrollTop % v.H;
      v.rows = rows; v.body.style.height = `${rows.length * v.H}px`;
      // Held still: the first row in view stays where it is, whatever came in above it.
      if (old) { let i = rows.findIndex((o) => o.key === old.key); if (i < 0) i = rows.findIndex((o) => o.t >= old.t); if (i >= 0) { v.scroll.scrollTop = i * v.H + off; v.top = v.scroll.scrollTop; } }
      return true;
    };

    // ---- What a row says
    const tookOf = (o) => (o.type === "turn" ? o.work + (o.tail ? o.tail.b - o.tail.a : 0) : o.seg ? o.seg.b - o.seg.a : 0);
    const isOpen = (o) => !!(o.type === "turn" ? o.tail : o.seg?.open);
    const words = (o) => {
      if (o.type === "mark") return o.text;
      if (o.type === "seg") return { idle: "Turn ended, waiting for you", off: "Session ended", back: "Turn ended, background work runs on", queued: "Added to the queue", ask: "Asked you something" }[o.k] || T.what(o.seg);
      const kinds = Object.keys(o.ms), main = T.KINDS[o.k].short;
      return !o.work ? "Working, no step reported yet" : kinds.length > 1 ? `Mostly ${main.toLowerCase()}` : main;
    };
    const extra = (o, names = true) => (o.type === "turn" ? [o.n ? `${o.n} tool call${o.n === 1 ? "" : "s"}` : "", o.fails ? `${o.fails} failed` : ""].filter(Boolean).join(", ") + (names && o.names.size ? ` · ${T.namesOf(o, 2)}` : "") : o.seg?.names ? T.namesOf(o.seg, 2) + (o.seg.fails ? `, ${o.seg.fails} failed` : "") : "");
    v.say = (o) => { const x = v.byId.get(o.id), took = tookOf(o), names = o.type === "turn" ? T.namesOf(o, 4) : ""; return [T.at(o.t, 300000), x ? `#${x.id} ${x.title}` : "", words(o), extra(o, false), names, took ? `${T.dur(took)}${isOpen(o) ? " so far" : ""}` : "", o.asked ? `${T.dur(o.asked)} more waiting for your answer` : ""].filter(Boolean).join(" · "); };
    const make = (o) => {
      if (o.type === "more") return h("button", { type: "button", className: "ra-more", text: `Show older rows (${o.n} more)`, data: { focusKey: "ra-more", key: o.key }, onclick: () => { v.most += 4000; ui.redraw(); } });
      if (o.type === "gap" || o.type === "day") { const n = box(`ra-row tk-cols ra-${o.type}`, v.cols.cells({ what: text("", o.type === "gap" ? `${T.dur(o.ms)} quiet` : o.text) })); n.dataset.key = o.key; return n; }
      const x = v.byId.get(o.id), took = tookOf(o), more = extra(o), ms = o.type === "turn" ? o.ms : o.seg ? { [o.k]: took } : null, bar = box("ra-spent");
      if (ms && took) { const s = T.shares(ms); s.style.width = `${Math.max(5, Math.min(100, Math.sqrt(took / 3600000) * 100))}%`; for (const i of s.children) i.removeAttribute("title"); bar.append(s); }
      const flag = o.mark && o.type === "mark" || o.k === "ask" ? text(`ra-glyph${BAD.has(o.mark) ? " ra-bad" : ""}`, T.MARKS[o.mark].glyph) : T.swatch(o.k);
      const b = h("button", { type: "button", className: "ra-row tk-cols", tabIndex: -1, data: { focusKey: `ra:${o.key}`, key: o.key, id: o.id, type: o.type, k: o.k || "", mark: o.mark || "" }, onclick: (e) => v.pick(o, e) }, v.cols.cells({
        time: text("tk-num", T.at(o.t)), rails: h("span"), session: text("ra-who", x.title), what: h("span", {}, flag, text("ra-words", words(o)), more ? text("ra-extra", more) : null),
        spent: bar, took: text("tk-num", took ? T.dur(took) : ""), details: text("", o.type === "turn" ? T.namesOf(o, 6) : o.seg ? T.namesOf(o.seg, 6) : ui.providerName(x)),
      }));
      b.title = v.say(o); return b;
    };
    const sig = (o) => `${v.cols.sig()}|${o.id ? v.byId.get(o.id)?.title : o.n || ""}|${o.type === "turn" ? `${o.work}|${o.n}|${o.tail ? 1 : 0}` : o.seg ? `${o.seg.open ? "open" : o.seg.b}|${o.seg.n}|${o.seg.fails}` : ""}`;

    // Only the rows near the view are on the page.
    v.window = () => {
      const s = v.scroll, n = v.rows.length, a = Math.max(0, Math.floor(s.scrollTop / v.H) - 8), b = Math.min(n, Math.ceil((s.scrollTop + s.clientHeight) / v.H) + 8), focused = v.win.contains(document.activeElement) ? document.activeElement.dataset.key : null;
      v.start = a; v.end = b; v.win.style.top = `${a * v.H}px`;
      reconcileKeyed(v.win, v.rows.slice(a, b), (o) => o.key, sig, make);
      if (focused && !v.win.contains(document.activeElement)) (v.node(focused) || s).focus({ preventScroll: true });
      const pickedIn = view.railRow && v.node(view.railRow); let stop = pickedIn;
      for (const r of v.win.children) if (r.dataset.id) { r.classList.toggle("ra-mine", v.from.length > 1 && r.dataset.id === v.sel?.id); r.setAttribute("aria-pressed", String(r === pickedIn)); r.tabIndex = -1; stop ||= r; }
      if (stop) stop.tabIndex = 0;
      v.paint();
    };
    v.node = (key) => { for (const r of v.win.children) if (r.dataset.key === key) return r; return null; };
    v.pin = () => { const s = v.scroll; s.scrollTop = s.scrollHeight; v.top = s.scrollTop; v.window(); };

    // ---- The rails
    const laneX = (p, w) => 11 + p * Math.min(15, Math.max(0, w - 22) / Math.max(1, v.lanes - 1));
    v.railBox = () => { const c = v.cols.head.querySelector('[data-col="rails"]'); return c ? { x: c.offsetLeft, w: c.offsetWidth } : null; };
    v.paint = () => {
      const c = v.canvas, at = v.railBox(), { H, start, end } = v, n = v.rows.length, high = (end - start) * H, dpr = window.devicePixelRatio || 1; c.hidden = !at || !n;
      if (c.hidden) return;
      const place = `${at.x}|${at.w}|${start}|${high}`; if (v.place !== place) { v.place = place; Object.assign(c.style, { left: `${at.x}px`, top: `${start * H}px`, width: `${at.w}px`, height: `${high}px` }); }
      if (c.width !== Math.round(at.w * dpr) || c.height !== Math.round(high * dpr)) { c.width = Math.round(at.w * dpr); c.height = Math.round(high * dpr); }
      const g = c.getContext("2d"), ink = T.inks(ui.root), css = getComputedStyle(ui.root), byAgent = ui.profile.options.rails === "provider", y = (i) => (i - start + .5) * H, order = [...v.pos].sort((a, b) => (a[0] === v.sel?.id) - (b[0] === v.sel?.id) || (a[0] === v.hot) - (b[0] === v.hot));
      const colorOf = (id) => (id === v.sel?.id ? ink.accent : byAgent ? css.getPropertyValue(`--w-${ui.agent(v.byId.get(id))}`).trim() || ink.muted : ink.muted);
      g.setTransform(dpr, 0, 0, dpr, 0, 0); g.clearRect(0, 0, at.w, high); g.lineCap = "butt";
      for (const [id, rail] of order) {
        if (rail.b < start || rail.a > end) continue;
        const x = laneX(rail.p, at.w), rec = T.of(v.byId.get(id)), mine = id === v.sel?.id, lit = mine || id === v.hot; g.strokeStyle = colorOf(id);
        const line = (y0, y1, style) => {
          g.lineWidth = { work: lit ? 4 : 2.5, you: lit ? 4 : 2.5 }[style] || (lit ? 2 : 1); g.globalAlpha = lit ? 1 : style === "work" ? .8 : style === "off" ? .35 : .6;
          g.setLineDash(style === "you" ? [5, 4] : style === "off" ? [1, 4] : []); g.lineDashOffset = y0 + start * H; g.beginPath(); g.moveTo(x, y0); g.lineTo(x, y1); g.stroke();
        };
        // Between one row and the next a rail shows what its session was at when the first began.
        const from = Math.max(rail.a, start - 1), to = Math.min(rail.b, end, n - 1); let y0 = y(from), style = null;
        for (let i = from; i < to || (rail.b === Infinity && i === to && to === n - 1); i++) { const s = i === n - 1 ? T.now(v.byId.get(id)) : T.hit(rec, v.rows[i].t), k = s ? T.KINDS[s.k].group : "off"; if (k !== style) { if (style) line(y0, y(i), style); y0 = y(i); style = k; } }
        if (style) line(y0, to === n - 1 && rail.b === Infinity ? high : y(to), style);
        // A subtask leaves the rail of the task that opened it.
        const up = v.pos.get(v.byId.get(id).parentId);
        if (up && rail.a >= start && rail.a <= end && up.a < rail.a && up.b >= rail.a) { const px = laneX(up.p, at.w), y1 = y(rail.a), yy = y1 - H; g.setLineDash([]); g.lineWidth = lit ? 3 : 2; g.globalAlpha = lit ? 1 : .8; g.beginPath(); g.moveTo(px, yy); g.bezierCurveTo(px, yy + H * .75, x, y1 - H * .75, x, y1); g.stroke(); }
      }
      g.setLineDash([]); g.textAlign = "center"; g.textBaseline = "middle"; g.font = "700 11px system-ui, sans-serif";
      for (let i = start; i < end; i++) {
        const o = v.rows[i], rail = o.id && v.pos.get(o.id); if (!rail) continue;
        const x = laneX(rail.p, at.w), yy = y(i), flag = o.mark && o.mark !== "note", hollow = !flag && ["idle", "back", "queued", "off"].includes(o.k), mine = o.id === v.sel?.id || o.id === v.hot;
        // A faint line from the node to its words.
        g.globalAlpha = mine ? .5 : .16; g.fillStyle = mine ? colorOf(o.id) : ink.muted; g.fillRect(x + 8, Math.round(yy), Math.max(0, at.w - x - 8), 1); g.globalAlpha = 1;
        const color = !o.k ? (BAD.has(o.mark) ? ink.bad : ink.ink) : ink[o.k] || ink.ink, size = flag ? 7.5 : hollow ? 3.5 : 5;
        g.beginPath(); g.arc(x, yy, size + 2, 0, 7); g.fillStyle = ink.bg; g.fill();
        g.beginPath(); g.arc(x, yy, size, 0, 7); if (hollow) { g.lineWidth = 1.75; g.strokeStyle = color; g.stroke(); } else { g.fillStyle = color; g.fill(); }
        if (flag) { g.fillStyle = ink.bg; g.fillText(T.MARKS[o.mark].glyph, x, yy + .5); }
      }
    };
    // The session whose rail is under the pointer.
    v.railAt = (e) => {
      const at = v.railBox(), z = uiScale(), b = v.body.getBoundingClientRect(), x = (e.clientX - b.left) / z - (at?.x || 0), i = Math.floor((e.clientY - b.top) / z / v.H); if (!at || x < 0 || x > at.w) return null;
      let best = null, near = 7; for (const [id, r] of v.pos) { const d = Math.abs(laneX(r.p, at.w) - x); if (i >= r.a && i <= r.b && d < near) { near = d; best = id; } }
      return best && { id: best, i };
    };
    v.pick = (o, e) => { const rail = e.detail && v.railAt(e), other = rail && rail.id !== o.id; view.railRow = other ? "" : o.key; ui.select(v.byId.get(other ? rail.id : o.id)); };
    v.point = (e) => {
      const row = e?.target.closest?.(".ra-row"), o = row && v.rows.find((q) => q.key === row.dataset.key), rail = o && v.railAt(e), x = rail && v.byId.get(rail.id), hot = rail?.id || o?.id || null;
      let say = o?.id ? v.say(o) : "";
      if (x && rail.id !== o.id) { const s = rail.i >= v.rows.length - 1 ? T.now(x) : T.hit(T.of(x), o.t); say = `${T.at(o.t, 300000)} · #${x.id} ${x.title} · ${s ? T.say(s) : "nothing recorded"}`; }
      setText(v.read, say); if (row?.dataset.id && say && row.title !== say) row.title = say;
      if (hot !== v.hot) { v.hot = hot; v.paint(); }
    };
    v.win.addEventListener("pointermove", v.point); v.win.addEventListener("pointerleave", () => v.point(null));
    v.win.addEventListener("keydown", (e) => {
      const by = { ArrowUp: -1, ArrowDown: 1 }[e.key], here = e.target.dataset?.key; if (!by || !here || e.altKey || e.ctrlKey) return;
      let i = v.rows.findIndex((o) => o.key === here) + by; while (v.rows[i] && !v.rows[i].id && v.rows[i].type !== "more") i += by;
      e.preventDefault(); e.stopPropagation(); if (!v.rows[i]) return;
      const s = v.scroll, room = s.clientHeight - HEAD, y = i * v.H; if (y < s.scrollTop) s.scrollTop = y; else if (y + v.H > s.scrollTop + room) s.scrollTop = y + v.H - room;
      v.moved(); v.window(); v.node(v.rows[i].key)?.focus({ preventScroll: true });
    });

    // ---- Following. A way up lets go, the end takes hold again; what this file scrolls itself is known by v.top.
    v.moved = () => { const s = v.scroll, top = s.scrollTop, left = s.scrollHeight - s.clientHeight - top, was = v.top; v.top = top; if (top < was - 1 && left > 6) v.follow.pause(); else if (top > was + 1 && left <= 6) v.follow.resume(); };
    v.scroll.addEventListener("scroll", () => { v.moved(); v.window(); }, { passive: true });
    v.scroll.addEventListener("wheel", (e) => { if (e.deltaY < 0 && !e.ctrlKey && !e.shiftKey && v.scroll.scrollTop > 0) v.follow.pause(); }, { passive: true });
    v.words = () => { let n = 0; if (v.held) for (let i = v.rows.length - 1; i >= 0 && v.rows[i].t > v.held; i--) if (v.rows[i].id) n++; v.follow.sync(n ? `${n} new · Back to now` : "Back to now"); };
    const seen = new ResizeObserver(() => { if (v.follow.on) v.pin(); else v.window(); }); seen.observe(v.scroll); ui.signal.addEventListener("abort", () => seen.disconnect());

    // ---- What each session is at now
    v.now = () => {
      const all = v.tasks.map((x) => ({ x, n: T.nowOf(x) })), count = (f) => all.filter(f).length, asks = (q) => q.n.k === "ask", works = (q) => q.n.busy, back = (q) => q.n.k === "back";
      const list = [...all.filter(asks), ...all.filter(works), ...all.filter(back)];
      reconcileKeyed(v.nowList, list, (q) => q.x.id, (q) => `${q.x.title}|${asks(q)}`, ({ x }) => {
        const p = { sw: T.swatch("off"), words: text("ra-n-words tk-num", ""), lane: ui.narrow ? null : h("canvas", { className: "ra-n-lane", attr: { "aria-hidden": "true" } }) };
        const b = h("button", { type: "button", className: "ra-n", title: `${x.title}. Click to select it`, data: { focusKey: `ra-now:${x.id}`, id: x.id }, onclick: () => { view.railRow = ""; ui.select(x); } }, p.sw, text("ra-n-name", x.title), p.words, p.lane);
        b._p = p; return b;
      });
      const nodes = v.nowList.children, end = Date.now(), ink = ui.narrow ? null : T.inks(ui.root);
      list.forEach(({ x, n }, i) => {
        const b = nodes[i], p = b._p; if (p.sw.dataset.k !== n.k) p.sw.dataset.k = n.k;
        setText(p.words, n.k === "ask" ? `Needs your answer · ${T.dur(n.ms)}` : n.busy ? (n.ms > 1500 ? `${n.words} · ${T.dur(n.ms)} ago` : n.words) : `${n.words} · ${T.dur(n.ms)}`);
        b.classList.toggle("ra-asks", n.k === "ask"); b.classList.toggle("ra-still", !!n.quiet); b.setAttribute("aria-pressed", String(x === v.sel));
        if (p.lane) T.paint(p.lane, T.of(x), { a: end - 900000, b: end, ink, marks: false, helpers: false });
      });
      const part = (f, one) => { const c = count(f); return c ? `${c} ${one}` : ""; };
      setText(v.nowSum, [part(asks, count(asks) === 1 ? "asks you" : "ask you"), part(works, "working"), part(back, "on background work"), part((q) => q.n.k === "idle", "waiting for your next prompt")].filter(Boolean).join(" · ") || "Nothing is running");
      v.nowList.classList.toggle("ra-none", !list.length);
    };
    // The time of each kind in all that is shown. The closed part of a record is added up once.
    const summed = new WeakMap();
    v.totals = () => { const out = {}; for (const x of v.from) { const r = T.of(x); let ms = summed.get(r); if (!ms) { ms = {}; for (const s of r.segs) ms[s.k] = (ms[s.k] || 0) + s.b - s.a; summed.set(r, ms); } for (const k in ms) out[k] = (out[k] || 0) + ms[k]; if (r.tail) out[r.tail.k] = (out[r.tail.k] || 0) + r.tail.b - r.tail.a; } v.legend.sync(out); };
    T.every(ui, () => {
      v.now(); v.totals();
      for (let i = v.start; i < v.end; i++) { const o = v.rows[i]; if (o?.id && isOpen(o)) { const c = v.node(o.key)?.querySelector(".tk-c-took"); if (c) setText(c, T.dur(tookOf(o))); } }
    });
    return v;
  },
  render(ui, v) {
    const T = BoardTime, { view } = ui, tasks = T.scoped(ui), t = tasks.includes(ui.selected) ? ui.selected : tasks[0] || null;
    v.tasks = tasks; v.sel = t; v.byId = new Map(tasks.map((x) => [x.id, x])); v.from = view.railSolo && t ? [t] : tasks;
    ui.scope(tasks, t); T.want(tasks); v.cols.sync(); v.dock.sync(); v.split.sync();
    v.gather(); v.now(); v.totals();
    if (v.follow.on) v.pin(); else v.window();
    v.words();
    const n = v.rows.reduce((c, o) => c + (o.id ? 1 : 0), 0); setText(v.count, n ? `${n.toLocaleString()} row${n === 1 ? "" : "s"}` : "");
    v.note.hidden = !!n; setText(v.note, !tasks.length ? "No open tasks. Choose “Done tasks too” to see finished work." : T.loading(tasks) ? "Reading the record…" : v.legend.only ? "Nothing of the kinds picked above. Click a picked kind again to let it go." : "Nothing recorded yet.");
    setText(v.soloWords, view.railSolo ? "All sessions" : "This session only"); v.solo.title = view.railSolo ? "Show every session again" : t ? `Show only ${t.title}` : "";
    const row = view.railRow && v.rows.find((o) => o.key === view.railRow && o.id === t?.id);
    T.inspect(ui, v.selected, t, { fact: row && row.type !== "turn" && !row.seg?.open ? v.say(row).replace(` · #${t.id} ${t.title}`, "") : "" });
  },
});
