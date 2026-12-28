// Tracks · every session on one clock: what it did, when it waited, and what it is at now.
// Adapted from r-spring/entomatical (development/entomatica at 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee,
// GNU GPL version 3 by its LICENSE file): media/board/workspaces/tracks.js
// Changed: lanes are drawn from the whole record by kind of activity (time.js) and follow the clock; columns and
// panes can be sized, moved and hidden; the time axis zooms and pans; open tasks by default.
const TRACK_SPANS = [[300000, "5 min"], [900000, "15 min"], [3600000, "1 hour"], [14400000, "4 hours"], [43200000, "12 hours"], [86400000, "24 hours"], [604800000, "7 days"], [0, "Fit all"]];
Entomatica.register({
  id: "tracks", name: "Tracks", description: "Every session on one clock: what it did, when it waited, what it is at now.",
  mark: "M3 4h18M3 9h8m4 0h6M3 14h5m3 0h8M3 19h10M15 3v18",
  colors: { background: "#141619", surface: "#202226", ink: "#f5f5f2", muted: "#b8bec8", accent: "#ffda46", button: "#181818", "needs-input": "#ff9067", review: "#6ce5a8", running: "#52c4ff", queued: "#c8a3ff", done: "#acb5c0", claude: "#ff9472", codex: "#62b9ff", grok: "#6ee2af", antigravity: "#cb9fff" },
  defaults: { density: "compact", composer: "bottom", inspector: "wide" },
  options: { color: { label: "Session color", values: ["status", "provider"] }, labels: { label: "Time labels", values: ["clock", "elapsed"] } },
  key: BoardTime.key,
  mount(ui, main) {
    const T = BoardTime, { box, text, tool, icon, h, view } = ui, v = { rows: new Map() };
    v.axis = h("canvas", { className: "tr-axis" }); v.hair = box("tr-hair"); v.hair.hidden = true;
    v.lanes = ui.region("tr-scroll", "tracks"); v.log = ui.region("tr-log", "events"); v.selected = ui.region("tr-selected", "selected");
    v.body = box("tr-rows"); v.note = text("tk-note", "", "p"); v.lanesBox = box("tr-lanes"); v.studio = box("tr-studio");
    v.cols = T.columns(ui, { host: v.studio, onsize: () => v.draw?.(), onmove: () => { v.rows.clear(); v.body.replaceChildren(); ui.redraw(); }, defs: [
      { id: "session", name: "Session", w: ui.narrow ? 120 : 190, min: 70, fixed: true },
      { id: "now", name: "Now", w: 132, min: 60, narrow: false, tip: "What it is at, and for how long" },
      { id: "worked", name: "Worked", w: 62, min: 46, narrow: false, tip: "Time at work in the part of the clock that is shown" },
      { id: "waited", name: "Waited", w: 62, min: 46, narrow: false, tip: "Time it waited for you in the part that is shown" },
      { id: "time", name: "Timeline", min: 220, fixed: true, flex: true, head: () => v.axis },
    ] });
    v.follow = T.follow(ui, { go: () => { v.end = 0; ui.redraw(); }, onchange: (on) => { if (!on && !v.end) v.end = Date.now(); ui.redraw(); } });
    v.legend = T.legend(ui, { onpick: () => v.draw?.() });
    v.span = T.choice(ui, "How much time is shown", "span", TRACK_SPANS, view.span ?? 3600000, (x) => v.zoomTo(Number(x)), "How much time is shown. Ctrl with the wheel over the lanes zooms at the pointer");
    v.prev = tool("Previous event of this session", icon("left"), () => v.step(-1), "tr-prev"); v.next = tool("Next event of this session", icon("right"), () => v.step(1), "tr-next");
    v.clock = h("output", { className: "tr-clock tk-num" });
    v.seek = h("input", { type: "range", className: "tr-seek", min: 0, max: 1000, value: 1000, ariaLabel: "Move through time", title: "Move through time. At the right end it follows", data: { focusKey: "tr-seek" }, oninput: () => v.seekTo(v.seek.valueAsNumber / 1000) });
    v.read = h("output", { className: "tr-read tk-num" });
    v.dock = T.dock(ui, [{ id: "log", name: "Event log", node: v.log, flex: true, min: 220, h: 170 }, { id: "selected", name: "Selected session", node: v.selected, w: 430, min: 240, h: 240 }]);
    v.solo = ui.btn("", () => ui.set({ solo: !view.solo }), "tr-solo", null, "tr-solo"); v.soloWords = v.solo.appendChild(h("span")); v.dock.top("log").append(v.solo);
    v.lanes.append(v.cols.head, v.body, v.note, v.hair); v.lanesBox.append(v.lanes, v.follow.jump); v.follow.jump.addEventListener("wheel", (e) => { v.lanes.scrollTop += e.deltaY; }, { passive: true });
    v.split = T.split(ui, { host: v.studio, id: "console", name: "the panes below", prop: "--tr-dock", w: 200, min: 84, max: 1100, node: v.dock.root, onsize: () => v.draw?.() });
    v.studio.append(box("tk-bar", h("h1", {}, ui.shape(ui.def.mark), "Timeline"), v.follow.button, v.span, box("tr-step", v.prev, v.clock, v.next), v.seek, T.scopeChoice(ui), v.cols.menu), box("tr-key", v.legend.node, v.read), v.lanesBox, v.split.bar, v.dock.root);
    main.append(v.studio);

    // The part of the clock that is shown. Following, it ends at now; held, at v.end.
    v.range = () => {
      const now = Date.now(), first = Math.min(now - 60000, ...(v.tasks || []).map((t) => T.of(t).from || now)), span = view.span === 0 ? Math.max(60000, (now - first) * 1.02) : view.span || 3600000, end = v.follow.on || !v.end ? now + span * .015 : v.end;
      return { now, first, span, a: end - span, b: end };
    };
    v.hold = (end) => { const now = Date.now(); if (end >= now) { v.end = 0; v.follow.resume(); } else { v.end = end; v.follow.pause(); } v.draw(); };
    v.seekTo = (part) => { const r = v.range(); if (part >= .999) return v.hold(r.now); v.hold(r.first + (r.now - r.first) * part); };
    v.zoomTo = (span, around) => {
      const r = v.range(), at = around ?? r.b, next = span || r.now - r.first;
      view.span = span; ui.save(); v.span.value = String(span);
      if (!v.follow.on && span) v.end = at + (r.b - at) * next / r.span; v.draw();
    };
    v.laneBox = () => v.axis.getBoundingClientRect();
    v.timeAt = (e) => { const b = v.laneBox(), r = v.range(); return r.a + (e.clientX - b.left) / b.width * r.span; };
    v.lanes.addEventListener("wheel", (e) => {
      const b = v.laneBox(); if (e.clientX < b.left) return;
      if (e.ctrlKey) {
        e.preventDefault(); const i = TRACK_SPANS.findIndex(([ms]) => ms === (view.span ?? 3600000)), to = TRACK_SPANS[i + (e.deltaY > 0 ? 1 : -1)];
        if (to && Date.now() - (v.zoomed || 0) > 90) { v.zoomed = Date.now(); v.zoomTo(to[0], v.timeAt(e)); }
      } else if (e.shiftKey || Math.abs(e.deltaX) > Math.abs(e.deltaY)) { e.preventDefault(); const r = v.range(); v.hold(r.b + (e.deltaX || e.deltaY) / b.width * r.span); }
    }, { passive: false });
    v.lanes.addEventListener("scroll", () => v.draw(), { passive: true });
    v.lanes.addEventListener("pointermove", (e) => v.point(e)); v.lanes.addEventListener("pointerleave", () => v.point(null));
    // A pull sideways on a lane moves through time; a click picks what is there.
    v.lanes.addEventListener("pointerdown", (e) => {
      const lane = e.target.closest?.(".tr-lane"); if (!lane || e.button) return;
      const x = e.clientX, r = v.range(), wide = v.laneBox().width; let moved = false;
      const go = (ev) => { if (!moved && Math.abs(ev.clientX - x) < 5) return; moved = true; v.lanes.classList.add("tr-pan"); v.hold(Math.max(r.first + r.span * .1, r.b - (ev.clientX - x) / wide * r.span)); };
      const up = (ev) => { window.removeEventListener("pointermove", go); window.removeEventListener("pointerup", up); window.removeEventListener("pointercancel", up); v.lanes.classList.remove("tr-pan"); if (!moved && ev.type === "pointerup") { const t = v.byId?.get(lane.dataset.lane); if (t) v.pick(t, v.timeAt(ev)); } };
      window.addEventListener("pointermove", go); window.addEventListener("pointerup", up); window.addEventListener("pointercancel", up);
    });
    T.watchSize(ui, v.lanes, () => v.draw?.());
    T.every(ui, () => { v.tick(); });
    return v;
  },
  render(ui, v) {
    const T = BoardTime, { h, box, text, view, profile } = ui, elapsed = profile.options.labels === "elapsed";
    const tasks = T.scoped(ui), t = tasks.includes(ui.selected) ? ui.selected : tasks[0] || null;
    v.tasks = tasks; v.byId = new Map(tasks.map((q) => [q.id, q])); ui.scope(tasks, t); T.want(tasks); v.cols.sync(); v.dock.sync(); v.split.sync(); v.follow.sync();
    const fmt = (ms, span) => (elapsed ? `${T.dur(Date.now() - ms)} ago` : T.at(ms, span));
    v.pick = (task, time) => { view.event = time; ui.select(task); };
    // The nearest thing that happened to this session before or after the one picked.
    v.step = (by) => {
      if (!t) return;
      const all = T.steps(t), at = view.event ?? Date.now(), one = by < 0 ? all.findLast((s) => s.t < at) : all.find((s) => s.t > at);
      if (!one) return; const r = v.range(); view.event = one.t; if (one.t < r.a || one.t > r.b) v.hold(Math.min(r.now, one.t + r.span / 2)); ui.redraw();
    };
    const showStatusInLabel = !v.cols.ids().includes("now");
    reconcileKeyed(v.body, tasks, (x) => x.id, (x) => `${x._sig}|${x === t ? 1 : 0}|${profile.options.color}|${v.cols.sig()}`, (x) => {
      const canvas = h("canvas", { className: "tk-lane", ariaLabel: `Timeline of ${x.title}`, attr: { role: "img" } }), lane = h("div", { className: "tr-lane", data: { lane: x.id } }, canvas);
      const swatch = T.swatch("off"), words = text("tr-now-words", ""), worked = text("tr-sum tk-num", ""), waited = text("tr-sum tk-num", "");
      const meta = showStatusInLabel ? `#${x.id} · ${ui.providerName(x)} · ${ui.names[ui.phase(x)]}` : `#${x.id} · ${ui.providerName(x)}`;
      const name = ui.title(x, () => { view.event = null; ui.select(x); }, "tr-task", box("tr-label", text("", x.title, "strong"), text("tr-provider", meta)));
      const row = ui.item(x, `tr-row tk-cols${x === t ? " tr-on" : ""}`, v.cols.cells({ session: box("", name), now: box("tr-now", swatch, words), worked, waited, time: lane }));
      row.dataset.color = profile.options.color; row._time = { canvas, lane, swatch, words, worked, waited };
      return row;
    });
    const empty = !tasks.length;
    v.note.hidden = !empty && !T.loading(tasks); setText(v.note, empty ? T.emptyMsg : "Reading the record…");

    v.now = () => {
      for (const row of v.body.children) {
        const x = v.byId.get(row.dataset.id), p = row._time; if (!x || !p) continue;
        const st = T.nowStatus(x), failed = x.state === "failed" || x.checks === "failed" || x.flag === "limited" || x.flag === "billing";
        if (p.swatch.dataset.k !== st.n.k) p.swatch.dataset.k = st.n.k;
        const label = failed && st.n.k === "off" ? (x.checks === "failed" ? "Checks failed" : x.flag === "limited" ? "Usage limit" : "Failed") : st.text;
        setText(p.words, label); p.words.classList.toggle("tr-quiet", st.quiet && !failed); p.words.classList.toggle("tr-fail", failed);
      }
    };
    v.draw = () => {
      const r = v.range(), ink = T.inks(ui.root), only = v.legend.only, port = v.lanes.getBoundingClientRect(), totals = {};
      // Batch all geometry reads before DOM/canvas writes to kill per-row forced reflows.
      const rowNodes = [...v.body.children], rects = rowNodes.map((row) => row.getBoundingClientRect());
      const sizes = rowNodes.map((row) => (row._time ? [row._time.canvas.clientWidth, row._time.canvas.clientHeight] : [0, 0]));
      const axisSize = [v.axis.clientWidth, v.axis.clientHeight];
      for (let i = 0; i < rowNodes.length; i++) {
        const row = rowNodes[i], x = v.byId.get(row.dataset.id), p = row._time; if (!x || !p) continue;
        const s = T.sum(x, r.a, r.b); for (const [k, ms] of Object.entries(s.ms)) totals[k] = (totals[k] || 0) + ms;
        setText(p.worked, s.work ? T.dur(s.work) : "–"); setText(p.waited, s.you ? T.dur(s.you) : "–");
        const b = rects[i]; if (b.bottom < port.top || b.top > port.bottom) continue;
        T.paint(p.canvas, T.of(x), { a: r.a, b: r.b, ink, only, cursor: x === t && view.event ? view.event : null, w: sizes[i][0], h: sizes[i][1] });
      }
      v.legend.sync(totals); v.scale(r, ink, axisSize[0], axisSize[1]);
      const part = Math.round(1000 * Math.min(1, Math.max(0, ((v.follow.on ? r.now : r.b) - r.first) / Math.max(1, r.now - r.first)))); if (document.activeElement !== v.seek || v.follow.on) v.seek.value = String(part);
      v.seek.setAttribute("aria-valuetext", `${fmt(r.a, r.span)} to ${fmt(Math.min(r.now, r.b), r.span)}`);
      if (!v.pointed) setText(v.read, `${T.at(r.a, r.span)} – ${v.follow.on ? "now" : T.at(r.b, r.span)}`);
    };
    // Round times under the headings, as many as fit.
    v.scale = (r, ink, w = v.axis.clientWidth, hgt = v.axis.clientHeight) => {
      const f = T.fitCanvas(v.axis, w, hgt); if (!f) return;
      const { g } = f, room = r.span > 86400000 || elapsed ? 100 : 62;
      g.font = "500 11px system-ui, sans-serif"; g.textBaseline = "middle"; g.strokeStyle = g.fillStyle = ink.muted;
      const stops = [];
      for (const x of T.axisTicks(r, w, room)) { const px = (x - r.a) / r.span * w; stops.push(px); g.globalAlpha = .5; g.fillRect(Math.round(px), hgt - 5, 1, 5); g.globalAlpha = 1; if (px < w - 72 - room * .5) g.fillText(fmt(x, r.span), px + 3, hgt / 2 - 1); }
      const lines = stops.map((px) => `linear-gradient(var(--w-rule), var(--w-rule)) ${Math.round(px)}px 0 / 1px 100% no-repeat`).join(", "); if (v.lines !== lines) { v.lines = lines; v.body.style.setProperty("--tr-lines", lines || "none"); }
    };
    v.point = (e) => {
      const lane = e?.target.closest?.(".tr-lane"), x = lane && v.byId.get(lane.dataset.lane); v.pointed = !!x; v.hair.hidden = !x;
      if (!x) { const r = v.range(); setText(v.read, `${T.at(r.a, r.span)} – ${v.follow.on ? "now" : T.at(r.b, r.span)}`); return; }
      const time = v.timeAt(e), r = v.range(), rec = T.of(x), slack = r.span / v.laneBox().width * 5, s = T.hit(rec, time, slack / 3), m = rec.marks.filter((q) => Math.abs(q.t - time) < slack).pop();
      const words = [T.at(time, Math.min(r.span, 300000)), `#${x.id}`, m && m.kind !== "note" ? m.text : "", s ? T.say(s) : "nothing recorded"].filter(Boolean).join(" · ");
      setText(v.read, words); if (lane.title !== words) lane.title = words;
      const z = uiScale(), port = v.lanes.getBoundingClientRect(); v.hair.style.left = `${(e.clientX - port.left) / z + v.lanes.scrollLeft}px`; v.hair.style.height = `${v.body.offsetHeight + v.cols.head.offsetHeight}px`;
    };
    v.tick = () => { v.now(); if (v.follow.on) v.draw(); if (++v.ticks % 3 === 0 && v.follow.on) v.list(); };
    v.ticks ||= 0;

    // The log: what happened in the part of the clock that is shown, newest first.
    v.list = () => {
      const r = v.range(), from = view.solo && t ? [t] : tasks, all = from.flatMap((x) => T.steps(x, r.a, r.b)).filter((s) => !(s.seg?.open && s.seg.mode === "work") && (!v.legend.only || (s.seg && v.legend.only.has(s.seg.k)))).sort((x, y) => y.t - x.t).slice(0, 200);
      reconcileKeyed(v.log, all, (s) => `${s.task.id}:${s.t}:${s.mark || "seg"}:${s.text || ""}`, (s) => `${s.task.title}|${s.seg ? `${s.seg.k}|${s.seg.open ? 1 : 0}|${s.seg.b}` : ""}|${view.event === s.t && s.task === t ? 1 : 0}`, (s) => {
        const b = ui.btn("", () => { view.event = s.t; ui.select(s.task); }, "tr-entry", null, `log:${s.task.id}:${s.t}:${s.mark || ""}`), names = s.seg ? T.namesOf(s.seg, 2) : "";
        b.append(text("tr-time tk-num", fmt(s.t, r.span)), s.seg ? T.swatch(s.seg.k) : text("tr-glyph", T.MARKS[s.mark].glyph), text("tr-what", s.seg ? `${T.what(s.seg)}${names ? ` · ${names}` : ""}` : s.text), text("tr-took tk-num", s.seg ? T.dur(s.seg.b - s.seg.a) : ""), text("tr-who", s.task.title));
        b.title = s.seg ? T.say(s.seg) : s.text; b.setAttribute("aria-pressed", String(view.event === s.t && s.task === t)); return b;
      });
      v.log.classList.toggle("tr-none", !all.length); v.log.classList.toggle("tr-long", elapsed || r.span > 86400000);
    };
    const at = t && view.event ? T.hit(T.of(t), view.event, 2000) : null;
    setText(v.clock, view.event ? T.at(view.event, 300000) : "Now"); v.prev.disabled = v.next.disabled = !t; v.next.disabled ||= !view.event;
    setText(v.soloWords, view.solo ? "All sessions" : "This session only");
    T.inspect(ui, v.selected, t, { fact: at && !at.open ? `${T.at(view.event, 300000)} · ${T.say(at)}` : "" });
    v.now(); v.draw(); v.list();
  },
});
