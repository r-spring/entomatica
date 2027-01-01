// The board in the theme editor: made-up tasks in every state, and an editor that answers what the page reads and does
// nothing it is asked to do. No command, agent or project is behind it, so nothing here can start, stop or change one.
window.acquireVsCodeApi = (() => {
  const now = Math.floor(Date.now() / 1000), post = (m) => window.postMessage(m, "*");
  const group = (state, attention) => (["interrupted", "failed"].includes(state) ? "needs-input"
    : ["starting", "running"].includes(state) ? (attention === "asked" ? "needs-input" : attention === "idle" ? "review" : "running") : ["review", "done"].includes(state) ? state : "queued");
  const task = (id, title, state, extra) => {
    const t = { id, title, isolated: false, state, attempt: state === "queued" ? 0 : 1, open_todos: 0, pid: null, exit_code: null, updated: now - id * 380, created: now - 9000 - id * 600, prompt: title + ".",
      provider: "", model: "", effort: "", account: "", permission: "", place: "terminal", parent: null, session: "", attention: "", line: "", stopped: false, held: false, ticket: false, unread: 0, began: null, turned: null,
      flag: "", needs: [], ready: true, checks: "", has_checks: false, ...extra };
    return { ...t, group: group(t.state, t.attention) };
  };
  const tasks = [
    task(1, "Add a search box to the help page", "running", { isolated: true, pid: 1101, provider: "claude", model: "opus", effort: "high", permission: "edits", account: "work", place: "held", held: true, attention: "working", session: "sample-1",
      prompt: "Add a search box to the help page.\nKeep it out of the way on a phone.", line: "Reading src/help/index.ts and the two tests that cover it" }),
    task(2, "Choose how dates are written", "running", { pid: 1102, provider: "codex", model: "gpt-6.2-sol", effort: "medium", permission: "ask", place: "held", held: true, attention: "asked", turned: now - 1260, line: "Asked you something",
      said: "The help pages write dates in two ways.\n\nWhich one should I use everywhere?\n- 26 December 2026\n- 2026-12-26" }),
    task(3, "Prepare the help site for launch", "review", { exit_code: 0, provider: "codex", model: "gpt-6.2-sol", effort: "medium", permission: "ask", place: "panel", goal_mode: true, created: now - 93600, isolated: true, checks: "passed", has_checks: true, open_todos: 1,
      prompt: "Shorten the welcome message, check the links and prepare the site for launch.",
      line: "Waiting for a link review.", said: "I shortened the welcome message and kept the link to the guide.\n\nThree links still point to the old page. Review task #10 before finishing." }),
    task(4, "Check the build on Linux", "queued", { provider: "grok", model: "grok-4.7", effort: "low", permission: "plan", needs: [3], ready: false, unread: 1 }),
    task(5, "Sort the list of languages", "queued", { provider: "antigravity", model: "gemini-4-neon", permission: "edits", isolated: true }),
    task(6, "Update the packages", "failed", { exit_code: 2, provider: "claude", model: "sonnet", account: "work", flag: "limited", line: "Claude stopped at the weekly limit" }),
    task(7, "Write the list of what is new", "done", { exit_code: 0, provider: "codex", line: "Listed the last twelve changes." }),
    task(8, "Fix the link in the footer", "done", { exit_code: 0, provider: "claude" }),
    task(9, "Read the tests of the help page", "running", { parent: 1, provider: "claude", model: "haiku", effort: "low", permission: "bypass", place: "held", held: true, attention: "working", pid: 1109, line: "Running the help tests" }),
    task(10, "Find every link to the old page", "review", { parent: 3, provider: "claude", model: "sonnet", exit_code: 0, checks: "failed", has_checks: true, line: "Found three links." }),
    task(11, "Make the pictures smaller", "running", { pid: 1111, provider: "grok", model: "grok-4.7", effort: "medium", permission: "bypass", place: "panel", attention: "working", line: "Working in Grok’s panel" }),
  ];
  const board = { version: 1, limit: 6, occupied: 4, tasks }, events = [];
  for (const t of tasks) for (const [kind, data, back] of [["added", "", 5400], ...(t.state === "queued" ? [] : [["state", "running", 3280], ["hook", JSON.stringify({ event: "UserPromptSubmit" }), 3200], ["hook", JSON.stringify({ event: "PostToolUse", tool: "Read" }), 2600], ["hook", JSON.stringify({ event: "PostToolUse", tool: "Edit" }), 1500]])]) events.push({ task: t.id, at: t.updated - back, kind, data });
  events.sort((a, b) => a.at - b.at).forEach((e, i) => { e.id = i + 1; });
  const usage = [["claude", [[300, 12], [10080, 64]]], ["codex", [[300, 23], [10080, 41]]], ["grok", [[10080, 58]]], ["antigravity", [[10080, 35]]]].map(([provider, windows]) => ({ provider, dir: "", accounts: [], default: true, signed_in: true, email: "you@example.com", plan: "",
    at: now - 240, asked: now - 240, windows: windows.map(([minutes, used]) => ({ minutes, used, resets: now + minutes * 30 })) }));
  const choice = (value, label, efforts = ["low", "medium", "high", "xhigh"]) => ({ value, id: value, label, efforts, ultracode: false, default: false, hidden: false });
  const permissions = [["ask", "Ask"], ["edits", "Accept edits"], ["auto", "Auto"], ["plan", "Plan"], ["bypass", "Bypass"]].map(([value, label]) => ({ value, label, about: label }));
  const own = { efforts: ["low", "medium", "high", "xhigh"], effortNames: { xhigh: "Extra high" }, panelPermission: true, permissions };
  const models = { claude: [choice("opus", "Opus"), choice("sonnet", "Sonnet"), choice("haiku", "Haiku", [])], codex: [choice("gpt-6.2-sol", "GPT-6.2 Sol"), choice("gpt-6.2-mini", "GPT-6.2 Mini")], grok: [choice("grok-4.7", "Grok 4.7")], antigravity: [choice("gemini-4-neon", "Gemini Neon")] };
  const agent = (id, parent, title, state, extra) => ({ id, parent, group: false, provider: "claude", role: "Explore", title, model: "claude-haiku-5-5", effort: null, state, doing: "", steps: 12, started: now - 900, updated: now - 20, ended: state === "running" ? null : now - 300, record: false, ...extra });
  const time = (at) => new Date(at * 1000).toTimeString().slice(0, 5), step = (back, text, n = 1) => ({ at: now - back, time: time(now - back), text, n });
  const detail = (id) => {
    const t = tasks.find((row) => row.id === Number(id)), passed = t?.checks === "passed", command = passed ? "npm test" : "npm run check-links";
    return { type: "detail", id, timeline: [step(3200, "Prompt sent"), step(2600, "Read ×9", 9), step(1500, "Edit ×3", 3), step(900, "Turn ended")], handoff: null, continued: null,
      turns: [{ id: 1, attempt: 1, at: now - 3200, prompt: t?.prompt, reply: t?.said || t?.line, replied: now - 900 }],
      activity: { tools: { Read: 9, Edit: 3, Bash: 2 }, failed: 0, files: ["src/welcome.ts", "docs/welcome.md"], agents: 1, agentsEnded: 1, prompts: 1, same: 0 },
      todos: t?.open_todos ? [{ content: "Shorten the welcome message", status: "completed" }, { content: "Review the three links in #10", status: "pending" }] : [],
      limit: null, ran: null, checks: t?.has_checks ? [command] : [], finish: null,
      results: t?.has_checks ? { at: now - 600, passed, of: 1, rev: "0a1b2c3", uncommitted: false, ran: [{ command, code: passed ? 0 : 1, ok: passed, seconds: 4.2, tail: passed ? "" : "Three links point to the old page." }] } : null };
  };
  const changes = (id) => ({ type: "changes", id, error: "", changes: { id, isolated: true, branch: "entomatica/" + id, onto: "main", has_branch: true, has_folder: true, ahead: 2, behind: 0, total: 2,
    files: [{ path: "src/welcome.ts", state: "M", added: 4, removed: 19 }, { path: "docs/welcome.md", state: "M", added: 2, removed: 6 }], loose: [] } });
  let kept;
  return () => ({
    postMessage(m) {
      if (m.type === "ready") {
        post({ type: "state", state: { mode: "board", folder: "Sample board", error: "", here: [], pushed: true, command: "99.0.0", sidebar: "", newer: "", longHorizon: true, codexPanel: "connected", claudePanel: "connected", grokPanel: "connected" } });
        post({ type: "board", trusted: true, board });
        post({ type: "codexGoal", id: 3, goal: { status: "paused", objective: "Prepare the help site for launch", timeUsedSeconds: 7800, tokensUsed: 24000, tokenBudget: 60000 } });
        post({ type: "events", events });
        post({ type: "prefs", prefs: {} });
        post({ type: "accounts", accounts: [{ name: "work", provider: "claude", dir: "" }] });
        post({ type: "models", providers: Object.fromEntries(Object.entries(models).map(([p, choices]) => [p, { at: now, choices, own }])) });
        post({ type: "limits", limits: [] });
        post({ type: "usage", usage });
        post({ type: "agents", id: 1, reset: true, gone: [], agents: [agent("a1", null, "Map the help pages", "running", { doing: "Reading src/help" }), agent("a2", "a1", "Read the index", "completed")] });
      }
      if (m.type === "detail") for (const id of m.ids || []) post(detail(id));
      if (m.type === "history") for (const id of m.ids || []) post({ type: "history", id, events: events.filter((e) => e.task === id) });
      if (m.type === "changes") post(changes(m.id));
      if (m.type === "watch") for (const id of m.ids || []) post({ type: "screen", id, text: "> Read src/help/index.ts\n> Read test/help.test.ts\n\nThe index builds the list by hand. I will add the box above it." });
    },
    getState: () => kept,
    setState(value) { kept = value; },
  });
})();
