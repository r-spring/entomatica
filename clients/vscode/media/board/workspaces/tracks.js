// Tracks · a scrubber for recorded observations, not an estimate of agent runtime.
// Adapted from r-spring/entomatical (development/entomatica at 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee,
// GNU GPL version 3 by its LICENSE file): media/board/workspaces/tracks.js
// Changed: "Current sessions" default excludes Done tasks; added render signature short-circuiting.
const TRACK_CLK_OPTS = { hour: "2-digit", minute: "2-digit", hourCycle: "h23" };
const TRACK_DATE_OPTS = { month: "short", day: "numeric", ...TRACK_CLK_OPTS };
Entomatica.register({
  id: "tracks", name: "Tracks", description: "Move through recorded events and inspect overlapping sessions.",
  mark: "M3 4h18M3 9h8m4 0h6M3 14h5m3 0h8M3 19h10M15 3v18",
  colors: { background: "#141619", surface: "#202226", ink: "#f5f5f2", muted: "#b8bec8", accent: "#ffda46", button: "#181818", "needs-input": "#ff9067", review: "#6ce5a8", running: "#52c4ff", queued: "#c8a3ff", done: "#acb5c0", claude: "#ff9472", codex: "#62b9ff", grok: "#6ee2af", antigravity: "#cb9fff" },
  defaults: { density: "compact", composer: "bottom", inspector: "wide" },
  reveal(view, task) { view.event = null; if ((view.window === undefined || view.window === "current") && task && columnOf(task) === "done") view.window = 0; },
  options: { color: { label: "Track color", values: ["status", "provider"] }, labels: { label: "Time labels", values: ["clock", "elapsed"] } },
  mount(ui, main) {
    const bar = ui.box("tr-bar"), timeline = ui.region("tr-scroll", "tracks"), summary = ui.region("tr-selected", "selected"), log = ui.region("tr-log", "events");
    main.append(ui.box("tr-studio", bar, timeline, ui.box("tr-console", log, summary)));
    return { bar, timeline, summary, log };
  },
  render(ui, v) {
    const { profile, box, h, btn, tool, icon, text, item, title, paint, view } = ui, now = Date.now();
    const hasFixed = (typeof view.window === "number" || (typeof view.window === "string" && view.window !== "")) && [0, 3600000, 86400000].includes(Number(view.window));
    const windowMs = hasFixed ? Number(view.window) : 0, windowValue = hasFixed ? String(windowMs) : "current";
    const tasks = hasFixed ? ui.tasks : ui.tasks.filter((x) => ui.phase(x) !== "done"), t = tasks.includes(ui.selected) ? ui.selected : tasks[0] || null;
    ui.scope(tasks, t);
    const LOG_CAP = 200;
    const soloKey = view.solo ? (t?.id || "") : "";
    const tasksSig = tasks.map((x) => x._sig || `${x.id}:${x.status}:${x.title}:${x.provider}:${x.updatedAt}:${x.createdAt}:${x.statusAt}:${x.timeline?.length || 0}`).join(";");
    const dataSig = `${windowValue}|${view.solo ? 1 : 0}|${soloKey}|${ui.filter}|${ui.narrow ? 1 : 0}|${profile.options.color}|${profile.options.labels}|${windowMs ? Math.floor(now / 15000) : 0}|${tasksSig}`;
    const selSig = `${dataSig}|${t?.id || ""}|${view.event ?? ""}`;
    if (v._selSig === selSig) return;
    v._selSig = selSig;

    const dataChanged = v._dataSig !== dataSig || !v._cache;
    if (dataChanged) {
      v._dataSig = dataSig;
      const records = tasks.map((task) => {
        const pts = new Map(), add = (at, word, rec = false) => {
          const time = typeof at === "number" ? at : Date.parse(at);
          if (!Number.isFinite(time) || time <= 0 || !word) return;
          const same = pts.get(time);
          if (!same) pts.set(time, { task, time, word }); else if (rec && same.word !== word) same.word += " · " + word;
        };
        for (const e of task.timeline || []) if (typeof e.text === "string") add(e.t ?? e.at, e.t ? e.text.replace(/^\d{2}:\d{2}:\d{2} /, "") : e.text, true);
        add(task.doing?.at, task.doing?.text || "Latest activity"); add(task.lastEventAt, "Latest activity");
        add(task.createdAt, "Created"); add(task.statusAt, "Status changed"); add(task.updatedAt, "Updated");
        return { task, points: [...pts.values()].sort((a, b) => a.time - b.time) };
      });
      const all = records.flatMap((r) => r.points).sort((a, b) => a.time - b.time);
      const end = windowMs ? now : (all.at(-1)?.time || now), begin = windowMs ? now - windowMs : Math.min(end - 60000, all[0]?.time || end - 60000), span = Math.max(1, end - begin);
      const within = (o) => o.time >= begin && o.time <= end, visible = all.filter((e) => within(e) && (!view.solo || e.task === t));
      const pos = (at) => Math.min(100, Math.max(0, 100 * (at - begin) / span));
      v._cache = { records, all, visible, begin, end, span, within, pos };
      v._logStart = 0;
    }

    const { records, visible, begin, end, span, within, pos } = v._cache;
    const event = visible.find((o) => o.task === t && o.time === view.event) || visible.findLast((o) => o.task === t);
    const index = event ? visible.indexOf(event) : -1;
    const date = (ms) => formatHostDate(ms, ui.host, "toLocaleString", TRACK_DATE_OPTS);
    const fmt = (ms) => profile.options.labels === "elapsed" ? `+${Math.round((ms - begin) / 60000)}m` : span >= 86400000 ? date(ms) : formatHostDate(ms, ui.host, "toLocaleTimeString", TRACK_CLK_OPTS);
    const eventLabel = (o) => `${date(o.time)} · ${o.word} · ${o.task.title}`;
    const go = (o) => { if (!o) return; view.event = o.time; ui.select(o.task); v.timeline.querySelector(".tr-on")?.scrollIntoView({ block: "nearest", inline: "nearest" }); };

    // Keep bar controls mounted and update in-place on selection/event changes.
    if (!v._bar || v._barWindow !== windowValue) {
      v._barWindow = windowValue;
      const timeBox = h("output", { className: "tr-clock" });
      const prev = tool("Previous event", icon("left"), () => { const c = v._cache, idx = v._eventIdx; go(c.visible[idx < 0 ? c.visible.length - 1 : idx - 1]); }, "tr-prev");
      const next = tool("Next event", icon("right"), () => { const c = v._cache; go(c.visible[v._eventIdx + 1]); }, "tr-next");
      const seek = h("input", { type: "range", className: "tr-seek", min: 0, max: 0, value: 0, data: { focusKey: "tr-seek" }, ariaLabel: "Choose recorded event" });
      seek.oninput = () => { const o = v._cache.visible[seek.valueAsNumber]; if (o) { timeBox.textContent = fmt(o.time); seek.setAttribute("aria-valuetext", eventLabel(o)); } };
      seek.onchange = () => go(v._cache.visible[seek.valueAsNumber]);
      const range = h("select", { ariaLabel: "Time window", className: "tr-window", data: { focusKey: "tr-window" }, onchange: (e) => ui.set({ window: e.target.value === "current" ? "current" : Number(e.target.value), event: null }) },
        ...[["current", "Current sessions"], [0, "Fit all"], [3600000, "Last hour"], [86400000, "Last 24 hours"]].map(([val, lbl]) => h("option", { value: String(val), textContent: lbl, selected: String(val) === windowValue })));
      v._bar = { timeBox, prev, next, seek, range };
      paint(v.bar, box("tr-brand", ui.shape(ui.def.mark), text("", "Timeline", "h1")), box("tr-controls", prev, timeBox, next, seek), range);
    }
    v._eventIdx = index;
    const { timeBox, prev, next, seek, range } = v._bar;
    timeBox.textContent = event ? fmt(event.time) : "—";
    prev.disabled = !visible.length || index === 0;
    next.disabled = !visible.length || index === visible.length - 1;
    seek.max = String(Math.max(0, visible.length - 1));
    seek.value = String(Math.max(index, 0));
    seek.disabled = visible.length < 2;
    seek.setAttribute("aria-valuetext", event ? eventLabel(event) : "No recorded events");
    range.value = windowValue;

    // Rebuild timeline rows only when data changed; bin markers horizontally to <= 100 per lane.
    if (dataChanged) {
      const ticks = ui.narrow ? 2 : span > 86400000 ? 4 : 8;
      const head = box("tr-head", text("tr-heading", `${tasks.length}${tasks.length === 1 ? " session" : " sessions"}`), box("tr-scale", ...Array.from({ length: ticks + 1 }, (_, i) => text("", fmt(begin + span * i / ticks)))));
      v._rows = [];
      v._markers = new Map();
      const rows = records.map(({ task, points }, i) => {
        const start = points[0]?.time, stop = points.at(-1)?.time, lane = box("tr-lane");
        const markers = [];
        if (points.length && start <= end && stop >= begin) {
          const band = btn("", () => ui.select(task), "tr-band", null, `tr-band:${task.id}`), p0 = pos(start), p1 = pos(stop);
          band.ariaLabel = `${task.title} · ${date(start)} – ${date(stop)}`; band.title = `${band.ariaLabel} · Time span between recorded events, including gaps`;
          band.style.left = `${p0}%`; band.style.width = `${p1 - p0}%`;
          if (!ui.narrow && stop > start && p1 > p0) {
            const edges = points.map((o) => pos(o.time)); if (event && event.time > start && event.time < stop) edges.push(pos(event.time)); edges.sort((a, b) => a - b);
            let space = 0, x = 0; for (let j = 1; j < edges.length; j++) if (edges[j] - edges[j - 1] > space) { space = edges[j] - edges[j - 1]; x = edges[j - 1]; }
            if (space > 0) { const gap = box("tr-gap", text("tr-label-text", `${ui.providerName(task)}  /  ${ui.names[ui.phase(task)]}`)), f = 100 / (p1 - p0); gap.style.left = `${(x - p0) * f}%`; gap.style.width = `${space * f}%`; band.append(gap); }
          }
          const buckets = new Map();
          for (const o of points) {
            if (!within(o)) continue;
            const px = pos(o.time), b = Math.min(99, Math.max(0, Math.floor(px)));
            let bucket = buckets.get(b);
            if (!bucket) { bucket = { rep: o, count: 0, times: new Set(), px }; buckets.set(b, bucket); }
            bucket.rep = o; bucket.count++; bucket.times.add(o.time); bucket.px = px;
          }
          for (const bucket of buckets.values()) {
            const o = bucket.rep;
            const mk = btn("", () => go(o), "tr-event", null, `event:${task.id}:${o.time}`);
            const lbl = bucket.count > 1 ? `${bucket.count} events · ${eventLabel(o)}` : eventLabel(o);
            mk.ariaLabel = mk.title = lbl; mk.style.left = `${bucket.px}%`;
            mk._times = bucket.times;
            markers.push(mk);
          }
          lane.append(band, ...markers);
        } else lane.append(text("tr-quiet", points.length ? "No events in this window" : "No recorded times"));
        const cur = box("tr-cursor"); cur.hidden = true; lane.append(cur);
        const row = item(task, "tr-row", title(task, () => ui.select(task), "tr-task", box("tr-name", text("tr-num", String(i + 1).padStart(2, "0")), ui.symbol(task), box("tr-label", text("", task.title, "strong"), text("tr-provider", `${ui.providerName(task)} · ${ui.names[ui.phase(task)]}`)))), lane);
        row.dataset.color = profile.options.color;
        v._rows.push({ task, row, cur, markers });
        return row;
      });
      paint(v.timeline, head, ...(rows.length ? rows : [text("tr-quiet tr-empty", ui.filter === "done" ? "Done tasks are hidden in Current sessions." : "No current sessions")]));
    }
    const curLeft = event ? `${pos(event.time)}%` : "";
    for (const r of v._rows || []) {
      const isOn = r.task === t;
      r.row.classList?.toggle("tr-on", isOn);
      r.cur.hidden = !event;
      if (event && r.cur.style.left !== curLeft) r.cur.style.left = curLeft;
      for (const mk of r.markers) mk.classList?.toggle("here", isOn && !!event && mk._times.has(event.time));
    }

    // Windowed event log (<= LOG_CAP buttons rendered at once).
    const revIdx = index >= 0 ? visible.length - 1 - index : -1;
    let logStart = Math.max(0, Math.min(v._logStart || 0, Math.max(0, visible.length - LOG_CAP)));
    if (revIdx >= 0 && (revIdx < logStart || revIdx >= logStart + LOG_CAP)) {
      logStart = Math.max(0, Math.min(revIdx - Math.floor(LOG_CAP / 2), Math.max(0, visible.length - LOG_CAP)));
    }
    v._logStart = logStart;
    const logSig = `${dataSig}|${logStart}`;
    if (v._logSig !== logSig) {
      v._logSig = logSig;
      const logEnd = Math.min(visible.length, logStart + LOG_CAP);
      const slice = [];
      for (let i = logStart; i < logEnd; i++) slice.push(visible[visible.length - 1 - i]);
      v._logBtns = new Map();
      const list = box("tr-entries", ...slice.map((o) => {
        const b = ui.tint(btn("", () => go(o), "tr-log-event", null, `log:${o.task.id}:${o.time}`), o.task);
        b.title = eventLabel(o); b.setAttribute("aria-pressed", String(event === o));
        b.append(text("tr-time", fmt(o.time)), text("ws-dot", ""), text("tr-what", o.word), text("tr-who", o.task.title));
        v._logBtns.set(`${o.task.id}:${o.time}`, b);
        return b;
      }));
      v._logList = list;
      const pager = visible.length > LOG_CAP ? box("tr-pager",
        Object.assign(btn("Newer", () => { v._logStart = Math.max(0, logStart - LOG_CAP); v._logSig = ""; v._selSig = ""; ui.redraw(); }, "", null, "tr-log-newer"), { disabled: logStart === 0 }),
        text("tr-quiet", `${logStart + 1}–${logEnd} of ${visible.length}`),
        Object.assign(btn("Older", () => { v._logStart = Math.min(Math.max(0, visible.length - LOG_CAP), logStart + LOG_CAP); v._logSig = ""; v._selSig = ""; ui.redraw(); }, "", null, "tr-log-older"), { disabled: logEnd >= visible.length })) : null;
      paint(v.log, box("tr-top", text("", "Event log", "h2"), btn(view.solo ? "All sessions" : "Show selected only", () => ui.set({ solo: !view.solo }), "", icon("filter"), "tr-solo")), pager, visible.length ? list : text("tr-quiet", "No recorded events"));
    }
    const activeKey = event ? `${event.task.id}:${event.time}` : "";
    if (v._logActiveKey !== activeKey) {
      if (v._logActiveKey && v._logBtns?.has(v._logActiveKey)) v._logBtns.get(v._logActiveKey).setAttribute("aria-pressed", "false");
      if (activeKey && v._logBtns?.has(activeKey)) v._logBtns.get(activeKey).setAttribute("aria-pressed", "true");
      v._logActiveKey = activeKey;
    }
    if (event !== undefined && t && (v.last !== event.time || v.lastId !== t.id)) {
      v.last = event.time; v.lastId = t.id;
      const syncScroll = () => {
        const hit = v._logBtns?.get(activeKey), lh = hit?.offsetHeight || 1;
        ui.scroll(v.log, hit ? Math.max(0, Math.round((hit.offsetTop - v.log.clientHeight / 2) / lh) * lh) : 0);
      };
      if (typeof requestAnimationFrame === "function") {
        if (v._scrollRaf !== undefined) cancelAnimationFrame(v._scrollRaf);
        v._scrollRaf = requestAnimationFrame(() => { v._scrollRaf = undefined; syncScroll(); });
      } else syncScroll();
    }
    const sumSig = `${t?.id || ""}|${t?._sig || t?.updatedAt || ""}|${event?.time || ""}|${event?.word || ""}|${ui.filter}`;
    if (v._sumSig !== sumSig) {
      v._sumSig = sumSig;
      paint(v.summary, t
        ? box("tr-read", box("ws-overline", ui.status(t), ui.provider(t)), text("", t.title, "h2"), event ? text("tr-fact", `${date(event.time)} · ${event.word}`, "p") : null, text("tr-brief", ui.brief(t), "p"), BoardAgents.strip(t), ui.actions(t, { more: true }))
        : box("tr-read", text("", "No current sessions", "h2"), text("tr-brief", ui.filter === "done" ? "Done tasks are hidden while Current sessions is selected." : "All matching tasks are in Done.", "p"), box("ws-actions", btn("Fit all", () => ui.set({ window: 0, event: null }), "", icon("filter"), "tr-fit-all"))));
    }
  },
});
