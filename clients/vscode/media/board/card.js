// Entomatica board page, cards: what a task says about itself, what can be done with it, the open
// card and the new-task composer.
//
// The markup follows Robert's own Entomatical board (the reference snapshot in this repository,
// imported from r-spring/entomatical's development/entomatica at 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee,
// GNU GPL version 3 by its LICENSE file):
//   media/board/card.js     (statusLine, summaryOf, card and its sections, the selection action)
//   media/board/compose.js  (the composer's frame: cmp-wrap, cmp-box, cmp-grid, cmp-opts;
//                                                  inserting a handoff's prompt; a new task from a selection)
//   media/board/board.js    (asking for a previous task, and "@card " in the prompt box)
// Changed: written again for the standalone command. A card's actions are the command's own verbs,
// each sent to the editor, which asks before anything that ends a session or removes work. Plans,
// pull requests and profiles are not here. With a 0.19.0 command a held session is a real terminal
// in its open card (F89, media/card-terminal.js); otherwise its
// screen is shown read-only, with a one-line box and a few keys under it that type into the live
// session: the editor runs the command's own `type` for each. What a worktree task
// changed and how its checks went are drawn from what the command says (`changes`, and the
// `detail` line of the feed); the reference board's review evidence (card.js, reviewEvidenceView)
// is where they sit, and the markup is new. Load handoff, Previous task, Write handoff, Continue,
// open to-dos, the billing flag and the timeline use what the 0.5.0 command lists and says; the
// editor runs each command, and only after a click. A summary's context menu stands in for the
// original's, which was the editor's own menu (data-vscode-context on a summary, in
// media/board/ui.js and workspaces/kit.js, with webview/context entries in its
// package.json); here it is drawn on the page from the same buttons as More, and the markup is new.
// Review diff, Open folder in new window, Copy folder path and Generate title follow commands in
// the original's palette (task.reviewDiff, task.openWorkspace, task.generateTitle), written again:
// each is sent to the editor, Review diff shows only VS Code's own diff (no model reads it), and a
// file's name in What changed opens its diff. With a 0.9.0 command a worktree task's work can be
// brought into the project folder while it goes on (F108 there): the card says how the last time
// went, Deliver now and Deliver every… are in its menu, and New task and Edit carry the setting.
// View transcript (F215 there) and Generate title with… (F102 there) are sent to the editor, which
// builds the one and asks the choices of the other. Every menu of a card ends with Move up, Move down and
// Settings…, and a provider's pill and a lane's heading have a menu too (arrange.js). Each part of
// an open card is shown, collapsed or hidden as Controls sets it for this board (the idea of F130
// there, where it was a setting for each part in VS Code).
const PLACE_WORDS ={ terminal: "This terminal", held: "Keeps running", panel: "Claude’s panel" };
// A panel task opens in its own agent's panel: Claude's, or with a 0.13.0 command Antigravity's,
// whose conversation this window starts, follows and shows in a tab of the task's own (F131, F220).
// With a 0.15.0 command Codex's too, whose conversation runs in the Codex extension's own panel,
// owned for the board by `entomatica panel ID --window` and opened by this window.
const panelName = (t) => (t.provider === "antigravity" ? "Antigravity’s panel" : t.provider === "codex" ? "Codex’s panel" : t.provider === "grok" ? "Grok’s panel" : "Claude’s panel");
const placeWords = (t) => (t.place === "panel" ? panelName(t) : PLACE_WORDS[t.place] || t.place);
const agyPanels = () => commandAtLeast("0.13.0");
const codexPanels = () => commandAtLeast("0.15.0");
// An Antigravity task whose conversation runs in Antigravity's panel now.
const agyLive = (t) => t.provider === "antigravity" && t.place === "panel" && isRunning(t) && !t.ticket;
// A Codex task whose conversation runs in Codex's panel now.
const codexPanelTask = (t) => t.provider === "codex" && t.place === "panel" && codexPanels();
const codexLive = (t) => codexPanelTask(t) && isRunning(t) && !t.ticket;
// Grok's own panel (F131), offered as Codex's is: with the same command, and once the editor says how
// Grok's panel in this window stands (extension.js, state.grokPanel).
const grokPanels = () => commandAtLeast("0.15.0") && typeof state.grokPanel === "string" && !!state.grokPanel;
const grokPanelTask = (t) => t.provider === "grok" && t.place === "panel" && grokPanels();
const grokLive = (t) => grokPanelTask(t) && isRunning(t) && !t.ticket;
// Whether Grok's panel in this window runs through entomatica-grok, with the way on. The editor
// names grok.cliPath, what it holds and what it would hold, and asks before anything changes.
function grokConnectionView() {
  const how = state.grokPanel;
  if (!how) return null;
  const line = (text, ...acts) => el("div", { className: "codex-link grok-link muted", role: "status" }, el("span", { textContent: text }), ...acts);
  if (how === "connected") return line("Grok’s panel in this window runs through entomatica-grok. ",
    button("Disconnect…", (e) => { e.stopPropagation(); send("grokDisconnect"); }, "Restore grok.cliPath to what it named before Connect. The editor says exactly what changes, for every profile on this PC, and asks first.", "b-sec"));
  if (how === "missing") return line("The Grok extension is not installed in this VS Code profile.");
  if (how === "restart") return line("grok.cliPath names entomatica-grok, but Grok in this window has not started through it yet. ",
    button("Restart extensions…", (e) => { e.stopPropagation(); send("restartExtensions"); }, "Restart every extension in this window, so that Grok starts through entomatica-grok. The editor says what that does and asks first. Terminals keep running.", "b-sec"));
  return line("Grok’s panel is not connected to Entomatica. ",
    button("Connect…", (e) => { e.stopPropagation(); send("grokConnect"); }, "Point grok.cliPath at entomatica-grok. The editor names the setting, what it holds now and what it would hold, and asks first.", "b-sec"));
}
// What the permission chosen starts a conversation in Codex's panel with: the engine's mapping
// (provider::codex_limits, the owner's permission_note), in words.
function codexPermissionWords(permission) {
  const start = permission === "bypass" ? "It starts with approval policy never and full access (danger-full-access)"
    : permission === "edits" ? "It starts with approval policy on-request and a sandbox that may write in its folder (workspace-write)"
    : permission === "auto" ? "It starts with approval policy on-request, a sandbox that may write in its folder (workspace-write), and Codex’s own reviewer, which answers the approvals it judges safe"
    : permission === "ask" || permission === "plan" ? "It starts with approval policy on-request and a read-only sandbox"
    : "It starts with Codex’s own approval policy and sandbox";
  return `${start}. You answer ${permission === "auto" ? "the other approvals and its questions" : "its approvals and questions"} yourself, in Codex’s panel. It uses this window’s Codex sign-in.`;
}
// Whether Codex's panel in this window runs through entomatica-codex, as the editor reads it
// (extension.js, codexPanelState), with the way on. The editor asks before anything changes.
function codexConnectionView() {
  const how = state.codexPanel;
  if (!how) return null;
  const line = (text, ...acts) => el("div", { className: "codex-link muted", role: "status" }, el("span", { textContent: text }), ...acts);
  if (how === "connected") return line("Codex’s panel in this window runs through entomatica-codex.");
  if (how === "missing") return line("The Codex extension is not installed in this VS Code profile.");
  if (how === "restart") return line("chatgpt.cliExecutable names entomatica-codex, but Codex in this window has not started through it yet. ",
    button("Restart extensions…", (e) => { e.stopPropagation(); send("restartExtensions"); }, "Restart every extension in this window, so that Codex starts through entomatica-codex. The editor says what that does and asks first. Terminals keep running.", "b-sec"));
  return line("Codex’s panel is not connected to Entomatica. ",
    button("Connect…", (e) => { e.stopPropagation(); send("codexConnect"); }, "Point chatgpt.cliExecutable at entomatica-codex. The editor says exactly what changes, for every profile on this PC, and asks first.", "b-sec"));
}
const isRunning = (t) => t.state === "running" || t.state === "starting";
// A task whose session may still be there: one running, or one whose terminal went away.
const inSession = (t) => isRunning(t) || t.state === "interrupted";
// With a 0.14.0 command: Stop wherever a task runs, Rename while it runs, Mark done from Queued and
// Failed, and a closed terminal whose task the command ends and moves to Review by itself.
const stopsAnywhere = () => commandAtLeast("0.14.0");
// A running task whose terminal in this window closed a moment ago: the command is recording its end.
const closingNow = (t) => isRunning(t) && renderClosingSet.has(t.id);
const freeSlot = () => state.occupied < state.limit;
// What the board has noticed about a session, in the command's own words (src/view.rs, flag). It is
// only ever shown: nothing is answered, stopped or started because of it.
const FLAG_WORDS = {
  unstarted: ["No word yet", "No word from the session since it started. It may be waiting at a question of its own: look at its terminal"],
  quiet: ["Quiet", "Working, and nothing reported for ten minutes"],
  repeating: ["Repeating", "The same call five times in a row"],
  limited: ["Usage limit", "Stopped at a usage limit"],
  billing: ["Billing problem", "Stopped at a billing problem"],
};
// ---- A scheduled start and what a task moved (0.16.0) ---------------------------------------------
// After the original app's F173 and F51 (docs/parity/FEATURES.md: "Schedule
// after reset", "Cancel schedule", "Account usage moved {}{}." and its tooltip; Robert's own
// Entomatical, r-spring/entomatical development/entomatica at 1a7e7f0, GNU GPL v3). Changed: the
// schedule, its reset and the figures are the command's own (a task's `schedule` and `usage`), the
// words follow what `entomatica show` prints, Start at a time… is new, and the window, not a timer of
// the extension's own board, takes the start once its time has come.
const scheduledNow = (t) => t.state === "queued" && !!t.schedule && scheduling();
function scheduleWords(t) {
  const s = t.schedule;
  return s ? `Starts after ${commandTime(s.at)}${s.how === "after-reset" && s.why ? `, ${s.why}${s.called ? ` of ${s.called}` : ""}` : ""}` : "";
}
// Why this window left a scheduled start whose time has come for the person, as the editor said it.
const scheduleHeldWhy = (t) => (typeof state.scheduleHeld?.[t.id] === "string" ? state.scheduleHeld[t.id] : "");
const scheduleDue = (t) => !!t.schedule && (t.schedule.due || t.schedule.at <= Date.now());
const USAGE_TIP = "Percentage points of the sign-in’s usage windows between the start and the end of this task’s runs, read within 15 minutes of each. Other sessions on the same sign-in count too.";
const USAGE_HOW = "To get figures, turn on reading by itself in Settings (Entomatica › Usage: Refresh Minutes, above 0), or press Refresh in Accounts around a task’s start and its end.";
const pointsWord = (p) => { const v = Math.round(p * 10) / 10; return `+${v} ${v === 1 ? "pt" : "pts"}`; };
// The line `entomatica show ID` prints for what a task's sessions moved, in the same words. None for
// a task with no runs.
function taskUsageLine(t) {
  const u = t.usage;
  if (!u || !scheduling() || !boardControlVisible("cardUsage")) return null;
  const how = state.readsItself ? USAGE_TIP : `${USAGE_TIP} ${USAGE_HOW}`, parts = [];
  let partial = false;
  for (const w of u.windows) {
    if (w.points !== null) parts.push(`${pointsWord(w.points)} ${w.window}${w.reset ? " (and a reset during the task)" : ""}`);
    else if (w.reset) parts.push(`${w.window}: reset during the task`);
    if (w.unknown) partial = true;
  }
  if (u.unknown >= u.runs || !parts.length) return { text: "Account usage: unknown", title: `No reading of its sign-in was taken within 15 min before a run started and after it ended. ${how}` };
  let text = `Account usage moved ${parts.join(" · ")}${u.open ? " so far" : ""}.`;
  if (u.unknown) text += ` ${u.unknown} of ${u.runs} runs had no reading within 15 min of its start or end, so this is a part.`;
  else if (partial) text += " A window was not in the readings at both ends of every run, so its figure is a part.";
  return { text, title: u.unknown || partial ? how : USAGE_TIP };
}
// ---- Delegation with limits (0.17.0) ----------------------------------------------------------------
// After the original app's F117 and F189 (docs/parity/FEATURES.md: "Allow
// delegation" in a card's menu, its limits on open, total and depth tasks, and the record of what a
// coordinator did; Robert's own Entomatical, r-spring/entomatical development/entomatica at 1a7e7f0,
// GNU GPL v3). Changed: the original dropped its menu item on 10 December 2026 and lets every card
// control its subcards from the first one; here the person gives the grant explicitly, in a form
// that shows every limit before he allows it, the command keeps it and its record, and the editor
// runs `delegate` only on his Allow, or on his yes to Take back. The chip, the Details row, the line
// of a task opened under a grant and the Delegation fold are new, and only show what the command says.
const DELEGATE_ABOUT = "Lets this task’s session start, stop, edit and close the tasks it opens, and those they open, within these limits. Each thing it does is recorded on both tasks. You can take it back at any time.";
const DELEGATE_MORE = "Its session is told when you allow it. The tasks it starts run in a terminal that keeps running, or in their own panel, where you can watch and stop them. A task you add yourself counts against none of these limits, and none of them keeps you from starting a task.";
const DELEGATION_MOST = 40;
// Allow delegation…: a task with an agent, not done, holding no grant and not opened under one.
const mayAllowDelegation = (t) => delegating() && !!PROVIDER_NAMES[t.provider] && t.state !== "done" && !t.delegation && !t.delegatedUnder;
const holdsDelegation = (t) => delegating() && !!t.delegation;
const openedUnder = (t) => delegating() && !!t.openedBy && !!t.delegatedUnder;
// "2 of 4 open, 2 of 100 opened in all, 0 of 3 running, 1 of 4 levels deep".
function delegationUse(d) {
  return `${d.used.open} of ${d.open} open, ${d.used.total} of ${d.total} opened in all, ${d.used.running} of ${d.running} running, ${d.used.depth} of ${d.depth} ${d.depth === 1 ? "level" : "levels"} deep`;
}
const delegationGiven = (d) => (d.since ? `Given ${stamp(d.since)}.` : "");
function delegationChip(t) {
  if (!holdsDelegation(t)) return null;
  const d = t.delegation;
  return chipEl(`Delegates ${d.used.open}/${d.open}`, "", `${delegationUse(d)}. ${delegationGiven(d)} Its session may start, stop, edit and close the tasks it opens, and those they open.`.replace(/\s+/g, " ").trim());
}
// "Opened by #3 under #1's delegation", or "under its delegation" when they are the same task.
function openedUnderWords(t) {
  return `Opened by #${t.openedBy} under ${t.openedBy === t.delegatedUnder ? "its" : `#${t.delegatedUnder}’s`} delegation`;
}
function openedUnderChip(t) {
  return openedUnder(t) ? chipEl(`Opened by #${t.openedBy}`, "", `${openedUnderWords(t)}. Its session opened it; what it did to this task is on both tasks’ records.`) : null;
}
// A task's number that opens its card when it is on the board, and is only said when it is gone.
function taskNumberLink(id) {
  const k = renderTasksById.get(String(id));
  if (!k) return el("span", { textContent: `#${id}`, title: `Task #${id} is no longer on the board` });
  return el("button", { type: "button", className: "link deleg-n", textContent: `#${id}`, title: `Open #${id} ${k.title}`, onclick: (e) => { e.stopPropagation(); openCard(k.id); } });
}
function openedUnderParts(t) {
  return ["Opened by ", taskNumberLink(t.openedBy), " under ", ...(t.openedBy === t.delegatedUnder ? ["its"] : [taskNumberLink(t.delegatedUnder), "’s"]), " delegation"];
}
// On the open card, where its parent is said.
const openedUnderLine = (t) => (openedUnder(t) ? el("p", { className: "deleg-by muted", title: openedUnderWords(t) }, ...openedUnderParts(t)) : null);
function changeDelegationButton(t, label = "Change limits…") {
  return button(label, (e) => { e.stopPropagation(); const live = renderTasksById.get(t.id); if (live && holdsDelegation(live)) openDelegationForm(live); },
    "Open the form with its present limits. Nothing changes until you press Allow.", "b-sec");
}
const takeBackDelegationButton = (t, label = "Take back…") => taskAction(t, label, "delegateOff",
  "Take back what this task’s session may do to the tasks it opened. The tasks it opened stay as they are. You confirm first.");
// The form: the whole grant before it is given, each limit with its default. Allow sends the four
// numbers to the editor, which runs `delegate`; Cancel, Escape or closing it sends nothing.
function openDelegationForm(t) {
  const d = holdsDelegation(t) ? t.delegation : null, limit = Math.max(1, Number(state.limit) || 1);
  const box = (key, label, value, hint, max) => {
    const input = el("input", { type: "number", min: "1", step: "1", value: String(value), ariaLabel: label, ...(max ? { max: String(max) } : {}), data: { limit: key } });
    return { key, label, input, node: field(label, input, el("p", { className: "muted", textContent: hint })) };
  };
  const boxes = [
    box("open", "Open at once", d ? d.open : 4, "Tasks it opened that are not done yet. Default 4."),
    box("total", "Opened in all", d ? d.total : 100, "Every task it opens while it holds this grant, done ones too. Default 100."),
    box("depth", "Levels deep", d ? d.depth : 4, "A task it opens is 1 level deep, and one that task opens is 2. At most 8. Default 4.", 8),
    box("running", "Running at once", d ? Math.min(d.running || limit, limit) : limit, `Tasks it opened that run at the same time. The board’s limit is ${limit}, which is also the most it can be. Default ${limit}.`, limit),
  ];
  const dlg = el("dialog", { className: "vs ea-dialog deleg-form", ariaLabel: d ? `Change the delegation of ${t.title}` : `Allow ${t.title} to delegate` });
  const problem = el("p", { className: "ln err", role: "alert", hidden: true });
  const allow = button("Allow", () => {
    const limits = {};
    for (const b of boxes) {
      const text = b.input.value.trim();
      if (!/^\d{1,9}$/.test(text) || Number(text) < 1) { problem.textContent = `${b.label} must be a whole number above 0.`; problem.hidden = false; b.input.focus(); return; }
      limits[b.key] = Number(text);
    }
    dlg.close();
    send("delegateForm", { id: t.n, ...limits });
  }, d ? "Change its limits to these. The command answers with what it allows now." : "Give this grant. The command answers with what it allows.", "b-pri");
  dlg.append(el("div", { className: "row" }, el("h2", { textContent: d ? `Change #${t.id}’s delegation` : `Allow #${t.id} to delegate` }), el("span", { className: "sp" }),
    button("Cancel", () => dlg.close(), "Close this form. Nothing changes.", "b-sec"), allow),
    el("p", { className: "deleg-about", textContent: DELEGATE_ABOUT }),
    ...(d ? [el("p", { className: "muted", textContent: `Now: ${delegationUse(d)}. ${delegationGiven(d)}`.trim() })] : []),
    el("div", { className: "form deleg-limits" }, ...boxes.map((b) => b.node)),
    problem,
    el("p", { className: "muted", textContent: DELEGATE_MORE }));
  dlg.addEventListener("keydown", (e) => { if (e.key === "Enter" && e.target?.matches?.("input")) { e.preventDefault(); allow.click(); } });
  dlg.addEventListener("close", () => dlg.remove(), { once: true });
  openDialog(dlg); boxes[0].input.focus(); boxes[0].input.select();
}
// The Details row: what the grant allows and how much is used, with Change limits… and Take back…;
// or, for a task opened under one, who opened it.
function delegationFacts(t) {
  if (holdsDelegation(t)) return ["Delegation", `${delegationUse(t.delegation)}. ${delegationGiven(t.delegation)}`.trim(), "What its session may do to the tasks it opens. Only you give, change or take back this grant."];
  if (openedUnder(t)) return ["Delegation", el("span", {}, ...openedUnderParts(t)), openedUnderWords(t)];
  return null;
}
const delegationActs = (t) => (holdsDelegation(t) ? el("div", { className: "acts deleg-acts" }, changeDelegationButton(t), takeBackDelegationButton(t)) : null);
// Who did what under a grant, or to a task opened under one: the command's record (`show ID --json`,
// detail.delegation_log), newest first. Read when the card opens, and again when the grant changes
// or the feed shows a new delegation event for it.
const delegationRevs = new Map(), delegationAsked = new Map(), openDelegationLogs = new Set();
function takeDelegationLog(m) {
  const id = String(m.id);
  state = { ...state, delegationLogs: { ...state.delegationLogs, [id]: { log: Array.isArray(m.log) ? m.log : null, error: typeof m.error === "string" ? m.error : "" } } };
  delegationRevs.set(id, (delegationRevs.get(id) || 0) + 1);
}
function askDelegationLog(t) {
  const key = [JSON.stringify(t.delegation), t.delegatedUnder, delegationSeen.get(t.id) || 0].join(":");
  if (delegationAsked.get(t.id) === key) return;
  delegationAsked.set(t.id, key);
  send("delegationLog", { id: t.n });
}
function delegationLogView(t) {
  if (!delegating()) return null;
  askDelegationLog(t);
  const got = state.delegationLogs?.[t.id];
  const rows = Array.isArray(got?.log) ? got.log.filter((x) => x && typeof x.text === "string" && x.text.trim()) : [];
  if (!rows.length) return null;
  const shown = rows.slice().reverse().slice(0, DELEGATION_MOST);
  const when = (x) => (Number.isFinite(x.at) && x.at > 0 ? commandTime(x.at * 1000) : "");
  return withToggle(el("details", { className: "timeline-sec deleg-sec" },
    el("summary", { textContent: `Delegation (${rows.length})`, title: "What was done under a grant of delegation, or to this task under one, and who did it: newest first" }),
    rows.length > DELEGATION_MOST ? el("p", { className: "muted", textContent: `The newest ${DELEGATION_MOST} of ${rows.length}.` }) : null,
    el("div", { className: "timeline", role: "list", ariaLabel: "Delegation, newest first" }, ...shown.map((x) => el("div", { role: "listitem",
      textContent: `${when(x)}  ${x.text.trim()} · by ${delegationWho(Number.isInteger(x.by) && x.by > 0 ? x.by : null)}`, title: Number.isFinite(x.at) ? stamp(x.at * 1000) : "" })))),
  openDelegationLogs, t.id);
}
// ---- A turn that left work running (0.18.0) ---------------------------------------------------------
// After the original app's F135 and F208 (src/status-line.ts formatCompactDuration,
// formatLiveHeartbeat and LiveHeartbeat; media/board/card.js heartbeatText and paintLiveSeconds, with
// ui.js and shell.js repainting the live line each second; docs/parity/FEATURES.md;
// Robert's own Entomatical, r-spring/entomatical development/entomatica at 1a7e7f0, GNU GPL v3).
// Changed: the figures are the command's (a task's `background`), not the extension's own terminals
// and transcripts; `cmd` counts from the end of the turn, which is when the command learns of the
// commands; the line before the figures is the command's own; the tooltip and the open card's row
// say in sentences when it goes to Review, and are new. Each second only text and a title change in
// place (paintBackground, called from paintLive in ui.js): no card is rebuilt.
function compactDur(ms) {
  const totalSec = Math.max(0, Math.floor(ms / 1000));
  if (totalSec < 60) return `${totalSec}s`;
  const totalMin = Math.floor(totalSec / 60), sec = totalSec % 60;
  if (totalMin < 60) return sec ? `${totalMin}m${sec}s` : `${totalMin}m`;
  const hr = Math.floor(totalMin / 60), min = totalMin % 60;
  return min ? `${hr}h${min}m` : `${hr}h`;
}
// "cmd 4m12s · output 3s ago · 2/3 subagents".
function backgroundFigures(b, now = Date.now()) {
  if (!b) return "";
  const parts = [];
  if (b.commands > 0) {
    parts.push(`cmd ${compactDur(now - b.since)}`);
    if (b.output) parts.push(`output ${compactDur(now - b.output)} ago`);
  }
  if (b.agentsStarted > 0) parts.push(`${b.agentsStopped}/${b.agentsStarted} subagents`);
  return parts.join(" · ");
}
const BACKGROUND_WAITS = "Waiting on work its turn left running";
const waitsWords = (t) => (t.line || "").split("\n")[0].trim() || t.background?.waits || BACKGROUND_WAITS;
// "waiting on 2 background commands" from the command's "Waiting on 2 background commands".
const waitsLower = (w) => (/^Waiting /.test(w) ? "w" + w.slice(1) : `waiting: ${w}`);
// Full sentences: that its turn ended and when, what it waits on, its commands' output, its
// sub-agents, and when it goes to Review at the latest.
function backgroundSentences(b, waits, now = Date.now()) {
  const ago = (ms) => liveAgo(ms).replace(/^0 s$/, "a moment");
  const out = [`Its turn ended at ${commandTime(b.since, now)}, ${ago(b.since)} ago, and it is ${waitsLower(waits)}.`];
  if (b.commands > 0) out.push(b.output ? `A background command last wrote output at ${commandTime(b.output, now)}, ${ago(b.output)} ago.` : "No output of its background commands has been found.");
  if (b.agentsStarted > 0) {
    out.push(`${b.agentsStopped} of ${b.agentsStarted} ${b.agentsStarted === 1 ? "sub-agent has" : "sub-agents have"} stopped${b.agentsHeard ? `; one was last heard from at ${commandTime(b.agentsHeard, now)}, ${ago(b.agentsHeard)} ago` : ""}.`);
  }
  if (b.until) out.push(`Its commands keep it in Running until ${commandTime(b.until, now)} at the latest, and it goes to Review sooner when they end or write nothing for 30 minutes.`);
  else if (b.agentsOpen > 0) out.push(`A sub-agent keeps it in Running for as long as it is heard from, with no latest time: it goes to Review when its sub-agents stop or say nothing for 15 minutes.`);
  return out.join(" ");
}
// The data a repainted node reads: the figures, the sentences, or the sentences as its title.
const backgroundData = (t, form) => ({ bg: JSON.stringify({ ...t.background, waits: waitsWords(t) }), bgForm: form });
function paintBackground(root) {
  const now = Date.now();
  for (const node of root.querySelectorAll("[data-bg]")) {
    let b; try { b = JSON.parse(node.dataset.bg); } catch { continue; }
    if (!b || !Number.isFinite(b.since)) continue;
    const form = node.dataset.bgForm;
    if (form === "figures") {
      const figures = backgroundFigures(b, now);
      setText(node, figures ? `· ${figures}` : "");
      const p = node.closest("p.ln");
      if (p) setAttr(p, "title", backgroundSentences(b, b.waits, now));
    } else if (form === "sentences") setText(node, backgroundSentences(b, b.waits, now));
  }
}
// The line on a card: the command's words, then the figures, with the working dot.
function backgroundLine(t) {
  const text = waitsWords(t);
  return { text, kind: "live", title: t.background ? backgroundSentences(t.background, text) : `${text}. Its turn ended with work still running, and it goes to Review when that work ends.`, bg: t.background ? t : null };
}
// The open card's Details row: why it is still in Running, and until when.
function backgroundFacts(t) {
  if (!heldForWork(t)) return null;
  const why = "Why it is still in Running: its turn ended with work still running. Nothing here stops it or moves it.";
  if (!t.background) return ["Still in Running", `Its turn ended, and it is ${waitsLower(waitsWords(t))}.`, why];
  return ["Still in Running", el("span", { textContent: backgroundSentences(t.background, waitsWords(t)), data: backgroundData(t, "sentences") }), why];
}
// The provider's own words for a limit or a billing problem, when an open card has them.
const limitText = (t) => { const limit = detailOf(t)?.limit; return typeof limit?.text === "string" && limit.text.trim() ? limit.text.trim() : ""; };
// A task that has run carries on in a new conversation when its next run is the one Continue set up.
function continuedNext(t) {
  const c = detailOf(t)?.continued;
  return handing() && t.state === "queued" && c && typeof c === "object" && c.attempt === t.runs + 1 ? c : null;
}
const docName = (path) => (typeof path === "string" && path ? path.split(/[\\/]/).pop() : "");
const numbered = (ids) => ids.map((n) => "#" + n).join(", ");
const plural = (n, one, many = one + "s") => `${n} ${n === 1 ? one : many}`;
// The tasks a queued task still waits for. Those already done, or deleted, no longer hold it back.
function waitsFor(t) {
  const open = t.needs.filter((n) => { const k = renderTasksById.get(String(n)); return k && k.state !== "done"; });
  return open.length ? open : t.needs;
}
const waiting = (t) => t.state === "queued" && !t.ready;
// "3, 5" or "#3 #5" as task numbers. Null when something in it is not one.
function pageTaskList(text) {
  const parts = String(text || "").split(/[\s,]+/).filter(Boolean).map((p) => p.replace(/^#/, ""));
  if (!parts.every((p) => /^[1-9]\d{0,8}$/.test(p))) return null;
  return [...new Set(parts.map(Number))];
}
// A task's checks, one command a line, within the command's own limits. Null when over them.
function pageCheckList(text) {
  const lines = String(text || "").split(/\r?\n/).map((l) => l.trim()).filter(Boolean);
  return lines.length <= 20 && lines.every((l) => l.length <= 2000) ? lines : null;
}
const hasChecks = (t) => t.hasChecks || (detailOf(t)?.checks || []).length > 0;

function statusLine(t) {
  const line = (kind, text, title = text) => ({ text, kind, title });
  const finStage = state.finishing?.[t.id];
  if (finStage) return line("live", `Finishing: ${finStage}`, `Finish in progress: ${finStage}`);
  const said = (t.line || "").split("\n")[0];
  if (t.state === "interrupted") return line("warn", "Its terminal went away", "Its terminal went away. The program may still be running. Check before you confirm.");
  if (t.state === "failed") return line("err", t.exitCode == null ? "It could not start, or ended without an exit code" : `Ended with exit code ${t.exitCode}`);
  if (closingNow(t)) return line("plain", "Its terminal was closed: ending its program…", "Its terminal was closed. The command ends its program and what it started, and the task moves to Review within a few seconds.");
  if (isRunning(t)) {
    if (t.ticket) return line("warn", `Waiting for ${t.place === "panel" ? panelName(t) : "its panel"} to open it`);
    if (t.attention === "asked") return line("warn", said || "Waiting for your answer", t.line || "Waiting for your answer");
    if (t.attention === "idle") return line("plain", said || "Turn ended", t.line || "Turn ended");
    // Kept in Running by work its turn left running (0.18.0): what it waits on, and its figures.
    if (heldForWork(t)) return backgroundLine(t);
    if (t.state === "starting") return line("plain", "Starting…");
    // With how long ago it said so, counting by the second (F171).
    if (said) return { ...line("live", said, t.line), at: t.updatedAt };
    if (t.held || renderOwnSet.has(t.id)) return line("live", "Working");
    return line("plain", t.place === "panel" ? `Running in ${panelName(t)}` : "Running in a terminal outside this window");
  }
  if (t.status === "review") return line("plain", said || "Turn ended", t.line || "Turn ended");
  // A start the person scheduled (0.16.0), with what it still waits for.
  if (scheduledNow(t)) {
    const words = scheduleWords(t), held = scheduleHeldWhy(t), also = waiting(t) ? ` · waits for ${numbered(waitsFor(t))}` : "";
    if (held) return line("warn", `${words} · waits for your Start`, `Its time has come, but ${held} It waits for your Start, and its schedule is kept.`);
    if (scheduleDue(t)) return line("plain", `${words} · its time has come${also}`, `${words}; its time has come, and an editor window with this board open starts it when a slot is free.`);
    return line("plain", words + also, `${words}. An editor window with this board open starts it by itself then, once a slot is free. Start stays available.`);
  }
  if (waiting(t)) return line("plain", `Waits for ${numbered(waitsFor(t))}`, "It can start once each of these is done");
  if (t.status === "queued") return line("plain", t.unread ? `Not started · ${t.unread} message${t.unread === 1 ? "" : "s"} waiting` : "Not started");
  return line("plain", said || "Finished", t.line || "Finished");
}

function taskAction(t, label, type, title, kind = "b-sec", iconName, extra) {
  const b = button(label, (e) => { e.stopPropagation(); send(type, { id: t.n, ...extra }); }, title, kind, iconName);
  b.dataset.cardAction = type; b.dataset.focusKey = `act:${t.id}:${label}`;
  return b;
}
function startHint(t) {
  if (waiting(t)) { const ids = waitsFor(t); return `It waits for ${numbered(ids)}, and can start once ${ids.length === 1 ? "that task is" : "they are"} done`; }
  if (!state.trusted && t.provider) return "This board is not trusted on this computer yet";
  if (!freeSlot()) return `All ${state.limit} slots are in use`;
  if (!t.provider) return "Choose a program and open this task’s terminal";
  if (t.place === "panel") return `Open it as a conversation in ${panelName(t)}`;
  if (t.place === "held") return "Start it in a terminal that keeps running, and show it here";
  return `Start ${providerLabel(t)} in a terminal in this window`;
}
// Stop: for a held session and a task in Antigravity's panel, and with a 0.14.0 command for a task
// in the foreground of a terminal or in Claude's panel too. Never for one still waiting for a panel
// to open it (Take back is there), nor while a closed terminal's task is being ended.
function cardStopButton(t) {
  if (!isRunning(t) || t.ticket || closingNow(t) || !(t.held || agyLive(t) || stopsAnywhere())) return null;
  const title = agyLive(t) ? `Cancel the conversation of ${t.title} in Antigravity’s panel. You confirm first.`
    : codexLive(t) ? `Interrupt the running turn of ${t.title} in Codex’s panel. It moves to Review, and nothing is committed or merged. You confirm first.`
    : grokLive(t) ? `Cancel the running turn of ${t.title} in Grok’s panel. It moves to Review, and nothing is committed or merged. You confirm first.`
    : t.held ? `End the session of ${t.title}. You confirm first.`
    : t.place === "panel" ? `End the conversation of ${t.title} in Claude’s panel and what it started. It moves to Review. You confirm first.`
    : `End the program of ${t.title} in its terminal and what it started. It moves to Review. You confirm first.`;
  const b = taskAction(t, "Stop", "stop", title, "b-danger", "stop");
  b.classList.add("danger");
  return b;
}
// Whether Show can bring a task's session forward from this window: its terminal is open here, the
// command keeps it running, or its conversation is in a panel. Focus, Focus terminal and Open panel
// are offered by this rule, and a click on a card goes by it too (activateCard, bar.js).
const showsSession = (t) => renderOwnSet.has(t.id) || (isRunning(t) && !t.ticket && (!!t.held || (t.place === "panel" && !!t.sessionId)));
// What can be done with a task. `main` is what a summary shows, `rest` is what the open card adds.
function cardActions(t, full) {
  const main = [], card = [], rest = [], asks = isRunning(t) && t.attention === "asked", lead = asks ? "b-pri" : "b-sec";
  const resumeBtn = (kind = "b-sec") => {
    const label = t.runs >= 1 ? "Resume" : "Start again";
    const tip = !state.trusted ? "This board is not trusted on this computer yet"
      : !freeSlot() ? `All ${state.limit} slots are in use`
      : t.runs >= 1 ? `Resume this conversation right now in ${placeWords(t)}.`
      : `Start this task right now in ${placeWords(t)}.`;
    const b = taskAction(t, label, "resume", tip, kind);
    b.disabled = !freeSlot() || !state.trusted;
    return b;
  };
  const returnToQueue = () => taskAction(t, "Return to queue", "requeue", "Move back to Queued without starting it yet. Its next start resumes the same conversation.");
  if (t.state === "queued") {
    const start = taskAction(t, "Start", "start", startHint(t) + (scheduledNow(t) ? ". Starting it now cancels its scheduled start" : ""), "b-pri");
    start.disabled = !freeSlot() || (!state.trusted && !!t.provider) || waiting(t);
    main.push(start);
    // With a 0.16.0 command, for a task with an agent: a start by itself after its sign-in's next
    // reset or at a time he types, and Cancel schedule once one is set. Start stays as it was.
    if (scheduling() && PROVIDER_NAMES[t.provider] && boardControlVisible("scheduleReset")) {
      if (t.schedule) main.push(taskAction(t, "Cancel schedule", "schedule", "Cancel its scheduled start. It stays queued, and Start works as before.", "b-sec", "clock", { how: "cancel" }));
      else {
        rest.push(taskAction(t, "Schedule after reset", "schedule", "Wait and start this task by itself after its sign-in’s next known reset. Start stays available.", "b-sec", "clock", { how: "reset" }));
        rest.push(taskAction(t, "Start at a time…", "schedule", "Start this task by itself at a time you type, once a slot is free and an editor window has this board open. Start stays available.", "b-sec", "clock", { how: "at" }));
      }
    }
  } else if (isRunning(t) && t.ticket) {
    // A panel task set aside for its panel can be opened right here with one click.
    if (t.provider === "claude" && t.place === "panel") main.push(taskAction(t, "Open panel", "start", "Open it in Claude’s panel in this window", "b-pri"));
    if (t.provider === "antigravity" && t.place === "panel" && agyPanels()) main.push(taskAction(t, "Start", "start", "Open it in Antigravity’s panel in this window", "b-pri"));
    if (codexPanelTask(t)) main.push(taskAction(t, "Start", "start", "Open it in Codex’s panel in this window", "b-pri"));
    if (grokPanelTask(t)) main.push(taskAction(t, "Start", "start", "Open it in Grok’s panel in this window", "b-pri"));
    main.push(taskAction(t, "Take back", "requeue", "Cancel waiting for the panel and return this task to Queued."));
  } else if (isRunning(t) && t.held) {
    main.push(taskAction(t, "Focus", "show", "Watch it and type to it. Closing that terminal leaves it running.", lead, "term"));
    rest.push(taskAction(t, "Message…", "send", "Typed in when it is waiting at its prompt, or left for it to read", "b-sec", "send"));
  } else if (isRunning(t)) {
    if (renderOwnSet.has(t.id)) main.push(taskAction(t, "Focus terminal", "show", "Type to it or stop it there", lead, "term"));
    else if (showsSession(t)) main.push(taskAction(t, "Open panel", "show", `Show this conversation in ${panelName(t)}${agyLive(t) ? ". Board commands it runs are not fenced." : ""}`, lead));
  } else if (t.state === "interrupted") {
    main.push(taskAction(t, "Confirm it stopped…", "resolve", "Its terminal went away. Check that the program has stopped, then confirm.", "b-pri"));
  } else if (t.state === "failed") {
    if (t.provider) { main.push(resumeBtn("b-pri")); rest.push(returnToQueue()); }
    else main.push(returnToQueue());
    rest.push(taskAction(t, "Queue a fresh start", "requeue", "Return it to Queued and start a new conversation next time", "b-sec", undefined, { fresh: true }));
  } else if (t.state === "review") {
    if (t.isolated && finishing()) {
      rest.push(taskAction(t, "Mark done (keep worktree)", "done", "Changes status to Done only — leaves its worktree and branch on disk. Use Finish to merge and clean up.", "b-sec", "done"));
    } else {
      main.push(taskAction(t, "Mark done", "done", "Changes status only. Nothing is merged, deleted or published.", finishing() ? "b-sec" : "b-pri", "done"));
    }
    if (t.provider) { main.push(resumeBtn("b-sec")); rest.push(returnToQueue()); }
    else main.push(returnToQueue());
  } else if (t.state === "done") {
    if (t.provider) { main.push(resumeBtn("b-sec")); rest.push(returnToQueue()); }
    else main.push(returnToQueue());
  }
  // Every card sitting in the Review column gets a Finish button, including an idle running panel
  // or held session. Finish stops the card, closes its panel and kills helper processes first,
  // then commits, merges, checks, fast-forwards, pushes (for worktree tasks), and marks it done.
  if (columnOf(t) === "review" && finishing()) {
    const finStage = state.finishing?.[t.id];
    if (finStage) {
      const busy = taskAction(t, "Finishing…", "finishReview", `Finish in progress: ${finStage}. Click to show Entomatica: Finish output.`, "b-pri", "spin");
      main.unshift(busy);
    } else {
      const finishTip = t.isolated
        ? "Stop the card, close its panel and kill helper processes, then commit, merge, run checks, push, remove its worktree, and mark it done. Verbose output goes to Entomatica: Finish."
        : "Stop the card, close its panel and kill helper processes, then mark it done. No branch is merged or pushed because this task worked in the main folder.";
      main.unshift(taskAction(t, "Finish", "finishReview", finishTip, "b-pri", "done"));
      if (t.isolated) {
        rest.unshift(taskAction(t, "Finish locally (no push)", "finishReviewLocal", "Stop the card, close its panel, commit, merge into the local branch, remove its worktree and branch, and mark it done without pushing to any remote.", "b-sec", "done"));
      }
    }
  }
  // With a 0.14.0 command a queued or failed task can be marked done too: in the menu, never as the
  // main button, and the editor asks first. A task in a session is never offered it.
  if (stopsAnywhere() && (t.state === "queued" || t.state === "failed")) {
    rest.push(taskAction(t, "Mark done…", "done", `Change its status to Done without ${t.state === "queued" ? "starting it" : "running it again"}. Nothing is committed, merged, deleted or published${t.isolated ? ", and its folder and branch stay" : ""}. You confirm first.`, "b-sec", "done"));
  }
  // A turn stopped at a usage limit (not a billing problem): with a 0.6.0 command it can carry on
  // with the next sign-in that has room. The editor says where, and asks first.
  if (t.flag === "limited" && PROVIDER_NAMES[t.provider] && commandAtLeast("0.6.0") && ["running", "review", "failed"].includes(t.state) && !t.ticket) {
    main.push(taskAction(t, "Move to next account", "moveOn", "End its session and carry it on with the next account that has room, in a new conversation. You confirm first."));
  }
  // Switch account… (F41): the account he picks, from the list New task shows, when its provider has
  // more than one. The editor decides what runs from where the task is, and asks first where a
  // session would end or a new conversation begin.
  if (PROVIDER_NAMES[t.provider] && commandAtLeast("0.6.0") && t.state !== "done" && !t.ticket && signInCount(t.provider) > 1) {
    const live = isRunning(t) || t.state === "interrupted";
    rest.push(taskAction(t, "Switch account…", "switchSignIn", t.state === "queued" && t.runs < 1 ? "Choose the account it starts on"
      : live ? "End its session and carry it on with an account you choose, in a new conversation. You confirm first."
      : "Carry it on with an account you choose, in a new conversation. Its conversation is not copied. You confirm first, and nothing starts until you press Start."));
  }
  if (!(isRunning(t) && t.held)) rest.push(taskAction(t, "Message…", "send", "Left for the task to read when it next runs", "b-sec", "send"));
  // Fix it (the original app's): what its failed checks said, as the command kept it, is left for
  // its session with a request to fix the cause.
  const ranChecks = detailOf(t)?.results;
  if (finishing() && t.checks === "failed" && ranChecks && ranChecks.passed === false && t.state !== "done") {
    card.push(taskAction(t, "Fix it", "fixChecks", "Leave what its failed checks said for its session, asking it to fix the cause. A held session gets it typed in. Run checks again afterwards."));
  }
  // With a 0.17.0 command: the person lets this task's session act on the tasks it opens, within
  // limits, from a form that shows the whole grant first; a task that holds one offers its change and
  // its taking back instead. Nothing a button of his does changes because of a grant.
  if (mayAllowDelegation(t)) {
    rest.push(button("Allow delegation…", (e) => { e.stopPropagation(); const live = renderTasksById.get(t.id); if (live && mayAllowDelegation(live)) openDelegationForm(live); },
      "Let this task’s session start, stop, edit and close the tasks it opens, within limits you set. A form shows the whole grant first, and nothing changes until you press Allow.", "b-sec"));
  } else if (holdsDelegation(t)) {
    rest.push(changeDelegationButton(t, "Change delegation limits…"), takeBackDelegationButton(t, "Take back delegation…"));
  }
  rest.push(button("Add subtask", (e) => { e.stopPropagation(); composeSubtask(t); }, "Queue a new task under this one", "b-sec", "branch"));
  // An older command changes a title only while no session runs it (edit --title); 0.14.0 at any
  // time. A Claude conversation that runs keeps the name it was started with.
  if (!isRunning(t) || stopsAnywhere()) {
    rest.push(taskAction(t, "Rename…", "rename", isRunning(t) && t.provider === "claude"
      ? "Give it a title of your own, which stays from then on. Its conversation in Claude Code keeps the name it was started with"
      : "Give it a title of your own, which stays from then on"));
  }
  // A worktree task's changes in VS Code's diff editor, and its own folder. Only read.
  const c = changesOf(t)?.data;
  if (finishing() && t.isolated && !(c && c.has_branch === false && !c.has_folder)) {
    rest.push(taskAction(t, "Review diff", "reviewDiff", "Open every file it changed in VS Code’s diff editor: each as it was where it started, beside the file in its folder. Nothing changes."));
  }
  // F199 / F176: a pull request from its branch, in a form that shows the title, base and commits
  // first (pr.js). Nothing is pushed or created until you press Create.
  if (t.isolated && !(c && c.has_branch === false) && typeof BoardPr === "object" && BoardPr.openCreate) {
    const pr = button("Create pull request…", (e) => { e.stopPropagation(); BoardPr.openCreate(t.n); },
      "Open a pull request from its branch. A form shows the title, the base branch and its commits first; it pushes only if you tick Push, and creates nothing until you press Create.", "b-sec");
    pr.dataset.cardAction = "prCreate"; pr.dataset.focusKey = `act:${t.id}:Create pull request`;
    rest.push(pr);
  }
  if (t.isolated && (c ? c.has_folder === true : t.state !== "done")) {
    rest.push(taskAction(t, "Open folder in new window…", "openFolder", "Open its own folder in a new VS Code window. You confirm first."));
    rest.push(taskAction(t, "Copy folder path", "copyFolder", "Copy the path of its own folder"));
  }
  // Its prompts and answers and its timeline, read-only in a tab. Nothing starts or resumes.
  if (handing() && t.runs >= 1) {
    rest.push(taskAction(t, "View transcript", "viewTranscript", "Open its prompts, the answers that ended its turns, and its timeline in a read-only tab, without starting or resuming a session"));
  }
  // F120: close an isolated worktree task in Review whose work is already in the project branch.
  if (typeof BoardCardBadges === "object" && BoardCardBadges.canCloseLanded(t)) {
    rest.push(taskAction(t, "Close (work landed)…", "closeLanded", "Remove its worktree and branch and mark it done. Nothing is committed, merged or pushed. You confirm first."));
  }
  // With a 0.9.0 command: sync a worktree task's work into the main folder while it keeps running.
  if (deliverable(t)) {
    rest.push(taskAction(t, "Sync to main now…", "deliverNow", "Commits uncommitted files in this task’s worktree, merges main into its branch, and fast-forwards your main project folder right now. Never pushes, never runs checks, and keeps the task and worktree open. Asks to confirm first."));
    rest.push(taskAction(t, "Auto-sync to main…", "chooseDelivery", "Choose how often this worktree task automatically commits its changes, merges main, and fast-forwards your main folder while running (or turn it off). Never pushes or closes the task."));
  }
  if (!isRunning(t)) {
    rest.push(button("Edit…", (e) => { e.stopPropagation(); openTaskEditor(t); }, "Change its title, prompt, agent or where it opens", "b-sec"));
    if (finishing() && t.state !== "interrupted") {
      // A finished task has no branch left. One marked done by hand may still have its work to bring in.
      const branch = changesOf(t)?.data?.has_branch;
      if (t.isolated && columnOf(t) !== "review" && (t.state === "done" ? branch === true : branch !== false)) {
        card.push(taskAction(t, "Finish…", "finish", "Commit its work, bring it into the project’s branch after its checks pass, then remove its folder and branch and mark it done. Pushes only if you choose to. You confirm first."));
      }
      if (hasChecks(t)) card.push(taskAction(t, "Run checks", "check", "Run its checks where its work is, in a terminal you can watch"));
    }
    if (t.isolated) {
      rest.push(taskAction(t, "Merge…", "merge", "Bring its branch into the project’s current branch. Never pushes. You confirm first."));
      rest.push(taskAction(t, "Discard worktree…", "discard", "Remove its folder and branch. Git refuses to lose unmerged work. You confirm first."));
    }
    rest.push(taskAction(t, "Delete…", "delete", "Remove this task from the board. You confirm first.", "b-ghost"));
  }
  // Handoff docs and a new conversation, with a command that has them. Neither starts anything.
  if (handing() && t.runs >= 1 && boardControlVisible("handoffContinue")) {
    if (isRunning(t) && !t.ticket) rest.splice(1, 0, taskAction(t, "Write handoff", "writeHandoff",
      "Ask its session to write a handoff doc in docs/handoffs. Typed in when it waits at its prompt, or left for it to read.", "b-sec"));
    if (["review", "failed", "queued"].includes(t.state)) rest.splice(1, 0, taskAction(t, "Continue…", "continue",
      "Queue it to carry on in a new conversation, on this sign-in or another, given its handoff doc or its last answer. Nothing starts until you press Start.", "b-sec"));
  }
  // A task in Review can be snoozed out of the list for a while. Only this board's view changes.
  if (columnOf(t) === "review" && boardControlVisible("snooze")) rest.push(snoozeButton(t));
  const all = [...card, ...rest];
  return { main, card: full ? card : [], rest: full ? rest : [], all, stop: cardStopButton(t) };
}
function snoozeItems(t) {
  // The click goes on to the menu, which closes itself.
  const item = (label, until, title) => button(label, () => snoozeTask(t, until()), title);
  return [item("Snooze for 1 hour", () => Date.now() + 3_600_000, "Leave the Review list for an hour. It comes back sooner if it changes."),
    item("Snooze for 4 hours", () => Date.now() + 4 * 3_600_000, "Leave the Review list for four hours. It comes back sooner if it changes."),
    item("Snooze until tomorrow", tomorrowMorning, "Leave the Review list until 9 AM tomorrow, your time. It comes back sooner if it changes.")];
}
function snoozeButton(t) {
  if (isSnoozed(t)) {
    const wake = button("Wake now", (e) => { e.stopPropagation(); wakeTasks([t.id]); }, `Snoozed until ${stamp(snoozeOf(t).until)}. Put it back in the Review list now.`, "b-sec");
    wake.dataset.cardAction = "wake"; wake.dataset.focusKey = `act:${t.id}:wake`;
    return wake;
  }
  const b = button("Snooze…", (e) => { e.stopPropagation(); openMenu(b, snoozeItems(t)); },
    "Take it out of the Review list for 1 hour, 4 hours or until tomorrow. Its state does not change, and it comes back sooner if it changes.", "b-sec", "clock");
  b.dataset.cardAction = "snooze"; b.dataset.focusKey = `act:${t.id}:snooze`;
  attrs(b, { "aria-haspopup": "menu" });
  return b;
}

// A small menu for the actions a summary has no room for. It opens under the button that asked
// for it, or at the pointer. Escape closes it and puts focus back where it was, or on what took
// its place when the board was drawn again meanwhile.
let openMenuEl = null, menuOpenedAt = 0;
function closeMenu() { if (openMenuEl) { openMenuEl.remove(); openMenuEl = null; } }
function menuReturn(back) {
  const node = back.node?.isConnected ? back.node : back.key ? firstShown(`[data-focus-key="${cssEsc(back.key)}"]`) : null;
  node?.focus({ preventScroll: true });
}
function openMenu(anchor, items, { at = null, back = anchor, label = "" } = {}) {
  closeMenu();
  if (!items.length) return;
  const menu = el("div", { className: "vs menu", role: "menu", ...(label ? { ariaLabel: label } : {}) },
    ...items.map((b) => { b.setAttribute("role", "menuitem"); b.className = "menu-item"; return b; }));
  const ret = { node: back, key: back?.dataset?.focusKey || "" };
  // An item's own click stops there, so the menu hears it on the way down and closes once it has
  // run. Focus goes back only when the action did not take it somewhere, as a dialog does.
  menu.addEventListener("click", () => setTimeout(() => {
    if (openMenuEl !== menu) return;
    const lost = !document.activeElement || document.activeElement === document.body || menu.contains(document.activeElement);
    closeMenu();
    if (lost) menuReturn(ret);
  }), true);
  menu.addEventListener("keydown", (e) => {
    if (e.key === "Escape") { e.preventDefault(); e.stopPropagation(); closeMenu(); menuReturn(ret); return; }
    const list = [...menu.querySelectorAll("button:enabled")], i = list.indexOf(document.activeElement);
    const to = e.key === "ArrowDown" ? i + 1 : e.key === "ArrowUp" ? (i < 0 ? -1 : i - 1) : e.key === "Home" ? 0 : e.key === "End" ? list.length - 1 : null;
    if (to === null || !list.length) return;
    e.preventDefault();
    list[(to + list.length) % list.length].focus();
  });
  document.body.append(menu);
  const w = menu.offsetWidth, h = menu.offsetHeight;
  if (at) {
    menu.style.left = `${Math.max(6, Math.min(at.x, window.innerWidth - w - 6))}px`;
    menu.style.top = `${Math.max(6, at.y + h + 6 > window.innerHeight ? at.y - h : at.y)}px`;
  } else {
    const r = anchor.getBoundingClientRect();
    menu.style.left = `${Math.max(6, Math.min(r.right - w, window.innerWidth - w - 6))}px`;
    menu.style.top = `${r.bottom + h + 6 > window.innerHeight ? Math.max(6, r.top - h - 4) : r.bottom + 4}px`;
  }
  openMenuEl = menu; menuOpenedAt = performance.now();
  menu.querySelector("button:enabled")?.focus();
}
// A press outside an open menu closes it, and the click that follows does nothing more to the card under it.
let menuDismissed = false;
document.addEventListener("pointerdown", (e) => { menuDismissed = !!openMenuEl && !openMenuEl.contains(e.target); if (menuDismissed) closeMenu(); }, true);
window.addEventListener("blur", closeMenu);
// A menu cannot open another, so Snooze's three choices are listed in place of its button.
const menuRest = (t, rest) => rest.flatMap((b) => (b.dataset.cardAction === "snooze" ? snoozeItems(t) : [b]));
function moreButton(t, onCard = false) {
  const more = el("button", { type: "button", className: "b b-sec b-ico", ariaLabel: `More actions for ${t.title}`, title: "Open all actions for this card: edit, sync to main, diff, merge, finish, delete, and more.", data: { focusKey: `more:${t.id}` }, attr: { "aria-haspopup": "menu" } }, icon("more"));
  more.onclick = (e) => {
    e.stopPropagation();
    const live = renderTasksById.get(t.id);
    if (!live) return;
    const acts = cardActions(live, true);
    openMenu(more, [...menuRest(live, onCard ? acts.rest : acts.all), ...cardMenuEnd(live)]);
  };
  return more;
}
// What every menu of a card ends with: Move up and Move down in its lane, then Settings… (F198 in
// the original app's list), which opens this extension's settings in VS Code.
const cardMenuEnd = (t) => [...moveItems(t), settingsItem("all", "Open VS Code Settings at this extension’s settings: where a task’s terminal opens, its messages, usage limits and the programs offered")];

// Right-click a summary (a tile, a row, a table row, a workspace's task) or an open card, or press
// the menu key or Shift+F10 on it, for one menu of what its own buttons and its More menu offer.
// On selected text, or in a box you type in, the editor's own menu stays, with Copy.
function cardMenuItems(t) {
  const { main, all, stop } = cardActions(t, true);
  return [...main, ...menuRest(t, all), stop, ...cardMenuEnd(t)].filter(Boolean);
}
function summaryAt(node) {
  if (openMenuEl?.contains(node)) return null;
  const hit = node?.closest?.("[data-id]");
  const card = node?.closest?.(".card[data-task]");
  if (hit && (!card || card.contains(hit))) {
    const t = renderTasksById.get(hit.dataset.id);
    return t ? { hit, t } : null;
  }
  if (card) {
    const t = renderTasksById.get(card.dataset.task);
    return t ? { hit: card, t } : null;
  }
  return null;
}
const typingInBox = (node) => !!node?.closest?.("input, textarea, select, [contenteditable]:not([contenteditable=false])");
function selectionOn(node) {
  const s = document.getSelection();
  if (!s || s.isCollapsed || !s.rangeCount || !s.toString().trim()) return false;
  for (let i = 0; i < s.rangeCount; i++) if (s.getRangeAt(i).intersectsNode(node)) return true;
  return false;
}
function openCardMenu({ hit, t }, at) {
  const active = document.activeElement, title = hit.querySelector("button.tt");
  const back = active && active !== document.body && hit.contains(active) ? active : title || hit;
  openMenu(title || hit, cardMenuItems(t), { at, back, label: `Actions for ${t.title}` });
  if (openMenuEl) openMenuEl.dataset.task = t.id;
}
document.addEventListener("contextmenu", (e) => {
  // The menu's own items, and a menu the keyboard has just opened, are not menued again.
  if (openMenuEl?.contains(e.target)) { e.preventDefault(); return; }
  if (typingInBox(e.target) || selectionOn(e.target)) return;
  const found = summaryAt(e.target);
  // A provider's pill and a lane's heading have a menu of their own (boardMenuAt, arrange.js).
  const other = found ? null : boardMenuAt(e.target);
  if (!found && !other) return;
  e.preventDefault();
  // A menu asked for from the keyboard has no pointer to open at.
  const at = e.clientX || e.clientY ? { x: e.clientX, y: e.clientY } : null;
  if (other) { if (!(openMenuEl && performance.now() - menuOpenedAt < 500)) openMenu(other.anchor, other.items, { at, label: other.label }); return; }
  if (openMenuEl?.dataset.task === found.t.id && performance.now() - menuOpenedAt < 500) return;
  openCardMenu(found, at);
});
document.addEventListener("keydown", (e) => {
  if (e.defaultPrevented || e.ctrlKey || e.altKey || e.metaKey || !(e.key === "ContextMenu" || (e.shiftKey && e.key === "F10"))) return;
  const node = document.activeElement;
  if (!node || typingInBox(node)) return;
  const found = summaryAt(node), other = found ? null : boardMenuAt(node);
  if (!found && !other) return;
  e.preventDefault();
  if (other) openMenu(other.anchor, other.items, { back: node, label: other.label });
  else openCardMenu(found, null);
});

// What the board noticed about a session, and how a task's checks last went. Every summary shows these.
// F171, after the original app's quiet and stale marks (media/board/
// card-parts.js quietChip, QUIET_FROM 10 and QUIET_LATE 20 minutes, and shell.js isStale;
// r-spring/entomatical development/entomatica at 1a7e7f0, GNU GPL v3). The command marks a working
// session Quiet after ten minutes; one that has reported nothing for twenty is marked Stale here,
// in its place. Changed: the chip says Stale and counts from the last thing the session reported.
// It is only shown: nothing is stopped, answered or marked done because of it.
const STALE_AFTER = 20 * 60_000;
function staleSince(t) {
  // Only a session the command already marked Quiet: one that never reports (no agent, or No word yet) keeps its own mark.
  // A task kept in Running by work its turn left running (0.18.0) has its own figures and limits instead.
  if (t.flag !== "quiet" || !isRunning(t) || t.ticket || t.state === "starting" || t.attention === "asked" || t.attention === "idle" || heldForWork(t)) return 0;
  const last = Math.max(t.updatedAt || 0, t.lastEventAt || 0);
  return last && Date.now() - last >= STALE_AFTER ? last : 0;
}
const staleFor = (t) => !!staleSince(t);
function noticeChips(t) {
  const chips = [], flagged = FLAG_WORDS[t.flag], stale = staleSince(t);
  if (stale) chips.push(el("span", { className: "chip warn", textContent: ageText(stale, "stale"), data: { age: String(stale), ageForm: "stale" },
    title: "Nothing reported since then. A long tool call can be quiet while it still works. This is only shown: nothing is stopped or marked done because of it." }));
  else if (flagged) chips.push(chipEl(flagged[0], t.flag === "quiet" ? "" : "warn", (t.flag === "billing" && limitText(t)) || flagged[1]));
  // To-dos its agent left unchecked when its turn ended (F207 in the original app's list).
  if (handing() && t.openTodos > 0 && turnEnded(t)) {
    chips.push(chipEl(`Stopped with ${plural(t.openTodos, "open to-do")}`, "warn",
      `This task ended its turn with ${t.openTodos === 1 ? "1 unchecked agent to-do" : `${t.openTodos} unchecked agent to-dos`} still pending or in progress.`));
  }
  if (t.checks === "passed") chips.push(chipEl("Checks passed", "ok", "Its checks passed the last time they ran"));
  else if (t.checks === "failed") chips.push(chipEl("Checks failed", "err", "A check failed the last time they ran. Its card shows what it said."));
  if (t.state !== "done" && !state.finishing?.[t.id]) {
    const finLog = state.finishLogs?.[t.id];
    const finFact = detailOf(t)?.finish;
    if ((finLog && finLog.ok === false) || (finFact && finFact.ok === false)) {
      const tip = String((finFact && finFact.text) || (finLog && finLog.error) || "The last Finish stopped.").split(/\r?\n/)[0];
      chips.push(chipEl("Finish stopped", "err", tip));
    }
  }
  return chips;
}
function cardChips(t) {
  // A grant of delegation it holds, or the task whose session opened it under one (0.17.0).
  const chips = [chipEl(`#${t.id}`, "", `Task ${t.id}`), ...noticeChips(t), delegationChip(t), openedUnderChip(t)].filter(Boolean);
  if (waiting(t)) chips.push(chipEl(`Waits for ${numbered(waitsFor(t))}`, "", "It can start once each of these is done"));
  const next = continuedNext(t);
  if (next) {
    const doc = docName(next.handoff), was = next.from && typeof next.from.account === "string" && next.from.account ? next.from.account : "";
    chips.push(chipEl("Continues in a new conversation", "", [`Its next start is a new conversation${next.mode === "switch" ? ` on another sign-in${was ? `, not ${was}` : ""}` : ""},`,
      doc ? `given the handoff doc ${doc}.` : "given its last answer.", "Nothing starts until you press Start."].join(" ")));
  }
  if (t.isolated) chips.push(chipEl("Worktree", "", `Its own branch ${t.branch}, in ${t.worktree}`));
  if (t.place !== "terminal") chips.push(chipEl(placeWords(t), "", t.place === "held" ? "The command keeps this session running when its terminal or the editor closes" : `It opens as a conversation in ${panelName(t)}`));
  if (t.attempt > 1) chips.push(chipEl(`Attempt ${t.attempt}`));
  if (t.unread) chips.push(chipEl(`${t.unread} message${t.unread === 1 ? "" : "s"}`, "warn", "Left for this task and not read by it yet"));
  if (t.permission === "bypass") chips.push(chipEl(permissionName(t.provider, "bypass"), "warn", "This task was set to skip the provider’s permission prompts"));
  else if (t.permission) chips.push(chipEl(permissionName(t.provider, t.permission), "", permissionAbout(t.provider, t.permission) || "Its permission mode"));
  return chips;
}
function summaryOf(t) {
  const { main, stop } = cardActions(t, false), line = statusLine(t);
  // A session that asked has waited since it asked.
  return { t, id: t.id, status: columnOf(t), title: t.title, age: t.statusAt || t.updatedAt, live: renderLiveSet.has(t.id), line,
    chips: cardChips(t).slice(0, 4), notes: noticeChips(t), kids: [], main, stop, more: moreButton(t), pinned: isPinned(t.id) };
}

function cardSection(key, h3, ...blocks) {
  const kids = blocks.flat().filter(Boolean);
  return kids.length ? el("section", { className: "d-sec", data: { sec: key } }, h3, ...kids) : null;
}
// The cards whose held session is on screen. The editor is asked for those screens and no others.
// The open cards are asked of the feed too, for their prompts, activity and checks.
let activeVisibleCards = new Set(), watchedKey = "", detailCards = new Set(), detailKey = "";
const cardShowsTerminal = (t) => isRunning(t) && t.held && !t.ticket;
// A screen hidden in Controls is not asked for.
function noteVisibleCard(t) {
  if (!cardShowsTerminal(t)) cardTermFellBack.delete(t.id);
  if (cardShowsTerminal(t) && cardPartMode("screen") !== "hidden" && !cardTermOn(t)) activeVisibleCards.add(t.id);
  detailCards.add(t.id);
}
function syncWatch() {
  const ids = [...activeVisibleCards].map(Number).sort((a, b) => a - b), key = ids.join(",");
  if (key === watchedKey) return;
  watchedKey = key;
  send("watch", { ids, lines: 40 });
}
function syncDetail() {
  const ids = finishing() ? [...detailCards].map(Number).filter((n) => n > 0).sort((a, b) => a - b).slice(0, 8) : [], key = ids.join(",");
  if (key === detailKey) return;
  detailKey = key;
  send("detail", { ids });
}
function paintScreens() {
  for (const pre of boardRoot.querySelectorAll("pre.screen[data-screen]")) {
    const shot = state.screens?.[pre.dataset.screen];
    setText(pre, shot ? (shot.gone ? "The session’s screen cannot be read right now." : shot.text.replace(/\s+$/, "") || " ") : "Reading the session’s screen…");
  }
}
function answerView(t) {
  const acts = cardActions(t, false);
  return el("div", { className: "asks plan-first" }, el("p", { className: "quote", textContent: t.line || "It is waiting for your answer." }),
    el("div", { className: "acts" }, ...acts.main));
}
const planFirstView = answerView;
function nowBlocks(t) {
  const blocks = [];
  if (isRunning(t) && t.attention === "asked") blocks.push(answerView(t));
  else if (t.state === "interrupted") blocks.push(el("p", { className: "muted", textContent: "The terminal that owned this task went away, and its program may still be running. Check before you confirm that it stopped. The task then moves to Review." }));
  else if (isRunning(t) && t.ticket) blocks.push(el("p", { className: "muted", textContent: t.provider === "antigravity" && t.place === "panel"
    ? "Nothing has started yet. Start opens it in Antigravity’s panel in this window, within two minutes of being set aside. Take it back to return it to Queued."
    : codexPanelTask(t) ? "Nothing has started yet. Start opens it in Codex’s panel in this window, within two minutes of being set aside. Take it back to return it to Queued."
    : grokPanelTask(t) ? "Nothing has started yet. Start opens it in Grok’s panel in this window, within two minutes of being set aside. Take it back to return it to Queued."
    : "Waiting for Claude’s panel to open it. Click Open panel to launch it in this window, or Take back to cancel and return it to Queued." }));
  // Whether Codex's panel in this window can take it, for a Codex panel task not yet done.
  if (codexPanelTask(t) && t.state !== "done") blocks.push(codexConnectionView());
  // The same for a Grok task in Grok's panel (F131).
  if (grokPanelTask(t) && t.state !== "done") blocks.push(grokConnectionView());
  if (!state.trusted && t.state === "queued" && t.provider) blocks.push(el("p", { className: "muted", textContent: "This board came from somewhere else, so the command will not start an agent from it until you run  entomatica trust  in this folder." }));
  if (t.unread) blocks.push(el("p", { className: "muted", textContent: `${t.unread} message${t.unread === 1 ? " waits" : "s wait"} for this task. It reads them when it next runs.` }));
  const flagged = FLAG_WORDS[t.flag], said = limitText(t);
  if (flagged) blocks.push(el("p", { className: "muted", textContent: (t.flag === "limited" || t.flag === "billing") && said ? `${flagged[1]}: ${said}` : flagged[1] + "." }));
  if (waiting(t)) blocks.push(el("p", { className: "muted", textContent: startHint(t) + ". Start stays off until then." }));
  // A start the person scheduled (0.16.0): when, who starts it, and why it waits for him if it does.
  if (scheduledNow(t)) {
    const held = scheduleHeldWhy(t);
    blocks.push(el("p", { className: "muted", textContent: `${scheduleWords(t)}. An editor window with this board open starts it by itself then, once a slot is free, as Start would. Start stays available, and starting it now cancels the schedule.` }));
    if (held) blocks.push(el("p", { className: "warn", role: "status", textContent: `Its time has come, but ${held} It waits for your Start, and its schedule is kept.` }));
  }
  blocks.push(finishStopView(t), ...deliveryView(t));
  return blocks;
}

// ---- A worktree task's work in the project folder (0.9.0) -----------------------------------------
// The idea of F108 in the original app's list (its card line "In main folder", "Not delivered: …";
// docs/parity/FEATURES.md and media/board/card.js, r-spring/entomatical
// development/entomatica at 1a7e7f0, GNU GPL v3). Changed: the words are the command's own, kept
// with the task (`delivery.text`), and the setting is the task's own number of turns.
const DELIVER_TURNS = [[0, "Off"], [1, "After every turn"], [2, "Every 2 turns"], [3, "Every 3 turns"], [5, "Every 5 turns"]];
// A choice of turns that keeps a number the command holds that is not among the usual ones.
function deliverChoices(now) {
  return DELIVER_TURNS.some(([n]) => n === now) || !Number.isInteger(now) ? DELIVER_TURNS.map(([n, w]) => [String(n), w])
    : [...DELIVER_TURNS, [now, `Every ${now} turns`]].sort((a, b) => a[0] - b[0]).map(([n, w]) => [String(n), w]);
}
const deliverable = (t) => delivering() && t.isolated && t.state !== "done";
// On the tile: a delivery that was refused, in the warning color. Nothing when the last one went.
function deliveryWarning(t) {
  const d = delivering() && t.isolated ? t.delivery : null;
  if (!d || d.ok) return null;
  return el("p", { className: "ln warn t-dlv", title: d.text }, icon("alert"), el("span", { textContent: d.text }));
}
// In the open card: how the last delivery went and why one waits.
function deliveryView(t) {
  if (!delivering() || !t.isolated) return [];
  const out = [], d = t.delivery;
  if (d) out.push(el("p", { className: d.ok ? "ln plain" : "ln warn", title: d.at ? stamp(d.at) : "" }, icon(d.ok ? "done" : "alert"), el("span", { textContent: d.text + (d.at ? ` · ${clock(d.at)}` : "") })));
  if (t.deliveryWaits) out.push(el("p", { className: "muted", textContent: t.deliveryWaits }));
  return out;
}
function isRemoteFinishText(text) {
  const lower = String(text || "").toLowerCase();
  return lower.includes("unrelated git histories")
    || lower.includes("unrelated histories")
    || lower.includes("while pushing")
    || lower.includes("refused the push")
    || lower.includes("could not fetch")
    || lower.includes("follows no branch on a remote")
    || lower.includes("non-fast-forward")
    || lower.includes("protected branch");
}
// What the last Finish said when it stopped, with actions to leave it for the task, inspect the
// verbose Output panel, finish locally when only push failed, or open a fresh panel/terminal to fix it.
function finishStopView(t) {
  const f = detailOf(t)?.finish;
  const liveLog = state.finishLogs?.[t.id];
  const hasFact = f && f.ok === false && typeof f.text === "string" && f.text.trim();
  const hasLive = liveLog && liveLog.ok === false && (typeof liveLog.error === "string" && liveLog.error.trim() || typeof liveLog.text === "string" && liveLog.text.trim());
  const doneWithoutBranch = t.state === "done" && !(t.isolated && changesOf(t)?.data?.has_branch === true);
  if (!finishing() || doneWithoutBranch || (!hasFact && !hasLive)) return null;
  const at = hasFact && f.at ? f.at : hasLive && liveLog.at ? liveLog.at : 0;
  const body = hasFact ? f.text.trim() : (liveLog.error || liveLog.text).trim();
  const canLocal = t.isolated && (liveLog?.canFinishLocal === true || isRemoteFinishText(body));
  const acts = el("div", { className: "acts" },
    canLocal ? taskAction(t, "Finish locally (no push)", "finishReviewLocal", "Land locally, delete the worktree and branch, and mark this card done without pushing to the remote.", "b-pri", "done") : null,
    hasFact ? taskAction(t, "Leave this for the task", "leaveFinish", "Leave these words as a message the task reads when it next runs. Nothing is sent until you click.", "b-sec", "send") : null,
    button("Show output", (e) => { e.stopPropagation(); send("showFinishOutput"); }, "Open the verbose Entomatica: Finish output channel", "b-sec", "term"),
    button("Fix error…", (e) => { e.stopPropagation(); openFinishFixDialog(t); }, "Open a new panel or terminal to diagnose and fix this Finish error, using the same settings or different dropdown choices", canLocal ? "b-sec" : "b-pri"));
  return el("div", { className: "finish-stop" },
    el("p", { className: "ln err" }, icon("alert"), el("span", { textContent: "The last Finish stopped" + (at ? ` at ${clock(at * 1000)}.` : ".") })),
    el("pre", { className: "ev-tail", textContent: body }),
    acts);
}

// Dialog launched from a failed Finish to start a fresh panel or terminal fixing the error,
// either keeping the card's own provider/model/settings or switching them via dropdowns.
function openFinishFixDialog(t) {
  if (!t) return;
  const dlg = el("dialog", { className: "vs ea-dialog task-editor", ariaLabel: `Fix Finish error for ${t.title}` });
  const canUseSame = !!PROVIDER_NAMES[t.provider];
  const mode = choose("Settings", [
    ["same", "Same provider & settings"],
    ["custom", "Different provider, model & settings"],
  ], "Choose whether to reuse this task’s agent and settings or pick different ones to diagnose and fix the Finish error.");
  mode.value = canUseSame ? "same" : "custom";

  const placeItemsFor = (prov) => {
    const panels = panelPlaces(prov).map(([v, label]) => [v, label.replace(/^Opens in /, "").replace(/^./, (c) => c.toUpperCase())]);
    return [...panels, ["terminal", "New terminal"], ["held", "Held terminal"]];
  };

  // Same-settings target: keeps provider/model/effort/permission/account, lets user pick panel or terminal.
  const samePlace = choose("Open fix session in", placeItemsFor(t.provider), "Where the fix session opens: an IDE panel, a regular terminal tab, or a held terminal that keeps running.");
  samePlace.value = [...samePlace.options].some((o) => o.value === t.place) ? t.place : (samePlace.options[0]?.value || "terminal");
  const sameSummaryText = canUseSame
    ? [PROVIDER_NAMES[t.provider], t.model || "default model", t.effort && effortName(t.provider, t.effort), t.permission && permissionName(t.provider, t.permission), t.account || "default account"].filter(Boolean).join(" · ")
    : "This card has no agent provider. Choose Different provider, model & settings.";
  const sameBox = el("div", { className: "form" },
    el("p", { className: "muted", textContent: `Uses: ${sameSummaryText}` }),
    field("Open in", samePlace));

  // Custom-settings dropdowns: reuse the exact existing controls from openTaskEditor.
  const provider = choose("Agent", AGENT_PROVIDERS, "Choose which AI agent runs the fix session.");
  provider.value = PROVIDER_NAMES[t.provider] ? t.provider : AGENT_PROVIDERS[0][0];
  const model = el("input", { type: "text", value: t.provider === provider.value ? t.model : "", placeholder: "Its default", title: "Type a custom model ID, or leave empty to use the agent’s default model." });
  const effort = choose("Effort", [["", "Its default"], ...Object.entries(EFFORT_NAMES)], "How hard the model thinks before answering. Higher effort gives deeper reasoning at higher usage cost.");
  setSelect(effort, t.provider === provider.value ? t.effort : "");
  const permission = choose("Permissions", [["", "Its default"], ...ANY_PERMISSIONS],
    "Controls what the agent can do without asking: Ask prompts first, Edits accepts file edits, Auto approves routine steps, Plan is read-only, Bypass skips all prompts.");
  setSelect(permission, t.provider === provider.value ? t.permission : "");
  const place = choose("Opens in", placeItemsFor(provider.value), "Where the fix session opens: an IDE panel, a regular terminal tab, or a held terminal.");
  const syncCustomPlaces = () => {
    const was = place.value || t.place;
    fillSelect(place, placeItemsFor(provider.value));
    place.value = [...place.options].some((o) => o.value === was) ? was : (place.options[0]?.value || "terminal");
  };
  syncCustomPlaces();
  place.value = [...place.options].some((o) => o.value === t.place) ? t.place : (place.options[0]?.value || "terminal");

  const account = choose("Account", [["", "Default account"], ...(state.accounts || []).map((a) => [a.name, `${a.name} · ${PROVIDER_NAMES[a.provider] || a.provider}`])],
    "Choose which logged-in account runs this fix session.");
  account.value = t.provider === provider.value ? t.account : "";
  const [accountRoomHere, accountNoteHere] = signInHintEls();
  const paintAccount = (fill) => {
    if (!usageOn()) return;
    if (fill) {
      const was = account.value;
      fillSelect(account, PROVIDER_NAMES[provider.value] ? signInChoices(provider.value) : [["", "Default account"]]);
      account.value = [...account.options].some((o) => o.value === was) ? was : "";
    }
    paintSignInHints(provider.value, account.value, accountRoomHere, accountNoteHere);
  };
  paintAccount(true);
  account.addEventListener("change", () => paintAccount(false));
  const signInField = field("Account", account, accountRoomHere, accountNoteHere);
  const paintSignIn = () => { signInField.hidden = provider.value === "codex" && place.value === "panel" && codexPanels(); };
  const menu = modelMenu(() => provider.value, model, effort, t.effort, { keepFor: t.provider, shown: () => mode.value === "custom" });
  const allowed = permissionMenu(() => provider.value, () => place.value, permission, { keep: t.permission, keepFor: t.provider });
  liveModelMenus.add(menu).add(allowed);
  menu.sync(); allowed.sync();
  provider.addEventListener("change", () => {
    menu.agentPicked();
    paintAccount(true);
    syncCustomPlaces();
    paintSignIn();
    allowed.agentPicked();
  });
  place.addEventListener("change", () => { paintSignIn(); allowed.sync(); });
  paintSignIn();

  const customBox = el("div", { className: "form" },
    el("div", { className: "cmp-grid" }, field("Provider", provider), field("Model", menu.pick, model), field("Effort", effort), field("Permissions", permission, allowed.note), field("Opens in", place), signInField),
    menu.line);

  const problem = el("p", { className: "ln err", role: "alert", hidden: true });
  const syncMode = () => {
    const isCustom = mode.value === "custom";
    sameBox.hidden = isCustom;
    customBox.hidden = !isCustom;
    problem.hidden = true;
    menu.sync();
  };
  mode.addEventListener("change", syncMode);
  syncMode();

  const startBtn = button("Start fix session", () => {
    if (mode.value === "same" && !canUseSame) {
      problem.textContent = "This card has no agent provider. Switch to Different provider, model & settings.";
      problem.hidden = false;
      return;
    }
    const inCodexPanel = mode.value === "custom" && provider.value === "codex" && place.value === "panel" && codexPanels();
    const choice = mode.value === "custom"
      ? { mode: "custom", provider: provider.value, model: model.value.trim(), effort: effort.value, permission: permission.value, place: place.value, account: inCodexPanel ? "" : account.value }
      : { mode: "same", place: samePlace.value };
    dlg.close();
    send("fixFinishError", { id: t.n, choice });
  }, "Open a new panel or terminal with the Finish error and verbose output to fix it", "b-pri");

  dlg.append(
    el("div", { className: "row" }, el("h2", { textContent: `Fix Finish error for #${t.id}` }), el("span", { className: "sp" }), button("Cancel", () => dlg.close(), "Close without starting a fix session.", "b-sec"), startBtn),
    el("div", { className: "form" }, field("Mode", mode)),
    sameBox,
    customBox,
    problem,
    el("p", { className: "muted", textContent: "Opens a fresh conversation on this task’s worktree with the Finish error and verbose output tail. You can also view the full log in Entomatica: Finish." }));
  dlg.addEventListener("close", () => { liveModelMenus.delete(menu); liveModelMenus.delete(allowed); dlg.remove(); }, { once: true });
  openDialog(dlg);
  mode.focus();
}

// ---- What a worktree task changed, and how its checks went -------------------------------------
// Read when the card opens and again when the task, its last Finish or its last checks change.
const changesAsked = new Map();
function askChanges(t, again = false) {
  const d = detailOf(t), key = [t.updatedAt, t.state, d?.finish?.at || 0, d?.results?.at || 0].join(":");
  if (!again && changesAsked.get(t.id) === key) return;
  changesAsked.set(t.id, key);
  send("changes", { id: t.n });
}
// A file's name opens its diff: as it was where the task started, beside the file in its folder.
function fileRow(f, t) {
  const path = typeof f?.path === "string" ? f.path : "", count = (v, sign, cls) => el("span", { className: cls, textContent: Number.isInteger(v) ? sign + v : "" });
  const name = t && path ? el("button", { type: "button", className: "link ev-path", textContent: path, title: `Open the diff of ${path}: as it was where the task started, beside the file in its folder`,
    onclick: (e) => { e.stopPropagation(); send("reviewDiff", { id: t.n, path }); } }) : el("span", { className: "ev-path", textContent: path });
  return el("li", { title: path }, el("span", { className: "ev-st", textContent: typeof f?.state === "string" ? f.state : "" }),
    count(f?.added, "+", "ev-add"), count(f?.removed, "−", "ev-del"), name);
}
function fileList(files, total, label, t) {
  const shown = files.slice(0, 20);
  return el("ul", { className: "ev-files", ariaLabel: label }, ...shown.map((f) => fileRow(f, t)),
    total > shown.length ? el("li", { className: "muted ev-more", textContent: `and ${total - shown.length} more` }) : null);
}
function changesView(t) {
  if (!finishing() || !t.isolated || inSession(t)) return null;
  askChanges(t);
  const got = changesOf(t), c = got?.data;
  const again = Object.assign(button("Look again", (e) => { e.stopPropagation(); askChanges(t, true); }, "Read what changed once more"), { className: "link" });
  if (!got) return [el("p", { className: "muted", textContent: "Reading what changed…" })];
  if (!c) return [el("p", { className: "muted", textContent: got.error || "What changed could not be read." }), again];
  const parts = [], branch = typeof c.branch === "string" && c.branch ? c.branch : t.branch, onto = typeof c.onto === "string" && c.onto ? c.onto : "the project’s branch";
  if (!c.has_branch) parts.push(el("p", { className: "muted", textContent: `There is no branch ${branch}: it has not been started, or its work was removed.` }));
  else {
    const files = Array.isArray(c.files) ? c.files : [], total = Number(c.total) || files.length, ahead = Number(c.ahead) || 0, behind = Number(c.behind) || 0;
    parts.push(el("p", { className: "ev-head", textContent: [total ? `${plural(total, "file")} changed on ${branch}` : `Nothing changed on ${branch} yet`,
      ahead ? `${plural(ahead, "commit")} not in ${onto}` : "", behind ? `${onto} has ${plural(behind, "commit")} it lacks` : ""].filter(Boolean).join(" · ") }));
    if (files.length) parts.push(fileList(files, total, `Files changed on ${branch}`, t));
  }
  const loose = Array.isArray(c.loose) ? c.loose : [];
  if (loose.length) parts.push(el("details", { className: "ev-loose" }, el("summary", { textContent: `${plural(loose.length, "file")} not committed in its folder`, title: "Show files in this task’s folder that have uncommitted changes." }), fileList(loose, loose.length, "Files not committed", t)));
  else if (c.has_folder) parts.push(el("p", { className: "muted", textContent: "Everything in its folder is committed." }));
  parts.push(again);
  return parts;
}
function checksView(t) {
  const d = detailOf(t);
  if (!finishing() || !d) return null;
  const commands = Array.isArray(d.checks) ? d.checks.filter((c) => typeof c === "string") : [];
  const results = d.results && typeof d.results === "object" ? d.results : null, ran = Array.isArray(results?.ran) ? results.ran.filter((r) => r && typeof r === "object") : [];
  if (!commands.length && !results) return null;
  const parts = [], of = Number(results?.of) || commands.length;
  if (results) {
    // Which commit the last run tested, and whether work not yet committed was there too (0.5.0).
    const when = (results.at ? ` · ${stamp(results.at * 1000)}` : "") + (typeof results.rev === "string" && results.rev ? ` · on ${results.rev}` : "")
      + (results.uncommitted === true ? " · with work not committed" : "");
    parts.push(el("p", { className: results.passed ? "ev-head ok" : "ev-head err", textContent: results.passed ? `Every check passed (${of})${when}` : `A check failed, after ${ran.length} of ${of}${when}` }));
    if (!t.checks) parts.push(el("p", { className: "muted", textContent: "That was before its checks or its work last changed." }));
  } else parts.push(el("p", { className: "muted", textContent: "Not run since they were set or the work changed." }));
  const used = new Set();
  const rows = (commands.length ? commands : ran.map((r) => String(r.command || ""))).map((command) => {
    const r = ran.find((x, i) => !used.has(i) && x.command === command && used.add(i));
    const how = !r ? "not run" : r.ok ? (Number.isFinite(r.seconds) ? `passed · ${r.seconds} s` : "passed") : r.code == null ? "stopped" : `failed · exit ${r.code}`;
    return el("li", { className: !r ? "" : r.ok ? "ok" : "err" }, el("span", { className: "ev-mark", textContent: !r ? "·" : r.ok ? "✓" : "✗" }),
      el("code", { textContent: command }), el("span", { className: "muted", textContent: how }),
      r && !r.ok && typeof r.tail === "string" && r.tail.trim() ? el("pre", { className: "ev-tail", textContent: r.tail.replace(/\s+$/, "") }) : null);
  });
  parts.push(el("ul", { className: "ev-checks", ariaLabel: "Checks" }, ...rows));
  return parts;
}

// ---- What its sessions were asked and said, did, and kept on their own list ---------------------
function turnsView(t) {
  const d = detailOf(t), turns = Array.isArray(d?.turns) ? d.turns.filter((u) => u && typeof u === "object").sort((a, b) => (b.id || 0) - (a.id || 0)) : [];
  if (!turns.length) return null;
  const whole = turnsAll.has(t.id), shown = whole ? turns : turns.slice(0, 4);
  const more = turns.length > 4 ? Object.assign(button(whole ? "Show the latest only" : `Show all ${turns.length}`, () => { turnsAll[whole ? "delete" : "add"](t.id); render(); }, "Switch between the latest 4 prompt/answer turns and the full history."), { className: "link" }) : null;
  return [el("ol", { className: "turns", ariaLabel: "Prompts, newest first, each with the start of its answer" }, ...shown.map((u) => {
    const ended = u.replied != null, prompt = typeof u.prompt === "string" ? u.prompt.trim() : "", reply = typeof u.reply === "string" ? u.reply.trim() : "";
    return el("li", {},
      el("div", { className: "turn-p", textContent: prompt || "(no words)", title: u.at ? stamp(u.at * 1000) : "" }),
      el("div", { className: reply ? "turn-r" : "turn-r muted", textContent: reply || (ended ? "It ended its turn without a word." : "No answer yet: this turn has not ended."), title: ended ? stamp(u.replied * 1000) : "" }));
  })), more, whole && turns.length >= 20 ? el("p", { className: "muted", textContent: `The newest 20, each cut short. In a terminal,  entomatica show ${t.id}  prints them whole.` }) : null];
}
function sessionActivity(t) {
  const a = detailOf(t)?.activity;
  if (!a || typeof a !== "object") return null;
  const tools = Object.entries(a.tools && typeof a.tools === "object" ? a.tools : {}).filter(([, n]) => Number(n) > 0).sort((x, y) => y[1] - x[1] || x[0].localeCompare(y[0]));
  const files = Array.isArray(a.files) ? a.files.filter((f) => typeof f === "string") : [], parts = [];
  if (tools.length) parts.push(tools.slice(0, 8).map(([name, n]) => `${name} ${n}`).join(", ") + (tools.length > 8 ? `, and ${tools.length - 8} more` : ""));
  if (a.failed > 0) parts.push(`${a.failed} failed`);
  if (a.agents > 0) parts.push(plural(a.agents, "sub-agent") + (a.agentsEnded > 0 ? `, ${a.agentsEnded} ended` : ""));
  if (files.length) parts.push(`${plural(files.length, "file")} written`);
  if (!parts.length) return null;
  return el("p", { className: "act-line", textContent: parts.join(" · "), title: files.length ? "Files written, most recent first:\n" + files.slice(0, 20).join("\n") : "Tools its sessions used, and how often" });
}
function todoView(t) {
  const todos = detailOf(t)?.todos;
  if (!Array.isArray(todos)) return null;
  const items = todos.filter((x) => x && typeof x.content === "string" && x.content.trim());
  if (!items.length) return null;
  const MARK = { completed: "✓", in_progress: "▸" };
  return el("ul", { className: "todos", ariaLabel: "The session’s own list" }, ...items.map((x) =>
    el("li", { data: { status: typeof x.status === "string" ? x.status : "" } }, el("span", { className: "ev-mark", textContent: MARK[x.status] || "○" }), el("span", { textContent: x.content.trim() }))));
}
// The screen is the Screen part of an open card: shown, collapsed or hidden. The box to type into the
// session stays under it with every choice.
function terminalView(t) {
  // A live conversation in Antigravity's panel takes a line, sent by the window that opened it.
  if (agyLive(t) || codexLive(t) || grokLive(t)) return typeInView(t, true);
  if (!cardShowsTerminal(t)) return null;
  const how = cardPartMode("screen");
  if (how !== "hidden" && cardTermOn(t)) {
    const term = cardTermView(t);
    return how === "collapsed" ? withToggle(el("details", { className: "part-fold" }, el("summary", { textContent: "Terminal", title: "Expand or collapse the live interactive terminal for this running session." }), term), partsOpen, `screen:${t.id}`) : term;
  }
  const screen = how === "hidden" ? null : el("pre", { className: "screen", data: { screen: t.id }, attr: { tabindex: "0", "aria-label": `Screen of ${t.title}, read-only` } });
  const why = cardTermFellBack.get(t.id);
  return [how === "collapsed" ? withToggle(el("details", { className: "part-fold" }, el("summary", { textContent: "Screen", title: "Expand or collapse the read-only screen capture of this running session." }), screen), partsOpen, `screen:${t.id}`) : screen,
    why ? el("p", { className: "muted", textContent: why }) : null, typeInView(t)];
}
// F89 (Sidebar 0.6.18, with a 0.19.0 command): a real terminal in the open card of a held running
// task, drawn by media/card-terminal.js from `entomatica attach ID --frames`. It needs the editor's
// entomatica.cardTerminal settings in the state (sent by an editor that runs the attach) and the
// Screen part shown or collapsed. A session that cannot give frames (a holder from before 0.19.0,
// exit 3), or a terminal whose files did not load, falls back to the screen and the type box, with
// the reason under the screen, until the task stops running.
const cardTermFellBack = new Map();
let cardTerms = null;
function cardTermSettings() { const s = state.cardTerminal; return s && typeof s === "object" && s.enabled !== false ? s : null; }
function cardTermOn(t) { return commandAtLeast("0.19.0") && !!cardTermSettings() && typeof window.createCardTerminals === "function" && Number.isInteger(t.n) && t.n > 0 && !cardTermFellBack.has(t.id); }
function cardTermView(t) {
  if (!cardTerms) cardTerms = window.createCardTerminals(send, { onFallback: (id, reason) => {
    cardTermFellBack.set(id, reason || "The terminal could not attach to this session.");
    detailRevs.set(id, (detailRevs.get(id) || 0) + 1);
    render();
  } });
  return cardTerms.view(t, cardTermSettings());
}
function disposeCardTerminals() {
  if (!cardTerms) return;
  cardTerms.dispose();
  cardTerms = null;
}
window.addEventListener("pagehide", disposeCardTerminals);
// Typing into a held session from its open card: one line, sent with Enter after it, and the keys a
// terminal program needs. Each goes to the editor, which runs the command's own `type` at once.
// Only the line still being written is kept, in this page's memory, so that a redraw does not lose
// it, and a line that did not go is put back. Nothing typed is saved.
const typeDrafts = new Map(), typeSent = new Map();
let typeAsk = 0;
const TYPE_KEY_BUTTONS = [["Enter", "enter", "Press Enter in the session"], ["Esc", "esc", "Press Escape in the session"],
  ["Up", "up", "Press the up arrow in the session"], ["Down", "down", "Press the down arrow in the session"],
  ["Tab", "tab", "Press Tab in the session"], ["Ctrl+C", "ctrl-c", "Press Ctrl+C in the session. Most programs stop what they are doing."]];
function typeInView(t, lineOnly = false) {
  const id = t.id;
  const box = el("input", { type: "text", className: "type-line", value: typeDrafts.get(id) || "", maxLength: 4000, placeholder: lineOnly ? "Write a message, then press Enter" : "Type a line, then press Enter",
    title: lineOnly ? "Type a follow-up message and press Enter to send it to this running panel conversation." : "Type a line and press Enter to send it directly into this running terminal session.",
    ariaLabel: lineOnly ? `Send a message to the conversation of ${t.title}` : `Type into the live session of ${t.title}`, data: { focusKey: `type:${id}` }, attr: { autocomplete: "off", spellcheck: "false" } });
  box.addEventListener("input", () => { if (box.value) typeDrafts.set(id, box.value); else typeDrafts.delete(id); });
  box.addEventListener("keydown", (e) => {
    if (e.key !== "Enter" || e.isComposing || e.shiftKey || e.ctrlKey || e.altKey || e.metaKey) return;
    e.preventDefault();
    const text = box.value;
    if (!text.trim()) return;
    typeAsk += 1; typeSent.set(typeAsk, { id, text });
    typeDrafts.delete(id); box.value = "";
    send("typeIn", { id: t.n, text, ask: typeAsk });
  });
  if (lineOnly) {
    return el("div", { className: "type-in", role: "group", ariaLabel: `Send to ${t.title}` }, box, el("div", { className: "type-keys" }, dictateButton(`type:${t.n}`, "b-sec")),
      el("p", { className: "muted", textContent: t.provider === "codex"
        ? "Enter sends the line to its conversation in Codex’s panel as your own message, through the window that opened it, once no turn is running. Open panel shows the conversation."
        : t.provider === "grok"
          ? "Enter sends the line to its conversation in Grok’s panel as your own message, through the window that opened it, once no turn is running. Open panel shows the conversation."
          : "Enter sends the line to its conversation in Antigravity’s panel as your own message, from the window that opened it. Open panel shows the conversation." }));
  }
  const keys = TYPE_KEY_BUTTONS.map(([label, key, title]) => {
    const b = button(label, (e) => { e.stopPropagation(); send("typeIn", { id: t.n, key }); }, title, "b-sec");
    b.dataset.focusKey = `typekey:${id}:${key}`;
    return b;
  });
  return el("div", { className: "type-in", role: "group", ariaLabel: `Type into ${t.title}` }, box, el("div", { className: "type-keys" }, dictateButton(`type:${t.n}`, "b-sec"), ...keys),
    el("p", { className: "muted", textContent: "This types into the live session, as if you typed in its terminal. Enter sends the line, and each key is pressed at once. Show opens the terminal itself." }));
}
// The editor's answer for a line: one that did not go goes back in its box, unless another is being written.
function typedAnswer(ask, ok) {
  const sent = typeSent.get(ask);
  typeSent.delete(ask);
  if (ok || !sent || typeDrafts.get(sent.id)) return;
  typeDrafts.set(sent.id, sent.text);
  for (const box of document.querySelectorAll(`input[data-focus-key="type:${cssEsc(sent.id)}"]`)) if (!box.value) box.value = sent.text;
}
function promptView(t) {
  if (!t.prompt) return null;
  const first = t.prompt.split("\n")[0];
  return withToggle(el("details", { className: "prompts" }, el("summary", { textContent: first, title: "Show the full prompt" }),
    el("div", { className: "prompt-list" }, el("div", { className: "prompt", textContent: t.prompt }))), openPrompts, t.id);
}
function activityView(t) {
  const all = t.timeline || [];
  if (!all.length) return null;
  const whole = showAll.has(t.id), shown = whole ? all : all.slice(-8);
  const more = all.length > 8 ? Object.assign(button(whole ? "Show latest only" : `Show all ${all.length}`, () => { showAll[whole ? "delete" : "add"](t.id); render(); }, "Switch between the latest 8 activity events and the full log."), { className: "link" }) : null;
  return [el("div", { className: "timeline" }, ...shown.slice().reverse().map((e) => el("div", { textContent: `${clock(e.t)}  ${e.text}${e.n > 1 ? `  ×${e.n}` : ""}`,
    title: e.tip ? `${e.tip}\n${stamp(e.t)}` : stamp(e.t) }))), more];
}
// What its sessions did, in plain words, as the command keeps it: oldest first, so the newest is last.
// The feed sends the newest 20. Each line already says how often ("Edit ×5").
const openTimelines = new Set();
function timelineView(t) {
  const list = handing() ? detailOf(t)?.timeline : null;
  if (!Array.isArray(list)) return null;
  const rows = list.filter((x) => x && typeof x.text === "string" && x.text.trim());
  if (!rows.length) return null;
  return withToggle(el("details", { className: "timeline-sec" }, el("summary", { textContent: `Timeline (${rows.length})`, title: "What its sessions did, newest last" }),
    el("div", { className: "timeline", role: "list", ariaLabel: "Timeline, newest last" }, ...rows.map((x) => el("div", { role: "listitem",
      textContent: `${typeof x.time === "string" && x.time ? x.time : Number.isFinite(x.at) ? clock(x.at * 1000) : ""}  ${x.text.trim()}`, title: Number.isFinite(x.at) ? stamp(x.at * 1000) : "" })))),
  openTimelines, t.id);
}
function detailsView(t) {
  // The model its last run started on, when the task named it by a shorter name (0.5.0), and
  // anything the command had to say about it.
  const ran = detailOf(t)?.ran, ranId = ran && typeof ran.id === "string" ? ran.id.trim() : "";
  const startedAs = t.provider && ranId && ranId !== t.model && ran.name === t.model ? ["Started as", ranId] : null;
  const ranNote = ran && typeof ran.note === "string" && ran.note.trim() ? el("p", { className: "muted ran-note", textContent: ran.note.trim() }) : null;
  // What its sessions moved on its sign-in (0.16.0), beside where its sign-in is said.
  const moved = taskUsageLine(t);
  const facts = [
    ["Task", `#${t.id}`], ["Opens in", t.provider || t.place !== "terminal" ? placeWords(t) : "A terminal, with the program you pick"],
    ["Works in", t.isolated ? `${t.worktree} on branch ${t.branch}` : "The project folder"],
    t.provider ? ["Agent", [providerLabel(t), t.model, t.effort && `${effortName(t.provider, t.effort)} effort`].filter(Boolean).join(" · ")] : null, startedAs,
    t.account ? ["Account", t.account] : moved ? ["Account", "Default account"] : null, moved ? ["Account usage", moved.text, moved.title] : null,
    t.permission ? ["Permissions", permissionName(t.provider, t.permission)] : null,
    // With a 0.17.0 command: the grant it holds, or who opened it under one.
    delegationFacts(t),
    // With a 0.18.0 command: why a task whose turn ended is still in Running, and until when.
    backgroundFacts(t),
    t.sessionId ? ["Conversation", t.sessionId] : null, t.attempt > 1 ? ["Attempt", String(t.attempt)] : null, t.pid ? ["Process", String(t.pid)] : null,
    t.exitCode != null ? ["Exit code", String(t.exitCode)] : null, ["Created", stamp(t.createdAt)], ["Changed", stamp(t.updatedAt)],
  ].filter(Boolean);
  return [el("dl", { className: "facts" }, ...facts.flatMap(([k, v, title]) => [el("dt", { textContent: k }),
    typeof v === "string" ? el("dd", { textContent: v, ...(title ? { title } : {}) }) : el("dd", { ...(title ? { title } : {}) }, v)])), delegationActs(t), ranNote];
}
function kidsView(t) {
  const kids = (state.tasks || []).filter((k) => k.parentId === t.id);
  if (!kids.length) return null;
  return el("ul", { className: "kids", ariaLabel: "Subtasks" }, ...kids.map((k) => {
    const status = columnOf(k), { word, cls } = STATUS_INFO[status];
    return el("li", { className: cls, data: { provider: providerKey(k) } },
      el("button", { type: "button", className: "k-open", title: `Open subtask #${k.id}: ${k.title} (${word})`, data: { id: k.id, open: "", focusKey: `kid:${k.id}` } }, statusIcon(status), el("span", { className: "k-t", textContent: k.title }), el("span", { className: "k-s", textContent: word })),
      cardStopButton(k));
  }));
}

// A triple click on an open task's title shows its session, as Show does (F67 in the original app's
// list). The editor says so when there is none to show.
function titleHeading(t) {
  const h = el("h2", { className: "d-title", textContent: t.title, title: "Triple-click to show its session" });
  h.addEventListener("click", (e) => { if (e.detail === 3) send("show", { id: t.n }); });
  return h;
}
function card(t, opts = {}) {
  const { brief = false, nohead = false, pager = null } = opts, live = renderLiveSet.has(t.id), column = columnOf(t), pinned = isPinned(t.id);
  const sessionId = sessionShort(t), treeInfo = taskTreeInfo(t);
  const pinBtn = iconButton(pinned ? "Unpin card" : "Pin card", "pin", () => togglePin(t.id));
  pinBtn.title = pinned ? "Unpin this card so it returns to normal column order." : "Pin this card to the top of its column so it stays easy to find.";
  attrs(pinBtn, { "aria-pressed": String(pinned), "data-focus-key": `pin:${t.id}` }); if (pinned) pinBtn.classList.add("pinned");
  const chips = cardChips(t);
  // A session waiting for an answer says how long it has waited, and work in review how long it has been there.
  const ageForm = live && column === "running" ? "live" : column === "needs-input" && isRunning(t) && t.attention === "asked" && t.turnedAt ? "wait" : column === "review" ? "review" : "full";
  const head = el("header", { className: "d-head" },
    nohead ? el("div", { className: "d-top" }, el("span", { className: "sp" }), pinBtn)
      : el("div", { className: "d-top" }, statusPill(column), ageSpan(ageForm === "wait" ? t.statusAt : t.updatedAt, ageForm), pinBtn, pager),
    !nohead && treeInfo?.parentId ? treeOrigin(treeInfo, true) : null,
    // Opened by a session under a grant of delegation (0.17.0), beside where its parent is said.
    openedUnderLine(t),
    // With its model and 6-char short ID (F143): "Claude Opus 5.5 · abc123".
    (() => {
      if (!sessionId) return null;
      const fmt = typeof BoardCardBadges === "object" && BoardCardBadges.formatSessionLabel
        ? BoardCardBadges.formatSessionLabel(providerLabel(t), t.provider ? modelName(t) : "", t.sessionId || sessionId)
        : { text: `${[providerLabel(t), t.provider ? modelName(t) : ""].filter(Boolean).join(" ")} Session ID: ${sessionId}`, title: t.sessionId };
      return fmt.text ? el("div", { className: "session-label", textContent: fmt.text, title: fmt.title }) : null;
    })(),
    nohead ? null : titleHeading(t),
    el("div", { className: "d-meta" }, agentTag(t, "full"), chips.length ? el("div", { className: "chips" }, ...chips) : null));
  const node = el("div", { className: "card d", data: { task: t.id, status: column, provider: providerKey(t), ...(treeInfo?.rootId ? { treeRoot: treeInfo.rootId, ...(treeInfo.tone >= 0 ? { treeTone: String(treeInfo.tone) } : {}) } : {}) } },
    head, statusLineEl(statusLine(t), null));
  const { main, card, stop } = cardActions(t, true);
  const acts = el("div", { className: "acts" }, ...main, ...card, el("span", { className: "sp" }), el("span", { className: "acts-end" }, moreButton(t, true), stop));
  noteVisibleCard(t);
  // Each part is shown, collapsed or hidden as Controls sets it for this board (cardPart, arrange.js).
  const promptsSec = cardPart("prompts", cardSection("prompts", el("h3", { textContent: "Prompt" }), promptView(t)), t);
  const turnsSec = cardPart("prompts", cardSection("turns", el("h3", { textContent: "Prompts and answers" }), turnsView(t)), t);
  const activitySec = cardPart("activity", cardSection("activity", el("h3", { textContent: "Activity" }), sessionActivity(t), activityView(t)), t);
  // Everyday leaves the timeline out (see boardControlVisible).
  const timelineSec = boardControlVisible("timeline") ? cardPart("timeline", cardSection("timeline", null, timelineView(t)), t) : null;
  const detailsSec = cardPart("details", cardSection("details", el("h3", { textContent: "Details" }), detailsView(t)), t);
  // Who did what under delegation (0.17.0), closed as Timeline is. No setting hides it.
  const delegationSec = cardSection("delegation", null, delegationLogView(t));
  // What a reviewer weighs before Merge or Finish. The shared look can hide it, as the reference board's could.
  const workSec = boardControl("reviewEvidence", cardPart("work", cardSection("work", el("h3", { textContent: "What changed" }), changesView(t)), t));
  const checksSec = boardControl("reviewEvidence", cardPart("checks", cardSection("checks", el("h3", { textContent: "Checks" }), checksView(t)), t));
  const reply = t.reply && !(isRunning(t) && t.attention === "asked") ? el("div", { className: "reply quote", textContent: `↩ ${t.reply}`, title: "The last thing it said" }) : null;
  // Wave 4 inline badges and sections (zero innerHTML; all gated by safe checks).
  const det = detailOf(t) || {};
  const goalData = state.goals?.[t.id] || det.goal || null;
  const parsedGoal = goalData && typeof BoardGoalBadge === "object" && BoardGoalBadge.parseGoalFact
    ? BoardGoalBadge.parseGoalFact(goalData)
    : null;
  const goalNode = parsedGoal && typeof BoardGoalBadge === "object" && BoardGoalBadge.renderGoalBadge
    ? cardPart("goal", cardSection("goal", el("h3", { textContent: "Goal" }), BoardGoalBadge.renderGoalBadge(parsedGoal, {
      controls: true,
      onAction: (action) => send(action, { id: t.id, objective: parsedGoal.objective }),
    })), t)
    : null;
  const partialNode = isRunning(t) && typeof BoardCardBadges === "object" && BoardCardBadges.renderPartialReply
    ? BoardCardBadges.renderPartialReply(det.partial_reply)
    : null;
  const cacheWarmth = typeof BoardCardParts === "object" && BoardCardParts.cardCacheWarmth
    ? BoardCardParts.cardCacheWarmth(t)
    : null;
  const contextNode = typeof BoardCardBadges === "object" && BoardCardBadges.renderContextWarmth
    // The context budget is det.context_budget; det.context is only one when it has its shape.
    ? BoardCardBadges.renderContextWarmth(det.context_budget || (det.context && (typeof det.context.percent === "number" || det.context.tier) ? det.context : null), cacheWarmth, {
      onHandoff: () => send("writeHandoff", { id: t.n }),
    })
    : null;
  const subagentsNode = typeof BoardCardBadges === "object" && BoardCardBadges.renderSubagents
    ? (() => {
      const rendered = BoardCardBadges.renderSubagents(det.subagents);
      return rendered ? cardPart("subagents", cardSection("subagents", el("h3", { textContent: "Sub-agents" }), rendered), t) : null;
    })()
    : null;
  const activityStripNode = typeof BoardCardBadges === "object" && BoardCardBadges.renderActivityStrip
    ? (() => {
      const rendered = BoardCardBadges.renderActivityStrip(det.activity_strip, det.child_lanes, {
        onOpenTask: (kidId) => openCard(String(kidId)),
      });
      return rendered ? cardPart("activityStrip", cardSection("activityStrip", el("h3", { textContent: "Activity strip" }), rendered), t) : null;
    })()
    : null;
  const runNode = typeof BoardRuns === "object" && BoardRuns.section
    ? (() => {
      const sec = BoardRuns.section(t.id);
      // A governed run its detail names, not read yet: the editor is asked for it once.
      if (!sec) askRun(t, det);
      return sec ? cardPart("run", cardSection("run", null, sec), t) : null;
    })()
    : null;
  node.append(acts, el("div", { className: "d-body" },
    goalNode,
    contextNode,
    cardSection("now", el("h3", { textContent: "Now" }), nowBlocks(t)),
    cardPart("subtasks", cardSection("run", el("h3", { textContent: "Subtasks" }), kidsView(t)), t),
    subagentsNode,
    activityStripNode,
    runNode,
    cardSection("reply", el("h3", { textContent: "Latest reply" }), partialNode, reply),
    cardSection("terminal", el("h3", { textContent: agyLive(t) || codexLive(t) || grokLive(t) ? panelName(t) : "Terminal" }), terminalView(t)),
    workSec, checksSec, cardPart("todos", cardSection("todos", el("h3", {}, el("span", { textContent: "Its own list" }),
      handing() && t.openTodos > 0 ? el("span", { className: "muted todo-open", textContent: `${t.openTodos} open`, title: "Left pending or in progress when its last turn ended" }) : null), todoView(t)), t),
    brief ? null : turnsSec, brief ? null : promptsSec, brief ? null : activitySec, brief ? null : timelineSec, brief ? null : delegationSec, brief ? null : detailsSec,
    brief && (turnsSec || promptsSec || activitySec || timelineSec || delegationSec || detailsSec) ? withToggle(el("details", { className: "more" },
      el("summary", { title: "Expand or collapse this card’s full prompt, turn history, activity log, timeline, and technical details." }, icon("right"), el("span", { textContent: "Prompt and details" })), el("div", { className: "d-body" }, turnsSec, promptsSec, activitySec, timelineSec, delegationSec, detailsSec)), briefOpen, t.id) : null));
  eaCardTools(node, t, acts);
  return node;
}

// ---- Model menus -----------------------------------------------------------------------------
// Governed runs (F75 / F114): the run an open card's detail names (run_id, runId, run or the last
// of runs), asked of the editor once per card and run. The editor reads `runs report` and, at the
// card's latest submitted commit, `runs readiness`; BoardRuns draws them.
const runsAsked = new Set();
function resetCardPanels() { runsAsked.clear(); }
function detailRunId(d) {
  const num = (v) => (Number.isInteger(v) && v > 0 ? v : typeof v === "string" && /^\d{1,12}$/.test(v) && Number(v) > 0 ? Number(v) : 0);
  if (!d || typeof d !== "object") return 0;
  const direct = num(d.run_id) || num(d.runId) || (d.run && typeof d.run === "object" ? num(d.run.id) : num(d.run));
  if (direct || !Array.isArray(d.runs) || !d.runs.length) return direct;
  const last = d.runs[d.runs.length - 1];
  return num(last && typeof last === "object" ? last.id : last);
}
function askRun(t, det) {
  const run = detailRunId(det), key = `${t.id}:${run}`;
  if (!run || runsAsked.has(key)) return;
  runsAsked.add(key);
  send("requestRun", { id: t.n, runId: run });
}

// ---- Model menus -----------------------------------------------------------------------------
// With a 0.5.0 command, each agent's models as its own program listed them (`entomatica models`),
// by name, with the id each runs (the idea of F88 and F123 in the original app's list; written here
// for this board). An agent always has a menu, never a bare text box: the text box stays what the
// form sends, the menu writes into it, and "Custom model ID…" shows it for a name the list does not
// have. A form that shows an agent says so to the editor (`modelsWanted`), which asks that agent's
// own program for its list when none is kept or the one kept is a day old (Robert, 2026-12-24). The
// line under the menu says so while it runs, and Refresh asks again. No prompt is sent and no model
// is called. Until Claude's list is there, its four standard names are offered. The effort menu
// offers the efforts the model picked names, else all that its agent takes, in the agent's words
// (agent-settings.js). Where an empty model is not the provider's default, `ownDefault` says what
// it is: { label, tip, is(choice) } (refine.js).
const OTHER_MODEL = "\u0001other";
const SYNC_MODELS = "\u0001sync";
const FALLBACK_MODEL_CHOICES = {
  claude: [["opus", "Opus"], ["sonnet", "Sonnet"], ["haiku", "Haiku"], ["fable", "Fable"]]
    .map(([value, label]) => ({ value, id: value, label, efforts: ["low", "medium", "high", "xhigh", "max"] })),
};
const liveModelMenus = new Set();
const listedModels = (provider) => (handing() && state.models && PROVIDER_NAMES[provider] ? state.models[provider] || { at: 0, choices: [] } : null);
function modelMenu(providerOf, input, effort, keepEffort = "", { keepFor = "", shown = () => true, ownDefault = null } = {}) {
  const pick = choose("Model", [], "Choose which AI model this agent uses. Leave on default to use the provider’s own default model.");
  pick.hidden = true;
  const ask = Object.assign(button("", () => send("modelsSync", { provider: providerOf() })), { className: "link" });
  const askAll = Object.assign(button("", () => send("modelsSync", { provider: "all" })), { className: "link" });
  const note = el("span", {}), asks = el("span", {}, " ", ask, " · ", askAll);
  const line = el("p", { className: "muted cmp-models", hidden: true }, note, asks);
  const first = [effort.options[0].value, effort.options[0].textContent];
  let other = false, sig = "", wanted = "", lastProvider = "", showing = "";
  function fillEfforts(provider, choices, value, drop, def) {
    const chosen = choices.find((c) => c.value === value) || (!value ? choices.find(def ? def.is : (c) => c.default) : null);
    // A model listed with no efforts takes none, when its agent lists them for its other models.
    const says = chosen && choices.some((c) => c.efforts?.length), all = agentRow(provider)?.efforts;
    const efforts = says ? chosen.efforts || [] : all?.length ? all : Object.keys(EFFORT_NAMES);
    const named = (e) => effortName(provider, e), starts = !def && chosen?.defaultEffort ? `, ${named(chosen.defaultEffort)}` : "";
    const items = [[first[0], first[1] + starts], ...efforts.map((e) => [e, named(e)])];
    // A task's own effort stays a choice, so that saving it changes nothing it was not asked to.
    if (refillSelect(effort, items, { drop, keep: provider === keepFor ? keepEffort : "", name: named })) effort.dispatchEvent(new Event("change"));
  }
  function sync(drop = false) {
    const provider = providerOf(), list = listedModels(provider), value = input.value.trim();
    const want = list && shown() ? provider : "";
    if (want !== wanted) { wanted = want; if (want) send("modelsWanted", { provider: want }); }
    if (provider !== lastProvider) { lastProvider = provider; other = false; }
    const name = PROVIDER_NAMES[provider], def = name && ownDefault ? ownDefault() : null;
    const asked = state.modelAsks || [], asking = asked.includes(provider), failed = state.modelFails?.[provider] || "";
    const key = JSON.stringify([provider, list, value, other, effort.value, asked, failed, def ? [def.label, def.tip] : null]);
    if (key === sig && !drop) return;
    sig = key;
    if (!name) { line.hidden = true; pick.hidden = true; input.hidden = false; fillEfforts(provider, [], value, drop, null); return; }
    const synced = list ? list.choices.filter((c) => c && typeof c.value === "string") : [];
    const choices = synced.length ? synced : FALLBACK_MODEL_CHOICES[provider] || [];
    line.hidden = !list; asks.hidden = asking;
    if (list) {
      const age = list.at ? shortAge(list.at * 1000) : "", rest = asked.map((p) => PROVIDER_NAMES[p]).filter(Boolean);
      setText(note, asking ? `Asking ${name} which models it has…` : failed ? `${name} did not list its models: ${failed}` : !synced.length ? "Exact models not fetched yet." : age ? `Listed ${age === "now" ? "just now" : age + " ago"}.` : "Listed by the command.");
      setText(ask, failed ? "Try again" : synced.length ? "Refresh" : `Fetch ${name} models`);
      ask.title = `Ask ${name}’s own program which models it has. It starts for a few seconds, sends no prompt and calls no model. It is asked by itself when you pick ${name} and its list is missing or a day old.`;
      setText(askAll, rest.length ? `Asking ${rest.join(", ")}…` : synced.length ? "Refresh all" : "Fetch all"); askAll.disabled = rest.length > 0;
      askAll.title = "Ask every agent’s own program which models it has (Claude, Codex, Grok, Antigravity), one at a time. Sends no prompt and calls no model.";
    }
    const matched = choices.find((c) => c.value === value) || choices.find((c) => c.id === value);
    const chosen = matched ? matched.value : value, kept = value && !matched && !other;
    fillSelect(pick, [def ? ["", def.label, false, def.tip] : ["", "Model · provider’s default", false, "Use whatever model this agent starts with by default"],
      ...choices.map((c) => [c.value, c.label + (c.default ? " · default" : "") + (c.hidden ? " · hidden" : ""), false, `Runs ${c.id || c.value}`]),
      ...(kept ? [[value, `${value} · custom`, false, "Not in the fetched list. Passed to the agent as entered."]] : []),
      ...(list && !asking ? [[SYNC_MODELS, synced.length ? "↻ Refresh models" : `↻ Fetch ${name} models`, false, `Ask ${name}’s own program which models it has (sends no prompt, calls no model)`]] : []),
      [OTHER_MODEL, "Custom model ID…", false, "Type a model ID that is not in this list"]]);
    pick.value = showing = other ? OTHER_MODEL : chosen;
    pick.hidden = false; input.hidden = !other;
    fillEfforts(provider, choices, chosen, drop, def);
  }
  pick.addEventListener("change", () => {
    if (pick.value === SYNC_MODELS) { pick.value = showing; send("modelsSync", { provider: providerOf() }); return; }
    other = pick.value === OTHER_MODEL;
    if (!other) input.value = pick.value;
    sync(!other);
    input.dispatchEvent(new Event("input"));
    if (other) input.focus();
  });
  input.addEventListener("input", () => sync());
  // Another agent was picked: the last one's model and effort are not its own.
  const agentPicked = () => { other = false; input.value = ""; effort.value = ""; sync(true); };
  return { pick, line, sync: () => sync(), agentPicked };
}

// ---- New task --------------------------------------------------------------------------------
const draft = savedDrafts.draft || {};
// Whether this view's form is its own: changed by you since its last add (form-start.js). While it
// is not, it starts on the board's last task, and follows it when a task is added elsewhere.
let formOwn = BoardStart.own(savedDrafts.draft), startPick = null, startSig = "";
let parentId = "";
// "Show title bar in New task", a switch in Controls kept for the board as ui.title-field (bar.js).
// Off by default so task naming stays with each provider's default title.
const showTitleBox = () => boardPref("title-field", false) === true;
const titleLabel = el("label", { className: "vh", htmlFor: "task-title", textContent: "Task title", hidden: !showTitleBox() });
const titleBox = el("input", { type: "text", id: "task-title", className: "cmp-title", placeholder: "Title (optional: the prompt’s first line is used)", maxLength: 200, value: draft.title || "", ariaLabel: "Task title", hidden: !showTitleBox() });
// The title Load handoff put in the box, which counts as nobody's typing while it is unchanged.
let filledTitle = "";
const promptBox = el("textarea", { id: "task-prompt", rows: 4, placeholder: "What should it do?", title: "Describe what you want the agent to do. Press Ctrl+Enter to add and start right away, or click Queue task to hold it in Queued.", value: draft.prompt || "", attr: { "aria-describedby": "ea-prompt-hint ea-reason" } });
const providerBox = choose("Agent", [["", "No agent · a terminal"], ...AGENT_PROVIDERS],
  "Choose which AI agent runs this task, or pick No agent to open a plain terminal with a program you choose.");
const modelBox = el("input", { type: "text", className: "cmp-model", placeholder: "Model · its default", ariaLabel: "Model", title: "Type a model ID the agent understands, or leave blank to use its default model.", value: draft.model || "", attr: { list: "task-models" } });
const modelList = el("datalist", { id: "task-models" });
const effortBox = choose("Effort", [["", "Effort · its default"], ...Object.entries(EFFORT_NAMES)],
  "How hard the model thinks before answering. Higher effort gives deeper reasoning but takes longer and uses more quota.");
const permissionBox = choose("Permissions", [["", "Permissions · its default"], ...ANY_PERMISSIONS],
  "What the agent may do without asking, in that agent’s own words. Point at a choice to read what it does.");
// "New tasks start on the permission used last", a switch in Controls kept for the board as
// ui.carry-permission (bar.js). Off until you turn it on: then Bypass is carried over too, and the
// form says so whenever what it shows was carried over and is Bypass.
const carryPermission = () => boardPref("carry-permission", false) === true;
// A saved form that is not this view's own and shows Bypass was carried over too.
let carriedBypass = !formOwn && draft.permission === "bypass";
const permissionNote = el("p", { className: "cmp-limit-note warn", hidden: true, role: "status", textContent: "Bypass, as on your last task: it skips every approval. Pick another to change it." });
const paintPermissionNote = () => {
  setText(permissionNote, `${permissionName(providerBox.value, "bypass")}, as on your last task: it skips every approval. Pick another to change it.`);
  permissionNote.hidden = !(carriedBypass && permissionBox.value === "bypass" && providerBox.value);
};
permissionBox.addEventListener("change", (e) => { if (e.isTrusted) carriedBypass = false; paintPermissionNote(); });
const placeBox = choose("Opens in", [["terminal", "This terminal"]],
  "Where the session opens: This terminal (ends if its tab closes), Terminal that keeps running (survives closing VS Code), or the agent’s own IDE panel.");
// Under the place, for a Codex task in Codex's panel (0.15.0): what the permission starts it with,
// and whether Codex's panel in this window is connected, with the way on.
const codexPlaceNote = el("div", { className: "cmp-limit-note cmp-codex", hidden: true });
let codexPlaceSig = "";
function paintCodexPlace(provider) {
  const shown = provider === "codex" && placeBox.value === "panel" && codexPanels();
  const sig = shown ? JSON.stringify([permissionBox.value, state.codexPanel]) : "";
  if (sig === codexPlaceSig) return;
  codexPlaceSig = sig;
  codexPlaceNote.hidden = !shown;
  codexPlaceNote.replaceChildren(...(shown ? [el("p", { className: "muted", textContent: codexPermissionWords(permissionBox.value) }), codexConnectionView()].filter(Boolean) : []));
}
// The same for a Grok task in Grok's panel (F131): whether it is connected, with Connect.
const grokPlaceNote = el("div", { className: "cmp-limit-note cmp-codex cmp-grok", hidden: true });
let grokPlaceSig = "";
function paintGrokPlace(provider) {
  const shown = provider === "grok" && placeBox.value === "panel" && grokPanels();
  const sig = shown ? String(state.grokPanel) : "";
  if (sig === grokPlaceSig) return;
  grokPlaceSig = sig;
  grokPlaceNote.hidden = !shown;
  grokPlaceNote.replaceChildren(...(shown ? [el("p", { className: "muted", textContent: "Its conversation runs in Grok’s own panel, through entomatica-grok. You answer its approvals and questions yourself, in Grok’s panel." }), grokConnectionView()].filter(Boolean) : []));
}
const accountBox = choose("Account", [["", "Default account"]],
  "Choose which logged-in account runs this task. Shows remaining allowance and automatically avoids accounts at a usage limit.");
// The tasks this one waits for, and the commands that check its work. Shown with a command that has them.
const afterBox = el("input", { type: "text", className: "cmp-after", placeholder: "After · task numbers, such as 3, 5", ariaLabel: "Wait for these tasks", maxLength: 200,
  title: "Wait to start until these task numbers are marked Done (for example: 3, 5). Leave blank to start right away.", value: draft.after || "" });
const checksBox = el("textarea", { rows: 2, className: "cmp-checks", placeholder: "Checks · one command a line, run in its folder", ariaLabel: "Checks", value: draft.checks || "",
  title: "Shell commands (one per line) run in the task’s folder before Finish accepts the work. They run under your own user account." });
const orderRow = el("div", { className: "cmp-more", hidden: true }, field("", afterBox), field("", checksBox));
// An on/off choice is a button whose own words say what is chosen (the idea of F100 in the original
// app's list; written here for this board). It keeps `checked` and says "change", as the checkbox it
// took the place of did, so the form sends the same.
function toggleButton(checked, onText, offText, title) {
  const b = el("button", { type: "button", className: "b b-sec tgl", title });
  let on = !!checked;
  const paint = () => { b.textContent = on ? onText : offText; b.setAttribute("aria-pressed", String(on)); };
  Object.defineProperty(b, "checked", { get: () => on, set: (value) => { on = !!value; paint(); } });
  b.addEventListener("click", () => { on = !on; paint(); b.dispatchEvent(new Event("change")); });
  paint();
  return b;
}
const worktreeBox = toggleButton(!!draft.worktree, "Own worktree", "In the project’s folder",
  "Own worktree: creates an isolated Git branch and folder so this task won’t disturb your main workspace. In the project’s folder: edits your current workspace directly. Click to switch.");
// With a 0.9.0 command and Own worktree: how often uncommitted work in the worktree is committed,
// merged with main, and fast-forwarded into the main folder while the task keeps running.
const SYNC_TO_MAIN_TIP = "Automatically commits uncommitted work in this task’s worktree, merges main into its branch, and fast-forwards your main project folder every few turns while the task keeps running. Never pushes, never stops the task, and leaves its worktree in place.";
const deliverBox = choose("Sync to main", DELIVER_TURNS.map(([n, w]) => [String(n), w]), SYNC_TO_MAIN_TIP);
const deliverField = el("label", { className: "cmp-dlv", hidden: true, title: SYNC_TO_MAIN_TIP }, el("span", { textContent: "Sync to main" }), deliverBox);
let deliverTouched = false, deliverKey = "";
deliverBox.addEventListener("change", () => { deliverTouched = true; });
const modelPicker = modelMenu(() => providerBox.value, modelBox, effortBox, "", { shown: () => !!boardUi.compose });
const permissionPicker = permissionMenu(() => providerBox.value, () => placeBox.value, permissionBox);
liveModelMenus.add(modelPicker).add(permissionPicker);
const MODEL_HINTS = { claude: ["fable", "opus", "sonnet", "haiku"], codex: [], grok: [], antigravity: [] };
providerBox.value = PROVIDER_NAMES[draft.provider] ? draft.provider : "";
setSelect(effortBox, draft.effort);
setSelect(permissionBox, draft.permission);
const subtaskName = el("span", {});
const detachSubtaskBtn = iconButton("Not a subtask", "x", () => { parentId = ""; syncComposer(); });
detachSubtaskBtn.title = "Detach from the parent task and create this as a standalone top-level task instead.";
const subtaskOf = el("div", { className: "cmp-sub", hidden: true }, icon("branch"), subtaskName, detachSubtaskBtn);
const eaRun = el("div", { className: "ea-run", id: "ea-run" });
const eaReason = el("p", { className: "ea-reason", id: "ea-reason", role: "status" });
const taskButton = button("Add task", () => submitTask(true), "Adds this task and starts it right away in the chosen place (Ctrl+Enter). If all slots are full or it waits on another task, it stays in Queued.", "b-pri");
// Every button that makes a task shares one look: the primary one, with a golden edge (F190).
taskButton.classList.add("task-btn");
taskButton.setAttribute("aria-describedby", "ea-run ea-reason");
const queueButton = button("Queue task", () => submitTask(false), "Adds this task to Queued without starting it, so you can review, edit, or start it later.", "queue-task-btn");
queueButton.setAttribute("aria-describedby", "ea-run ea-reason");
// With a 0.6.0 command: how much the chosen sign-in has used, and a note when it is at a limit
// (accounts.js). A pick the person makes is remembered for its provider.
const [accountRoom, accountNote] = signInHintEls();
const accountField = field("", accountBox, accountRoom, accountNote);
// Start from: a handoff doc's text, or a done task named by its title and a command (F101, F226).
// The editor shows the list and sends back only the words that go in. Nothing is added or started.
const loadButton = boardControl("loadHandoff", button("Load handoff…", () => send("loadHandoff"),
  "Pick a handoff doc from docs/handoffs/ and put its text in the prompt box. Nothing starts."));
const previousButton = boardControl("previousTask", button("Previous task…", () => askPreviousTask(), "Name a done task by its title. You can also type @task followed by a space."));
// F72 / F116: a plan from .entomatica/plans, previewed with its variables before you approve and
// queue it (plan-setup.js), with a 0.22.0 command. Nothing runs until you press Run there.
const planButton = button("Run a plan…", () => { if (typeof BoardPlanSetup === "object" && BoardPlanSetup.open) BoardPlanSetup.open(); },
  "Pick a plan, fill in its variables and preview its tasks. Nothing is queued until you approve and press Run.");
const plansShown = () => commandAtLeast("0.22.0") && typeof BoardPlanSetup === "object" && !!BoardPlanSetup.open;
const startFrom = el("div", { className: "cmp-tpl cmp-from", hidden: true }, el("span", { textContent: "Start from" }), loadButton, previousButton, planButton);
// Dictate: what you say goes in a box where its caret was, written by a speech program the editor
// runs on this computer. The microphone is on only after a press of Dictate, which is Stop while it
// records. The editor sends the words to this page only, named by the box that asked, and words for a
// box that has gone are dropped. Nothing is kept. Adapted from the original app's mic button and its
// dictated text (media/board/form.js: the mic button, paintMic and Add task's
// dictateCancel; media/board.js: the dictating, dictatedLive and dictated
// messages; r-spring/entomatical development/entomatica at 1a7e7f0, GNU GPL v3). Changed: the words go
// where the caret was, not at the end; each box asks by its name; a held session's type box has one.
let dictationNow = { state: "", target: "", elsewhere: false }; // this window's recording, as the editor says
let dictating = null; // { target, before, at, shown, live }: where this page's words go
function dictationBox(target) {
  if (target === "prompt") return boardUi.compose && promptBox.isConnected ? promptBox : null;
  const m = /^type:(\d+)$/.exec(target);
  return m ? document.querySelector(`input.type-line[data-focus-key="type:${m[1]}"]`) : null;
}
function dictateButton(target, kind) {
  const b = button("Dictate", (e) => { e.stopPropagation(); pressDictate(target); }, "", kind, "mic");
  b.classList.add("dictate-btn");
  b.dataset.dictate = target;
  paintDictateButton(b);
  return b;
}
function paintDictateButton(b) {
  const now = dictationNow, mine = !!now.state && now.target === b.dataset.dictate, busy = !!now.state && !mine;
  const [iconName, text, title] = !mine
    ? ["mic", "Dictate", busy ? "A recording is running for another box. Stop it first." : "Speak, and your words go in this box where the caret is. A speech program on this computer writes them; nothing is sent anywhere."]
    : now.state === "recording" ? ["stop", "Stop", "Stop and put your words here"]
    : now.state === "starting" ? ["mic", "Starting\u2026", "Starting the microphone\u2026"]
    : ["spin", "Finishing\u2026", "Finishing dictation\u2026"];
  const off = busy || (mine && now.state !== "recording"), key = [iconName, text, title, off].join("|");
  if (b.dataset.paint === key) return;
  b.dataset.paint = key;
  b.replaceChildren(icon(iconName), text);
  b.title = title;
  b.disabled = off;
  b.setAttribute("aria-pressed", mine && now.state === "recording" ? "true" : "false");
}
const paintDictateButtons = () => document.querySelectorAll("button[data-dictate]").forEach(paintDictateButton);
function pressDictate(target) {
  const now = dictationNow;
  if (now.state) {
    if (now.state === "recording" && now.target === target) send("dictate", { target });
    return;
  }
  const box = dictationBox(target);
  if (!box) return;
  const at = typeof box.selectionEnd === "number" ? box.selectionEnd : box.value.length;
  dictating = { target, before: box.value, at, shown: box.value, live: "" };
  // Pressed once: it cannot be pressed again until the editor says where it stands.
  dictationNow = { state: "starting", target, elsewhere: false };
  paintDictateButtons();
  send("dictate", { target });
}
// The words so far (live) or the last words, in place of any words shown before them.
function dictationWords(m, final) {
  const d = dictating;
  if (!d || m.target !== d.target || typeof m.text !== "string" || !m.text.trim()) return;
  if (final) dictating = null;
  const box = dictationBox(d.target);
  if (!box) { if (final) announce("The box you dictated into has gone, so the words were dropped."); return; }
  // Typed in meanwhile: the words go at the end of what is there now.
  if (box.value !== d.shown) { d.before = box.value; d.at = box.value.length; }
  const head = d.before.slice(0, d.at), tail = d.before.slice(d.at), words = m.text.trim();
  const lead = head && !/\s$/.test(head) ? " " : "", trail = tail && !/^\s/.test(tail) ? " " : "";
  box.value = head + lead + words + trail + tail;
  d.shown = box.value; d.live = final ? "" : words;
  const caret = head.length + lead.length + words.length;
  if (final) box.focus();
  if (final || document.activeElement === box) box.setSelectionRange(caret, caret);
  if (d.target === "prompt") settlePrompt(); else box.dispatchEvent(new Event("input"));
  if (final) announce("Your words are in the box.");
}
// Where this window's recording stands. Once it has ended, a Cancel takes out the words shown while
// you spoke.
function dictationState(m) {
  dictationNow = { state: typeof m.state === "string" ? m.state : "", target: typeof m.target === "string" ? m.target : "", elsewhere: m.elsewhere === true };
  if (!dictationNow.state && dictating) {
    const d = dictating, box = m.ended === "cancelled" && m.target === d.target ? dictationBox(d.target) : null;
    dictating = null;
    if (box && d.live && box.value === d.shown) {
      box.value = d.before;
      if (d.target === "prompt") settlePrompt(); else box.dispatchEvent(new Event("input"));
    }
  }
  paintDictateButtons();
}
// The box is sent or closed while it records: the recording is cancelled.
function dropDictation(target) {
  if (!dictating || dictating.target !== target) return;
  dictating = null;
  send("dictateCancel");
}
const promptDictate = dictateButton("prompt", "");

// Attach: the editor's file dialog, and one line for each file picked (the file half of F127 in the
// original app's list; written here for this board). Nothing is copied, and no image is pasted.
const attachButton = button("Attach…", () => send("attach"), "Pick files. Each file’s path goes in the prompt on a line of its own, for the session to open. Nothing is copied.", "", "file");
// F127: an image or file pasted into the prompt box (with no text beside it on the clipboard) is
// sent to the editor, which keeps it under .entomatica/attachments and sends its path back, to go
// in at the caret (attachPasted). Over 20 MB is not sent. Text pastes stay ordinary pastes.
if (typeof BoardDrafts === "object" && BoardDrafts.wirePasteAttachment) {
  BoardDrafts.wirePasteAttachment(promptBox, { target: "new", send });
}
// The paths the editor wrote for a paste, each on its own line at the box's caret.
function attachPasted(target, paths) {
  if (target !== "new" || typeof BoardDrafts !== "object") return;
  const text = BoardDrafts.formatAttachmentLines(paths);
  if (!text) return;
  if (!boardUi.compose) openComposer();
  const { value, caret } = BoardDrafts.insertAttachedAtCaret(promptBox.value, promptBox.selectionEnd, text);
  promptBox.value = value;
  promptBox.focus(); promptBox.setSelectionRange(caret, caret); settlePrompt();
  const n = text.split("\n").length;
  announce(n === 1 ? "Attached a pasted file to the prompt." : `Attached ${n} pasted files to the prompt.`);
}
const noAgentNote = el("p", { className: "muted", hidden: true, textContent: "With no agent, the prompt is not kept: the task opens a terminal with the program you pick. Choose an agent to keep it." });

// Saved prompts: one button for each that is on, under the prompt box. The words in the box are its
// subject; with none the editor asks for one. The command writes the prompt; only its text and the
// names of the parts it added come back. Nothing is added or started. Adapted from the original
// app's Prompts row, its Undo and the note under it (media/board/compose.js:
// syncPromptButtons, requestPrompt, applyBuiltPrompt, undoBuiltPrompt and paintPromptNote;
// r-spring/entomatical development/entomatica at 1a7e7f0, GNU GPL v3). Changed: the command builds
// the prompt, so there is no model check and no part to take out; a part found by matching words is
// said to be so; Save as prompt and Manage are asked in the editor.
const promptUndo = button("Undo", () => undoBuiltPrompt(), "Put back what was in the box before the prompt was written");
promptUndo.hidden = true;
// F229: the draft in the other view (the sidebar or the board in a tab), copied here only on a click
// of Copy sidebar draft / Copy editor draft in an empty, idle form (drafts.js). The other view's
// draft stays where it is; typing or changing a setting while it is asked for cancels the copy.
const peerCopy = button("Copy sidebar draft", () => { if (peerSync) peerSync.requestCopy(); }, "", "b-sec");
const peerNote = el("span", { className: "muted", role: "status" });
const peerRow = el("div", { className: "cmp-tpl cmp-peer", hidden: true }, peerCopy, peerNote);
const composerDraft = () => ({ title: titleBox.value, prompt: promptBox.value, provider: providerBox.value, model: modelBox.value, effort: effortBox.value, permission: permissionBox.value,
  place: placeBox.value, account: accountBox.value, after: afterBox.value, checks: checksBox.value, parentId, worktree: worktreeBox.checked, own: formOwn });
const peerSync = typeof BoardDrafts === "object" && BoardDrafts.createPeerDraftSync ? BoardDrafts.createPeerDraftSync({
  send,
  // Idle: no prompt being written, refined or dictated into the box.
  isIdle: () => !promptAsk && !(dictating && dictating.target === "prompt"),
  getDraft: composerDraft,
  // Only an agent this form offers, and with it a place it offers, can be copied in.
  controlsCompatible: (d) => !d.provider || !!PROVIDER_NAMES[d.provider],
  applyDraft: (d) => {
    if (!boardUi.compose) openComposer();
    titleBox.value = d.title; promptBox.value = d.prompt;
    providerBox.value = PROVIDER_NAMES[d.provider] ? d.provider : "";
    modelBox.value = d.model; setSelect(effortBox, d.effort);
    setSelect(permissionBox, d.permission);
    draft.place = d.place; draft.account = d.account; placeBox.value = d.place; accountBox.value = d.account;
    afterBox.value = d.after; checksBox.value = d.checks; worktreeBox.checked = d.worktree;
    parentId = d.parentId && renderTasksById.has(d.parentId) ? d.parentId : "";
    // The places and sign-ins are offered again for its agent before its own are chosen.
    composerSig = ""; composerFor = null; formOwn = true;
    syncComposer(); rememberDraft(); settlePrompt();
    promptBox.focus();
  },
  onUpdate: (ui) => {
    peerRow.hidden = ui.buttonHidden && !ui.notice;
    peerCopy.hidden = ui.buttonHidden;
    setText(peerCopy, ui.buttonLabel); peerCopy.title = ui.buttonTooltip; peerCopy.disabled = ui.buttonDisabled;
    setText(peerNote, ui.notice || "");
  },
}) : null;
// What another view said about its draft, relayed by the editor (board.js).
function peerDraftReceive(m) { if (peerSync) peerSync.handleMessage(m); }
const promptRow = el("div", { className: "cmp-tpl cmp-prompts", role: "group", ariaLabel: "Prompts", hidden: true });
const promptNote = el("div", { className: "cmp-tpl cmp-built", role: "status", hidden: true });
let promptAsk = null, builtPrompt = null, promptRowKey = "";
function promptTip(p) {
  if (typeof p.description === "string" && p.description.trim()) return p.description.trim();
  const first = typeof p.prompt === "string" ? p.prompt.split(/\r?\n/).map((l) => l.trim()).find(Boolean) || "" : "";
  return first.length > 140 ? first.slice(0, 139).trimEnd() + "…" : first;
}
function syncPromptRow() {
  const shown = handing() && Array.isArray(state.prompts), on = shown ? state.prompts.filter((p) => p.enabled) : [];
  const manage = shown && state.prompts.length > 0 && boardControlVisible("promptManage");
  const key = JSON.stringify([shown, on.map((p) => [p.id, p.name, promptTip(p)]), manage]);
  if (key !== promptRowKey) {
    promptRowKey = key;
    promptRow.hidden = !shown;
    promptRow.replaceChildren(...(shown ? [el("span", { textContent: "Prompts" }), ...on.map((p) => button(p.name, () => requestPrompt(p), promptTip(p))),
      button("Save as prompt…", () => send("promptSave", { text: promptBox.value }),
        "Save the words in the prompt box as a prompt with a button of its own. Write {{subject}} where the subject goes: the words in the box when you press its button."),
      manage ? button("Manage…", () => send("promptManage"), "Switch saved prompts on or off, or delete one. You confirm a delete first.") : null, promptUndo] : []));
  }
  paintPromptNote();
}
function requestPrompt(p) {
  // A second press while a written prompt stands uses the same subject, and Undo still goes back to the first words.
  const standing = builtPrompt && promptBox.value === builtPrompt.text, previous = standing ? builtPrompt.previous : promptBox.value;
  promptAsk = { requestId: `b${Date.now().toString(36)}${Math.random().toString(36).slice(2, 6)}`, value: promptBox.value, previous };
  send("promptBuild", { prompt: p.id, requestId: promptAsk.requestId, subject: previous.trim() });
}
function promptBuilt(m) {
  const ask = promptAsk;
  if (!ask || ask.requestId !== m.requestId) return;
  promptAsk = null;
  if (typeof m.text !== "string" || !m.text.trim()) return;
  if (promptBox.value !== ask.value) { announce("The prompt box changed while the prompt was written, so it was left as it is."); return; }
  const parts = (Array.isArray(m.parts) ? m.parts : []).filter((p) => p && typeof p.label === "string").map((p) => ({ label: p.label, guess: !!p.guess }));
  builtPrompt = { previous: ask.previous, text: m.text.replace(/\s+$/, ""), name: typeof m.name === "string" ? m.name : "Saved", parts };
  if (!boardUi.compose) openComposer();
  promptBox.value = builtPrompt.text;
  // The box keeps its own line endings, so what it holds now is the prompt as written.
  builtPrompt.text = promptBox.value;
  promptBox.setSelectionRange(0, 0); promptBox.scrollTop = 0;
  promptBox.focus(); settlePrompt();
  announce(`${builtPrompt.name} prompt written in the box. Nothing was added or started.`);
}
function undoBuiltPrompt() {
  const b = builtPrompt;
  if (!b) return;
  builtPrompt = null;
  promptBox.value = b.previous;
  promptBox.focus(); settlePrompt();
  announce("Put back what was in the box.");
}
// Under the row: the parts the command added. Gone once the box no longer holds the prompt as written.
function paintPromptNote() {
  if (builtPrompt && promptBox.value !== builtPrompt.text) builtPrompt = null;
  promptUndo.hidden = !builtPrompt;
  const b = builtPrompt, key = b ? JSON.stringify([b.name, b.parts]) : "";
  if (promptNote.dataset.key === key) return;
  promptNote.dataset.key = key; promptNote.hidden = !b;
  if (!b) { promptNote.replaceChildren(); return; }
  const guessed = b.parts.filter((p) => p.guess).length;
  promptNote.replaceChildren(
    el("span", { textContent: b.parts.length ? `${b.name} prompt written from your words, with:` : `${b.name} prompt written from your words. Nothing else was added.` }),
    ...b.parts.map((p) => chipEl(p.guess ? `${p.label} · found by words` : p.label, p.guess ? "warn" : "", p.guess ? "Found by matching words. It may not bear on this." : "Named in your words")),
    ...(guessed ? [el("span", { textContent: guessed === b.parts.length ? "These were found by matching words and may not bear on it." : "Those marked were found by matching words and may not bear on it." })] : []));
}
promptBox.addEventListener("input", paintPromptNote);
// A draft this view kept from before is offered to the other view at once (F229).
if (peerSync) peerSync.syncOffer();

// Under the title, while it and the prompt are typed: the open tasks this one looks like, at most
// three, by the rule the command uses when a task is added (alike.js, from src/alike.rs). Only said:
// it blocks nothing, and it goes when the words no longer match (F205).
const alikeLine = el("div", { className: "cmp-alike muted", hidden: true, role: "status", attr: { "aria-live": "polite" } });
let alikeKey = "";
function paintAlike() {
  // Read only while the form is open: the board is drawn again far more often than a key is pressed.
  if (!boardUi.compose) return;
  const prompt = promptBox.value.trim(), provider = providerBox.value;
  // The title Add task would send (submitTask), and the prompt only with an agent.
  const first = prompt.split("\n").find((line) => line.trim() && !/^<!--.*-->$/.test(line.trim())) || "";
  const title = ((showTitleBox() ? titleBox.value.trim() : "") || first).replace(/\s+/g, " ").slice(0, 120).trim();
  const tasks = state.tasks || [];
  const hits = title || prompt ? BoardAlike.overlap(title, provider ? prompt : "", tasks, parentId) : [];
  const key = JSON.stringify(hits.map((h) => [h.t.n, h.t.title, h.t.state, h.reasons]));
  if (key === alikeKey) return;
  alikeKey = key;
  alikeLine.hidden = !hits.length;
  alikeLine.replaceChildren(...hits.map((h) => el("p", { textContent: `Looks like #${h.t.n} ${h.t.title} (${h.t.state}): both name ${h.reasons.join("; ")}.` })));
}

const recipeBarSlot = el("div", { className: "cmp-recipes", hidden: true });
const taskForm = el("section", { className: "form cmp" }, subtaskOf, recipeBarSlot,
  el("div", { className: "cmp-box" }, titleLabel, titleBox, alikeLine,
    el("label", { className: "vh", htmlFor: "task-prompt", textContent: "Task prompt" }), promptBox,
    el("div", { className: "cmp-tools" }, el("span", { className: "muted", id: "ea-prompt-hint", textContent: "Ctrl+Enter adds and starts the task" }), el("div", { className: "row prompt-row" }, promptDictate, attachButton)),
    startFrom, promptRow, promptNote, peerRow),
  noAgentNote,
  el("strong", { className: "ea-label", textContent: "Run with" }),
  el("div", { className: "cmp-grid" }, field("", providerBox), field("", modelPicker.pick, modelBox, modelList), field("", effortBox), field("", permissionBox, permissionNote, permissionPicker.note), field("", placeBox, codexPlaceNote, grokPlaceNote), accountField),
  modelPicker.line,
  orderRow,
  el("div", { className: "cmp-opts" }, worktreeBox, deliverField),
  eaRun, eaReason, el("div", { className: "add" }, queueButton, taskButton));
// Only what you do yourself to what the form keeps makes it this view's own: the page's own changes
// to it say nothing. The switches say so with their click, since their change is the page's.
const OWN_BOXES = new Set([titleBox, promptBox, providerBox, modelBox, modelPicker.pick, effortBox, permissionBox, placeBox, accountBox, afterBox, checksBox]);
for (const type of ["input", "change"]) taskForm.addEventListener(type, (e) => { if (e.isTrusted && OWN_BOXES.has(e.target)) markFormOwn(); }, true);
worktreeBox.addEventListener("click", (e) => { if (e.isTrusted) markFormOwn(); });
const closeComposerBtn = iconButton("Close", "x", () => closeComposer());
closeComposerBtn.title = "Close the New task form. Your unfinished draft stays saved.";
const composerBox = el("div", { className: "cmp-wrap" },
  el("div", { className: "cmp-h" }, el("h3", { textContent: "New task" }), agentLegend(), closeComposerBtn), taskForm);

// Control Desk Run Recipes: read or apply one preset combo (provider, model, effort, permission,
// place, account) without auto-adding or auto-starting anything.
function currentComposerRecipe() {
  return {
    provider: providerBox.value, model: modelBox.value.trim(), effort: effortBox.value,
    permission: permissionBox.value, place: placeBox.value, account: accountBox.value,
  };
}
function applyRecipeToComposer(r) {
  if (!r || typeof r !== "object") return;
  markFormOwn();
  const provider = PROVIDER_NAMES[r.provider] ? r.provider : "";
  providerBox.value = provider;
  modelBox.value = typeof r.model === "string" ? r.model : "";
  setSelect(effortBox, r.effort);
  setSelect(permissionBox, r.permission);
  carriedBypass = false;
  paintPermissionNote();
  const bestAcct = provider && !r.account && typeof bestFreeAccount === "function" ? bestFreeAccount(provider) : (r.account || "");
  draft.place = typeof r.place === "string" ? r.place : "";
  draft.account = provider === "antigravity" ? "" : bestAcct;
  composerSig = ""; composerFor = null;
  if (!boardUi.compose) openComposer();
  syncComposer();
  if (r.place && [...placeBox.options].some((o) => o.value === r.place)) placeBox.value = r.place;
  if (r.effort && [...effortBox.options].some((o) => o.value === r.effort)) effortBox.value = r.effort;
  if (draft.account && [...accountBox.options].some((o) => o.value === draft.account)) accountBox.value = draft.account;
  rememberDraft();
  promptBox.focus();
}

function rememberDraft() {
  vscode.setState({ ...(vscode.getState?.() || {}), draft: { title: titleBox.value, prompt: promptBox.value, provider: providerBox.value, model: modelBox.value,
    effort: effortBox.value, permission: permissionBox.value, place: placeBox.value, account: accountBox.value, worktree: worktreeBox.checked,
    after: afterBox.value, checks: checksBox.value, own: formOwn } });
  // Whether this view has a draft another view could copy changed, perhaps (F229).
  if (peerSync) peerSync.syncOffer();
}
// The form starts on the board's last task (the pref ui.new-task), unless this view's form is its
// own or has words in it. Called when the board's prefs arrive or change.
function startWhereLeft() {
  const carry = carryPermission();
  // The switch turned off: a Bypass the form carried over, and you did not pick, goes back to the default.
  if (!carry && carriedBypass && permissionBox.value === "bypass") { permissionBox.value = ""; carriedBypass = false; paintPermissionNote(); rememberDraft(); }
  // The same rule the host test reads (form-start.js, own), with this view's form as it is now.
  if (parentId || BoardStart.own({ own: formOwn, title: titleBox.value, prompt: promptBox.value, after: afterBox.value, checks: checksBox.value })) return;
  const last = BoardStart.take(boardPref("new-task", null), { bypass: carry });
  const sig = last ? JSON.stringify(last) : "";
  if (!last || sig === startSig) return;
  startSig = sig;
  startPick = { provider: last.provider, account: last.account };
  providerBox.value = last.provider;
  modelBox.value = last.model;
  setSelect(effortBox, last.effort);
  setSelect(permissionBox, last.permission); carriedBypass = last.permission === "bypass";
  placeBox.value = last.place; draft.place = last.place;
  draft.account = last.account;
  worktreeBox.checked = last.worktree;
  // The sign-ins and places are offered again for this agent, and the effort once its model's are.
  composerSig = ""; composerFor = null;
  syncComposer();
  if ([...effortBox.options].some((o) => o.value === last.effort)) effortBox.value = last.effort;
  rememberDraft();
}
function markFormOwn() {
  if (formOwn) return;
  formOwn = true; startPick = null;
  rememberDraft();
}
let composerSig = "", composerFor = null, accountSwap = "";
// Claude's panel is offered for Claude, Antigravity's for Antigravity with a 0.13.0 command, and the
// agent's settings only when there is an agent.
function panelPlaces(provider) {
  if (provider === "claude") return [["panel", "Opens in Claude’s panel"]];
  if (provider === "antigravity" && agyPanels()) return [["panel", "Opens in Antigravity’s panel"]];
  if (provider === "codex" && codexPanels()) return [["panel", "Opens in Codex’s panel"]];
  if (provider === "grok" && grokPanels()) return [["panel", "Opens in Grok’s panel"]];
  return [];
}
function syncComposer() {
  const provider = providerBox.value, names = (state.accounts || []).filter((a) => a.provider === provider).map((a) => a.name);
  const reading = usageOn() && !!provider;
  const sig = JSON.stringify([provider, names, reading ? [state.usage, state.limits, Math.floor(Date.now() / 60_000)] : null, agyPanels(), codexPanels(), grokPanels()]);
  if (sig !== composerSig) {
    composerSig = sig;
    // A new provider, or sign-ins read for the first time: its remembered pick is chosen, unless the
    // form opens with a draft's own, and a pick at a limit gives way to the first free sign-in.
    const fresh = `${provider}|${reading}` !== composerFor, first = composerFor === null;
    composerFor = `${provider}|${reading}`;
    const place = placeBox.value || draft.place || "terminal";
    let account = accountBox.value || draft.account || "";
    if (fresh) accountSwap = "";
    // The board's last task's sign-in, for its agent, until you change the form: kept waiting when
    // the sign-ins have not arrived yet.
    let fromBoard = false;
    if (startPick && startPick.provider === provider && (fresh || startPick.unseen)) {
      account = startPick.account; startPick.unseen = !!account && !names.includes(account); fromBoard = true;
    } else if (fresh && reading && !(first && draft.account)) {
      const saved = boardPref("account." + provider, null);
      if (typeof saved === "string") account = saved;
    }
    const places = [["terminal", "Opens in this terminal"], ["held", "Opens in a terminal that keeps running"]];
    places.push(...panelPlaces(provider));
    fillSelect(placeBox, places); placeBox.value = places.some(([v]) => v === place) ? place : "terminal";
    fillSelect(accountBox, reading ? signInChoices(provider) : [["", "Default account"], ...names.map((n) => [n, n])]); accountBox.value = names.includes(account) ? account : "";
    if ((fresh || fromBoard) && reading) { const pick = signInPick(provider, accountBox.value); accountBox.value = pick.name; accountSwap = pick.note; }
    // An empty pick is a pick too: the draft read at load must not bring an older one back.
    draft.account = accountBox.value;
    modelList.replaceChildren(...(MODEL_HINTS[provider] || []).map((value) => el("option", { value })));
    if (provider) accountField.dataset.provider = provider; else delete accountField.dataset.provider;
  }
  paintSignInHints(provider, accountBox.value, accountRoom, accountNote, accountSwap);
  for (const box of [modelBox, effortBox, permissionBox, accountBox]) box.closest(".fld").hidden = !provider;
  // A window's Codex has one sign-in, so a task in Codex's panel takes no other: none is offered.
  if (provider === "codex" && placeBox.value === "panel" && codexPanels()) {
    accountBox.closest(".fld").hidden = true;
    if (accountBox.value) { accountBox.value = ""; draft.account = ""; accountSwap = ""; }
  }
  paintCodexPlace(provider);
  paintGrokPlace(provider);
  paintPermissionNote();
  // Refine draft, with a command that has it (refine.js, loaded after this file).
  if (typeof syncRefine === "function") syncRefine();
  for (const menu of liveModelMenus) menu.sync();
  const parent = parentId && renderTasksById.get(parentId);
  if (parentId && !parent && snapshotReady) parentId = "";
  subtaskOf.hidden = !parent; if (parent) setText(subtaskName, `Subtask of ${parent.title}`);
  const showTitle = showTitleBox();
  titleLabel.hidden = !showTitle;
  titleBox.hidden = !showTitle;
  const hasText = !!(promptBox.value.trim() || (showTitle && titleBox.value.trim()));
  taskForm.classList.toggle("has-text", hasText);
  paintAlike();
  // What an empty title box means: with a 0.7.0 command, the provider's default title applies.
  const namedByClaude = provider === "claude" && commandAtLeast("0.7.0");
  const titleHint = namedByClaude
    ? "Title (optional: Claude Code names it after its first reply)"
    : provider && commandAtLeast("0.7.0")
      ? "Title (optional: uses provider default title)"
      : "Title (optional: the prompt’s first line is used)";
  // What the command gives a new worktree task: the board's setting, or none for a subtask.
  const delivers = worktreeBox.checked && delivering(), given = parent ? 0 : state.deliver ?? 0;
  deliverField.hidden = !delivers;
  if (delivers) {
    const key = JSON.stringify(deliverChoices(given));
    if (key !== deliverKey) { const was = deliverBox.value; deliverKey = key; fillSelect(deliverBox, deliverChoices(given)); deliverBox.value = was; }
    if (!deliverTouched || ![...deliverBox.options].some((o) => o.value === deliverBox.value)) deliverBox.value = String(given);
  }
  if (titleBox.placeholder !== titleHint) {
    titleBox.placeholder = titleHint;
    titleBox.title = namedByClaude
      ? "Left empty, the prompt’s first line stands in until Claude Code names the task after its first reply. A title you type stays."
      : provider && commandAtLeast("0.7.0")
        ? "Left empty, the prompt’s first line stands in and the provider keeps its default IDE tab title. A title you type stays."
        : "Optional title for this card. Leave blank to use the first line of your prompt.";
  }
  // The shared look may hide a control by name or by its Everyday preset, so this is asked each time.
  for (const node of [loadButton, previousButton]) node.hidden = !boardControlVisible(node.dataset.boardControl);
  planButton.hidden = !plansShown();
  startFrom.hidden = (!handing() || (loadButton.hidden && previousButton.hidden)) && planButton.hidden;
  if (!handing()) { loadButton.hidden = true; previousButton.hidden = true; }
  syncPromptRow();
  noAgentNote.hidden = !!provider || !promptBox.value.trim();
  const ordering = finishing();
  orderRow.hidden = !ordering;
  const after = ordering ? pageTaskList(afterBox.value) : [], checks = ordering ? pageCheckList(checksBox.value) : [];
  const reason = !snapshotReady ? "Loading board…" : !hasText ? "Write a task first" : !after ? "After takes task numbers, such as 3, 5" : !checks ? "At most 20 checks, each one line" : "";
  taskButton.disabled = !!reason; taskButton.title = reason || "Adds this task and starts it right away in the chosen place (Ctrl+Enter). If all slots are full or it waits on another task, it stays in Queued.";
  queueButton.disabled = !!reason; queueButton.title = reason || "Adds this task to Queued without starting it, so you can review, edit, or start it later.";
  setText(eaReason, reason); eaReason.hidden = !reason;
  const word = (box) => box.selectedOptions[0]?.textContent?.trim() || "";
  const holds = (after || []).filter((n) => { const k = renderTasksById.get(String(n)); return k && k.state !== "done"; });
  const action = holds.length ? `Will queue · it waits for ${numbered(holds)}`
    : freeSlot() ? "Add task starts immediately · Queue task leaves it queued" : `Will queue · ${state.occupied} of ${state.limit} slots in use`;
  const settings = [provider ? PROVIDER_NAMES[provider] : "No agent: you pick a program when it starts", provider && modelBox.value.trim(), provider && effortBox.value && `${word(effortBox)} effort`,
    provider && permissionBox.value && word(permissionBox), word(placeBox), provider && accountBox.value, worktreeBox.checked && "Own worktree",
    delivers && deliverBox.value !== "0" && `Auto-syncs to main ${word(deliverBox).toLowerCase()}`,
    parent && `Subtask of ${parent.title}`,
    after?.length && `After ${numbered(after)}`, checks?.length && plural(checks.length, "check")].filter(Boolean).join(" · ");
  const runSig = JSON.stringify([action, settings, permissionBox.value]);
  if (eaRun.dataset.signature !== runSig) {
    eaRun.dataset.signature = runSig;
    eaRun.replaceChildren(el("strong", { textContent: action }), el("div", { textContent: settings, className: permissionBox.value === "bypass" ? "warn" : "muted" }));
  }
}
function submitTask(startNow = true) {
  const start = startNow !== false;
  const prompt = promptBox.value.trim(), provider = providerBox.value;
  // A handoff doc's marker line is for the command, not a title.
  const first = prompt.split("\n").find((line) => line.trim() && !/^<!--.*-->$/.test(line.trim())) || "";
  const typed = showTitleBox() ? titleBox.value.trim() : "", untitled = !typed || typed === filledTitle;
  const title = (typed || first).replace(/\s+/g, " ").slice(0, 120).trim();
  if (!title) { promptBox.focus(); return; }
  // What it waits for and its checks go only to a command that has them, and only when given.
  const order = finishing() ? { after: afterBox.value.trim() || undefined, checks: checksBox.value.trim() || undefined } : {};
  // A title nobody typed is said to be one: with a 0.7.0 command the provider keeps its default
  // title (and Claude Code's title updates the card). No helper model call is spawned.
  // A Long Horizon test case at the end of the prompt goes with its labels (horizon.js). The editor
  // checks them again against the prompt itself, and keeps a record only with the setting on.
  const longHorizon = provider && typeof activeHorizonAttachment === "function" ? activeHorizonAttachment(prompt) : undefined;
  send("add", { title, untitled, prompt: provider ? prompt : "", provider, model: provider ? modelBox.value.trim() : "", effort: provider ? effortBox.value : "", permission: provider ? permissionBox.value : "",
    place: placeBox.value, account: provider ? accountBox.value : "", worktree: worktreeBox.checked, start, parent: parentId ? Number(parentId) : undefined, ...order,
    // Its own delivery setting; the editor changes it after the add only when it differs from what the command gave.
    deliver: worktreeBox.checked && delivering() ? Number(deliverBox.value) : undefined, ...(longHorizon ? { longHorizon } : {}) });
  // Where the next task starts, in every view and window of this board (form-start.js). Bypass only
  // with the board's switch on, and then the form says it was carried over.
  const carry = carryPermission();
  const used = BoardStart.of({ provider, account: provider ? accountBox.value : "", model: provider ? modelBox.value.trim() : "", effort: provider ? effortBox.value : "",
    permission: provider ? permissionBox.value : "", place: placeBox.value, worktree: worktreeBox.checked, start }, { bypass: carry });
  saveBoardPref("new-task", used);
  formOwn = false; startPick = { provider: used.provider, account: used.account }; startSig = JSON.stringify(used);
  if (permissionBox.value === "bypass") { if (carry) carriedBypass = true; else permissionBox.value = used.permission; }
  titleBox.value = ""; promptBox.value = ""; parentId = ""; afterBox.value = ""; checksBox.value = ""; filledTitle = ""; deliverTouched = false;
  // A refinement of the draft goes with it (refine.js).
  if (typeof dropRefinement === "function") dropRefinement();
  // So does its Long Horizon test case (horizon.js).
  if (typeof clearHorizonAttachment === "function") clearHorizonAttachment();
  rememberDraft(); announce(`${start ? "Added" : "Queued"} ${title}`);
  closeComposer();
}
function composeSubtask(t) { parentId = t.id; openComposer(); }
for (const box of [titleBox, promptBox, modelBox, afterBox, checksBox]) box.addEventListener("input", () => { rememberDraft(); syncComposer(); });
// The person's own pick of a sign-in is remembered for its provider, and the note of a pick made for them goes.
accountBox.addEventListener("change", () => { accountSwap = ""; draft.account = accountBox.value; if (usageOn() && providerBox.value) saveBoardPref("account." + providerBox.value, accountBox.value); });
// Switching agents clears the last one's model and effort, and a permission the new one does not have.
providerBox.addEventListener("change", () => { modelPicker.agentPicked(); permissionPicker.agentPicked(); });
for (const box of [providerBox, effortBox, permissionBox, placeBox, accountBox, worktreeBox, deliverBox]) box.addEventListener("change", () => { rememberDraft(); syncComposer(); });
taskForm.addEventListener("keydown", (e) => { if (e.key === "Enter" && (e.ctrlKey || e.metaKey) && !taskButton.disabled) { e.preventDefault(); submitTask(true); } });

// Text the editor sends for the prompt box: a handoff doc's prompt (Load handoff), or the line that
// names a done task (Previous task). It goes in first, in place of "@task " or on its own lines at
// the end, never over the person's words. Adapted from the original app's insertPrompt and requestPreviousCard
// (media/board/compose.js and board.js, r-spring/entomatical
// development/entomatica at 1a7e7f0, GNU GPL v3); changed: "@task" for "@card", the editor sends
// only the words to put in, and a late answer goes at the end once the box has changed.
// The box's own input listeners keep the draft and the form in step.
function settlePrompt() { promptBox.dispatchEvent(new Event("input")); titleBox.dispatchEvent(new Event("input")); }
function appendLines(text) {
  const now = promptBox.value.replace(/\s+$/, "");
  promptBox.value = now ? `${now}\n\n${text}` : text;
  promptBox.setSelectionRange(promptBox.value.length, promptBox.value.length);
}
// A handoff doc's prompt goes first, since the command reads its marker line at the start of a
// prompt; any words already in the box follow it after a blank line.
function insertPrompt(prompt, title) {
  if (typeof prompt !== "string" || !prompt.trim()) return;
  if (!boardUi.compose) openComposer();
  const had = promptBox.value.trim();
  promptBox.value = had ? `${prompt.replace(/\s+$/, "")}\n\n${had}` : prompt.replace(/\s+$/, "");
  promptBox.setSelectionRange(promptBox.value.length, promptBox.value.length);
  // A handoff doc's title stands in like the prompt's first line: nobody typed it, unless it is changed.
  if (showTitleBox() && !titleBox.value.trim() && typeof title === "string" && title.trim()) { titleBox.value = title.trim().slice(0, 200); filledTitle = titleBox.value.trim(); }
  promptBox.focus(); settlePrompt();
  announce("Loaded the handoff doc into the prompt. Nothing was added or started.");
}
// Attach: one line for each file picked, at the end of the prompt.
function attachPaths(paths) {
  const lines = (Array.isArray(paths) ? paths : []).filter((p) => typeof p === "string" && p.trim() && !/[\r\n]/.test(p)).map((p) => `Attached file: ${p}`);
  if (!lines.length) return;
  if (!boardUi.compose) openComposer();
  appendLines(lines.join("\n"));
  promptBox.focus(); settlePrompt();
  announce(lines.length === 1 ? "Attached a file to the prompt." : `Attached ${lines.length} files to the prompt.`);
}
// From the button, the line goes on its own at the end. From "@task " it takes the place of those words.
let previousAsk = null;
function askPreviousTask(replace = null) {
  if (!handing()) return;
  const requestId = `p${Date.now().toString(36)}${Math.random().toString(36).slice(2, 6)}`;
  previousAsk = { requestId, value: promptBox.value, replace };
  send("previousTask", { requestId });
}
function previousTaskAnswer(requestId, text) {
  const ask = previousAsk;
  if (!ask || ask.requestId !== requestId) return;
  previousAsk = null;
  if (typeof text !== "string" || !text) return;
  if (!boardUi.compose) openComposer();
  if (promptBox.value !== ask.value) appendLines(text);
  else if (ask.replace) {
    const [start, end] = ask.replace, before = promptBox.value.slice(0, start), after = promptBox.value.slice(end);
    const lead = before && !/\s$/.test(before) ? " " : "", tail = after && !/^\s/.test(after) ? " " : "";
    promptBox.setRangeText(lead + text + tail, start, end, "end");
  } else appendLines(text);
  promptBox.focus(); settlePrompt();
}
// Typing "@task " opens the same list. The two words are replaced by what is picked, or stay.
promptBox.addEventListener("input", (e) => {
  if (!handing() || !boardControlVisible("previousTask") || e.inputType !== "insertText" || e.data !== " ") return;
  const end = promptBox.selectionEnd, before = promptBox.value.slice(0, end);
  if (/(?:^|\s)@task $/i.test(before)) askPreviousTask([end - "@task ".length, end]);
});

// ---- New task from selected text -------------------------------------------------------------
// Select some of a task's reply, answer or prompt and a small button offers a new task that quotes
// it, as a subtask of that task (F206). Adapted from the original app's selection action
// (media/board/card.js, replySelBar, and compose.js, newCardFromSelection;
// r-spring/entomatical development/entomatica at 1a7e7f0, GNU GPL v3); changed: "task" for "card",
// the source is named by its number, and no scale is applied to the position.
let selFrom = null;
const selButton = button("New card from selection", (e) => { e.preventDefault(); const from = selFrom; hideSelBar(); if (from) newTaskFromSelection(from.id, from.text); },
  "Open New task with the selected text quoted, as a subtask of this task. Nothing is added until you press Add task or Queue task.", "b-sec");
const selBar = el("div", { className: "vs sel-action", hidden: true }, selButton);
selBar.addEventListener("pointerdown", (e) => e.preventDefault()); // keep the selection while clicking
function hideSelBar() { selBar.hidden = true; selFrom = null; }
function selectedQuote() {
  const sel = window.getSelection();
  if (!sel || sel.isCollapsed || !sel.rangeCount) return null;
  const text = sel.toString().trim();
  if (text.length < 3) return null;
  const range = sel.getRangeAt(0), node = range.commonAncestorContainer, at = node.nodeType === 1 ? node : node.parentElement;
  const part = at?.closest?.(".reply, .turn-r, .turn-p, .prompt");
  const host = part?.closest(".card[data-task]");
  if (!part || !host || at.closest("input, textarea, [contenteditable], .xterm")) return null;
  return { id: host.dataset.task, text, rect: range.getBoundingClientRect() };
}
let selPending = 0;
function placeSelBar() {
  selPending = 0;
  const found = selectedQuote();
  if (!found || !renderTasksById.get(found.id)) { hideSelBar(); return; }
  selFrom = { id: found.id, text: found.text };
  if (!selBar.isConnected) document.body.append(selBar);
  selBar.hidden = false;
  const w = selBar.offsetWidth, h = selBar.offsetHeight, r = found.rect;
  selBar.style.left = `${Math.max(6, Math.min(r.left, window.innerWidth - w - 6))}px`;
  selBar.style.top = `${r.bottom + h + 8 > window.innerHeight ? Math.max(6, r.top - h - 6) : r.bottom + 6}px`;
}
const queueSelBar = () => { if (!selPending) selPending = requestAnimationFrame(placeSelBar); };
document.addEventListener("selectionchange", queueSelBar);
document.addEventListener("keydown", (e) => { if (e.key === "Escape" && !selBar.hidden) hideSelBar(); });
window.addEventListener("blur", hideSelBar);
function newTaskFromSelection(sourceId, excerpt) {
  const t = renderTasksById.get(String(sourceId));
  if (!t || typeof excerpt !== "string" || !excerpt.trim()) return;
  const clipped = excerpt.trim().replace(/^↩\s*/, "").slice(0, 4000); // the reply's arrow is not its words
  const quoted = clipped.split(/\r?\n/).map((line) => `> ${line}`).join("\n");
  const header = `From task #${t.id} "${t.title}"${t.isolated ? ` (branch ${t.branch})` : ""}:`;
  parentId = t.id;
  if (!boardUi.compose) openComposer();
  appendLines(`${header}\n\n${quoted}\n\n`);
  promptBox.focus(); settlePrompt();
  window.getSelection()?.removeAllRanges();
}

// ---- Edit a task -----------------------------------------------------------------------------
function openTaskEditor(t) {
  const dlg = el("dialog", { className: "vs ea-dialog task-editor", ariaLabel: `Edit ${t.title}` });
  const title = el("input", { type: "text", value: t.title, maxLength: 200, title: "Title shown on this card across the board." }), prompt = el("textarea", { rows: 6, value: t.prompt, title: "Instructions sent to the agent when this task starts." });
  const provider = choose("Agent", [["", "No agent · a terminal"], ...AGENT_PROVIDERS], "Choose which AI agent runs this task, or No agent to run a terminal program you pick."); provider.value = t.provider;
  const model = el("input", { type: "text", value: t.model, placeholder: "Its default", title: "Type a custom model ID, or leave blank to use the agent’s default model." });
  const effort = choose("Effort", [["", "Its default"], ...Object.entries(EFFORT_NAMES)], "How hard the model thinks before answering. Higher effort gives deeper reasoning at higher usage cost."); setSelect(effort, t.effort);
  const permission = choose("Permissions", [["", "Its default"], ...ANY_PERMISSIONS],
    "What the agent may do without asking, in that agent’s own words. Point at a choice to read what it does."); setSelect(permission, t.permission);
  // Its agent's own panel is offered as on New task, and stays offered for the place it has now.
  const place = choose("Opens in", [["terminal", "This terminal"]], "Where this task’s session opens: This terminal, a held terminal that keeps running, or the agent’s IDE panel.");
  const placeChoices = () => {
    const was = place.value || t.place, panels = panelPlaces(provider.value).map(([v, label]) => [v, label.replace(/^Opens in /, "").replace(/^./, (c) => c.toUpperCase())]);
    if (!panels.length && t.place === "panel" && provider.value === t.provider) panels.push(["panel", panelName(t)]);
    fillSelect(place, [["terminal", "This terminal"], ["held", "A terminal that keeps running"], ...panels]);
    place.value = [...place.options].some((o) => o.value === was) ? was : "terminal";
  };
  placeChoices(); place.value = [...place.options].some((o) => o.value === t.place) ? t.place : "terminal";
  const account = choose("Account", [["", "Default account"], ...(state.accounts || []).map((a) => [a.name, `${a.name} · ${PROVIDER_NAMES[a.provider] || a.provider}`])],
    "Choose which logged-in account runs this task."); account.value = t.account;
  // With a 0.6.0 command it lists the agent's own accounts with their marks, as on New task, and
  // says how much the chosen one has used. Nothing is picked for the person here.
  const [accountRoomHere, accountNoteHere] = signInHintEls();
  const paintAccount = (fill) => {
    if (!usageOn()) return;
    if (fill) { const was = account.value; fillSelect(account, PROVIDER_NAMES[provider.value] ? signInChoices(provider.value) : [["", "Default account"]]); account.value = [...account.options].some((o) => o.value === was) ? was : ""; }
    paintSignInHints(provider.value, account.value, accountRoomHere, accountNoteHere);
  };
  paintAccount(true);
  account.addEventListener("change", () => paintAccount(false));
  // The agent's listed models, as on New task. Its own model and effort stay choices as they are.
  const menu = modelMenu(() => provider.value, model, effort, t.effort, { keepFor: t.provider });
  const allowed = permissionMenu(() => provider.value, () => place.value, permission, { keep: t.permission, keepFor: t.provider });
  liveModelMenus.add(menu).add(allowed);
  menu.sync(); allowed.sync();
  // No account is offered for a task in Codex's panel (0.15.0): it runs on this window's own.
  const signInField = field("Account", account, accountRoomHere, accountNoteHere);
  const paintSignIn = () => { signInField.hidden = provider.value === "codex" && place.value === "panel" && codexPanels(); };
  // A Grok task in Grok's panel (F131): whether that panel is connected, with Connect.
  const grokNote = el("div", { className: "cmp-limit-note cmp-grok", hidden: true });
  const paintGrok = () => {
    const shown = provider.value === "grok" && place.value === "panel" && grokPanels();
    grokNote.hidden = !shown;
    grokNote.replaceChildren(...(shown ? [grokConnectionView()].filter(Boolean) : []));
  };
  provider.addEventListener("change", () => {
    menu.agentPicked();
    // Back on the agent it had: its own model, effort and permission again.
    if (provider.value === t.provider) { model.value = t.model; setSelect(effort, t.effort); setSelect(permission, t.permission); menu.sync(); }
    paintAccount(true); placeChoices(); paintSignIn(); paintGrok(); allowed.agentPicked();
  });
  place.addEventListener("change", () => { paintSignIn(); paintGrok(); allowed.sync(); });
  paintSignIn(); paintGrok();
  // What it waits for, and its checks. Its checks are known once its card has been open, and they
  // are sent only when they were changed here, so that an edit of anything else leaves them alone.
  const ordering = finishing(), known = detailOf(t), had = Array.isArray(known?.checks) ? known.checks.filter((c) => typeof c === "string") : [];
  const after = el("input", { type: "text", value: t.needs.join(", "), placeholder: "Task numbers, such as 3, 5. Empty: it waits for none", title: "Wait to start until these task numbers are Done (for example: 3, 5). Clear to remove dependencies.", maxLength: 200 });
  const checks = el("textarea", { rows: 3, value: had.join("\n"), disabled: !known, placeholder: known ? "One command a line, run in its folder. Empty: no checks" : "Open its card first to read and change its checks", title: "Shell commands (one per line) run in the task’s folder before Finish accepts the work." });
  let checksChanged = false;
  checks.addEventListener("input", () => { checksChanged = true; });
  const problem = el("p", { className: "ln err", role: "alert", hidden: true });
  // With a 0.9.0 command, for a worktree task: how often worktree edits sync into the main folder.
  const delivers = deliverable(t), deliver = delivers ? choose("Sync to main", deliverChoices(t.deliver), SYNC_TO_MAIN_TIP) : null;
  if (deliver) deliver.value = String(t.deliver);
  const save = button("Save", () => {
    // A task in Codex's panel takes this window's one Codex sign-in, so it keeps none of its own.
    const inCodexPanel = provider.value === "codex" && place.value === "panel" && codexPanels();
    const now = { title: title.value.trim(), prompt: prompt.value, provider: provider.value, model: model.value.trim(), effort: effort.value, permission: permission.value, place: place.value, account: inCodexPanel ? "" : account.value };
    const changes = Object.fromEntries(Object.entries(now).filter(([key, value]) => value !== t[key] && !(key === "title" && !value)));
    if (deliver && Number(deliver.value) !== t.deliver) changes.deliver = Number(deliver.value);
    if (ordering) {
      const waitFor = pageTaskList(after.value), commands = known && checksChanged ? pageCheckList(checks.value) : had;
      if (!waitFor || !commands) { problem.textContent = !waitFor ? "After takes task numbers, such as 3, 5." : "At most 20 checks, each one line."; problem.hidden = false; return; }
      if (waitFor.join(",") !== t.needs.join(",")) changes.after = waitFor.join(",");
      if (known && checksChanged && commands.join("\n") !== had.join("\n")) changes.checks = commands;
    }
    dlg.close();
    if (Object.keys(changes).length) send("edit", { id: t.n, changes });
  }, "Save your edits to this task.", "b-pri");
  dlg.append(el("div", { className: "row" }, el("h2", { textContent: `Edit #${t.id}` }), el("span", { className: "sp" }), button("Cancel", () => dlg.close(), "Close without saving changes.", "b-sec"), save),
    el("div", { className: "form" }, field("Title", title), field("Prompt", prompt),
      el("div", { className: "cmp-grid" }, field("Agent", provider), field("Model", menu.pick, model), field("Effort", effort), field("Permissions", permission, allowed.note), field("Opens in", place, grokNote), signInField),
      menu.line, ordering ? field("After", after) : null, ordering ? field("Checks", checks) : null, deliver ? field("Sync to main", deliver) : null),
    problem,
    el("p", { className: "muted", textContent: "An empty model, effort, permission or sign-in means the agent’s own default." }));
  dlg.addEventListener("close", () => { liveModelMenus.delete(menu); liveModelMenus.delete(allowed); dlg.remove(); }, { once: true });
  openDialog(dlg); title.focus();
}
