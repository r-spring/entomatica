// What the timeline workspaces share: Tracks, Rundown, Rails and Timesheet. New to this project.
// This file is GPLv3, as the rest of the page.
//
// The board's record says when a session reported something, not how long each thing took. So a stretch
// of time is named by the report that ended it: the two minutes before "used Bash" are drawn as running
// commands, and the model's own thinking before the call is in them. Time with no report behind it yet is
// drawn as such, and never guessed at.
//
//   Record      take(events)  takeHistory(m)  want(tasks)  loading(tasks)  of(task) -> { segs, marks, helpers, tools, from }
//   Figures     sum(task, a, b) -> { ms: { kind: ms }, work, you, machine, tools, fails, prompts }   now(task) -> the last stretch
//               steps(task, a, b) -> what happened, in order   nowOf(task) -> { k, words, ms, busy, quiet }
//   Words       KINDS  dur(ms)  at(ms, spanMs)  say(seg)  MARKS
//   Parts       columns(ui, defs)  dock(ui, panes)  split(ui, opts)  follow(ui, opts)  legend(ui, opts)  every(ui, fn)
//               inspect(ui, node, task)  shares(ms)  choice(...)  scopeChoice(ui)  scoped(ui)
//   Drawing     paint(canvas, record, opts)  hit(record, time, slack)  swatch(kind)
const BoardTime = (() => {
  // `level` is how much of a lane's height a stretch takes, so what it is does not rest on color alone.
  // `group`: work (the session is busy), you (it waits for you), machine (it waits for something else), off.
  const KINDS = {
    look: { name: "Reading and searching", short: "Reading", group: "work", level: .5, tip: "Files read, code searched, web pages looked up" },
    edit: { name: "Editing files", short: "Editing", group: "work", level: 1, tip: "Files written or changed" },
    run: { name: "Running commands", short: "Running", group: "work", level: .75, tip: "Shell commands, git, browser and other tools" },
    test: { name: "Running tests and checks", short: "Testing", group: "work", level: 1, tip: "Test runs, linters and type checks" },
    agents: { name: "Working through sub-agents", short: "Sub-agents", group: "work", level: .62, tip: "Starting sub-agents, waiting for them and reading what they send" },
    think: { name: "Thinking and writing", short: "Thinking", group: "work", level: .3, tip: "Planning, the answer that ends a turn, and work whose session reports no steps" },
    ask: { name: "Needs your answer", short: "Asks you", group: "you", level: 1, tip: "It asked you something and cannot go on" },
    idle: { name: "Waiting for you", short: "Your turn", group: "you", level: .5, tip: "Its turn ended. Nothing runs until you write to it or finish it" },
    back: { name: "Waiting on background work", short: "Background", group: "machine", level: .3, tip: "Its turn ended and work it started still runs" },
    queued: { name: "Queued or starting", short: "Queued", group: "machine", level: .16, tip: "Not begun yet" },
    off: { name: "No session running", short: "Ended", group: "off", level: .1, tip: "The session is over. The task is in Review, failed or done" },
  };
  const ORDER = Object.keys(KINDS);
  const MARKS = {
    ask: { name: "Asked you something", glyph: "?", rank: 6 }, fail: { name: "A tool failed", glyph: "×", rank: 3 }, error: { name: "Stopped on an error", glyph: "!", rank: 7 },
    limit: { name: "Usage limit or billing", glyph: "!", rank: 8 }, refused: { name: "Refused by the board", glyph: "!", rank: 5 }, stop: { name: "Stopped", glyph: "■", rank: 5 },
    merge: { name: "Finished or merged", glyph: "◆", rank: 6 }, handoff: { name: "Handoff or delegation", glyph: "↳", rank: 5 }, checks: { name: "Checks", glyph: "✓", rank: 4 }, prompt: { name: "Prompt sent", glyph: "›", rank: 2 }, note: { name: "Other", glyph: "·", rank: 1 },
  };
  const MOST = 8000, ASK_MOST = 40, QUIET_MS = 5 * 60000, HELPER_GAP = 120000;

  // ---- The record -----------------------------------------------------------------------------
  const logs = new Map(), asked = new Set(), got = new Set(), built = new Map();
  let lastId = 0, rev = 0;

  const TOOL = [
    ["edit", /^(edit|write|multiedit|notebookedit|apply_patch|edit_file|write_file|create_file|str_replace\w*|search_replace|replace\w*)$/],
    ["look", /^(read\w*|view\w*|grep\w*|glob|find|ls|list\w*|search\w*|toolsearch|webfetch|websearch|fetch|web_\w+|codebase_search|skill)$/],
    ["agents", /^(agent|task|dispatch|workflow|sendmessage|taskstop|taskoutput|tasklist|taskcreate|taskupdate|taskget|listagents|swarm\w*|manage_task|.*subagent.*|wait_agent|close_agent|spawn_agent)$/],
    ["think", /^(todowrite|update_\w+|(enter|exit)_?planmode|(enter|exit)_plan_mode|structuredoutput|askuserquestion|ask_user\w*|schedule|schedulewakeup)$/],
  ];
  const DID = { read: "look", edit: "edit", test: "test", git: "run", run: "run" };
  const toolKinds = new Map();
  function kindOfTool(name) {
    let k = toolKinds.get(name);
    if (!k) { const low = String(name).toLowerCase(); k = (TOOL.find(([, re]) => re.test(low)) || ["run"])[0]; toolKinds.set(name, k); }
    return k;
  }
  const toolName = (name) => { const m = /^mcp__(.+?)__(.+)$/.exec(name); return m ? `${m[2].replace(/_/g, " ")} (${m[1].replace(/_/g, " ")})` : name; };
  const cutText = (s, n = 160) => (s.length > n ? s.slice(0, n - 1) + "…" : s);
  const parsed = (e) => {
    if (typeof parseEventData === "function") return parseEventData(e) || {};
    if (e && typeof e === "object" && e._data) return e._data;
    let j = {}; try { const x = JSON.parse(e && typeof e === "object" ? e.data : e); if (x && typeof x === "object") j = x; } catch {}
    if (e && typeof e === "object" && Object.isExtensible(e)) e._data = j;
    return j;
  };

  // One line of the record, as what it changes: `mode` is what the session is at from then on.
  function readEvent(e) {
    const out = { i: e.id, t: Number(e.at) * 1000 }, data = typeof e.data === "string" ? e.data : "";
    if (!Number.isFinite(out.t)) return null;
    const mark = (kind, text) => { out.mark = kind; out.text = cutText(text || MARKS[kind].name); };
    switch (e.kind) {
      case "added": out.mode = "queued"; mark("note", "Added"); break;
      case "state":
        out.mode = { queued: "queued", starting: "queued", "waiting for an editor": "queued", running: "work", "resumed in panel": "idle" }[data] || "off";
        if (data === "failed") mark("error", "Failed"); else if (data === "done") mark("note", "Moved to Done");
        break;
      case "attention": out.mode = { working: "work", idle: "idle", asked: "ask", background: "back" }[data]; if (data === "asked") mark("ask"); break;
      case "exit": out.mode = "off"; if (data && !/^(exit )?0$/.test(data)) mark(/^stopped/.test(data) ? "stop" : "error", /^(exit )?-?\d+$/.test(data) ? `Ended with exit code ${data.replace(/^exit /, "")}` : /^killed by /i.test(data) ? `Killed by ${data.slice(10)}` : data); break;
      case "stop": mark("stop", "Stopped by you"); break;
      case "finish": case "merge": case "delivery": mark(/^stopped while/.test(data) ? "error" : "merge", e.kind === "merge" ? `Merged: ${data}` : data || "Finished"); break;
      case "checks": mark(data === "passed" ? "checks" : "fail", data === "passed" ? "Checks passed" : data || "A check failed"); break;
      case "limit": case "billing": mark("limit", data); break;
      case "fence": mark("refused", `Refused: ${parsed(e).refused || ""}`); break;
      case "delegation": { const text = parsed(e).text; if (typeof text === "string") mark("handoff", text); break; }
      case "error": mark("error", data); break;
      case "hook": {
        const h = parsed(e), inner = typeof h.agent === "string" && !!h.agent;
        if (inner) out.inner = true;
        switch (h.event) {
          case "PostToolUse": case "PostToolUseFailure":
            if (!h.tool) return null;
            // An older command keeps only the tool's name: then every shell command is "Running commands".
            out.tool = String(h.tool); out.k = DID[h.did] || kindOfTool(out.tool);
            out.name = typeof h.about === "string" && h.about ? (h.did || out.k !== "run" ? h.about : `${toolName(out.tool)}: ${h.about}`) : toolName(out.tool);
            if (h.event === "PostToolUseFailure") { out.fail = true; if (!inner) mark("fail", `Failed: ${out.name}`); }
            break;
          case "UserPromptSubmit": if (inner) return null; out.mode = "work"; mark("prompt"); break;
          case "StopFailure": if (inner) return null; out.mode = "idle"; mark("error"); break;
          case "Interrupt": if (inner) return null; out.mode = "idle"; mark("stop", "Interrupted"); break;
          case "PreCompact": if (inner) return null; mark("note", "Compacting its context"); break;
          case "PanelState": out.mode = h.state === "running" ? "work" : h.state === "idle" ? "idle" : undefined; if (!out.mode) return null; break;
          case "SubagentStart": case "SubagentStop": out.inner = true; out.k = "agents"; break;
          default: return null;
        }
        break;
      }
      default: return null;
    }
    return out;
  }
  function put(id, events) {
    let log = logs.get(id);
    if (!log) logs.set(id, log = { list: [], last: 0, rev: 0 });
    let older = false, changed = false;
    const known = events.length && events[0].id <= log.last ? new Set(log.list.map((r) => r.i)) : null;
    for (const e of events) {
      if (known?.has(e.id)) continue;
      const r = readEvent(e);
      if (!r) continue;
      if (r.i < log.last) older = true; else log.last = r.i;
      log.list.push(r); changed = true;
    }
    if (!changed) return;
    if (older) log.list.sort((a, b) => a.t - b.t || a.i - b.i);
    if (log.list.length > MOST) log.list.splice(0, log.list.length - MOST);
    log.rev = ++rev;
  }
  function take(events) {
    const by = new Map(); let first = 0, last = 0;
    for (const e of Array.isArray(events) ? events : []) {
      if (!e || !Number.isFinite(e.id)) continue;
      first ||= e.id; last = Math.max(last, e.id);
      const id = String(e.task); if (!by.has(id)) by.set(id, []); by.get(id).push(e);
    }
    // A board that was out of sight gets only the newest lines when it is back: what lies between is asked for again.
    if (lastId && first > lastId + 1) asked.clear();
    lastId = Math.max(lastId, last);
    for (const [id, list] of by) put(id, list);
  }
  function takeHistory(m) {
    const id = String(m.id);
    got.add(id); rev++;
    if (Array.isArray(m.events)) put(id, m.events);
  }
  // Ask for the whole record of these tasks, once each. The feed brings only the newest lines of the board.
  function want(tasks) {
    const ids = tasks.filter((t) => !asked.has(t.id) && Number.isInteger(t.n)).slice(0, ASK_MOST).map((t) => { asked.add(t.id); return t.n; });
    if (ids.length) send("history", { ids });
  }
  const loading = (tasks) => tasks.some((t) => asked.has(t.id) && !got.has(t.id));
  function prune(ids) { for (const m of [logs, built]) for (const id of [...m.keys()]) if (!ids.has(id)) m.delete(id); for (const s of [asked, got]) for (const id of [...s]) if (!ids.has(id)) s.delete(id); }
  function clear() { logs.clear(); built.clear(); asked.clear(); got.clear(); lastId = 0; rev++; }

  // ---- Stretches of time ----------------------------------------------------------------------
  const modeOf = (t) => {
    const why = typeof runningWhyOf === "function" ? runningWhyOf(t) : null;
    return t.status === "done" ? "off" : (t.state === "running" || t.state === "starting") ? { asked: "ask", idle: why ? "back" : "idle", background: "back" }[t.attention] || "work" : why ? "back" : t.state === "queued" || t.state === "starting" ? "queued" : "off";
  };
  function build(t) {
    const log = logs.get(t.id), list = log?.list || [], segs = [], marks = [], helpers = [], tools = [];
    let mode = null, cur = 0, helperAt = 0;
    const push = (k, a, b, r) => {
      const p = segs[segs.length - 1];
      if (p && p.k === k && p.b === a) { p.b = b; } else if (b > a) segs.push({ k, a, b, n: 0, fails: 0, names: null });
      const s = segs[segs.length - 1];
      if (r?.tool && s && s.k === k) { s.n++; if (r.fail) s.fails++; s.names ||= new Map(); const n = s.names.get(r.name) || 0; s.names.delete(r.name); s.names.set(r.name, n + 1); }
    };
    for (const r of list) {
      if (r.mark) marks.push({ t: r.t, kind: r.mark, text: r.text });
      if (r.inner) {
        if (r.tool) tools.push(r);
        const a = helperAt && r.t - helperAt < HELPER_GAP ? helperAt : r.t - 2000, p = helpers[helpers.length - 1];
        if (p && p.k === r.k && p.b >= a) p.b = r.t; else if (r.t > a) helpers.push({ k: r.k, a, b: r.t });
        helperAt = r.t; continue;
      }
      if (r.tool) {
        tools.push(r);
        if (mode !== "work") { if (mode) push(mode, cur, r.t); mode = "work"; cur = r.t; }
        push(r.k, cur, r.t, r); cur = r.t; continue;
      }
      if (!r.mode || r.mode === mode) continue;
      if (mode) push(mode === "work" ? "think" : mode, cur, r.t);
      mode = r.mode; cur = r.t;
    }
    // What the board says of the task now goes before a record that is short of a line.
    const now = modeOf(t);
    if (mode !== now) {
      const since = Math.max(cur, (now === "work" ? t.updatedAt : t.statusAt) || t.updatedAt || cur);
      if (mode && since > cur) push(mode === "work" ? "think" : mode, cur, since);
      mode = now; cur = since || t.createdAt || Date.now();
    }
    // The last stretch is still open: it grows with the clock (tail). A task that is done has none.
    const tail = t.status === "done" ? null : { k: mode === "work" ? "think" : mode, a: cur, mode, n: 0, fails: 0, names: null, open: true };
    const lastSeg = segs[segs.length - 1];
    return { segs, marks, helpers, tools, tail, from: segs[0]?.a || tail?.a || 0, lastTs: tail ? tail.a : lastSeg?.b || 0, rev: log?.rev || 0, quietAfter: helperAt };
  }
  // The record of one task, its open stretch up to now included. The parts are shared: do not change them.
  function of(t, now = Date.now()) {
    const whyKind = (typeof runningWhyOf === "function" ? runningWhyOf(t)?.kind : "") || "";
    const key = `${logs.get(t.id)?.rev || 0}|${t.status}|${t.state}|${t.attention}|${whyKind}|${t.updatedAt}`;
    let r = built.get(t.id);
    if (!r || r.key !== key) { r = build(t); r.key = key; built.set(t.id, r); }
    if (r.tail) {
      r.tail.b = Math.max(r.tail.a, now);
      r.tail.quiet = r.tail.mode === "work" && now - Math.max(r.tail.a, r.quietAfter) > QUIET_MS;
    }
    return r;
  }
  const last = (r) => r.tail || r.segs[r.segs.length - 1] || null;
  const now = (t) => last(of(t));
  // The first stretch that ends after a time, by halves: a long record is asked many times a second.
  function firstAfter(segs, a) { let lo = 0, hi = segs.length; while (lo < hi) { const mid = (lo + hi) >> 1; if (segs[mid].b <= a) lo = mid + 1; else hi = mid; } return lo; }
  function firstIndexAt(list, t) { let lo = 0, hi = list.length; while (lo < hi) { const mid = (lo + hi) >> 1; if (list[mid].t < t) lo = mid + 1; else hi = mid; } return lo; }
  function eachSeg(r, a, b, fn) {
    for (let i = firstAfter(r.segs, a); i < r.segs.length && r.segs[i].a < b; i++) fn(r.segs[i]);
    if (r.tail && r.tail.b > a && r.tail.a < b) fn(r.tail);
  }
  function sum(t, a, b) {
    const r = of(t), out = { ms: {}, work: 0, you: 0, machine: 0, off: 0, tools: 0, fails: 0, prompts: 0 };
    eachSeg(r, a, b, (s) => { const d = Math.min(b, s.b) - Math.max(a, s.a); if (d > 0) { out.ms[s.k] = (out.ms[s.k] || 0) + d; out[KINDS[s.k].group] += d; } });
    for (const x of r.tools) if (x.t >= a && x.t <= b) { out.tools++; if (x.fail) out.fails++; }
    for (const m of r.marks) if (m.kind === "prompt" && m.t >= a && m.t <= b) out.prompts++;
    return out;
  }
  const hit = (r, time, slack = 0) => { let found = null; eachSeg(r, time - slack, time + slack + 1, (s) => { if (!found || (s.a <= time && s.b > time)) found = s; }); return found; };

  // ---- Words ----------------------------------------------------------------------------------
  function dur(ms) {
    const s = Math.max(0, Math.round(ms / 1000));
    if (s < 60) return `${s}s`;
    const m = Math.floor(s / 60);
    if (m < 60) return m < 10 && s % 60 ? `${m}m ${s % 60}s` : `${m}m`;
    const h = Math.floor(m / 60);
    return h < 48 ? `${h}h${m % 60 ? ` ${m % 60}m` : ""}` : `${Math.floor(h / 24)}d${h % 24 ? ` ${h % 24}h` : ""}`;
  }
  const CLOCK = { hour: "2-digit", minute: "2-digit", hourCycle: "h23" }, SECS = { ...CLOCK, second: "2-digit" }, DAY = { month: "short", day: "numeric", ...CLOCK };
  // A time of day, with seconds on a short scale and the date on a long one.
  const at = (ms, span = 3600000) => formatHostDate(ms, state, "toLocaleString", span > 86400000 ? DAY : span <= 300000 ? SECS : CLOCK);
  // What a stretch was about, the last of it first.
  const namesOf = (s, most = 3) => { const all = [...(s.names || [])].reverse(); return all.slice(0, most).map(([n, c]) => n + (c > 1 ? ` ×${c}` : "")).join(", ") + (all.length > most ? `, ${all.length - most} more` : ""); };
  const what = (s) => (s.open && s.mode === "work" ? (s.quiet ? "Working, nothing reported" : "Working, next report not in yet") : KINDS[s.k].name);
  const say = (s) => { const names = namesOf(s); return `${what(s)} · ${dur(s.b - s.a)}${names ? ` · ${names}` : ""}${s.fails ? ` · ${s.fails} failed` : ""}`; };

  // What a session is at, in a few words. `k` is its kind: for one at work, that of its last report.
  function nowOf(t) {
    const r = of(t), s = last(r);
    if (!s) return { k: "off", words: t.status === "done" ? "Done" : "No record", ms: 0 };
    if (!s.open || s.mode !== "work") return { k: s.k, words: t.status === "done" ? "Done" : KINDS[s.k].short, ms: s.b - s.a, seg: s };
    const p = r.segs[r.segs.length - 1], k = p && p.b === s.a && KINDS[p.k].group === "work" ? p.k : "think";
    return { k, words: s.quiet ? "Nothing reported" : p?.k === k ? KINDS[k].short : "Working", ms: s.b - s.a, seg: s, quiet: s.quiet, busy: true };
  }
  const nowStatus = (t) => { const n = nowOf(t); return { n, text: n.busy && n.ms > 1500 ? `${n.words} · ${dur(n.ms)} ago` : `${n.words}${n.ms ? ` · ${dur(n.ms)}` : ""}`, quiet: !!n.quiet || n.k === "ask" }; };
  // What happened to a task between two times, oldest first: its stretches, { t, task, seg }, and marks, { t, task, mark, text }.
  function steps(t, a = 0, b = Infinity) {
    const r = of(t), out = [];
    eachSeg(r, a, b, (seg) => out.push({ t: seg.a, task: t, seg }));
    for (const m of r.marks) if (m.t >= a && m.t <= b) out.push({ t: m.t, task: t, mark: m.kind, text: m.text });
    return out.sort((x, y) => x.t - y.t);
  }

  // ---- Drawing --------------------------------------------------------------------------------
  const swatch = (k) => el("i", { cls: "tk-swatch", data: { k } });
  function lightness(hex) { const m = /^#([0-9a-f]{6})/i.exec(hex); if (!m) return 0; const n = parseInt(m[1], 16); return (.299 * (n >> 16) + .587 * ((n >> 8) & 255) + .114 * (n & 255)) / 255; }
  // The colors as the page has them now. Also tells the style sheet whether the board is light.
  let inksKey = "", inksVal = null;
  const inkKey = (root) => `${typeof BoardTheme === "object" && BoardTheme.rev ? BoardTheme.rev() : 0}|${root.dataset.workspace || ""}|${root.dataset.tone || ""}|${root.style.getPropertyValue("--w-background")}|${typeof BoardTheme === "object" && BoardTheme.kind ? BoardTheme.kind() : ""}`;
  function inks(root) {
    const key = inkKey(root);
    if (inksVal && key === inksKey) return inksVal;
    const css = getComputedStyle(root), get = (n) => css.getPropertyValue(n).trim(), tone = lightness(get("--w-background")) > .55 ? "light" : "dark";
    if (root.dataset.tone !== tone) root.dataset.tone = tone;
    const out = { ink: get("--w-ink"), muted: get("--w-muted"), bg: get("--w-background"), accent: get("--w-accent"), bad: get("--a-bad") };
    for (const k of ORDER) out[k] = get(`--a-${k}`);
    inksKey = inkKey(root);
    return (inksVal = out);
  }
  const hatchRect = (g, color, x, y, w, h, dpr) => { g.fillStyle = hatch(g, color, dpr); g.save(); g.setTransform(1, 0, 0, 1, 0, 0); g.fillRect(x * dpr, y * dpr, w * dpr, h * dpr); g.restore(); };
  const TICKS = [15e3, 30e3, 6e4, 12e4, 3e5, 6e5, 9e5, 18e5, 36e5, 72e5, 108e5, 216e5, 432e5, 864e5, 1728e5, 6048e5];
  function axisTicks(r, w, room, minStep = 0) {
    const step = TICKS.find((s) => s >= minStep && s / r.span * w >= room) || 6048e5, off = new Date(r.b).getTimezoneOffset() * 60000, out = [];
    for (let x = Math.ceil((r.a - off) / step) * step + off; x < r.b; x += step) out.push(x);
    return out;
  }
  function watchSize(ui, nodes, fn) {
    const seen = new ResizeObserver(fn);
    for (const n of Array.isArray(nodes) ? nodes : [nodes]) seen.observe(n);
    ui.signal.addEventListener("abort", () => seen.disconnect());
  }
  const emptyMsg = "No open tasks. Choose “Done tasks too” to see finished work.";
  function fitCanvas(canvas, w = canvas.clientWidth, h = canvas.clientHeight) {
    const dpr = window.devicePixelRatio || 1;
    if (!w || !h) return null;
    const pw = Math.round(w * dpr), ph = Math.round(h * dpr);
    if (canvas.width !== pw || canvas.height !== ph) { canvas.width = pw; canvas.height = ph; }
    const g = canvas.getContext("2d"); g.setTransform(dpr, 0, 0, dpr, 0, 0); g.clearRect(0, 0, w, h);
    return { g, w, h, dpr };
  }
  const patterns = new Map();
  function hatch(g, color, dpr) {
    const key = `${color}|${dpr}`;
    if (!patterns.has(key)) {
      if (patterns.size > 40) patterns.clear();
      const c = document.createElement("canvas"), n = Math.round(6 * dpr), p = c.getContext("2d"); c.width = c.height = n;
      p.strokeStyle = color; p.lineWidth = 1.4 * dpr;
      for (const x of [-n, 0, n]) { p.beginPath(); p.moveTo(x - 1, n + 1); p.lineTo(x + n + 1, -1); p.stroke(); }
      patterns.set(key, c);
    }
    return g.createPattern(patterns.get(key), "repeat");
  }
  // One session across a canvas, from time `a` to `b`. `only`: a set of kinds to keep bright, the rest fade.
  // `marks: false` leaves the marks out; `helpers: false` the thin line of what its sub-agents do.
  function paint(canvas, r, { a, b, ink, only = null, marks = true, helpers = true, cursor = null, w = canvas.clientWidth, h = canvas.clientHeight } = {}) {
    const f = fitCanvas(canvas, w, h); if (!f) return;
    const { g, dpr } = f, x = (t) => (t - a) / (b - a) * w, top = marks && h >= 30 ? 11 : 1, foot = helpers && r.helpers.length && h >= 24 ? 5 : 0, base = h - foot - 1, tall = base - top;
    const bar = (k, x0, x1, s) => {
      const kind = KINDS[k], hgt = Math.max(2, Math.round(tall * kind.level)), y = base - hgt, wide = Math.max(1, x1 - x0 - (x1 - x0 > 4 ? 1 : 0));
      g.globalAlpha = only && !only.has(k) ? .13 : 1;
      if (k === "idle" || k === "back" || (s?.open && s.mode === "work")) {
        g.globalAlpha *= .22; g.fillStyle = ink[k]; g.fillRect(x0, y, wide, hgt); g.globalAlpha /= .22;
        hatchRect(g, s?.quiet ? ink.ask : ink[k], x0, y, wide, hgt, dpr);
      } else if (k === "off" || k === "queued") { g.globalAlpha *= k === "off" ? .4 : .75; g.fillStyle = ink[k]; g.fillRect(x0, base - (k === "off" ? 1 : 2), wide, k === "off" ? 1 : 2); }
      else {
        g.fillStyle = ink[k]; g.fillRect(x0, y, wide, hgt);
        // Tests are commands too: the same color, striped.
        if (k === "test" && wide > 3) hatchRect(g, ink.bg, x0, y, wide, hgt, dpr);
      }
    };
    // Stretches thinner than a dot share one, which goes to whichever took the most of it.
    let slot = -1, share = {};
    const flush = () => { if (slot < 0) return; const k = Object.keys(share).sort((m, n) => share[n] - share[m])[0]; bar(k, slot * 2, slot * 2 + 2); slot = -1; share = {}; };
    eachSeg(r, a, b, (s) => {
      const x0 = Math.max(0, x(s.a)), x1 = Math.min(w, x(s.b));
      if (x1 - x0 >= 2) { flush(); bar(s.k, x0, x1, s); return; }
      const at2 = Math.floor(x0 / 2); if (at2 !== slot) { flush(); slot = at2; }
      share[s.k] = (share[s.k] || 0) + (s.b - s.a);
    });
    flush(); g.globalAlpha = 1;
    if (foot) for (let i = firstAfter(r.helpers, a); i < r.helpers.length && r.helpers[i].a < b; i++) { const s = r.helpers[i]; g.fillStyle = ink[s.k]; g.globalAlpha = only && !only.has(s.k) ? .13 : 1; g.fillRect(Math.max(0, x(s.a)), h - 4, Math.max(1.5, x(s.b) - Math.max(0, x(s.a))), 3); }
    g.globalAlpha = 1;
    if (marks && h >= 30) {
      // Marks that would lie on one another give their place to the one that matters most.
      const seen = new Map();
      for (const m of r.marks) if (m.t >= a && m.t <= b && m.kind !== "note") { const c = Math.floor(x(m.t) / 10), was = seen.get(c); if (!was || MARKS[m.kind].rank >= MARKS[was.kind].rank) seen.set(c, m); }
      g.font = "700 11px system-ui, sans-serif"; g.textAlign = "center"; g.textBaseline = "middle";
      for (const m of seen.values()) { g.fillStyle = m.kind === "ask" ? ink.ask : m.kind === "handoff" ? ink.accent : ["fail", "error", "limit", "refused"].includes(m.kind) ? ink.bad : m.kind === "prompt" ? ink.muted : ink.ink; g.fillText(MARKS[m.kind].glyph, Math.min(w - 4, Math.max(4, x(m.t))), 6); }
    }
    if (cursor !== null && cursor >= a && cursor <= b) { g.fillStyle = ink.accent; g.fillRect(Math.round(x(cursor)) - 1, 0, 2, h); }
  }

  // ---- What a person arranges -----------------------------------------------------------------
  // Kept with this board, in lists of words, for wide and narrow apart: "name:240", or "-name:240" when it is hidden.
  const LISTS = ["cols", "colsN", "panes", "panesN"];
  function keep(ui, name, list) {
    ui.view[name] = list; ui.save();
    ui.remember(Object.fromEntries(LISTS.filter((k) => Array.isArray(ui.view[k])).map((k) => [k, ui.view[k]])));
  }
  const readPlaces = (list, defs = null) => {
    const kept = new Map(), out = [];
    for (const word of Array.isArray(list) ? list : []) { const m = /^(-?)([a-z0-9_.-]+):(\d+)$/i.exec(word); if (m && (!defs || defs.some((d) => d.id === m[2]))) kept.set(m[2], { id: m[2], w: Number(m[3]), hidden: m[1] === "-" }); }
    for (const p of kept.values()) out.push(p);
    // A column that is new since then goes where it stands in the list of all.
    if (defs) defs.forEach((d, i) => { if (!kept.has(d.id)) out.splice(kept.size ? Math.min(i, out.length) : out.length, 0, { id: d.id, w: 0, hidden: !!d.hidden }); });
    return out;
  };
  const writePlaces = (places) => places.map((p) => `${p.hidden ? "-" : ""}${p.id}:${Math.round(p.w || 0)}`);

  // A pull on a node, with the page's zoom taken out. `move(dx, dy, event)`; Escape puts it back through `cancel`.
  function pull(node, { start, move, end, cancel, slack = 0 }) {
    node.addEventListener("pointerdown", (e) => {
      if (e.button !== 0) return;
      const z = (typeof uiScale === "function" && uiScale()) || 1, x = e.clientX, y = e.clientY; let on = slack === 0;
      if (start(e) === false) return;
      if (on) e.preventDefault();
      const stop = () => { for (const [n, f] of [["pointermove", go], ["pointerup", up], ["pointercancel", off], ["keydown", key]]) window.removeEventListener(n, f, true); document.body.classList.remove("tk-pulling", "tk-pull-x", "tk-pull-y"); };
      const go = (ev) => { const dx = (ev.clientX - x) / z, dy = (ev.clientY - y) / z; if (!on && Math.hypot(dx, dy) < slack) return; if (!on) on = true; document.body.classList.add("tk-pulling"); ev.preventDefault(); move(dx, dy, ev); };
      const up = (ev) => { stop(); if (on) end?.(ev); }, off = () => { stop(); cancel?.(); }, key = (ev) => { if (ev.key === "Escape") { ev.preventDefault(); ev.stopPropagation(); off(); } };
      for (const [n, f] of [["pointermove", go], ["pointerup", up], ["pointercancel", off], ["keydown", key]]) window.addEventListener(n, f, true);
    });
  }
  function edge(label, tip, { axis = "x", size, set, done, reset }) {
    const bar = el("div", { cls: `tk-edge tk-edge-${axis}`, tabIndex: 0, title: tip, attr: { role: "separator", "aria-orientation": axis === "x" ? "vertical" : "horizontal", "aria-label": label } });
    let from = 0;
    pull(bar, { start: (e) => { e.stopPropagation(); from = size(); document.body.classList.add(axis === "x" ? "tk-pull-x" : "tk-pull-y"); }, move: (dx, dy) => set(from, axis === "x" ? dx : dy), end: () => done(), cancel: () => { set(from, 0); done(); } });
    bar.addEventListener("dblclick", (e) => { e.stopPropagation(); reset(); });
    bar.addEventListener("click", (e) => e.stopPropagation());
    bar.addEventListener("keydown", (e) => {
      const step = { ArrowLeft: -16, ArrowUp: -16, ArrowRight: 16, ArrowDown: 16 }[e.key];
      if (e.key === "Home") { e.preventDefault(); reset(); } else if (step && (axis === "x") === /Left|Right/.test(e.key)) { e.preventDefault(); e.stopPropagation(); set(size(), step); done(); }
    });
    return bar;
  }

  /* Columns of a table a person can size, move and hide. `defs`: { id, name, w, min?, max?, tip?, hidden?, narrow?: false, flex?, fixed?, head?: () => node }.
     One column is `flex`: it takes what the others leave. `narrow: false` starts hidden in a narrow board; `fixed` cannot be hidden.
       cols.head            the row of headings, to put above the rows once
       cols.menu            a button that shows and hides columns
       cols.ids()           the columns now shown, in order. Draw a row's cells in this order
       cols.cells({ id: node })   the cells in that order
       cols.sig()           changes when columns are moved, shown or hidden (not when sized): draw the rows again
     Every row and the head take `display: grid; grid-template-columns: var(--tk-cols)` (class tk-cols). The variable is set on `host`.
     `onsize` is told after each change of width, for canvases. */
  function columns(ui, { host, defs, onsize, onmove }) {
    const key = ui.narrow ? "colsN" : "cols", byId = new Map(defs.map((d) => [d.id, d]));
    const start = defs.map((d) => ({ ...d, hidden: d.hidden || (ui.narrow && d.narrow === false) }));
    const head = ui.box("tk-cols tk-head"), min = (d) => d.min || 48, max = (d) => d.max || 900;
    let places, from, drawn = "";
    const load = () => { if (places && from === ui.view[key]) return; from = ui.view[key]; places = readPlaces(from, start); for (const p of places) if (byId.get(p.id).fixed) p.hidden = false; };
    const wide = (p) => Math.min(max(byId.get(p.id)), Math.max(min(byId.get(p.id)), p.w || byId.get(p.id).w || 100));
    const shown = () => { load(); return places.filter((p) => !p.hidden); };
    const ids = () => shown().map((p) => p.id);
    const sig = () => ids().join(",");
    const measure = () => host.style.setProperty("--tk-cols", shown().map((p) => (byId.get(p.id).flex ? `minmax(${min(byId.get(p.id))}px, 1fr)` : `${wide(p)}px`)).join(" "));
    const save = () => { keep(ui, key, from = writePlaces(places)); };
    const changed = () => { save(); drawn = ""; sync(); onmove?.(); onsize?.(); };
    function move(id, to) { load(); const i = places.findIndex((p) => p.id === id), t = places.findIndex((p) => p.id === to.id); if (i < 0 || t < 0 || i === t) return; const [p] = places.splice(i, 1); let j = places.findIndex((q) => q.id === to.id); if (to.after) j++; places.splice(j, 0, p); changed(); }
    function nudge(id, by) { const list = shown(), i = list.findIndex((p) => p.id === id), to = list[i + by]; if (to) { move(id, { id: to.id, after: by > 0 }); head.querySelector(`[data-col="${id}"] .tk-grip`)?.focus(); } }
    function cell(p, i, list) {
      const d = byId.get(p.id), grip = el("button", { type: "button", cls: "tk-grip", data: { focusKey: `col:${d.id}` }, title: `${d.tip ? d.tip + ". " : ""}Drag to move this column. Alt with an arrow key moves it too`, text: d.name });
      const c = el("div", { cls: `tk-h tk-c-${d.id}`, data: { col: d.id } }, d.sort ? null : grip, d.head ? d.head(grip) : null);
      if (d.sort) { grip.onclick = () => { if (!grip._pulled) d.sort(d.id); }; c.prepend(grip); }
      grip.addEventListener("keydown", (e) => { const by = e.altKey ? { ArrowLeft: -1, ArrowRight: 1 }[e.key] : 0; if (by) { e.preventDefault(); nudge(d.id, by); } });
      // The heading follows the pointer's place among the others: the line shows where it will land.
      let to = null;
      const line = (n) => { for (const x of head.children) x.classList.remove("tk-before", "tk-after"); if (n) n.cell.classList.add(n.after ? "tk-after" : "tk-before"); };
      pull(grip, { slack: 5, start: () => { to = null; grip._pulled = false; }, move: (_x, _y, e) => {
        grip._pulled = true; c.classList.add("tk-moving"); to = null;
        for (const x of head.children) { const r = x.getBoundingClientRect(); if (e.clientX >= r.left && e.clientX < r.right && x.dataset.col !== d.id) to = { cell: x, id: x.dataset.col, after: e.clientX > r.left + r.width / 2 }; }
        line(to);
      }, end: () => { c.classList.remove("tk-moving"); line(null); if (to) move(d.id, to); setTimeout(() => { grip._pulled = false; }); }, cancel: () => { c.classList.remove("tk-moving"); line(null); } });
      // The edge after a column sizes it. Beside the flexible column it sizes the one on the other side.
      const next = list[i + 1], sized = d.flex ? next : p, sign = d.flex ? -1 : 1;
      if (next && sized) {
        const other = byId.get(sized.id);
        c.append(edge(`Width of ${other.name}`, "Drag to size this column. Double-click for its own width", {
          size: () => wide(sized), set: (was, by) => { sized.w = Math.min(max(other), Math.max(min(other), was + sign * by)); measure(); onsize?.(); }, done: save,
          reset: () => { sized.w = 0; measure(); save(); onsize?.(); },
        }));
      }
      return c;
    }
    function sync() { load(); measure(); const now = sig(); if (drawn === now) return; drawn = now; const list = shown(); head.replaceChildren(...list.map(cell)); }
    const menu = ui.btn("Columns", () => pickList(menu, "Columns", places.filter((p) => !byId.get(p.id).fixed).map((p) => [p.id, byId.get(p.id).name, !p.hidden]), (id, on) => { places.find((p) => p.id === id).hidden = !on; changed(); }, () => { places = null; keep(ui, key, []); from = undefined; drawn = ""; sync(); onmove?.(); onsize?.(); }), "tk-menu", ui.icon("layout"), "tk-columns");
    menu.title = "Show, hide or reset columns. Drag a heading to move it, its edge to size it";
    sync();
    return { head, menu, ids, sig, sync, cells: (nodes) => ids().map((id) => { const n = nodes[id] || el("span"); n.classList.add("tk-cell", `tk-c-${id}`); return n; }) };
  }
  function pickList(anchor, name, items, set, reset) {
    const d = dialogBox("ws-dialog tk-pick", name, [
      ...items.map(([id, label, on]) => el("label", { cls: "tk-check" }, el("input", { type: "checkbox", checked: on, onchange: (e) => set(id, e.target.checked) }), label)),
      el("div", { cls: "ws-edit-actions" }, Object.assign(el("button", { type: "button", cls: "ws-btn", text: "Reset order and widths" }), { onclick: () => { reset(); d.close(); } })),
    ], { onClose: () => { d.dlg.remove(); anchor.focus(); } });
    d.open();
  }

  /* Panes side by side that a person can size, move and fold. `panes`: { id, name, node, w, min?, max?, flex?, folded?, fixed? }.
     One is `flex`. Returns the node to put on the page. In a narrow board they lie under one another and are sized by height.
     `fixed` cannot be folded. dock.name(id, words) changes a heading; dock.top(id) is the heading's own row, to add buttons to. */
  function dock(ui, panes, { onsize, key = ui.narrow ? "panesN" : "panes" } = {}) {
    const root = el("div", { cls: `tk-dock${ui.narrow ? " tk-dock-y" : ""}` }), byId = new Map(panes.map((p) => [p.id, p])), axis = ui.narrow ? "y" : "x";
    const min = (d) => d.min || (ui.narrow ? 90 : 200);
    let places, from, drawn = "";
    const load = () => { if (places && from === ui.view[key]) return false; from = ui.view[key]; places = readPlaces(from, panes.map((p) => ({ ...p, hidden: p.folded }))); for (const p of places) if (byId.get(p.id).fixed) p.hidden = false; return true; };
    const size = (p) => Math.min(byId.get(p.id).max || 1400, Math.max(min(byId.get(p.id)), p.w || (ui.narrow && byId.get(p.id).h) || byId.get(p.id).w || 320));
    const measure = () => { for (const p of places) { const d = byId.get(p.id); d.shell.style.flex = p.hidden ? "0 0 auto" : d.flex ? `1 1 ${min(d)}px` : `0 1 ${size(p)}px`; d.shell.style[ui.narrow ? "minHeight" : "minWidth"] = p.hidden ? "0" : `${Math.min(min(d), 120)}px`; } };
    // An edge of its own (split) keeps its size in the same list.
    const save = () => keep(ui, key, from = [...writePlaces(places), ...(ui.view[key] || []).filter((word) => !byId.has(word.replace(/^-|:.*$/g, "")))]);
    const settle = () => { save(); drawn = ""; sync(); onsize?.(); };
    for (const d of panes) {
      const grip = el("button", { type: "button", cls: "tk-grip", data: { focusKey: `pane:${d.id}` }, title: "Drag onto another pane to change places. Alt with an arrow key moves it too", text: d.name });
      const fold = d.fixed ? null : el("button", { type: "button", cls: "tk-fold", data: { focusKey: `fold:${d.id}` }, onclick: () => { const p = places.find((x) => x.id === d.id); p.hidden = !p.hidden; settle(); } }, ui.icon("right"));
      d.grip = grip; d.foldBtn = fold; d.head = el("div", { cls: "tk-pane-top" }, fold, grip);
      d.shell = el("section", { cls: `tk-pane tk-pane-${d.id}`, ariaLabel: d.name, data: { pane: d.id } }, d.head, d.node);
      const move = (to, after) => { const i = places.findIndex((p) => p.id === d.id), [p] = places.splice(i, 1); let j = places.findIndex((q) => q.id === to); if (after) j++; places.splice(j, 0, p); settle(); };
      grip.addEventListener("keydown", (e) => { const by = e.altKey ? { ArrowLeft: -1, ArrowUp: -1, ArrowRight: 1, ArrowDown: 1 }[e.key] : 0, i = places.findIndex((p) => p.id === d.id), to = by && places[i + by]; if (to) { e.preventDefault(); move(to.id, by > 0); grip.focus(); } });
      let over = null;
      const show = (n) => { for (const x of panes) x.shell.classList.toggle("tk-over", x === n); };
      pull(grip, { slack: 5, start: () => { over = null; }, move: (_x, _y, e) => {
        d.shell.classList.add("tk-moving"); over = panes.find((x) => { const r = x.shell.getBoundingClientRect(); return x !== d && e.clientX >= r.left && e.clientX < r.right && e.clientY >= r.top && e.clientY < r.bottom; }) || null; show(over);
      }, end: () => { d.shell.classList.remove("tk-moving"); show(null); if (over) { const i = places.findIndex((p) => p.id === d.id), j = places.findIndex((p) => p.id === over.id); move(over.id, j > i); } }, cancel: () => { d.shell.classList.remove("tk-moving"); show(null); } });
    }
    function sync() {
      load();
      const now = places.map((p) => p.id + (p.hidden ? "-" : "")).join();
      if (now !== drawn) {
        drawn = now; const nodes = [];
        places.forEach((p, i) => {
          const d = byId.get(p.id); d.shell.classList.toggle("tk-folded", p.hidden); d.node.hidden = p.hidden;
          if (d.foldBtn) { d.foldBtn.setAttribute("aria-expanded", String(!p.hidden)); d.foldBtn.title = p.hidden ? `Unfold ${d.name}` : `Fold ${d.name}`; d.foldBtn.setAttribute("aria-label", d.foldBtn.title); }
          nodes.push(d.shell);
          const next = places[i + 1]; if (!next || p.hidden || next.hidden) return;
          const flexed = d.flex ? next : p, sign = d.flex ? -1 : 1, other = byId.get(flexed.id);
          nodes.push(edge(`Size of ${other.name}`, "Drag to size. Double-click for its own size", { axis,
            // From the size on the screen, which the window may have squeezed, not the one that was kept.
            size: () => other.shell[ui.narrow ? "offsetHeight" : "offsetWidth"], set: (was, by) => { flexed.w = Math.min(other.max || 1400, Math.max(min(other), was + sign * by)); measure(); onsize?.(); }, done: save, reset: () => { flexed.w = 0; measure(); save(); onsize?.(); } }));
        });
        // Only what is out of place is moved: a pane that stays keeps its scroll.
        ui.place(root, nodes);
      }
      measure();
    }
    sync();
    return { root, sync, name: (id, words) => setText(byId.get(id).grip, words), top: (id) => byId.get(id).head };
  }
  // One edge between two rows or columns of a layout of your own. `prop` is the variable it sets on `host`, in px.
  function split(ui, { host, id, name, prop, axis = "y", w, min = 80, max = 1400, sign = -1, node, onsize }) {
    const key = ui.narrow ? "panesN" : "panes", find = () => (ui.view[key] || []).find((x) => x.startsWith(id + ":"));
    const apply = (px) => { if (px) host.style.setProperty(prop, `${Math.round(px)}px`); else host.style.removeProperty(prop); };
    let px = 0;
    const save = () => keep(ui, key, [...(ui.view[key] || []).filter((x) => !x.startsWith(id + ":")), ...(px ? [`${id}:${Math.round(px)}`] : [])]);
    const sync = () => { const kept = Number(find()?.split(":")[1]) || 0; if (kept !== px) { px = kept; apply(px); } };
    const bar = edge(`Size of ${name}`, "Drag to size. Double-click for its own size", { axis, size: () => (node ? node[axis === "y" ? "offsetHeight" : "offsetWidth"] : px || w),
      set: (was, by) => { px = Math.min(max, Math.max(min, was + sign * by)); apply(px); onsize?.(); }, done: save, reset: () => { px = 0; apply(0); save(); onsize?.(); } });
    sync();
    return { bar, sync };
  }

  /* Keeps the newest in view. `go()` moves there. The theme calls pause() when a person scrolls away and
     resume() when they are back at the newest; `f.on` says which. `f.button` is the switch, and `f.jump` a pill for over the content,
     shown while it is off, that goes back to now. f.sync(words) sets the pill's words, such as "12 new". Kept with the board. */
  function follow(ui, { go, onchange }) {
    const button = ui.btn("", () => set(!f.on), "tk-follow", el("i", { cls: "tk-live" }), "tk-follow"), words = button.appendChild(el("span"));
    const jump = ui.btn("", () => set(true), "tk-jump", null, "tk-jump"), jumpWords = jump.appendChild(el("span", { text: "Back to now" }));
    asPart("ws.timeFollow", button);
    const sync = (say = "Back to now") => { button.setAttribute("aria-pressed", String(f.on)); setText(words, f.on ? "Following" : "Follow"); button.title = f.on ? "The newest stays in view. Click, or press F, to hold still" : "Keep the newest in view (F)"; jump.hidden = f.on; setText(jumpWords, say); };
    const set = (on) => { if (f.on !== on) { ui.view.follow = on; ui.save(); } sync(); if (on) go(); onchange?.(on); };
    const f = { get on() { return ui.view.follow !== false; }, button, jump, sync, set, pause: () => { if (f.on) set(false); }, resume: () => { if (!f.on) set(true); } };
    ui.timeFollow = f; sync();
    return f;
  }
  // A bar of where the time went, one part for each kind, and the same in words.
  const shares = (ms) => { const all = ORDER.filter((k) => ms[k] > 0); return el("div", { cls: "tk-shares", role: "img", ariaLabel: all.map((k) => `${KINDS[k].name} ${dur(ms[k])}`).join(", ") }, all.map((k) => el("i", { cls: "tk-fill", data: { k }, style: { flex: `${Math.round(ms[k] / 1000) + 1} 1 0` }, title: `${KINDS[k].name}: ${dur(ms[k])}` }))); };
  // The selected task: what it says, what can be done with it, and where its time went. Drawn again only when it changed.
  function inspect(ui, node, t, { fact = "" } = {}) {
    const sig = t ? `${t.id}|${t._sig}|${ui.question(t) ? 1 : 0}|${boardUi.sel || ""}|${fact}|${logs.get(t.id)?.rev || 0}` : "none";
    if (node._sig === sig) return;
    node._sig = sig;
    if (!t) { ui.paint(node, ui.text("tk-note", "Select a session", "p")); return; }
    const s = sum(t, 0, Date.now()), total = (word, ms) => (ms ? el("span", {}, `${word} `, el("b", { text: dur(ms) })) : null);
    ui.paint(node, el("div", { cls: "tk-inspect" }, fact ? ui.text("tk-fact", fact, "p") : null, ui.info(t),
      el("div", { cls: "tk-totals" }, shares(s.ms), el("p", {}, total("Working", s.work), total("Waiting for you", s.you), total("Waiting on other work", s.machine), s.prompts ? el("span", {}, "Prompts ", el("b", { text: s.prompts })) : null, s.tools ? el("span", {}, "Tool calls ", el("b", { text: s.tools })) : null, s.fails ? el("span", {}, "Failed ", el("b", { text: s.fails })) : null))));
  }
  // F in a timeline workspace: pass it as `key` of the workspace, or call it from yours.
  function key(ui, e) { if (e.key !== "f" || e.ctrlKey || e.metaKey || e.altKey || !ui.timeFollow) return false; e.preventDefault(); ui.timeFollow.set(!ui.timeFollow.on); return true; }

  /* What the colors and shapes mean, each with its share of the time shown. A click keeps that kind bright and fades the rest.
     legend.only is the set of kinds picked, or null. legend.sync({ kind: ms }) writes the shares. */
  function legend(ui, { onpick }) {
    const node = ui.box("tk-legend"), chips = new Map(), pick = () => { const k = (ui.view.only || []).filter((x) => KINDS[x]); return k.length ? new Set(k) : null; };
    asPart("ws.timeLegend", node);
    for (const k of ORDER) {
      const time = el("span", { cls: "tk-share" }), c = el("button", { type: "button", cls: "tk-chip", title: `${KINDS[k].name}. ${KINDS[k].tip}. Click to pick it out`, data: { focusKey: `legend:${k}`, k }, onclick: () => { const s = pick() || new Set(); s.has(k) ? s.delete(k) : s.add(k); ui.view.only = [...s]; ui.save(); sync(); onpick?.(); } }, swatch(k), el("span", { text: KINDS[k].short }), time);
      chips.set(k, { c, time }); node.append(c);
    }
    let was;
    function sync(ms) { if (ms) was = ms; const s = pick(); for (const [k, { c, time }] of chips) { c.setAttribute("aria-pressed", String(!!s?.has(k))); setText(time, was?.[k] ? dur(was[k]) : ""); c.classList.toggle("tk-none", !!was && !was[k] && !s?.has(k)); } }
    sync();
    return { node, sync, get only() { return pick(); } };
  }
  // Once a second while this workspace is on the page and in sight.
  function every(ui, fn, ms = 1000) {
    const timer = setInterval(() => { if (ui.signal.aborted) return clearInterval(timer); if (!document.hidden && ui.root.isConnected && !(typeof selectHold !== "undefined" && selectHold.holding())) fn(); }, ms);
    ui.signal.addEventListener("abort", () => clearInterval(timer));
  }
  const choice = (ui, label, name, items, value, onpick, tip) => el("select", { cls: "tk-choice", ariaLabel: label, title: tip || label, data: { focusKey: `tk-${name}` }, onchange: (e) => onpick(e.target.value) }, items.map(([v, words]) => el("option", { value: String(v), text: words, selected: String(v) === String(value) })));
  // Tasks this kind of view is about: the open ones, or the finished too, newest work first among those.
  const scoped = (ui) => (ui.view.scope === "all" || ui.filter === "done" ? ui.tasks : ui.tasks.filter((t) => t.status !== "done"));
  const scopeChoice = (ui) => choice(ui, "Which tasks", "scope", [["open", "Open tasks"], ["all", "Done tasks too"]], ui.view.scope || "open", (v) => ui.set({ scope: v }));

  return { KINDS, ORDER, MARKS, QUIET_MS, emptyMsg, take, takeHistory, want, loading, prune, clear, of, now, sum, hit, eachSeg, firstAfter, firstIndexAt, steps, nowOf, nowStatus, shares, inspect, kindOfTool, dur, at, say, what, namesOf, swatch, inks, hatch, hatchRect, axisTicks, watchSize, fitCanvas, paint, pull, edge, pickList, readPlaces, writePlaces, columns, dock, split, follow, key, legend, every, choice, scoped, scopeChoice, get rev() { return rev; } };
})();
