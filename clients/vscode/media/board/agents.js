// Entomatica board page: the agents each task's session started, at every depth, for every provider.
//
// - A card on the board shows its agents as a tree under it: those at work, and all of them on a click.
// - An open card shows one tree of its subtasks and agents, and theirs.
// - An agent opens as a card of its own, with all it was told, thought, said, ran and got back,
//   written on as it works.
//
// The command reads all of this from the records the providers' own programs keep (src/agents.rs).
// Nothing here can reach an agent: there is no button that types into one or stops one.
//
// What is drawn here is painted into places the cards leave for it (data-agents, data-agents-tree),
// so an agent's step changes a line and never draws a card again.
(function (root) {
  "use strict";

  const WORK = new Set(["running"]);
  const STATE = {
    running: { word: "Running", icon: "spin", cls: "s-running" },
    quiet: { word: "Quiet", icon: "clock", cls: "s-queued", tip: "It has written nothing for 15 minutes. It may be waiting, or have ended without a word." },
    completed: { word: "Done", icon: "done", cls: "s-done" },
    failed: { word: "Failed", icon: "alert", cls: "s-needs" },
    interrupted: { word: "Stopped", icon: "stop", cls: "s-queued", tip: "It was interrupted, or its session ended first." },
  };
  // Roles that say nothing of an agent, left out of its row and shown on its card.
  const PLAIN = new Set(["general-purpose", "agent", "self", "subagent", "workflow-subagent"]);
  const stateOf = (a) => STATE[a.state] || STATE.interrupted;
  // A tree this long or shorter is shown whole. In a longer one, branches with nothing at work are folded.
  const SHORT = 40;
  // The most rows a card on the board shows of the agents at work before it is asked for all.
  const STRIP = 6;

  // ---- The tree (no page needed) ---------------------------------------------------------------

  const byStart = (a, b) => (a.started || Infinity) - (b.started || Infinity) || (a.id < b.id ? -1 : 1);

  // One node for each agent under `taskId`, and, with `tasks`, for each subtask with its own agents.
  function forest(agentsOf, taskId, tasks = null, seen = new Set()) {
    if (seen.has(taskId)) return [];
    seen.add(taskId);
    const list = [...(agentsOf.get(taskId)?.values() || [])].sort(byStart), kids = new Map(), ids = new Set(list.map((a) => a.id));
    for (const a of list) {
      const parent = a.parent && ids.has(a.parent) && a.parent !== a.id ? a.parent : "";
      if (!kids.has(parent)) kids.set(parent, []);
      kids.get(parent).push(a);
    }
    const node = (a) => { const own = (kids.get(a.id) || []).map(node); return { key: `${taskId}:${a.id}`, task: taskId, agent: a, kids: own, work: (!a.group && WORK.has(a.state)) || own.some((k) => k.work) }; };
    const out = (kids.get("") || []).map(node);
    for (const t of tasks || []) {
      if (t.parentId !== taskId || seen.has(t.id)) continue;
      const own = forest(agentsOf, t.id, tasks, seen);
      out.push({ key: `#${t.id}`, task: t.id, sub: t, kids: own, work: t.status === "running" || own.some((k) => k.work) });
    }
    return out;
  }
  const size = (nodes) => nodes.reduce((n, k) => n + 1 + size(k.kids), 0);

  // The rows to draw: each node with its depth and the lines beside it. `open(node)` says whether
  // what is under it shows, and `pick(node)` whether it shows at all.
  function flatten(nodes, { open = () => true, pick = () => true } = {}, lines = [], out = []) {
    const shown = nodes.filter(pick);
    shown.forEach((n, i) => {
      const last = i === shown.length - 1, isOpen = n.kids.length > 0 && open(n);
      out.push({ node: n, lines, last, open: isOpen });
      if (isOpen) flatten(n.kids, { open, pick }, [...lines, !last], out);
    });
    return out;
  }
  function tally(agents) {
    const n = { all: 0, running: 0, quiet: 0, failed: 0, done: 0 };
    for (const a of agents) {
      if (a.group) continue;
      n.all += 1;
      if (a.state === "running") n.running += 1; else if (a.state === "quiet") n.quiet += 1; else if (a.state === "failed") n.failed += 1; else n.done += 1;
    }
    return n;
  }
  function tallyWords(n) {
    const word = n.all === 1 ? "agent" : "agents";
    const head = n.running ? (n.running === n.all ? `${n.all} ${word} running` : `${n.running} of ${n.all} ${word} running`) : `${n.all} ${word}`;
    return [head, n.quiet ? `${n.quiet} quiet` : "", n.failed ? `${n.failed} failed` : ""].filter(Boolean).join(" · ");
  }
  function duration(s) {
    s = Math.max(0, Math.floor(s));
    return s < 60 ? `${s} s` : s < 3600 ? `${Math.floor(s / 60)} min` : `${Math.floor(s / 3600)} h ${Math.floor((s % 3600) / 60)} min`;
  }
  const tookOf = (a, now = Date.now() / 1000) => (!a.started ? "" : duration((a.state === "running" ? now : a.ended || a.updated || now) - a.started));

  // The parts of a log in order, each result put with the call it answers, wherever it was written.
  function pair(entries) {
    const calls = new Map(), out = [];
    for (const e of entries) {
      if (e.kind === "tool") { const one = { key: `${e.o}:${e.i}`, tool: e, results: [], ran: [] }; if (e.call) calls.set(e.call, one); out.push(one); continue; }
      const last = out[out.length - 1];
      if (e.kind === "result") {
        const own = e.call ? calls.get(e.call) : last?.tool && !last.results.length ? last : null;
        if (own) { own.results.push(e); continue; }
      }
      // A command a script of the agent's own ran, under the call that ran the script.
      if (e.kind === "ran" && last?.tool) { last.ran.push(e); continue; }
      out.push({ key: `${e.o}:${e.i}`, one: e });
    }
    return out;
  }
  const merge = (kept, more) => { for (const e of more) if (e && Number.isFinite(e.o)) kept.set(`${e.o}:${e.i}`, e); return kept; };
  const inOrder = (kept) => [...kept.values()].sort((a, b) => a.o - b.o || a.i - b.i);

  const pure = { forest, flatten, tally, tallyWords, tookOf, duration, pair, merge, inOrder, size };
  if (typeof module === "object" && module.exports) { module.exports = pure; return; }

  // ---- What the command said -------------------------------------------------------------------

  const agentsOf = new Map(); // task id -> its agents, by id
  const folds = new Map();    // "task:agent" or "#task" -> whether its branch was opened or folded by hand
  const strips = new Set();   // the cards on the board whose whole tree was asked for
  const openCalls = new Set(); // the parts of a log unfolded by hand
  let view = null;            // the agent whose card is open: { id, agent }
  let asked = "";             // the agent whose record the command was last asked for
  let log = null;             // that record, as far as it was sent
  let queued = false;

  const has = (id) => !!agentsOf.get(String(id))?.size;
  function later() {
    if (queued) return;
    queued = true;
    requestAnimationFrame(() => { queued = false; paint(); });
  }
  function receive(m) {
    if (m.type === "agentsClear") { agentsOf.clear(); later(); return; }
    const id = String(m.id);
    if (m.type === "agents") {
      const had = has(id), kept = m.reset ? new Map() : agentsOf.get(id) || new Map();
      for (const a of Array.isArray(m.agents) ? m.agents : []) if (a && typeof a.id === "string") kept.set(a.id, a);
      for (const gone of Array.isArray(m.gone) ? m.gone : []) kept.delete(gone);
      if (kept.size) agentsOf.set(id, kept); else agentsOf.delete(id);
      // An open card gets its section of agents with its first one, and lets it go with the last.
      if (had !== has(id)) queueRender();
      later();
      return;
    }
    if (!log || log.key !== `${id}:${m.agent}`) return;
    const fresh = Array.isArray(m.entries) ? m.entries.filter(Boolean) : [];
    if (m.how === "start") {
      // Asked again, as another window does, it sends its last page again: what was read stays,
      // unless the record was written anew or has moved on past it.
      const newest = Math.max(-1, ...[...log.entries.values()].map((e) => e.o));
      if (!(newest >= m.from) || (fresh.length && newest > fresh[fresh.length - 1].o)) { log.entries = new Map(); log.from = m.from; log.whole = m.whole === true; }
      log.ready = true;
      log.path = typeof m.path === "string" ? m.path : "";
    }
    if (m.how === "before") { log.waiting = false; if (m.before === log.from) { log.from = m.from; log.whole = m.whole === true; } }
    log.error = typeof m.error === "string" ? m.error : "";
    merge(log.entries, fresh);
    log.rev += 1;
    later();
  }
  function reset() {
    agentsOf.clear(); folds.clear(); strips.clear(); openCalls.clear();
    view = null; log = null; asked = "";
  }

  // ---- Rows ------------------------------------------------------------------------------------

  const stateIcon = (s) => el("span", { className: `sti ${s.cls}`, title: s.tip ? `${s.word}. ${s.tip}` : s.word }, icon(s.icon));
  const lineMarks = (row) => (row.lines.length || !row.root ? el("span", { className: "ag-g", attr: { "aria-hidden": "true" } },
    ...row.lines.map((on) => el("i", { className: on ? "v" : "" })), el("i", { className: row.last ? "b last" : "b" })) : null);
  const tookEl = (a) => el("span", { className: "ag-took", textContent: tookOf(a), title: a.started ? `Started ${stamp(a.started * 1000)}${a.ended ? `, ended ${stamp(a.ended * 1000)}` : ""}` : "",
    data: a.state === "running" && a.started ? { agSince: String(a.started) } : {} });
  const plural = (n, one) => `${n} ${one}${n === 1 ? "" : "s"}`;
  const modelOf = (a) => [modelName({ provider: a.provider, model: a.model || "" }), a.effort ? effortName(a.provider, a.effort) : ""].filter(Boolean).join(" · ");

  function rowEl(row, full) {
    const n = row.node, a = n.agent, t = n.sub;
    const fold = n.kids.length ? el("button", { type: "button", className: "ag-fold", title: row.open ? "Fold what is under it" : `Show the ${size(n.kids)} under it`,
      ariaLabel: `${row.open ? "Fold" : "Unfold"} ${t ? t.title : a.title}`, attr: { "aria-expanded": String(row.open) }, data: { focusKey: `agf:${n.key}` },
      onclick: (e) => { e.stopPropagation(); folds.set(n.key, !row.open); paint(); } }, icon(row.open ? "down" : "right")) : el("span", { className: "ag-fold" });
    if (t) {
      const { word, cls } = STATUS_INFO[columnOf(t)];
      return el("li", { className: `ag-row ${cls}`, data: { provider: providerKey(t) } }, lineMarks(row), fold,
        el("button", { type: "button", className: "ag-open", title: `Open subtask #${t.id}: ${t.title} (${word})`, data: { focusKey: `ag:${n.key}` }, onclick: (e) => { e.stopPropagation(); openCard(t.id); } },
          statusIcon(columnOf(t)), el("span", { className: "ag-main" }, el("span", { className: "ag-t" }, el("b", { textContent: `#${t.id}` }), ` ${t.title}`), full && t.doing ? el("span", { className: "ag-doing", textContent: t.doing.text }) : null),
          full ? el("span", { className: "ag-facts", textContent: [providerLabel(t), agentModel(t)].filter(Boolean).join(" · ") }) : null, el("span", { className: "ag-took", textContent: word })),
        full ? cardStopButton(t) : null);
    }
    const s = stateOf(a), work = a.state === "running", facts = [PLAIN.has(a.role) ? "" : a.role, full ? modelOf(a) : "", full && a.steps != null && !a.group ? plural(a.steps, "step") : "", row.open || !n.kids.length ? "" : `${size(n.kids)} under it`].filter(Boolean).join(" · ");
    return el("li", { className: `ag-row ${s.cls}${a.group ? " ag-group" : ""}`, data: { provider: a.provider } }, lineMarks(row), fold,
      el("button", { type: "button", className: "ag-open", title: [a.title, s.word, a.role, modelOf(a), a.doing].filter(Boolean).join("\n"), data: { focusKey: `ag:${n.key}` },
        onclick: (e) => { e.stopPropagation(); show(n.task, a.id); } },
        stateIcon(s), el("span", { className: "ag-main" }, el("span", { className: "ag-t", textContent: a.title }), work && a.doing ? el("span", { className: "ag-doing", textContent: a.doing }) : null),
        facts ? el("span", { className: "ag-facts", textContent: facts }) : null, a.state === "running" ? null : el("span", { className: "ag-word", textContent: s.word }), a.group && !a.started ? null : tookEl(a)));
  }
  const rowSig = (row, full) => {
    const { node: n } = row, a = n.agent;
    return `${full ? 1 : 0}${row.open ? 1 : 0}${row.last ? 1 : 0}${row.root ? 1 : 0}${row.lines.map((v) => (v ? 1 : 0)).join("")}|${size(n.kids)}|${modelsRev}|${a ? JSON.stringify([a.title, a.role, a.state, a.doing, a.steps, a.model, a.effort, a.ended]) : `${taskSig(n.sub)}|${state.command}`}`;
  };
  function drawRows(list, rows, full) {
    reconcileKeyed(list, rows, (r) => r.node.key, (r) => rowSig(r, full), (r) => rowEl(r, full));
  }
  // A branch shows what is under it when it was opened by hand, when something under it is at work,
  // and in a short tree.
  const opener = (total) => (n) => folds.get(n.key) ?? (total <= SHORT || n.kids.some((k) => k.work));

  // ---- Under a card on the board ----------------------------------------------------------------

  // The place for it, painted below. Empty, and not seen, for a task with no agents.
  const strip = (t) => el("div", { className: "ag-strip", hidden: true, data: { agents: t.id } });
  function paintStrip(node) {
    const id = node.dataset.agents, own = agentsOf.get(id);
    node.hidden = !own?.size;
    if (node.hidden) { node.replaceChildren(); node._ag = null; return; }
    if (!node._ag || !node.contains(node._ag.head)) {
      const head = el("button", { type: "button", className: "ag-head", data: { focusKey: `ags:${id}` }, onclick: (e) => { e.stopPropagation(); strips[strips.has(id) ? "delete" : "add"](id); paint(); } });
      const list = el("ul", { className: "ag-rows", ariaLabel: "Agents" });
      node.replaceChildren(head, list); node._ag = { head, list, text: "" };
    }
    const { head, list } = node._ag, whole = strips.has(id), nodes = forest(agentsOf, id), n = tally(own.values()), total = size(nodes);
    let rows = whole ? flatten(nodes, { open: opener(total) }) : flatten(nodes, { pick: (k) => k.work });
    const left = whole ? 0 : rows.filter((r) => !r.node.kids.length).length - rows.slice(0, STRIP).filter((r) => !r.node.kids.length).length;
    if (!whole) rows = rows.slice(0, STRIP);
    const text = `${tallyWords(n)}${left > 0 ? ` · ${left} more at work` : ""}|${whole}`;
    if (node._ag.text !== text) {
      node._ag.text = text;
      head.replaceChildren(icon(whole ? "down" : "right"), icon("branch"), el("span", { textContent: text.slice(0, text.lastIndexOf("|")) }));
      head.title = whole ? "Show only the agents at work" : "Show every agent this session started";
      setAttr(head, "aria-expanded", String(whole));
    }
    drawRows(list, rows, false);
  }

  // ---- In an open card ---------------------------------------------------------------------------

  // One tree of a card's subtasks and agents, and all under them. Null when it has none.
  function section(t) {
    if (!has(t.id) && !(state.tasks || []).some((k) => k.parentId === t.id)) return null;
    return el("ul", { className: "ag-rows ag-tree", ariaLabel: "Agents and subtasks", data: { agentsTree: t.id } });
  }
  function find(nodes, key) {
    for (const n of nodes) { const hit = n.key === key ? n : find(n.kids, key); if (hit) return hit; }
    return null;
  }
  function paintTree(list) {
    const id = list.dataset.agentsTree, under = list.dataset.under;
    let nodes = forest(agentsOf, id, under ? null : state.tasks || []);
    if (under) nodes = find(nodes, `${id}:${under}`)?.kids || [];
    drawRows(list, flatten(nodes, { open: opener(size(nodes)) }).map((r) => ({ ...r, root: false })), true);
    const sec = list.closest(".ag-kids");
    if (sec) sec.hidden = !nodes.length;
  }

  // ---- An agent's own card ------------------------------------------------------------------------

  const viewed = () => (view && boardUi.sel === view.id ? view : null);
  function show(id, agent) {
    if (boardUi.sel !== id || viewed()) openCard(id);
    view = { id, agent };
    log = { key: `${id}:${agent}`, entries: new Map(), from: 0, whole: false, ready: false, waiting: false, error: "", path: "", rev: 0 };
    openCalls.clear();
    render();
    const node = firstShown(".ag-card");
    if (node) { node.tabIndex = -1; node.focus({ preventScroll: true }); node.scrollIntoView({ block: "nearest" }); }
    announce(`Opened agent ${agentsOf.get(id)?.get(agent)?.title || agent}`);
  }
  // Back to the task's own card.
  function leave() { if (!view) return; view = null; log = null; }
  // While an agent's card is open the card is drawn once, and painted from then on.
  const sig = (id) => { const v = viewed(); return v && v.id === id ? `agent:${v.id}:${v.agent}` : ""; };

  function crumbs(id, agent) {
    const own = agentsOf.get(id), t = renderTasksById.get(id), chain = [], seen = new Set([agent]);
    for (let a = own?.get(own.get(agent)?.parent); a && !seen.has(a.id); a = own.get(a.parent)) { seen.add(a.id); chain.unshift(a); }
    const step = (label, title, go, key) => el("button", { type: "button", className: "ag-crumb", textContent: label, title, data: { focusKey: `agc:${key}` }, onclick: go });
    return [step(`#${id} ${t?.title || ""}`.trim(), "Back to the task’s card", () => { leave(); render(); }, id),
      ...chain.map((a) => step(a.title, `Open ${a.title}`, () => show(id, a.id), a.id))].flatMap((b, i) => (i ? [icon("right"), b] : [icon("branch"), b]));
  }
  function card(t) {
    const v = viewed();
    if (!v || v.id !== t.id) return null;
    const box = el("div", { className: "ag-log", tabIndex: 0, ariaLabel: "What it is doing", attr: { role: "log", "aria-live": "off" } });
    const node = el("div", { className: "card d ag-card", data: { task: t.id, agent: v.agent, provider: providerKey(t) } },
      el("header", { className: "d-head" }),
      el("section", { className: "d-sec ag-kids", hidden: true }, el("h3", { textContent: "Its own agents" }), el("ul", { className: "ag-rows ag-tree", ariaLabel: "Its own agents", data: { agentsTree: t.id, under: v.agent } })),
      el("section", { className: "d-sec ag-work" }, el("h3", {}, el("span", { textContent: "Everything it did" }), el("span", { className: "sp" }),
        button("Unfold all", (e) => unfold(e.currentTarget), "Show every tool’s input and output in full", "b-ghost"),
        button("Newest", () => { box._stick = true; box.scrollTop = box.scrollHeight; }, "Go to the newest line and stay there", "b-ghost", "sort")), box));
    box._stick = true;
    box.addEventListener("scroll", () => { box._stick = box.scrollHeight - box.scrollTop - box.clientHeight < 40; }, { passive: true });
    // Its agent's task is still the open card, whose detail and screen are not asked for meanwhile.
    return node;
  }
  function unfold(b) {
    const all = document.querySelectorAll(".ag-log details"), open = [...all].some((d) => !d.open);
    for (const d of all) d.open = open;
    b.textContent = open ? "Fold all" : "Unfold all";
  }

  function paintCard(node) {
    const { task: id, agent } = node.dataset, a = agentsOf.get(id)?.get(agent), head = node.querySelector(".d-head");
    const s = a ? stateOf(a) : STATE.interrupted, key = JSON.stringify([a, renderTasksById.get(id)?.title, modelsRev]);
    if (head._key !== key) {
      head._key = key;
      node.dataset.status = !a ? "done" : a.state === "running" ? "running" : a.state === "failed" ? "needs-input" : "done";
      if (a) node.dataset.provider = a.provider;
      keepFocus(() => head.replaceChildren(
        el("div", { className: "ag-crumbs", attr: { role: "navigation" }, ariaLabel: "Who started it" }, ...crumbs(id, agent)),
        el("h2", { className: "d-title", textContent: a?.title || "This agent is no longer there" }),
        ...(a ? [el("div", { className: "d-meta" }, el("span", { className: `pill ${s.cls}`, title: s.tip || s.word }, icon(s.icon), s.word),
          a.group ? null : agentTag({ provider: a.provider, model: a.model || "", effort: a.effort || "" }, "short"),
          el("div", { className: "chips" }, ...[a.role, a.steps != null && !a.group ? plural(a.steps, "step") : ""].filter(Boolean).map((c) => chipEl(c))), tookEl(a)),
          a.state === "running" && a.doing ? el("p", { className: "ln live" }, el("span", { textContent: a.doing })) : null] : [])));
    }
    node.querySelector(".ag-work").hidden = !!a && !a.record;
    paintLog(node.querySelector(".ag-log"), id, agent);
  }

  const more = (e) => (e.size ? el("button", { type: "button", className: "link", textContent: `Show all ${e.size.toLocaleString()} characters`, title: "Read all of it",
    onclick: () => send("agentEntry", { id: Number(log.key.split(":")[0]), agent: log.key.slice(log.key.indexOf(":") + 1), o: e.o, i: e.i }) }) : null);
  const said = (e, cls = "") => el("div", { className: `ag-text${e.error ? " err" : ""}${cls}` }, el("span", { textContent: e.text }), e.size ? "… " : null, more(e));
  const timeEl = (e) => (e.at ? el("time", { textContent: clock(e.at * 1000), title: stamp(e.at * 1000) }) : null);
  const firstLine = (text) => (text || "").split("\n").find((l) => l.trim())?.trim().slice(0, 240) || "";
  function fold(key, cls, head, ...body) {
    const d = el("details", { className: `ag-e ${cls}` }, el("summary", {}, ...head), ...body);
    d.open = openCalls.has(key);
    d.ontoggle = () => openCalls[d.open ? "add" : "delete"](key);
    return d;
  }
  const LABEL = { prompt: "Told", text: "Said", thinking: "Thought", note: "", result: "Got back", ran: "Ran" };
  function partEl(p) {
    if (p.tool) {
      const e = p.tool, bad = p.results.some((r) => r.error), first = firstLine(e.text).replace(/^(command|CommandLine|file_path|TargetFile|pattern|query|url|description): /, "");
      return fold(p.key, `ag-tool${bad ? " err" : ""}`, [icon(bad ? "alert" : "term"), el("b", { textContent: e.name || "tool" }), el("span", { className: "ag-arg", textContent: first }), p.results.length ? null : el("span", { className: "ag-wait", textContent: "no answer yet" }), timeEl(e)],
        said(e, " ag-in"), ...p.ran.map((r) => said(r, " ag-in")), ...p.results.map((r) => said(r, " ag-out")));
    }
    const e = p.one;
    if (e.kind === "thinking") return fold(p.key, "ag-think", [icon("sparkle"), el("span", { className: "ag-arg", textContent: firstLine(e.text) }), timeEl(e)], said(e));
    const name = e.kind === "prompt" && e.name ? `Told by ${e.name}` : LABEL[e.kind] ?? "";
    return el("div", { className: `ag-e ag-${e.kind}${e.error ? " err" : ""}` }, name || e.at ? el("div", { className: "ag-who" }, el("b", { textContent: name }), timeEl(e)) : null, said(e));
  }
  const partSig = (p) => (p.tool ? `${p.tool.size || 0}:${p.tool.text.length}|${p.ran.length}|${p.results.map((r) => `${r.size || 0}:${r.text.length}`).join()}` : `${p.one.size || 0}:${p.one.text.length}`);
  function paintLog(box, id, agent) {
    if (!log || log.key !== `${id}:${agent}`) return;
    if (!box._list) {
      box._top = el("div", { className: "ag-top" }); box._list = el("div", { className: "ag-list" });
      box.replaceChildren(box._top, box._list);
    }
    const key = `${log.rev}:${log.waiting}:${log.ready}`;
    if (box._key === key) return;
    box._key = key;
    const height = box.scrollHeight, top = box.scrollTop, first = box._first;
    // An empty thought is a provider's note that it thought, with none of the words.
    const parts = pair(inOrder(log.entries).filter((e) => e.text || e.kind === "tool" || e.kind === "result"));
    const note = log.error || (!log.ready ? "Reading its record…" : !parts.length ? "It has written nothing yet." : "");
    box._top.replaceChildren(...[note ? el("p", { className: log.error ? "ln err" : "muted", textContent: note }) : null,
      log.ready && !log.whole && parts.length ? button(log.waiting ? "Reading…" : "Show earlier", () => earlier(id, agent), "Read further back in its record", "b-sec", "up") : null].filter(Boolean));
    reconcileKeyed(box._list, parts, (p) => p.key, partSig, partEl);
    box._first = parts[0]?.key;
    if (box._stick) box.scrollTop = box.scrollHeight;
    // What came in above pushes nothing the person is reading.
    else if (first && box._first !== first) box.scrollTop = top + box.scrollHeight - height;
  }
  function earlier(id, agent) {
    if (!log || log.waiting || log.whole) return;
    log.waiting = true;
    send("agentBefore", { id: Number(id), agent, o: log.from });
    later();
  }

  // ---- Painting -------------------------------------------------------------------------------------

  function paint() {
    if (state.mode !== "board") return;
    // Another card was opened, or this one closed.
    if (view && !viewed()) leave();
    const want = view ? `${view.id}:${view.agent}` : "";
    if (want !== asked) { asked = want; send("agentOpen", view ? { id: Number(view.id), agent: view.agent } : {}); }
    for (const node of boardRoot.querySelectorAll("[data-agents]")) paintStrip(node);
    for (const node of boardRoot.querySelectorAll("[data-agents-tree]")) paintTree(node);
    for (const node of boardRoot.querySelectorAll(".ag-card")) paintCard(node);
  }
  setInterval(() => {
    if (state.mode !== "board" || document.hidden) return;
    const now = Date.now() / 1000;
    for (const node of boardRoot.querySelectorAll("[data-ag-since]")) setText(node, duration(now - Number(node.dataset.agSince)));
  }, 1000);

  root.BoardAgents = { ...pure, receive, reset, paint, strip, section, card, sig, leave, show, has };
})(typeof globalThis !== "undefined" ? globalThis : this);
