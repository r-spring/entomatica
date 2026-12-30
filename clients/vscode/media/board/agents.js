// Entomatica board page: a task's subtasks, whatever started them: other tasks, agents of its own
// provider, and provider programs run as a command. One tree on every card and in the open card, and
// read-only log cards. Painted into [data-agents] / [data-agents-tree] slots. Also the processes an open
// card's session started ([data-procs]), drawn only while that section is open.
(function (root) {
  "use strict";
  const STATE = {
    running: { word: "Running", icon: "spin", cls: "s-running" },
    quiet: { word: "Quiet", icon: "clock", cls: "s-queued", tip: "It has written nothing for 15 minutes. It may be waiting, or have ended without a word." },
    completed: { word: "Done", icon: "done", cls: "s-done" }, failed: { word: "Failed", icon: "alert", cls: "s-needs" },
    interrupted: { word: "Stopped", icon: "stop", cls: "s-queued", tip: "It was interrupted, or its session ended first." },
  };
  const SWARM_PHASE = {
    working: { word: "Working", icon: "spin", cls: "s-running", rank: 1, tip: "Actively working on its assigned slice." },
    error: { word: "Error", icon: "alert", cls: "s-needs", rank: 0, tip: "Reported an error in its latest step." },
    quota: { word: "Quota", icon: "alert", cls: "s-needs", rank: 0, tip: "Blocked or stopped at a quota or rate limit." },
    stuck: { word: "Stuck", icon: "clock", cls: "s-needs", rank: 0, tip: "No transcript progress for over 10 minutes while marked working." },
    waiting: { word: "Waiting", icon: "clock", cls: "s-queued", rank: 2, tip: "Idle on the board, waiting for a mention or next message." },
    stopped: { word: "Stopped", icon: "stop", cls: "s-queued", rank: 3, tip: "Stopped before finishing." },
    done: { word: "Done", icon: "done", cls: "s-done", rank: 3, tip: "Posted [done] for its assignment." },
    killed: { word: "Killed", icon: "x", cls: "s-done", rank: 4, tip: "Terminated by the coordinator." },
  };
  const SWARM_STATE = {
    active: { word: "Active", icon: "spin", cls: "s-running" },
    needs_user: { word: "Needs you", icon: "alert", cls: "s-needs" },
    waiting: { word: "Waiting", icon: "clock", cls: "s-queued" },
    done: { word: "Done", icon: "done", cls: "s-done" },
  };
  const PLAIN = new Set(["general-purpose", "agent", "self", "subagent", "workflow-subagent"]);
  const SWARM_AUX_ROLES = new Set(["monitor", "narrator"]);
  const SWARM_ATTN_PHASES = new Set(["error", "quota", "stuck"]);
  const SWARM_TAG_CLS = new Set(["done", "stall", "brief"]);
  const LABEL = { prompt: "Told", text: "Said", thinking: "Thought", note: "", result: "Got back", ran: "Ran" };
  const SHORT = 40, STRIP = 6;
  const isSwarmAuxRole = (role) => SWARM_AUX_ROLES.has(String(role || "").toLowerCase());
  const isSwarmAttn = (phase) => SWARM_ATTN_PHASES.has(String(phase || "").toLowerCase());
  const isSwarmAgent = (a) => Boolean(a && (a.swarm_phase || a.swarm_role));
  const swarmPhaseOf = (phase) => SWARM_PHASE[String(phase || "").toLowerCase()] || SWARM_PHASE.waiting;
  const swarmStateOf = (st) => SWARM_STATE[String(st || "").toLowerCase()] || SWARM_STATE.waiting;
  const stateOf = (a) => (a?.swarm_phase && SWARM_PHASE[a.swarm_phase]) ? SWARM_PHASE[a.swarm_phase] : (STATE[a.state] || STATE.interrupted);
  const clipLine = (s, max = 140) => {
    const clean = String(s || "").replace(/\s+/g, " ").trim();
    return clean.length > max ? clean.slice(0, max - 1).trimEnd() + "…" : clean;
  };
  const memberRoleLabel = (m) => {
    const r = String(m?.role || m?.swarm_role || "").toLowerCase();
    return isSwarmAuxRole(r) ? r : "";
  };
  const memberTip = (m) => {
    const ph = swarmPhaseOf(m.phase), role = memberRoleLabel(m);
    const wake = m.phase === "waiting" && m.wake_mode ? `Waiting (${m.wake_mode === "anything" ? "any post" : m.wake_mode})` : ph.tip;
    return [m.name, role, ph.word + (wake ? `. ${wake}` : ""), m.model, m.task ? `Task: ${m.task}` : "", m.doing ? `Doing: ${m.doing}` : "", m.last_post_seq > 0 ? `Last post: #${m.last_post_seq}` : ""].filter(Boolean).join("\n");
  };
  function swarmCountsFrom(summary, detail, agentsMap) {
    const base = detail?.counts || summary;
    const out = {
      workers: Number(base?.workers) || 0, working: Number(base?.working) || 0, waiting: Number(base?.waiting) || 0,
      done: Number(base?.done) || 0, killed: Number(base?.killed) || 0, attention: Number(base?.attention) || 0,
      posts: Number(detail?.posts_total ?? summary?.posts) || 0, headSeq: Number(detail?.head_seq ?? summary?.headSeq ?? summary?.head_seq) || 0,
      error: 0, quota: 0, stuck: 0,
    };
    const members = Array.isArray(detail?.members) ? detail.members.filter((m) => m && m.role !== "coordinator") : null;
    if (members && members.length) {
      for (const m of members) {
        const ph = String(m.phase || "").toLowerCase();
        if (ph === "error" || ph === "quota" || ph === "stuck") out[ph] += 1;
      }
      if (!base) {
        for (const m of members) {
          if (isSwarmAuxRole(m.role)) continue;
          const ph = String(m.phase || "").toLowerCase();
          out.workers += 1;
          if (isSwarmAttn(ph)) continue;
          if (ph === "working") out.working += 1;
          else if (ph === "waiting") out.waiting += 1;
          else if (m.killed || ph === "killed" || ph === "stopped") out.killed += 1;
          else if (m.done || ph === "done") out.done += 1;
        }
        out.attention = out.error + out.quota + out.stuck;
      }
    } else if (!base && agentsMap && agentsMap.size) {
      for (const a of agentsMap.values()) {
        if (!isSwarmAgent(a) || a.swarm_role === "coordinator") continue;
        const ph = String(a.swarm_phase || "").toLowerCase();
        if (ph === "error" || ph === "quota" || ph === "stuck") out[ph] += 1;
        if (isSwarmAuxRole(a.swarm_role)) continue;
        out.workers += 1;
        if (isSwarmAttn(ph)) continue;
        if (ph === "working" || a.state === "running") out.working += 1;
        else if (ph === "waiting") out.waiting += 1;
        else if (ph === "killed" || ph === "stopped") out.killed += 1;
        else if (ph === "done" || a.state === "completed") out.done += 1;
      }
      out.attention = out.error + out.quota + out.stuck;
    }
    return out;
  }
  function swarmHeadText(summary, detail, agentsMap) {
    const st = detail?.state || summary?.state || "waiting";
    const remote = detail?.remote === true || summary?.remote === true;
    if (remote) return ["Swarm", "remote", st === "needs_user" ? "needs you" : st === "active" ? "active" : ""].filter(Boolean).join(" · ");
    const c = swarmCountsFrom(summary, detail, agentsMap);
    if (st === "needs_user" && c.working === 0 && c.attention === 0) return "Swarm · needs you";
    if (st === "done" && c.working === 0 && c.attention === 0) {
      return ["Swarm", c.workers > 0 ? `${c.workers} ${c.workers === 1 ? "worker" : "workers"}` : "", "done"].filter(Boolean).join(" · ");
    }
    const parts = ["Swarm"];
    const attnSum = c.error + c.quota + c.stuck;
    if (attnSum > 0) {
      if (c.error > 0) parts.push(`${c.error} error`);
      if (c.quota > 0) parts.push(`${c.quota} quota`);
      if (c.stuck > 0) parts.push(`${c.stuck} stuck`);
    } else if (c.attention > 0) parts.push(`${c.attention} attention`);
    if (c.working > 0) parts.push(`${c.working} working`);
    if (c.waiting > 0) parts.push(`${c.waiting} waiting`);
    if (parts.length === 1) {
      if (c.done > 0) parts.push(`${c.done} done`);
      else if (c.workers > 0) parts.push(`${c.workers} ${c.workers === 1 ? "worker" : "workers"}`);
      else if (c.killed > 0) parts.push(`${c.killed} killed`);
      else parts.push("idle");
    }
    if (st === "needs_user") parts.push("needs you");
    return parts.join(" · ");
  }
  function swarmLatestOf(summary, detail) {
    if (detail && Array.isArray(detail.posts) && detail.posts.length) {
      const sorted = sortSwarmPosts(detail.posts);
      const top = sorted[0];
      if (top) return { seq: top.seq, agent: top.agent, text: top.text, tag: top.tag || "", time: top.time || "" };
    }
    return summary?.latest || null;
  }
  function swarmGoalOf(summary, detail) {
    const title = String(detail?.title || summary?.title || "").trim();
    const goal = String(detail?.goal_line || detail?.goal_title || summary?.goal || "").trim();
    return { title, goal };
  }
  function swarmHeadTooltip(summary, detail, agentsMap) {
    const { title, goal } = swarmGoalOf(summary, detail), c = swarmCountsFrom(summary, detail, agentsMap);
    const st = swarmStateOf(detail?.state || summary?.state).word;
    const counts = [`${c.workers} ${c.workers === 1 ? "worker" : "workers"}`, c.working && `${c.working} working`, c.waiting && `${c.waiting} waiting`, c.attention && `${c.attention} attention`, c.done && `${c.done} done`, c.killed && `${c.killed} killed`, c.posts && `${c.posts} ${c.posts === 1 ? "post" : "posts"}`].filter(Boolean).join(" · ");
    const latest = swarmLatestOf(summary, detail);
    const latestLine = latest && latest.text ? `Latest${latest.seq ? ` #${latest.seq}` : ""}${latest.agent ? ` ${latest.agent}` : ""}${latest.tag ? ` [${latest.tag}]` : ""}: ${clipLine(latest.text, 120)}` : "";
    return [title ? `Swarm: ${title}` : "Swarm", goal, `${st} · ${counts}`, latestLine, "Click to expand or collapse"].filter(Boolean).join("\n");
  }
  function sortSwarmPosts(posts) {
    return (Array.isArray(posts) ? posts : [])
      .filter((p) => p && typeof p === "object" && typeof p.text === "string")
      .map((p, idx) => ({ p, idx, seq: Number.isFinite(p.seq) ? p.seq : -1 }))
      .sort((a, b) => b.seq - a.seq || b.idx - a.idx)
      .map(({ p }) => ({
        seq: Number.isFinite(p.seq) ? p.seq : 0,
        agent: String(p.agent || "").trim(),
        channel: String(p.channel || "").trim(),
        kind: String(p.kind || "").trim(),
        tag: String(p.tag || "").trim(),
        text: p.text,
        time: String(p.time || "").trim(),
        at: Number.isFinite(p.at) ? p.at : 0,
      }));
  }
  function normalizeSwarmMembers(detail, agentsMap) {
    const out = [], seen = new Set();
    const mapAgent = (cid) => {
      if (!cid || !agentsMap) return null;
      const direct = agentsMap.get(cid);
      if (direct) return direct;
      for (const a of agentsMap.values()) if (a.id === cid) return a;
      return null;
    };
    if (Array.isArray(detail?.members) && detail.members.length) {
      for (const m of detail.members) {
        if (!m || typeof m !== "object" || m.role === "coordinator") continue;
        const name = String(m.name || "").trim() || String(m.conversation_id || "").slice(0, 8) || "worker";
        const cid = String(m.conversation_id || "").trim();
        const ag = mapAgent(cid);
        const rawPhase = String(m.phase || ag?.swarm_phase || (m.killed ? "killed" : m.done ? "done" : "waiting")).toLowerCase();
        const phase = SWARM_PHASE[rawPhase] ? rawPhase : "waiting";
        seen.add(cid || name);
        out.push({
          key: cid || `m:${name}`, name, conversation_id: cid, agentId: ag?.id || "", hasRecord: Boolean(ag?.record),
          role: String(m.role || ag?.swarm_role || "worker").toLowerCase(),
          phase, attention: String(m.attention || "").trim(),
          model: String(m.model || ag?.model || "").trim(),
          wake_mode: String(m.wake_mode || ag?.wake_mode || "").trim(),
          task: String(m.task || ag?.swarm_task || "").trim(),
          doing: String(m.doing || ag?.doing || "").trim(),
          last_post_seq: Number.isInteger(m.last_post_seq) && m.last_post_seq > 0 ? m.last_post_seq : 0,
          done: m.done === true || phase === "done",
          killed: m.killed === true || phase === "killed",
        });
      }
    } else if (agentsMap && agentsMap.size) {
      for (const a of agentsMap.values()) {
        if (!isSwarmAgent(a) || a.swarm_role === "coordinator" || seen.has(a.id)) continue;
        seen.add(a.id);
        const rawPhase = String(a.swarm_phase || (a.state === "running" ? "working" : a.state === "failed" ? "error" : a.state === "completed" ? "done" : a.state === "interrupted" ? "stopped" : "waiting")).toLowerCase();
        const phase = SWARM_PHASE[rawPhase] ? rawPhase : "waiting";
        out.push({
          key: a.id, name: String(a.title || a.role || a.id).trim(), conversation_id: a.id, agentId: a.id, hasRecord: Boolean(a.record),
          role: String(a.swarm_role || "worker").toLowerCase(),
          phase, attention: isSwarmAttn(phase) ? phase : "",
          model: String(a.model || "").trim(),
          wake_mode: String(a.wake_mode || "").trim(),
          task: String(a.swarm_task || "").trim(),
          doing: String(a.doing || "").trim(),
          last_post_seq: 0,
          done: phase === "done",
          killed: phase === "killed",
        });
      }
    }
    const rankOf = (m) => swarmPhaseOf(m.phase).rank;
    out.sort((a, b) => rankOf(a) - rankOf(b) || (isSwarmAuxRole(a.role) ? 1 : 0) - (isSwarmAuxRole(b.role) ? 1 : 0) || a.name.localeCompare(b.name));
    return out;
  }
  function swarmStripMembers(members, { all = false } = {}) {
    if (all) return members;
    const active = members.filter((m) => isSwarmAttn(m.phase) || (!isSwarmAuxRole(m.role) && (m.phase === "working" || m.phase === "waiting")));
    if (active.length) {
      let urgent = 0;
      while (urgent < active.length && (isSwarmAttn(active[urgent].phase) || active[urgent].phase === "working")) urgent += 1;
      return active.slice(0, Math.max(STRIP, urgent));
    }
    const nonAuxLive = members.filter((m) => !isSwarmAuxRole(m.role) && !m.killed);
    return nonAuxLive.length ? nonAuxLive.slice(0, STRIP) : members.slice(0, STRIP);
  }
  const swarmPreviewText = (summary, detail) => {
    const { goal } = swarmGoalOf(summary, detail), latest = swarmLatestOf(summary, detail);
    if (latest && latest.text) return `#${latest.seq || "?"} ${latest.agent || "board"}${latest.tag ? ` [${latest.tag}]` : ""}: ${clipLine(latest.text, 140)}`;
    return goal ? clipLine(goal, 140) : "";
  };
  const byStart = (a, b) => (a.started || Infinity) - (b.started || Infinity) || (a.id < b.id ? -1 : 1);
  // Priority: needs-input (0) > running (1) > quiet / failed / review / queued (2) > ended (3).
  const TASK_RANK = { "needs-input": 0, running: 1, review: 2, queued: 2, done: 3 };
  const AGENT_RANK = { running: 1, quiet: 2, failed: 2, completed: 3, interrupted: 3 };
  const selfRank = (n) => (n.sub ? (TASK_RANK[n.sub.status] ?? 2) : n.agent.group ? 3 : (AGENT_RANK[n.agent.state] ?? 3));
  const endedAt = (n) => (n.agent ? (n.agent.ended || n.agent.updated || n.agent.started || 0) : (Number(n.sub?.updatedAt || n.sub?.createdAt) || 0) / 1000);
  const byPriority = (a, b) => a.rank - b.rank || (a.rank === 3 ? endedAt(b) - endedAt(a) : 0) || (a.order - b.order);

  function forest(agentsOf, taskId, tasks = null, seen = new Set()) {
    if (seen.has(taskId)) return [];
    seen.add(taskId);
    const list = [...(agentsOf.get(taskId)?.values() || [])].sort(byStart), kids = new Map(), ids = new Set(list.map((a) => a.id));
    for (const a of list) { const p = a.parent && ids.has(a.parent) && a.parent !== a.id ? a.parent : ""; (kids.get(p) || kids.set(p, []).get(p)).push(a); }
    const node = (a, order) => {
      const own = (kids.get(a.id) || []).map(node).sort(byPriority);
      const n = { key: `${taskId}:${a.id}`, task: taskId, agent: a, kids: own, order, work: (!a.group && a.state === "running") || own.some((k) => k.work), rank: 3 };
      n.rank = Math.min(selfRank(n), ...own.map((k) => k.rank));
      return n;
    };
    const out = (kids.get("") || []).map(node);
    const children = tasks instanceof Map ? (tasks.get(taskId) || []) : (tasks || []).filter((t) => t.parentId === taskId);
    for (const t of children) if (!seen.has(t.id)) {
      const own = forest(agentsOf, t.id, tasks, seen);
      const n = { key: `#${t.id}`, task: t.id, sub: t, kids: own, order: out.length, work: t.status === "running" || t.status === "needs-input" || own.some((k) => k.work), rank: 3 };
      n.rank = Math.min(selfRank(n), ...own.map((k) => k.rank));
      out.push(n);
    }
    return out.sort(byPriority);
  }
  const size = (nodes) => nodes.reduce((n, k) => n + 1 + size(k.kids), 0);
  function flatten(nodes, { open = () => true, pick = () => true } = {}, lines = [], out = []) {
    const shown = nodes.filter(pick);
    shown.forEach((n, i) => { const last = i === shown.length - 1, isOpen = n.kids.length > 0 && open(n); out.push({ node: n, lines, last, open: isOpen }); if (isOpen) flatten(n.kids, { open, pick }, [...lines, !last], out); });
    return out;
  }
  function stripRows(listed, { pick, compact = false, total = size(listed), open = () => true, statusOf = (t) => t.status } = {}) {
    if (pick === 1) return flatten(listed, { open });
    if (pick === 0 || compact) return [];
    const active = flatten(listed, { pick: (k) => k.work || (k.sub && statusOf(k.sub) !== "done") });
    let urgent = 0;
    while (urgent < active.length && active[urgent].node.rank <= 1) urgent += 1;
    return active.slice(0, Math.max(STRIP, urgent));
  }
  // Every subtask in a tree but the groups, which only hold others. `column` gives a task's status.
  function tally(nodes, column = (t) => t.status, n = { all: 0, running: 0, needs: 0, quiet: 0, failed: 0, done: 0 }) {
    for (const k of nodes) {
      if (!k.agent?.group) {
        const s = k.sub ? column(k.sub) : k.agent.state;
        n.all += 1; n[s === "needs-input" ? "needs" : s === "running" || s === "quiet" || s === "failed" ? s : "done"] += 1;
      }
      tally(k.kids, column, n);
    }
    return n;
  }
  const tallyWords = (n) => { return [`${n.all} ${n.all === 1 ? "subtask" : "subtasks"}`, n.running && `${n.running} running`, n.needs && `${n.needs} ${n.needs === 1 ? "needs" : "need"} you`, n.quiet && `${n.quiet} quiet`, n.failed && `${n.failed} failed`].filter(Boolean).join(" · "); };
  const duration = (s) => { s = Math.max(0, Math.floor(s)); return s < 60 ? `${s} s` : s < 3600 ? `${Math.floor(s / 60)} min` : `${Math.floor(s / 3600)} h ${Math.floor((s % 3600) / 60)} min`; };
  const tookOf = (a, now = Date.now() / 1000) => (!a.started ? "" : duration((a.state === "running" ? now : a.ended || a.updated || now) - a.started));
  function pair(entries) {
    const calls = new Map(), out = [];
    for (const e of entries) {
      if (e.kind === "tool") { const one = { key: `${e.o}:${e.i}`, tool: e, results: [], ran: [] }; if (e.call) calls.set(e.call, one); out.push(one); continue; }
      const last = out[out.length - 1];
      if (e.kind === "result") { const own = e.call ? calls.get(e.call) : last?.tool && !last.results.length ? last : null; if (own) { own.results.push(e); continue; } }
      if (e.kind === "ran" && last?.tool) { last.ran.push(e); continue; }
      out.push({ key: `${e.o}:${e.i}`, one: e });
    }
    return out;
  }
  const merge = (kept, more) => { for (const e of more) if (e && Number.isFinite(e.o)) kept.set(`${e.o}:${e.i}`, e); return kept; };
  const inOrder = (kept) => [...kept.values()].sort((a, b) => a.o - b.o || a.i - b.i);

  // Processes: one message merged into what a task has, and the rows its tree shows. A shown row whose
  // parent is not shown hangs under the nearest one above it that is.
  function mergeProcs(was, m) {
    const rows = (!m.reset && was?.rows) || new Map();
    for (const p of Array.isArray(m.processes) ? m.processes : []) if (p && typeof p.id === "string") rows.set(p.id, p);
    for (const id of Array.isArray(m.gone) ? m.gone : []) rows.delete(id);
    return { rows, watched: m.watched !== false, shared: m.shared === true, hidden: m.hidden > 0 ? m.hidden : 0, rev: (was?.rev || 0) + 1 };
  }
  function procRows(rows, all) {
    const shown = new Map(), pick = (p) => all || p.state === "running";
    for (const p of rows.values()) if (pick(p)) {
      let up = rows.get(p.parent); const seen = new Set([p.id]);
      while (up && !pick(up) && !seen.has(up.id)) { seen.add(up.id); up = rows.get(up.parent); }
      shown.set(p.id, { ...p, parent: up && pick(up) ? up.id : null });
    }
    return flatten(forest(new Map([["", shown]]), ""));
  }
  function procWords({ rows, hidden }) {
    const n = { running: 0, ended: hidden, unknown: 0 };
    for (const p of rows.values()) n[p.state in n ? p.state : "unknown"] += 1;
    return [`${n.running} running`, `${n.ended} ended`, n.unknown && `${n.unknown} not known`].filter(Boolean).join(" · ");
  }

  const pure = {
    mergeProcs, procRows, procWords, forest, flatten, stripRows, tally, tallyWords, tookOf, duration, pair, merge, inOrder, size,
    SWARM_PHASE, SWARM_STATE, isSwarmAuxRole, isSwarmAttn, isSwarmAgent, swarmCountsFrom, swarmHeadText, swarmHeadTooltip,
    swarmLatestOf, swarmGoalOf, swarmPreviewText, sortSwarmPosts, normalizeSwarmMembers, swarmStripMembers, clipLine,
  };
  if (typeof module === "object" && module.exports) { module.exports = pure; return; }

  const LOG_CAP = 500;
  const agentsOf = new Map(), agentRevs = new Map(), swarmsOf = new Map(), swarmRevs = new Map(), swarmSigs = new Map();
  const swarmShowAll = new Set(), openSwarmBoards = new Set(), openSwarmPosts = new Set();
  const folds = new Map(), openCalls = new Set();
  let view = null, asked = "", log = null, queued = false, deferred = false, globalRev = 0, runningRev = 0, clearRev = 0, entrySeq = 0, anyShown = false, anyRunning = false;
  const has = (id) => !!agentsOf.get(String(id))?.size;
  const runningCount = (id) => {
    const m = agentsOf.get(String(id));
    if (!m) return 0;
    let n = 0;
    for (const a of m.values()) if (a && !a.group && a.state === "running") n += 1;
    return n;
  };
  const hasRunning = (id) => runningCount(id) > 0;
  const hasSwarmAgents = (id) => { const m = agentsOf.get(String(id)); if (!m) return false; for (const a of m.values()) if (isSwarmAgent(a)) return true; return false; };
  const hasNonSwarm = (id) => { const m = agentsOf.get(String(id)); if (!m) return false; for (const a of m.values()) if (!isSwarmAgent(a)) return true; return false; };
  const hasSwarm = (id) => { const sid = String(id); return swarmsOf.has(sid) || hasSwarmAgents(sid) || Boolean(typeof renderTasksById !== "undefined" && renderTasksById.get(sid)?.swarm); };
  const swarmSig = (id, taskSwarm) => {
    const sid = String(id), rev = swarmRevs.get(sid) || 0, ag = hasSwarmAgents(sid) ? 1 : 0;
    const tsw = taskSwarm ? `${taskSwarm.state}:${taskSwarm.workers}:${taskSwarm.working}:${taskSwarm.waiting}:${taskSwarm.attention}:${taskSwarm.headSeq}:${taskSwarm.posts}` : "";
    return rev || ag || tsw ? `${rev}|${ag}|${tsw}` : "";
  };
  const anyTaskHasSwarm = () => {
    if (typeof state === "undefined" || !Array.isArray(state.tasks)) return false;
    for (const t of state.tasks) if (t && t.swarm) return true;
    return false;
  };
  const bumpTask = (id) => {
    globalRev += 1;
    let cur = id; const seen = new Set();
    while (cur && !seen.has(cur)) {
      seen.add(cur);
      agentRevs.set(cur, (agentRevs.get(cur) || 0) + 1);
      cur = typeof renderTasksById !== "undefined" ? renderTasksById.get(cur)?.parentId : "";
    }
  };
  const recomputeRunning = () => {
    anyRunning = false;
    for (const m of agentsOf.values()) for (const a of m.values()) if (a.state === "running" && a.started) { anyRunning = true; return; }
  };
  const later = () => {
    if (typeof selectHold === "object" && selectHold.holding?.()) { deferred = true; return; }
    if (!queued) { queued = true; requestAnimationFrame(() => { queued = false; paint(); }); }
  };
  const flushDeferred = () => { if (deferred) { deferred = false; later(); } };
  function appendEntries(lg, fresh) {
    if (!lg.ordered) lg.ordered = [];
    let needSort = false, lastO = -1, lastI = -1;
    if (lg.ordered.length) { const tail = lg.ordered[lg.ordered.length - 1]; lastO = tail.o; lastI = tail.i; }
    for (const e of fresh) {
      if (!e || !Number.isFinite(e.o)) continue;
      const k = `${e.o}:${e.i}`, prev = lg.entries.get(k);
      e._r = ++entrySeq;
      lg.entries.set(k, e);
      if (prev) needSort = true;
      else if (e.o > lastO || (e.o === lastO && e.i > lastI)) { lg.ordered.push(e); lastO = e.o; lastI = e.i; }
      else needSort = true;
    }
    if (needSort) lg.ordered = inOrder(lg.entries);
    if (lg.entries.size > LOG_CAP) {
      const drop = lg.ordered.length - LOG_CAP;
      for (let i = 0; i < drop; i++) { const d = lg.ordered[i]; lg.entries.delete(`${d.o}:${d.i}`); }
      lg.ordered.splice(0, drop);
      if (lg.ordered.length) lg.from = lg.ordered[0].o;
      lg.whole = false;
    }
  }

  function receive(m) {
    if (m.type === "processes") { takeProcs(m); return; }
    if (m.type === "agentsClear") {
      const hadRun = [...agentsOf.keys()].some((k) => hasRunning(k));
      procsOf.clear(); agentsOf.clear(); agentRevs.clear(); swarmsOf.clear(); swarmRevs.clear(); swarmSigs.clear(); globalRev += 1; clearRev += 1; anyRunning = false;
      if (hadRun) { runningRev += 1; queueRender(); }
      later(); return;
    }
    const id = String(m.id);
    if (m.type === "swarm") {
      const next = m.swarm && typeof m.swarm === "object" && !Array.isArray(m.swarm) ? m.swarm : null;
      const sig = next ? (typeof rawHash === "function" ? rawHash(next) : JSON.stringify(next)) : "";
      if (swarmSigs.get(id) === sig && swarmsOf.has(id) === Boolean(next)) return;
      if (next) { swarmsOf.set(id, next); swarmSigs.set(id, sig); anyShown = true; }
      else { swarmsOf.delete(id); swarmSigs.delete(id); }
      swarmRevs.set(id, (swarmRevs.get(id) || 0) + 1);
      bumpTask(id);
      later();
      return;
    }
    if (m.type === "agents") {
      const had = has(id), wasRun = runningCount(id), kept = m.reset ? new Map() : agentsOf.get(id) || new Map();
      for (const a of Array.isArray(m.agents) ? m.agents : []) if (a && typeof a.id === "string") kept.set(a.id, a);
      for (const gone of Array.isArray(m.gone) ? m.gone : []) kept.delete(gone);
      if (kept.size) { agentsOf.set(id, kept); anyShown = true; } else agentsOf.delete(id);
      const nowRun = runningCount(id);
      if (wasRun !== nowRun) runningRev += 1;
      bumpTask(id); recomputeRunning();
      if (had !== has(id) || wasRun !== nowRun) queueRender();
      later(); return;
    }
    if (!log || log.key !== `${id}:${m.agent}`) return;
    const fresh = Array.isArray(m.entries) ? m.entries.filter(Boolean) : [];
    if (m.how === "start") {
      const newest = log.ordered?.length ? log.ordered[log.ordered.length - 1].o : -1;
      if (!(newest >= m.from) || (fresh.length && newest > fresh[fresh.length - 1].o)) { log.entries = new Map(); log.ordered = []; log.from = m.from; log.whole = m.whole === true; }
      log.ready = true; log.path = typeof m.path === "string" ? m.path : "";
    }
    if (m.how === "before") { log.waiting = false; if (m.before === log.from) { log.from = m.from; log.whole = m.whole === true; } }
    log.error = typeof m.error === "string" ? m.error : "";
    appendEntries(log, fresh); log.rev += 1; later();
  }
  function prune(ids) {
    let droppedRun = false;
    for (const k of [...agentsOf.keys()]) if (!ids.has(k)) { if (hasRunning(k)) droppedRun = true; agentsOf.delete(k); }
    for (const k of [...agentRevs.keys()]) if (!ids.has(k)) agentRevs.delete(k);
    for (const k of [...swarmsOf.keys()]) if (!ids.has(k)) { swarmsOf.delete(k); swarmRevs.delete(k); swarmSigs.delete(k); }
    for (const k of [...swarmShowAll]) if (!ids.has(k)) swarmShowAll.delete(k);
    for (const k of [...openSwarmBoards]) if (!ids.has(k)) openSwarmBoards.delete(k);
    for (const k of [...openSwarmPosts]) { const i = k.indexOf(":"); if (i >= 0 && !ids.has(k.slice(0, i))) openSwarmPosts.delete(k); }
    for (const k of [...folds.keys()]) {
      const tid = k.startsWith("#") ? k.slice(1) : k.split(":")[0];
      if (!ids.has(tid)) folds.delete(k);
    }
    if (droppedRun) runningRev += 1;
    recomputeRunning();
  }
  const reset = () => { procsOf.clear(); procsAsked = ""; procsAll.clear(); procTicks = false; agentsOf.clear(); agentRevs.clear(); swarmsOf.clear(); swarmRevs.clear(); swarmSigs.clear(); swarmShowAll.clear(); openSwarmBoards.clear(); openSwarmPosts.clear(); folds.clear(); openCalls.clear(); view = null; log = null; asked = ""; globalRev += 1; runningRev += 1; clearRev += 1; deferred = false; anyShown = false; anyRunning = false; };

  const stateIcon = (s) => el("span", { cls: `sti ${s.cls}`, title: s.tip ? `${s.word}. ${s.tip}` : s.word }, icon(s.icon));
  const lineMarks = (r) => (r.lines.length || !r.root ? el("span", { cls: "ag-g", attr: { "aria-hidden": "true" } }, r.lines.map((on) => el("i", { cls: on ? "v" : "" })), el("i", { cls: r.last ? "b last" : "b" })) : null);
  const tookEl = (a) => el("span", { cls: "ag-took", text: tookOf(a), title: a.started ? `Started ${stamp(a.started * 1000)}${a.ended ? `, ended ${stamp(a.ended * 1000)}` : ""}` : "", data: a.state === "running" && a.started ? { agSince: String(a.started) } : {} });
  const plural = (n, one) => `${n} ${one}${n === 1 ? "" : "s"}`;
  const modelOf = (a) => [modelName({ provider: a.provider, model: a.model || "" }), a.effort ? effortName(a.provider, a.effort) : ""].filter(Boolean).join(" · ");

  // Programs that are not providers of this board can still be asked by one of its sessions.
  const cliName = (a) => ({ gemini: "Gemini", copilot: "Copilot", opencode: "OpenCode", cursor: "Cursor" })[a.provider] || providerLabel(a);

  function rowEl(row, full) {
    const n = row.node, a = n.agent, t = n.sub;
    const fold = n.kids.length ? el("button", { type: "button", cls: "ag-fold", title: row.open ? "Fold what is under it" : `Show the ${size(n.kids)} under it`, ariaLabel: `${row.open ? "Fold" : "Unfold"} ${t ? t.title : a.title}`, attr: { "aria-expanded": String(row.open) }, data: { focusKey: `agf:${n.key}` }, onclick: (e) => { e.stopPropagation(); folds.set(n.key, !row.open); bumpTask(n.task); paint(); } }, icon(row.open ? "down" : "right")) : el("span", { cls: "ag-fold" });
    if (t) {
      const { word, cls } = STATUS_INFO[columnOf(t)];
      return el("li", { cls: `ag-row ${cls}`, data: { provider: providerKey(t) } }, lineMarks(row), fold,
        el("button", { type: "button", cls: "ag-open", title: `Open subtask #${t.id}: ${t.title} (${word})`, data: { focusKey: `ag:${n.key}` }, onclick: (e) => { e.stopPropagation(); openCard(t.id); } },
          statusIcon(columnOf(t)), el("span", { cls: "ag-main" }, el("span", { cls: "ag-t" }, el("b", { text: `#${t.id}` }), ` ${t.title}`), full && t.doing ? el("span", { cls: "ag-doing", text: t.doing.text }) : null),
          full ? el("span", { cls: "ag-facts", text: [providerLabel(t), agentModel(t)].filter(Boolean).join(" · ") }) : null, el("span", { cls: "ag-took", text: word })), full ? cardStopButton(t) : null);
    }
    const s = stateOf(a), work = a.state === "running" || a.swarm_phase === "working", facts = [memberRoleLabel(a) || (PLAIN.has(a.role) ? "" : a.role), a.cli && full ? "command" : "", full || a.cli ? modelOf(a) || cliName(a) : "", full && a.steps != null && !a.group ? plural(a.steps, "step") : "", row.open || !n.kids.length ? "" : `${size(n.kids)} under it`].filter(Boolean).join(" · ");
    return el("li", { cls: `ag-row ${s.cls}${a.group ? " ag-group" : ""}`, data: { provider: a.provider } }, lineMarks(row), fold,
      el("button", { type: "button", cls: "ag-open", title: [a.title, s.word, a.cli ? "A provider’s program that the session ran as a command" : a.role, modelOf(a), a.doing].filter(Boolean).join("\n"), data: { focusKey: `ag:${n.key}` }, onclick: (e) => { e.stopPropagation(); show(n.task, a.id); } },
        stateIcon(s), a.cli ? el("span", { cls: "sti", attr: { "aria-hidden": "true" } }, icon("term")) : null, el("span", { cls: "ag-main" }, el("span", { cls: "ag-t", text: a.title }), work && a.doing ? el("span", { cls: "ag-doing", text: a.doing }) : null),
        facts ? el("span", { cls: "ag-facts", text: facts }) : null, work ? null : el("span", { cls: "ag-word", text: s.word }), a.group && !a.started ? null : tookEl(a)));
  }
  const rowSig = (r, full) => { const n = r.node, a = n.agent; return `${full ? 1 : 0}${r.open ? 1 : 0}${r.last ? 1 : 0}${r.root ? 1 : 0}${r.lines.map((v) => (v ? 1 : 0)).join("")}|${size(n.kids)}|${modelsRev}|${a ? JSON.stringify([a.title, a.role, a.state, a.doing, a.steps, a.model, a.effort, a.ended]) : `${taskSig(n.sub)}|${state.command}`}`; };
  const drawRows = (list, rows, full) => reconcileKeyed(list, rows, (r) => r.node.key, (r) => rowSig(r, full), (r) => rowEl(r, full));
  const opener = (total) => (n) => folds.get(n.key) ?? (total <= SHORT || n.kids.some((k) => k.work));

  // `nest` says where a card's subtasks have cards of their own: "lane", when they have its status and
  // follow it, or "card", when they are all drawn inside it. Those are counted here and not listed twice.
  const strip = (t, nest = "lane") => el("div", { cls: "ag-strip", hidden: true, data: { agents: t.id, nest } });
  const chosen = (id) => boardUi.subtasks[id];
  const headOf = (id) => el("button", { type: "button", cls: "ag-head", data: { focusKey: `ags:${id}` }, onclick: (e) => { e.stopPropagation(); setSubtasksOpen(id, e.currentTarget.getAttribute("aria-expanded") !== "true"); } });
  function drawHead(head, label, open, title = "") {
    const key = `${label}|${open}|${title}`; if (head._key === key) return;
    head._key = key; head.replaceChildren(icon(open ? "down" : "right"), icon("branch"), el("span", { text: label }));
    head.title = title || (open ? "Collapse its subtasks" : "Expand its subtasks"); setAttr(head, "aria-expanded", String(open));
  }
  const swPhasePill = (m) => {
    const ph = swarmPhaseOf(m.phase);
    const tip = m.phase === "waiting" && m.wake_mode ? `Waiting on the board (${m.wake_mode === "anything" ? "any post" : m.wake_mode})` : ph.tip;
    return el("span", { cls: `sw-phase ${ph.cls}`, text: ph.word, title: tip });
  };
  function swMemberEl(id, m, { full = false } = {}) {
    const ph = swarmPhaseOf(m.phase), role = memberRoleLabel(m);
    const shortModel = m.model ? (modelName({ provider: "antigravity", model: m.model }) || m.model) : "";
    const detailLine = full && m.task && m.doing && m.task !== m.doing ? `${m.task}` : "";
    const subLine = m.doing || m.task || "";
    const clickable = Boolean(m.agentId && m.hasRecord) || (!full && Boolean(renderTasksById.get(id)));
    const onOpen = (e) => {
      e.stopPropagation();
      if (m.agentId && m.hasRecord) show(id, m.agentId);
      else if (!full) openCard(id);
    };
    const inner = [
      el("span", { cls: `sti ${ph.cls}`, title: ph.tip }, icon(ph.icon)),
      el("span", { cls: "ag-main" },
        el("span", { cls: "sw-row-top" },
          el("b", { cls: "sw-name", text: m.name }),
          role ? el("span", { cls: "sw-role", text: role }) : null,
          swPhasePill(m),
          full && shortModel ? el("span", { cls: "ag-facts sw-model", text: shortModel }) : null,
          full && m.last_post_seq > 0 ? el("span", { cls: "ag-took sw-seq", text: `#${m.last_post_seq}`, title: `Latest board post #${m.last_post_seq}` }) : null),
        detailLine ? el("span", { cls: "sw-task", text: detailLine, title: m.task }) : null,
        subLine ? el("span", { cls: "ag-doing", text: full ? (detailLine ? m.doing : subLine) : subLine, title: subLine }) : null),
    ];
    return el("li", { cls: `ag-row sw-row ${ph.cls}${isSwarmAuxRole(m.role) ? " sw-aux" : ""}`, data: { provider: "antigravity", phase: m.phase } },
      clickable
        ? el("button", { type: "button", cls: "ag-open", title: memberTip(m), data: { focusKey: `swm:${id}:${m.key}` }, onclick: onOpen }, inner)
        : el("div", { cls: "ag-open", title: memberTip(m) }, inner));
  }
  const swMemberSig = (m, full) => JSON.stringify([full ? 1 : 0, m.name, m.role, m.phase, m.model, m.wake_mode, m.task, m.doing, m.last_post_seq, m.agentId, m.hasRecord]);
  function paintSwarmStrip(node, own) {
    const id = node.dataset.agents, summary = own?.swarm || null, detail = swarmsOf.get(id) || null, agentsMap = agentsOf.get(id) || null;
    const rev = `sw|${clearRev}|${modelsRev}|${chosen(id) ?? "d"}|${swarmShowAll.has(id) ? 1 : 0}|${swarmSig(id, summary)}|${agentRevs.get(id) || 0}`;
    if (node._agRev === rev && (node.hidden || (node._sw && node.contains(node._sw.head)))) return;
    node._agRev = rev;
    node.hidden = false;
    node.classList.add("sw-strip");
    if (!node._sw || !node.contains(node._sw.head)) {
      const head = headOf(id), preview = el("p", { cls: "sw-preview", hidden: true }), list = el("ul", { cls: "ag-rows sw-rows", ariaLabel: "Swarm workers" });
      const all = el("button", { type: "button", cls: "link ag-all", data: { focusKey: `swa:${id}` }, onclick: (e) => { e.stopPropagation(); if (!swarmShowAll.delete(id)) swarmShowAll.add(id); paintStrip(node); } });
      node.replaceChildren(head, preview, list, all);
      node._ag = null;
      node._sw = { head, preview, list, all };
    }
    const { head, preview, list, all } = node._sw;
    const pick = chosen(id);
    // Low-noise default: swarms stay collapsed on summary cards until explicitly expanded.
    const open = pick === 1;
    drawHead(head, swarmHeadText(summary, detail, agentsMap), open, swarmHeadTooltip(summary, detail, agentsMap));
    if (!open) {
      preview.hidden = true; list.hidden = true; all.hidden = true;
      list.replaceChildren();
      return;
    }
    const prevText = swarmPreviewText(summary, detail);
    preview.hidden = !prevText;
    if (prevText) { setText(preview, prevText); preview.title = prevText; }
    const members = normalizeSwarmMembers(detail, agentsMap);
    const showAll = swarmShowAll.has(id);
    const shown = swarmStripMembers(members, { all: showAll });
    const defaultLen = swarmStripMembers(members, { all: false }).length;
    list.hidden = !shown.length;
    if (shown.length) reconcileKeyed(list, shown, (m) => m.key, (m) => swMemberSig(m, false), (m) => swMemberEl(id, m, { full: false }));
    else list.replaceChildren();
    if (!showAll && members.length > shown.length) {
      all.hidden = false; setText(all, `Show all ${members.length}`); all.title = "Show ended workers and monitor/narrator roles";
    } else if (showAll && members.length > defaultLen) {
      all.hidden = false; setText(all, "Hide ended & roles"); all.title = "Show only active and waiting workers";
    } else if (!members.length) {
      all.hidden = false; setText(all, "Open card for roster & board"); all.title = "Open this card to view the swarm roster and board messages";
      all.onclick = (e) => { e.stopPropagation(); openCard(id); };
    } else {
      all.hidden = true;
    }
    if (members.length) all.onclick = (e) => { e.stopPropagation(); if (!swarmShowAll.delete(id)) swarmShowAll.add(id); paintStrip(node); };
  }
  function swPostEl(id, p) {
    const key = `${id}:${p.seq}`, tagCls = SWARM_TAG_CLS.has(p.tag.toLowerCase()) ? ` tag-${p.tag.toLowerCase()}` : "";
    const meta = el("span", { cls: "sw-post-meta" },
      el("span", { cls: "sw-seq", text: `#${p.seq}` }),
      el("b", { cls: "sw-author", text: p.agent || "system" }),
      p.channel && p.channel !== "main" ? el("span", { cls: "sw-chan", text: p.channel }) : null,
      p.tag ? el("span", { cls: `sw-tag${tagCls}`, text: p.tag }) : null,
      p.time ? el("time", { cls: "sw-time", text: p.time.slice(-8), title: p.time }) : null);
    const det = el("details", { cls: "sw-post-det" },
      el("summary", { cls: "sw-post-sum" }, meta, el("span", { cls: "sw-text-clip", text: clipLine(p.text, 160) })),
      el("div", { cls: "sw-text-full", text: p.text }));
    withToggle(det, openSwarmPosts, key);
    return el("li", { cls: "sw-post" }, det);
  }
  function paintSwarmPanel(node) {
    const id = node.dataset.swarmPanel, own = renderTasksById.get(id), summary = own?.swarm || null, detail = swarmsOf.get(id) || null, agentsMap = agentsOf.get(id) || null;
    const rev = `${clearRev}|${modelsRev}|${swarmSig(id, summary)}|${agentRevs.get(id) || 0}|${openSwarmBoards.has(id) ? 1 : 0}`;
    if (node._swRev === rev && node._sw) return;
    node._swRev = rev;
    if (!summary && !detail && !hasSwarmAgents(id)) { node.hidden = true; node.replaceChildren(); node._sw = null; return; }
    node.hidden = false;
    if (!node._sw) {
      const head = el("div", { cls: "sw-head" }), roster = el("ul", { cls: "ag-rows ag-tree sw-roster", ariaLabel: "Swarm roster" });
      const boardSum = el("summary", { cls: "sw-board-sum", title: "Expand or collapse recent swarm board posts" });
      const postList = el("ol", { cls: "sw-posts", ariaLabel: "Swarm board messages, newest first" });
      const boardDet = el("details", { cls: "sw-board" }, boardSum, postList);
      withToggle(boardDet, openSwarmBoards, id);
      node.replaceChildren(head, roster, boardDet);
      node._sw = { head, roster, boardDet, boardSum, postList };
    }
    const { head, roster, boardDet, boardSum, postList } = node._sw;
    const st = swarmStateOf(detail?.state || summary?.state);
    const { title, goal } = swarmGoalOf(summary, detail);
    const c = swarmCountsFrom(summary, detail, agentsMap);
    const countsText = [
      c.workers > 0 ? `${c.workers} ${c.workers === 1 ? "worker" : "workers"}` : "",
      c.working > 0 ? `${c.working} working` : "",
      c.waiting > 0 ? `${c.waiting} waiting` : "",
      c.attention > 0 ? `${c.attention} attention` : "",
      c.done > 0 ? `${c.done} done` : "",
      c.killed > 0 ? `${c.killed} killed` : "",
    ].filter(Boolean).join(" · ");
    const remote = detail?.remote === true || summary?.remote === true;
    head.replaceChildren(
      el("div", { cls: "sw-head-top" },
        el("span", { cls: `pill ${st.cls}` }, icon(st.icon), st.word),
        title ? el("strong", { cls: "sw-title", text: title }) : null,
        remote ? el("span", { cls: "chip", text: detail?.backend ? `remote · ${detail.backend}` : "remote" }) : null,
        countsText ? el("span", { cls: "sw-counts muted", text: countsText }) : null),
      goal ? el("p", { cls: "sw-goal muted", text: goal }) : null);
    const members = normalizeSwarmMembers(detail, agentsMap);
    roster.hidden = !members.length;
    if (members.length) reconcileKeyed(roster, members, (m) => m.key, (m) => swMemberSig(m, true), (m) => swMemberEl(id, m, { full: true }));
    else roster.replaceChildren();
    const posts = sortSwarmPosts(detail?.posts);
    const totalPosts = c.posts || posts.length;
    boardDet.hidden = !posts.length && !totalPosts;
    setText(boardSum, `Board · ${totalPosts} ${totalPosts === 1 ? "post" : "posts"}`);
    if (posts.length) reconcileKeyed(postList, posts, (p) => `${id}:${p.seq}`, (p) => JSON.stringify([p.seq, p.agent, p.channel, p.tag, p.text, p.time, openSwarmPosts.has(`${id}:${p.seq}`) ? 1 : 0]), (p) => swPostEl(id, p));
    else postList.replaceChildren(el("li", { cls: "sw-post-empty muted", text: detail ? "No board messages yet." : "Board messages load with swarm details." }));
  }
  function subtreeSig(id, seen = new Set()) {
    if (!id || seen.has(id)) return "";
    seen.add(id);
    const t = renderTasksById.get(id), kids = renderKidsByParent.get(id);
    let out = `${agentRevs.get(id) || 0}:${t ? taskSig(t) : ""}`;
    if (kids) for (const k of kids) out += `,${subtreeSig(k.id, seen)}`;
    return out;
  }
  function paintStrip(node) {
    const id = node.dataset.agents, own = renderTasksById.get(id);
    if (own?.swarm || swarmsOf.has(id) || hasSwarmAgents(id)) { paintSwarmStrip(node, own); return; }
    node.classList.remove("sw-strip");
    node._sw = null;
    const subSig = has(id) || renderKidsByParent.has(id) ? subtreeSig(id) : "";
    const rev = `${clearRev}|${modelsRev}|${chosen(id)}|${state.command || ""}|${subSig}`;
    if (node._agRev === rev && (node.hidden || (node._ag && node.contains(node._ag.head)))) return;
    node._agRev = rev;
    const nodes = subSig ? forest(agentsOf, id, renderKidsByParent) : [];
    if (!nodes.length) { if (!node.hidden) { node.hidden = true; node.replaceChildren(); node._ag = null; } return; }
    node.hidden = false;
    if (!node._ag || !node.contains(node._ag.head)) {
      const head = headOf(id), list = el("ul", { cls: "ag-rows", ariaLabel: "Subtasks" }), all = el("button", { type: "button", cls: "link ag-all", title: "Show every subtask, finished ones too", data: { focusKey: `aga:${id}` }, onclick: (e) => { e.stopPropagation(); setSubtasksOpen(id, chosen(id) === 1 ? null : true); } });
      node.replaceChildren(head, list, all); node._ag = { head, list, all };
    }
    const { head, list, all } = node._ag, here = own && columnOf(own), n = tally(nodes, columnOf);
    const nested = (k) => !!k.sub && (node.dataset.nest === "card" || columnOf(k.sub) === here), listed = nodes.filter((k) => !nested(k)), total = size(listed);
    const nestedDone = nodes.filter((k) => nested(k) && columnOf(k.sub) === "done").length;
    const nestedActive = nodes.length - listed.length - nestedDone;
    const nestedShown = node.dataset.nest === "card" ? nestedActive : (nodes.length - listed.length);
    const compact = !!node.closest(".op-row, .st-task"), pick = chosen(id);
    const rows = stripRows(listed, { pick, compact, total, open: opener(total), statusOf: columnOf });
    const open = pick === 1 || (pick !== 0 && (rows.length > 0 || nestedShown > 0));
    drawHead(head, tallyWords(n), open);
    drawRows(list, rows, false);
    const activeCount = stripRows(listed, { pick: undefined, compact: false, total, statusOf: columnOf }).length;
    const hasEnded = total > activeCount || (node.dataset.nest === "card" && nestedDone > 0);
    if (pick === 1 && !compact && hasEnded && (activeCount > 0 || nestedActive > 0)) {
      all.hidden = false; setText(all, "Hide ended"); all.title = "Show only active subtasks";
    } else {
      all.hidden = pick !== undefined || !open || (!hasEnded && rows.length >= total);
      setText(all, `Show all ${n.all}`); all.title = "Show every subtask, finished ones too";
    }
  }
  const section = (t) => {
    const sw = Boolean(t.swarm || hasSwarm(t.id));
    const other = hasNonSwarm(t.id) || renderKidsByParent.has(t.id);
    if (!sw && !other) return null;
    if (!sw) return el("div", { cls: "ag-strip ag-whole" }, headOf(t.id), el("ul", { cls: "ag-rows ag-tree", ariaLabel: "Subtasks", data: { agentsTree: t.id } }));
    const parts = [el("div", { cls: "sw-panel", data: { swarmPanel: t.id } })];
    if (other) parts.push(el("div", { cls: "ag-strip ag-whole" }, headOf(t.id), el("ul", { cls: "ag-rows ag-tree", ariaLabel: "Subtasks", data: { agentsTree: t.id, excludeSwarm: "1" } })));
    return parts.length === 1 ? parts[0] : parts;
  };
  const findNode = (nodes, key) => { for (const n of nodes) { const hit = n.key === key ? n : findNode(n.kids, key); if (hit) return hit; } return null; };
  function paintTree(list) {
    const id = list.dataset.agentsTree, under = list.dataset.under || "", excludeSwarm = list.dataset.excludeSwarm === "1";
    const rev = `${clearRev}|${agentRevs.get(id) || 0}|${modelsRev}|${excludeSwarm ? "xs" : ""}|${under ? "" : `${chosen(id)}|${state.command || ""}|${subtreeSig(id)}`}`;
    if (list._agRev === rev) return;
    list._agRev = rev;
    let source = agentsOf;
    if (excludeSwarm && agentsOf.has(id)) {
      const filtered = new Map();
      for (const [k, a] of agentsOf.get(id).entries()) if (!isSwarmAgent(a)) filtered.set(k, a);
      source = new Map(agentsOf);
      if (filtered.size) source.set(id, filtered); else source.delete(id);
    }
    let nodes = forest(source, id, under ? null : renderKidsByParent); if (under) nodes = findNode(nodes, `${id}:${under}`)?.kids || [];
    drawRows(list, flatten(nodes, { open: opener(size(nodes)) }).map((r) => ({ ...r, root: false })), true);
    const head = under ? null : list.parentNode?.querySelector(":scope > .ag-head");
    if (head) { const open = chosen(id) !== 0; drawHead(head, tallyWords(tally(nodes, columnOf)), open); list.hidden = !open; }
    const sec = list.closest(".ag-kids"); if (sec) sec.hidden = !nodes.length;
  }

  // Nothing is drawn, and nothing ticks, while the section is collapsed or no card is open.
  const PROC_ICON = { asks: "sparkle", provider: "sparkle" };
  const procsOf = new Map(), procsAll = new Set();
  let procTicks = false, procsQueued = false;
  function takeProcs(m) {
    const id = String(m.id);
    procsOf.set(id, mergeProcs(procsOf.get(id), m));
    if (typeof selectHold === "object" && selectHold.holding?.()) { deferred = true; return; }
    if (!procsQueued && openProcs().length) { procsQueued = true; requestAnimationFrame(() => { procsQueued = false; paintProcs(); }); }
  }
  // Only the lists that are unfolded are read and sent.
  let procsAsked = "";
  function askProcs() {
    const open = new Set(openProcs().map((n) => n.dataset.procs)), ids = [...open].map(Number).sort((a, b) => a - b), key = ids.join(",");
    if (key === procsAsked) return;
    procsAsked = key; send("procs", { ids });
    for (const id of [...procsOf.keys()]) if (!open.has(id)) procsOf.delete(id);
    for (const id of [...procsAll]) if (!open.has(id)) procsAll.delete(id);
  }
  const procSection = (id) => el("div", { cls: "ag-procs", data: { procs: id } });
  // Opening the section draws it; closing it drops what was drawn.
  const watchProcs = (sec) => { sec?.addEventListener("toggle", paintProcs, true); return sec; };
  const isOpenProc = (n) => !n.closest("details:not([open])");
  const openProcs = () => [...boardRoot.querySelectorAll("[data-procs]")].filter(isOpenProc);
  function procEl(r) {
    const p = r.node.agent, ended = p.state === "ended", failed = ended && p.exit != null && p.exit !== 0, s = p.state === "running" ? STATE.running : failed ? STATE.failed : ended ? STATE.completed : STATE.quiet;
    const from = p.started / 1000, took = p.state === "running" ? duration(Date.now() / 1000 - from) : p.ended ? duration((p.ended - p.started) / 1000) : "";
    return el("li", { cls: `ag-row ${s.cls}` }, lineMarks(r), el("div", { cls: "ag-open", title: [p.command || p.program, `Process ${p.pid}`, p.started ? `Started ${stamp(p.started)}` : ""].filter(Boolean).join("\n") },
      el("span", { cls: `sti ${s.cls}` }, icon(failed ? "alert" : PROC_ICON[p.kind] || "term")), el("span", { cls: "ag-main" }, el("span", { cls: "ag-t", text: p.doing || p.program || "" })),
      p.shared ? el("span", { cls: "ag-facts", text: "shared with the panel", title: "The panel's server runs several conversations, so this may belong to another one" }) : null,
      failed ? el("span", { cls: "ag-word", text: `exit ${p.exit}` }) : p.state === "running" || ended ? null : el("span", { cls: "ag-word", text: "not known", title: "It is not known whether this still runs" }),
      p.started && took ? el("span", { cls: "ag-took", text: took, data: p.state === "running" ? { agSince: String(from) } : {} }) : null));
  }
  const procSig = (r) => { const p = r.node.agent; return JSON.stringify([r.last, r.lines, p.doing, p.command, p.state, p.exit, p.ended, p.shared]); };
  function paintProcs() {
    procTicks = false;
    askProcs();
    for (const n of boardRoot.querySelectorAll("[data-procs]")) {
      const id = n.dataset.procs, all = procsAll.has(id), kept = procsOf.get(id);
      if (!kept || !isOpenProc(n)) { if (n._procs) { n._procs = null; n.replaceChildren(); } continue; }
      if (n._procs?.kept !== kept || n._procs.all !== all) {
        if (!n._procs) {
          const words = el("span", {}), more = el("button", { type: "button", cls: "link", title: "Show or leave out the processes that have ended", data: { focusKey: `prs:${id}` }, onclick: () => { if (!procsAll.delete(id)) procsAll.add(id); paintProcs(); } });
          n._procs = { words, more, list: el("ul", { cls: "ag-rows ag-tree", ariaLabel: "Processes" }), note: el("p", { cls: "muted" }) };
          n.replaceChildren(el("div", { cls: "pr-head" }, words, more), n._procs.note, n._procs.list);
        }
        const d = n._procs, rows = procRows(kept.rows, all); d.kept = kept; d.all = all;
        d.running = rows.some((r) => r.node.agent.state === "running");
        setText(d.words, procWords(kept)); d.words.parentNode.hidden = !kept.watched && !kept.rows.size;
        setText(d.more, all ? "Hide ended" : "Show ended"); d.more.hidden = !all && !kept.hidden && ![...kept.rows.values()].some((p) => p.state !== "running");
        setText(d.note, !kept.watched ? "This session started before processes were recorded, or on a version without it." : all && kept.hidden ? `${kept.hidden} more that ended are left out.` : ""); d.note.hidden = !d.note.textContent;
        d.list.hidden = !rows.length; reconcileKeyed(d.list, rows, (r) => r.node.key, procSig, procEl);
      }
      if (n._procs.running) procTicks = true;
    }
  }

  const viewed = () => (view && boardUi.sel === view.id ? view : null);
  function show(id, agent) {
    if (boardUi.sel !== id || viewed()) openCard(id);
    view = { id, agent }; log = { key: `${id}:${agent}`, entries: new Map(), ordered: [], from: 0, whole: false, ready: false, waiting: false, error: "", path: "", rev: 0 };
    openCalls.clear(); render();
    const node = firstShown(".ag-card"); if (node) { node.tabIndex = -1; node.focus({ preventScroll: true }); node.scrollIntoView({ block: "nearest" }); }
    announce(`Opened agent ${agentsOf.get(id)?.get(agent)?.title || agent}`);
  }
  const leave = () => { if (view) { view = null; log = null; } }, sig = (id) => { const v = viewed(); return v && v.id === id ? `agent:${v.id}:${v.agent}` : ""; };
  function crumbs(id, agent) {
    const own = agentsOf.get(id), t = renderTasksById.get(id), chain = [], seen = new Set([agent]);
    for (let a = own?.get(own.get(agent)?.parent); a && !seen.has(a.id); a = own.get(a.parent)) { seen.add(a.id); chain.unshift(a); }
    const step = (label, title, onclick, key) => el("button", { type: "button", cls: "ag-crumb", text: label, title, data: { focusKey: `agc:${key}` }, onclick });
    return [step(`#${id} ${t?.title || ""}`.trim(), "Back to the task’s card", () => { leave(); render(); }, id), ...chain.map((a) => step(a.title, `Open ${a.title}`, () => show(id, a.id), a.id))].flatMap((b, i) => [icon(i ? "right" : "branch"), b]);
  }
  function card(t) {
    const v = viewed(); if (!v || v.id !== t.id) return null;
    const box = el("div", { cls: "ag-log", tabIndex: 0, ariaLabel: "What it is doing", attr: { role: "log", "aria-live": "off" } });
    box._stick = true; box.addEventListener("scroll", () => { box._stick = box.scrollHeight - box.scrollTop - box.clientHeight < 40; }, { passive: true });
    return el("div", { cls: "card d ag-card", data: { task: t.id, agent: v.agent, provider: providerKey(t) } }, el("header", { cls: "d-head" }),
      el("section", { cls: "d-sec ag-kids", hidden: true }, el("h3", { text: "Its own agents" }), el("ul", { cls: "ag-rows ag-tree", ariaLabel: "Its own agents", data: { agentsTree: t.id, under: v.agent } })),
      el("section", { cls: "d-sec ag-work" }, el("h3", {}, el("span", { text: "Everything it did" }), el("span", { cls: "sp" }),
        button("Unfold all", (e) => { const all = document.querySelectorAll(".ag-log details"), open = [...all].some((d) => !d.open); for (const d of all) d.open = open; e.currentTarget.textContent = open ? "Fold all" : "Unfold all"; }, "Show every tool’s input and output in full", "b-ghost"),
        button("Newest", () => { box._stick = true; box.scrollTop = box.scrollHeight; }, "Go to the newest line and stay there", "b-ghost", "sort")), box));
  }
  function paintCard(node) {
    const { task: id, agent } = node.dataset, a = agentsOf.get(id)?.get(agent), head = node.querySelector(".d-head");
    const s = a ? stateOf(a) : STATE.interrupted, key = JSON.stringify([a, renderTasksById.get(id)?.title, modelsRev]);
    if (head._key !== key) {
      head._key = key; node.dataset.status = !a ? "done" : a.state === "running" ? "running" : a.state === "failed" ? "needs-input" : "done";
      if (a) node.dataset.provider = a.provider;
      keepFocus(() => head.replaceChildren(
        el("div", { cls: "ag-crumbs", attr: { role: "navigation" }, ariaLabel: "Who started it" }, crumbs(id, agent)),
        el("h2", { cls: "d-title", text: a?.title || "This agent is no longer there" }),
        ...(a ? [el("div", { cls: "d-meta" }, el("span", { cls: `pill ${s.cls}`, title: s.tip || s.word }, icon(s.icon), s.word), a.group ? null : agentTag({ provider: a.provider, model: a.model || "", effort: a.effort || "" }, "short"), el("div", { cls: "chips" }, [a.cli ? "Command" : (memberRoleLabel(a) || a.role), a.swarm_task ? clipLine(a.swarm_task, 48) : "", a.steps != null && !a.group ? plural(a.steps, "step") : ""].filter(Boolean).map((c) => chipEl(c))), tookEl(a)), (a.state === "running" || a.swarm_phase === "working") && a.doing ? el("p", { cls: "ln live" }, el("span", { text: a.doing })) : null] : []).filter(Boolean)));
    }
    node.querySelector(".ag-work").hidden = !!a && !a.record; paintLog(node.querySelector(".ag-log"), id, agent);
  }
  const more = (e) => (e.size ? el("button", { type: "button", cls: "link", text: `Show all ${e.size.toLocaleString()} characters`, title: "Read all of it", onclick: () => { if (!log) return; send("agentEntry", { id: Number(log.key.split(":")[0]), agent: log.key.slice(log.key.indexOf(":") + 1), o: e.o, i: e.i }); } }) : null);
  const said = (e, cls = "") => el("div", { cls: `ag-text${e.error ? " err" : ""}${cls}` }, el("span", { text: e.text }), e.size ? "… " : null, more(e));
  const timeEl = (e) => (e.at ? el("time", { text: clock(e.at * 1000), title: stamp(e.at * 1000) }) : null);
  const firstLine = (t) => (t || "").split("\n").find((l) => l.trim())?.trim().slice(0, 240) || "";
  const foldEl = (key, cls, head, ...body) => withToggle(el("details", { cls: `ag-e ${cls}` }, el("summary", {}, head), body), openCalls, key);
  function partEl(p) {
    if (p.tool) {
      const e = p.tool, bad = p.results.some((r) => r.error), first = firstLine(e.text).replace(/^(command|CommandLine|file_path|TargetFile|pattern|query|url|description): /, "");
      return foldEl(p.key, `ag-tool${bad ? " err" : ""}`, [icon(bad ? "alert" : "term"), el("b", { text: e.name || "tool" }), el("span", { cls: "ag-arg", text: first }), p.results.length ? null : el("span", { cls: "ag-wait", text: "no answer yet" }), timeEl(e)], said(e, " ag-in"), p.ran.map((r) => said(r, " ag-in")), p.results.map((r) => said(r, " ag-out")));
    }
    const e = p.one;
    if (e.kind === "thinking") return foldEl(p.key, "ag-think", [icon("sparkle"), el("span", { cls: "ag-arg", text: firstLine(e.text) }), timeEl(e)], said(e));
    const name = e.kind === "prompt" && e.name ? `Told by ${e.name}` : LABEL[e.kind] ?? "";
    return el("div", { cls: `ag-e ag-${e.kind}${e.error ? " err" : ""}` }, name || e.at ? el("div", { cls: "ag-who" }, el("b", { text: name }), timeEl(e)) : null, said(e));
  }
  const entrySig = (e) => `${e._r || 0}:${e.error ? 1 : 0}:${e.name || ""}:${e.size || 0}:${e.text ? e.text.length : 0}`;
  const partSig = (p) => (p.tool ? `${entrySig(p.tool)}|${p.ran.map(entrySig).join(",")}|${p.results.map(entrySig).join(",")}` : entrySig(p.one));
  function paintLog(box, id, agent) {
    if (!log || log.key !== `${id}:${agent}`) return;
    if (!box._list) { box._top = el("div", { cls: "ag-top" }); box._list = el("div", { cls: "ag-list" }); box.replaceChildren(box._top, box._list); }
    const key = `${log.rev}:${log.waiting}:${log.ready}`; if (box._key === key) return;
    box._key = key;
    const first = box._first, anchorNode = !box._stick && first ? box._list._rk?.get(first)?.node : null;
    const anchorTop = anchorNode && anchorNode.isConnected ? anchorNode.getBoundingClientRect().top : null;
    const parts = pair((log.ordered || inOrder(log.entries)).filter((e) => e.text || e.kind === "tool" || e.kind === "result"));
    const note = log.error || (!log.ready ? "Reading its record…" : !parts.length ? "It has written nothing yet." : "");
    box._top.replaceChildren(...[note ? el("p", { cls: log.error ? "ln err" : "muted", text: note }) : null, log.ready && !log.whole && parts.length ? button(log.waiting ? "Reading…" : "Show earlier", () => { if (!log.waiting && !log.whole) { log.waiting = true; send("agentBefore", { id: Number(id), agent, o: log.from }); later(); } }, "Read further back in its record", "b-sec", "up") : null].filter(Boolean));
    reconcileKeyed(box._list, parts, (p) => p.key, partSig, partEl);
    box._first = parts[0]?.key;
    if (box._stick) box.scrollTop = box.scrollHeight;
    else if (anchorNode && anchorTop !== null && anchorNode.isConnected) box.scrollTop += anchorNode.getBoundingClientRect().top - anchorTop;
  }
  function paint() {
    if (state.mode !== "board") return;
    if (view && !viewed()) leave();
    const want = view ? `${view.id}:${view.agent}` : "";
    if (want !== asked) { asked = want; send("agentOpen", view ? { id: Number(view.id), agent: view.agent } : {}); }
    if (agentsOf.size || swarmsOf.size || renderKidsByParent.size || anyTaskHasSwarm() || anyShown) {
      anyShown = true;
      for (const n of boardRoot.querySelectorAll("[data-agents]")) paintStrip(n);
      if (!agentsOf.size && !swarmsOf.size && !renderKidsByParent.size && !anyTaskHasSwarm()) anyShown = false;
    }
    if (boardUi.sel) {
      for (const n of boardRoot.querySelectorAll("[data-swarm-panel]")) paintSwarmPanel(n);
      for (const n of boardRoot.querySelectorAll("[data-agents-tree]")) paintTree(n);
    }
    paintProcs();
    if (view) for (const n of boardRoot.querySelectorAll(".ag-card")) paintCard(n);
  }
  const tick = () => { if (document.hidden || !(anyRunning || procTicks)) return; const now = Date.now() / 1000; for (const n of boardRoot.querySelectorAll("[data-ag-since]")) setText(n, duration(now - Number(n.dataset.agSince))); };
  root.BoardAgents = { ...pure, receive, reset, prune, flushDeferred, paint, tick, strip, procSection, watchProcs, section, card, sig, leave, show, has, hasRunning, runningCount, get runningRev() { return runningRev; }, hasSwarm, hasNonSwarm, swarmSig };
})(typeof globalThis !== "undefined" ? globalThis : this);
