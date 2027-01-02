// Entomatica board page, cards: task summaries, open card views, actions, model menus, composer,
// Carry on and Edit dialogs.

const PLACE_WORDS = { terminal: "VS Code terminal", held: "Terminal", panel: "Claude’s panel" };
const PANEL_NAMES = { antigravity: "Antigravity’s panel", codex: "Codex’s panel", grok: "Grok’s panel" };
const panelName = (t) => PANEL_NAMES[t.provider] || "Claude’s panel";
const placeWords = (t) => (t.place === "panel" ? panelName(t) : PLACE_WORDS[t.place] || t.place);
const agyPanels = () => commandAtLeast("0.13.0"), codexPanels = () => commandAtLeast("0.15.0");
const agyLive = (t) => t.provider === "antigravity" && t.place === "panel" && isRunning(t) && !t.ticket;
const codexPanelTask = (t) => t.provider === "codex" && t.place === "panel" && codexPanels();
const codexLive = (t) => codexPanelTask(t) && isRunning(t) && !t.ticket;
const grokPanels = () => commandAtLeast("0.22.0") && typeof state.grokPanel === "string" && !!state.grokPanel;
const grokPanelTask = (t) => t.provider === "grok" && t.place === "panel" && grokPanels();
const grokLive = (t) => grokPanelTask(t) && isRunning(t) && !t.ticket;

const mutedP = (text, extra) => el("p", { cls: "muted", text, ...extra });
const linkBtn = (label, onclick, title) => Object.assign(button(label, onclick, title), { className: "link" });
const moreLink = (set, id, n, lim, tip, latest = "Show latest only") => n > lim ? linkBtn(set.has(id) ? latest : `Show all ${n}`, () => { set[set.has(id) ? "delete" : "add"](id); render(); }, tip) : null;
const foldSec = (cls, sum, title, body, set, id) => withToggle(el("details", { cls }, el("summary", { text: sum, title }), body), set, id);

const CODEX_PERMS = {
  bypass: "It starts with approval policy never and full access (danger-full-access)",
  edits: "It starts with approval policy on-request and a sandbox that may write in its folder (workspace-write)",
  auto: "It starts with approval policy on-request, a sandbox that may write in its folder (workspace-write), and Codex’s own reviewer, which answers the approvals it judges safe",
  ask: "It starts with approval policy on-request and a read-only sandbox", plan: "It starts with approval policy on-request and a read-only sandbox",
};
const codexPermissionWords = (p) => `${CODEX_PERMS[p] || "It starts with Codex’s own approval policy and sandbox"}. You answer ${p === "auto" ? "the other approvals and its questions" : "its approvals and questions"} yourself, in Codex’s panel. It uses this window’s Codex sign-in.`;
function panelConnectionView(which) {
  const isGrok = which === "grok", how = isGrok ? state.grokPanel : state.codexPanel;
  if (!how) return null;
  const agent = isGrok ? "Grok" : "Codex", relay = isGrok ? "entomatica-grok" : "entomatica-codex", setting = isGrok ? "grok.cliPath" : "chatgpt.cliExecutable";
  const act = (l, fn, tip) => button(l, (e) => { e.stopPropagation(); fn(); }, tip, "b-sec");
  const line = (text, btn = null) => el("div", { cls: isGrok ? "codex-link grok-link muted" : "codex-link muted", role: "status" }, el("span", { text }), btn);
  if (how === "connected") return line(`${agent}’s panel in this window runs through ${relay}.${isGrok ? " " : ""}`, isGrok ? act("Disconnect…", () => send("grokDisconnect"), "Restore grok.cliPath to what it named before Connect. The editor says exactly what changes, for every profile on this computer, and asks first.") : null);
  if (how === "missing") return line(`The ${agent} extension is not installed in this VS Code profile.`);
  if (how === "restart") return line(`${isGrok ? "grok.cliPath names entomatica-grok" : "Codex’s panel is connected"}, but ${agent} in this window has not started through ${relay} yet. `, act("Restart extensions…", () => send("restartExtensions"), `Restart every extension in this window, so that ${agent} starts through ${relay}. The editor says what that does and asks first. Terminals keep running.`));
  return line(`${agent}’s panel is not connected to Entomatica. `, act("Connect…", isGrok ? () => send("grokConnect") : () => send("codexConnect"), `Point ${setting} at ${relay}. The editor names the setting, what it holds now and what it would hold, and asks first.`));
}
const codexConnectionView = () => panelConnectionView("codex"), grokConnectionView = () => panelConnectionView("grok");

function panelPlaceNotes(providerOf, placeOf, permOf) {
  const box = el("div", { cls: "cmp-limit-note cmp-codex", hidden: true });
  let sig = "";
  const sync = () => {
    const p = providerOf(), inPanel = placeOf() === "panel";
    const kind = inPanel && p === "codex" && codexPanels() ? "codex" : inPanel && p === "grok" && grokPanels() ? "grok" : "";
    const next = kind === "codex" ? `c|${permOf()}|${state.codexPanel}` : kind === "grok" ? `g|${state.grokPanel}` : "";
    if (next === sig) return;
    sig = next; box.hidden = !kind; box.classList.toggle("cmp-grok", kind === "grok");
    replaceKids(box, kind ? [mutedP(kind === "codex" ? codexPermissionWords(permOf()) : "Its conversation runs in Grok’s own panel, through entomatica-grok. You answer its approvals and questions yourself, in Grok’s panel."), panelConnectionView(kind)] : []);
  };
  return { el: box, sync };
}

const isRunning = (t) => t.state === "running" || t.state === "starting";
const inSession = (t) => isRunning(t) || t.state === "interrupted";
const stopsAnywhere = () => commandAtLeast("0.14.0"), closingNow = (t) => isRunning(t) && renderClosingSet.has(t.id), freeSlot = () => state.occupied < state.limit;
const FLAG_WORDS = { limited: ["Usage limit", "Stopped at a usage limit"], billing: ["Billing problem", "Stopped at a billing problem"] };

// ---- Scheduled starts, usage, delegation & background work --------------------------------------
const scheduledNow = (t) => t.state === "queued" && !!t.schedule && scheduling();
const scheduleWords = (t) => (t.schedule ? `Starts after ${commandTime(t.schedule.at)}${t.schedule.how === "after-reset" && t.schedule.why ? `, ${t.schedule.why}${t.schedule.called ? ` of ${t.schedule.called}` : ""}` : ""}` : "");
const scheduleHeldWhy = (t) => (typeof state.scheduleHeld?.[t.id] === "string" ? state.scheduleHeld[t.id] : "");
const scheduleDue = (t) => !!t.schedule && (t.schedule.due || t.schedule.at <= Date.now());
const USAGE_TIP = "Percentage points of the sign-in’s usage windows between the start and the end of this task’s runs, read within 15 minutes of each. Other sessions on the same sign-in count too.";
const USAGE_HOW = "To get figures, turn on reading by itself in Settings (Entomatica › Usage: Refresh Minutes, above 0), or press Refresh in Accounts around a task’s start and its end.";
const pointsWord = (p) => { const v = Math.round(p * 10) / 10; return `+${v} ${v === 1 ? "pt" : "pts"}`; };
function taskUsageLine(t) {
  const u = t.usage; if (!u || !scheduling() || !partOn("card.usage")) return null;
  const how = state.readsItself ? USAGE_TIP : `${USAGE_TIP} ${USAGE_HOW}`, parts = []; let partial = false;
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

const DELEGATION_MOST = 40, delegationRevs = new Map(), delegationAsked = new Map(), openDelegationLogs = new Set();
const openedUnder = (t) => delegating() && !!t.openedBy && !!t.delegatedUnder;
const openedUnderWords = (t) => `Opened by #${t.openedBy} under ${t.openedBy === t.delegatedUnder ? "its" : `#${t.delegatedUnder}’s`} delegation`;
const openedUnderChip = (t) => (openedUnder(t) ? chipEl(`Opened by #${t.openedBy}`, "", `${openedUnderWords(t)}. Its session opened it; what it did to this task is on both tasks’ records.`) : null);
const taskNumberLink = (id) => { const k = renderTasksById.get(String(id)); return k ? el("button", { type: "button", cls: "link deleg-n", text: `#${id}`, title: `Open #${id} ${k.title}`, onclick: (e) => { e.stopPropagation(); openCard(k.id); } }) : el("span", { text: `#${id}`, title: `Task #${id} is no longer on the board` }); };
const openedUnderParts = (t) => ["Opened by ", taskNumberLink(t.openedBy), " under ", ...(t.openedBy === t.delegatedUnder ? ["its"] : [taskNumberLink(t.delegatedUnder), "’s"]), " delegation"];
const openedUnderLine = (t) => (openedUnder(t) ? el("p", { cls: "deleg-by muted", title: openedUnderWords(t) }, openedUnderParts(t)) : null);
const delegationFacts = (t) => (openedUnder(t) ? ["Delegation", el("span", {}, openedUnderParts(t)), openedUnderWords(t)] : null);
function takeDelegationLog(m) {
  const id = String(m.id);
  state = { ...state, delegationLogs: { ...state.delegationLogs, [id]: { log: Array.isArray(m.log) ? m.log : null, error: typeof m.error === "string" ? m.error : "" } } };
  delegationRevs.set(id, (delegationRevs.get(id) || 0) + 1);
}
function delegationLogView(t) {
  if (!delegating()) return null;
  const key = [t.delegation?.total || 0, t.delegatedUnder || "", delegationSeen.get(t.id) || 0].join(":");
  if (delegationAsked.get(t.id) !== key) { delegationAsked.set(t.id, key); send("delegationLog", { id: t.n }); }
  const rows = (state.delegationLogs?.[t.id]?.log || []).filter((x) => typeof x?.text === "string" && x.text.trim());
  if (!rows.length) return null;
  return foldSec("timeline-sec deleg-sec", `Delegation (${rows.length})`, "What was done under a grant of delegation, or to this task under one, and who did it: newest first", [
    rows.length > DELEGATION_MOST && mutedP(`The newest ${DELEGATION_MOST} of ${rows.length}.`),
    el("div", { cls: "timeline", role: "list", ariaLabel: "Delegation, newest first" }, rows.slice().reverse().slice(0, DELEGATION_MOST).map((x) => el("div", {
      role: "listitem", title: Number.isFinite(x.at) ? stamp(x.at * 1000) : "",
      text: `${Number.isFinite(x.at) && x.at > 0 ? commandTime(x.at * 1000) : ""}  ${x.text.trim()} · by ${delegationWho(Number.isInteger(x.by) && x.by > 0 ? x.by : null)}`,
    }))),
  ], openDelegationLogs, t.id);
}

const compactDur = (ms) => { const s = Math.max(0, Math.floor(ms / 1000)), m = Math.floor(s / 60), h = Math.floor(m / 60); return s < 60 ? `${s}s` : m < 60 ? (s % 60 ? `${m}m${s % 60}s` : `${m}m`) : (m % 60 ? `${h}h${m % 60}m` : `${h}h`); };
const backgroundFigures = (b, now = Date.now()) => !b ? "" : [b.commands > 0 && `cmd ${compactDur(now - b.since)}`, b.commands > 0 && b.output && `output ${compactDur(now - b.output)} ago`, b.agentsStarted > 0 && `${b.agentsStopped}/${b.agentsStarted} subagents`].filter(Boolean).join(" · ");
const waitsWords = (t) => (t.line || "").split("\n")[0].trim() || t.background?.waits || "Waiting on work its turn left running";
const waitsLower = (w) => (/^Waiting /.test(w) ? "w" + w.slice(1) : `waiting: ${w}`);
function backgroundSentences(b, waits, now = Date.now()) {
  const ago = (ms) => liveAgo(ms).replace(/^0 s$/, "a moment");
  return [`Its turn ended at ${commandTime(b.since, now)}, ${ago(b.since)} ago, and it is ${waitsLower(waits)}.`,
    b.commands > 0 && (b.output ? `A background command last wrote output at ${commandTime(b.output, now)}, ${ago(b.output)} ago.` : "No output of its background commands has been found."),
    b.agentsStarted > 0 && `${b.agentsStopped} of ${b.agentsStarted} ${b.agentsStarted === 1 ? "sub-agent has" : "sub-agents have"} stopped${b.agentsHeard ? `; one was last heard from at ${commandTime(b.agentsHeard, now)}, ${ago(b.agentsHeard)} ago` : ""}.`,
    b.until ? `Its commands keep it in Running until ${commandTime(b.until, now)} at the latest, and it goes to Review sooner when they end or write nothing for 30 minutes.`
      : b.agentsOpen > 0 && "A sub-agent keeps it in Running for as long as it is heard from, with no latest time: it goes to Review when its sub-agents stop or say nothing for 15 minutes."].filter(Boolean).join(" ");
}
const backgroundData = (t, form) => ({ bg: JSON.stringify({ ...t.background, waits: waitsWords(t) }), bgForm: form });
function paintBackground(root) {
  const now = Date.now();
  for (const node of root.querySelectorAll("[data-bg]")) {
    const raw = node.dataset.bg;
    if (!node._bg || node._bgRaw !== raw) { try { node._bg = JSON.parse(raw); } catch { node._bg = null; } node._bgRaw = raw; }
    const b = node._bg;
    if (!b || !Number.isFinite(b.since)) continue;
    if (node.dataset.bgForm === "figures") { const f = backgroundFigures(b, now); setText(node, f ? `· ${f}` : ""); const p = node.closest("p.ln"); if (p) setAttr(p, "title", backgroundSentences(b, b.waits, now)); }
    else if (node.dataset.bgForm === "sentences") setText(node, backgroundSentences(b, b.waits, now));
  }
}
const backgroundLine = (t) => { const text = waitsWords(t); return { text, kind: "live", title: t.background ? backgroundSentences(t.background, text) : `${text}. Its turn ended with work still running, and it goes to Review when that work ends.`, bg: t.background ? t : null }; };
const backgroundFacts = (t) => {
  if (heldForWork(t)) return ["Still in Running", t.background ? el("span", { text: backgroundSentences(t.background, waitsWords(t)), data: backgroundData(t, "sentences") }) : `Its turn ended, and it is ${waitsLower(waitsWords(t))}.`, "Why it is still in Running: its turn ended with work still running. Nothing here stops it or moves it."];
  const why = typeof runningWhyOf === "function" ? runningWhyOf(t) : null;
  if (!why) return null;
  return ["Related work", runningWhyWords(why), "This turn has ended. Check the related work before finishing this task."];
};

const limitText = (t) => (typeof detailOf(t)?.limit?.text === "string" ? detailOf(t).limit.text.trim() : "");
const continuedNext = (t) => { const c = detailOf(t)?.continued; return handing() && t.state === "queued" && c && typeof c === "object" && c.attempt === t.runs + 1 ? c : null; };
const docName = (p) => (typeof p === "string" && p ? p.split(/[\\/]/).pop() : ""), numbered = (ids) => ids.map((n) => "#" + n).join(", "), plural = (n, one, many = one + "s") => `${n} ${n === 1 ? one : many}`;
const waitsFor = (t) => { const open = t.needs.filter((n) => { const k = renderTasksById.get(String(n)); return k && k.state !== "done"; }); return open.length ? open : t.needs; };
const waiting = (t) => t.state === "queued" && !t.ready, hasChecks = (t) => t.hasChecks || (detailOf(t)?.checks || []).length > 0;
const pageTaskList = (text) => { const p = String(text || "").split(/[\s,]+/).filter(Boolean).map((x) => x.replace(/^#/, "")); return p.every((x) => /^[1-9]\d{0,8}$/.test(x)) ? [...new Set(p.map(Number))] : null; };
const pageCheckList = (text) => { const ls = String(text || "").split(/\r?\n/).map((l) => l.trim()).filter(Boolean); return ls.length <= 20 && ls.every((l) => l.length <= 2000) ? ls : null; };

// ---- Status line & actions ----------------------------------------------------------------------
function statusLine(t) {
  const line = (kind, text, title = text) => ({ text, kind, title }), finStage = state.finishing?.[t.id], pendingFin = state.pendingFinishes?.[t.id], said = (t.line || "").split("\n")[0];
  if (finStage) return line("live", `Finishing: ${finStage}`, `Finish in progress: ${finStage}`);
  if (pendingFin) {
    const files = Array.isArray(pendingFin.files) && pendingFin.files.length ? ` (${pendingFin.files.slice(0, 2).join(", ")}${pendingFin.files.length > 2 ? ", …" : ""})` : "";
    return line("live", `Resolving conflicts${files} · auto-finish armed`, `Waiting for this task’s session to commit resolved conflicts with ${pendingFin.onto || "main"}, then Entomatica will finish it automatically.`);
  }
  if (t.state === "interrupted") return line("warn", "Session status unknown", "The session was interrupted. Its process may still be running.");
  if (t.state === "failed") {
    if (t.exitSignal) {
      const isKill = /SIGKILL|\(9\)|\bKilled\b/i.test(t.exitSignal);
      const text = isKill ? `Killed by ${t.exitSignal} (often out of memory)` : `Killed by ${t.exitSignal}`;
      return line("err", text, `Its process was terminated by ${t.exitSignal}${isKill ? " — on Linux this is commonly the kernel or cgroup OOM killer" : ""}.`);
    }
    return line("err", t.exitCode == null ? "It could not start, or ended without an exit code" : `Ended with exit code ${t.exitCode}`);
  }
  if (closingNow(t)) return line("plain", "Its terminal was closed: ending its program…", "Its terminal was closed. The command ends its program and what it started, and the task moves to Review within a few seconds.");
  if (columnOf(t) === "review") {
    const why = typeof runningWhyOf === "function" && runningWhyOf(t);
    const note = why ? ` · ${runningWhyWords(why)}` : "";
    return line("plain", (why ? "Turn ended" : said || "Turn ended") + note, (t.line || "Turn ended") + note);
  }
  if (isRunning(t)) {
    if (t.ticket) return line("warn", `Waiting for ${t.place === "panel" ? panelName(t) : "its panel"} to open it`);
    if (t.attention === "asked") return line("warn", said || "Waiting for your answer", t.line || "Waiting for your answer");
    if (heldForWork(t)) return backgroundLine(t);
    if (t.attention === "idle") return line("plain", said || "Turn ended", t.line || "Turn ended");
    if (t.state === "starting") return line("plain", "Starting…");
    if (said) return { ...line("live", said, t.line), at: t.updatedAt };
    return t.held || renderOwnSet.has(t.id) ? line("live", "Working") : line("plain", t.place === "panel" ? `Running in ${panelName(t)}` : "Running in a terminal outside this window");
  }
  if (scheduledNow(t)) {
    const w = scheduleWords(t), held = scheduleHeldWhy(t), also = waiting(t) ? ` · waits for ${numbered(waitsFor(t))}` : "";
    if (held) return line("warn", `${w} · waits for your Start`, `Its time has come, but ${held} It waits for your Start, and its schedule is kept.`);
    return scheduleDue(t) ? line("plain", `${w} · its time has come${also}`, `${w}; its time has come, and an editor window with this board open starts it when a slot is free.`)
      : line("plain", w + also, `${w}. An editor window with this board open starts it by itself then, once a slot is free. Start stays available.`);
  }
  if (waiting(t)) return line("plain", `Waits for ${numbered(waitsFor(t))}`, "It can start once each of these is done");
  if (t.status === "queued") return line("plain", t.unread ? `Not started · ${t.unread} message${t.unread === 1 ? "" : "s"} waiting` : "Not started");
  return line("plain", said || "Finished", t.line || "Finished");
}

function taskAction(t, label, type, title, kind = "b-sec", iconName, extra) {
  const b = button(label, (e) => { e.stopPropagation(); send(type, { id: t.n, ...extra }); }, title, kind, iconName);
  if (type === "schedule" && extra?.how === "cancel") b.dataset.cancel = "1";
  b.dataset.cardAction = type; b.dataset.focusKey = `act:${t.id}:${label}`; return b;
}
function startHint(t) {
  if (waiting(t)) { const ids = waitsFor(t); return `It waits for ${numbered(ids)}, and can start once ${ids.length === 1 ? "that task is" : "they are"} done`; }
  if (!state.trusted && t.provider) return "This board is not trusted on this computer yet";
  if (!freeSlot()) return `All ${state.limit} slots are in use`;
  if (!t.provider) return "Choose a program and open this task’s terminal";
  return t.place === "panel" ? `Open it as a conversation in ${panelName(t)}` : t.place === "held" ? "Start it in a terminal that keeps running, and show it here" : `Start ${providerLabel(t)} in a terminal in this window`;
}
function cardStopButton(t) {
  if (!(isRunning(t) || t.state === "interrupted") || t.ticket || closingNow(t) || !(t.held || agyLive(t) || stopsAnywhere())) return null;
  const title = agyLive(t) ? `Cancel the conversation of ${t.title} in Antigravity’s panel. You confirm first.`
    : codexLive(t) ? `Interrupt the running turn of ${t.title} in Codex’s panel. It moves to Review, and nothing is committed or merged. You confirm first.`
    : grokLive(t) ? `Cancel the running turn of ${t.title} in Grok’s panel. It moves to Review, and nothing is committed or merged. You confirm first.`
    : t.held ? `End the session of ${t.title}. You confirm first.`
    : t.place === "panel" ? `End the conversation of ${t.title} in Claude’s panel and what it started. It moves to Review. You confirm first.`
    : `End the program of ${t.title} in its terminal and what it started. It moves to Review. You confirm first.`;
  const b = taskAction(t, "Stop", "stop", title, "b-danger", "stop"); b.classList.add("danger"); return b;
}
const showsSession = (t) => renderOwnSet.has(t.id) || (isRunning(t) && !t.ticket && (!!t.held || (t.place === "panel" && !!t.sessionId)));
function landed(t) {
  const c = changesOf(t)?.data;
  return !!c && c.has_folder === true && c.has_branch === true && typeof c.onto === "string" && c.ahead === 0 && Array.isArray(c.loose) && !c.loose.length;
}
const mayCarryOn = (t) => handing() && t.runs >= 1 && !t.ticket && !!PROVIDER_NAMES[t.provider] && t.state !== "done";
function carryOnButton(t, label = "Carry on…", from = "", title = `${inSession(t) ? "End its session and go" : "Go"} on in a new conversation, on the agent, account and model you pick.${inSession(t) ? " You confirm first." : " Resume keeps the conversation it has."}`, kind = "b-sec") {
  const b = button(label, (e) => { e.stopPropagation(); openCarryOn(renderTasksById.get(t.id) || t, from); }, title, kind);
  b.dataset.cardAction = "carryOn"; b.dataset.focusKey = `act:${t.id}:${label}`; return b;
}
function resumeHint(t) {
  if (isRunning(t)) return showsSession(t) ? "Focus this session and send “Resume.” as your message, so that it goes on from where it stopped"
    : "Its session is in a terminal of another window. Type there to go on.";
  return t.runs < 1 ? "Put it back in Queued. It has not run yet."
    : t.flag === "limited" && PROVIDER_NAMES[t.provider] && scheduling() ? "Go on with the same conversation, now or once its account’s limit resets"
    : !state.trusted && t.provider ? "Put it back in Queued: this board is not trusted on this computer yet. Its next start goes on with the same conversation."
    : !freeSlot() ? `Put it back in Queued: all ${state.limit} slots are in use. Its next start goes on with the same conversation.`
    : !t.provider ? "Open its terminal again and choose a program"
    : !t.sessionId ? `Start it again in ${placeWords(t)}, in a new conversation with its prompt`
    : t.provider === "claude" || t.place === "panel" || commandAtLeast("0.35.0") ? `Go on with the same conversation in ${placeWords(t)}: it is opened, focused and sent “Resume.” as your message`
    : `Open the same conversation again in ${placeWords(t)}. Nothing is sent.`;
}
const grading = () => state.longHorizon === true && state.horizon?.auto === true && state.horizon?.grading === true;
function cardActions(t, full) {
  const main = [], card = [], rest = [], asks = isRunning(t) && t.attention === "asked", lead = asks ? "b-pri" : "b-sec";
  const inReview = columnOf(t) === "review", needsYou = columnOf(t) === "needs-input", related = typeof runningWhyOf === "function" && !!runningWhyOf(t), stage = finishing() && state.finishing?.[t.id];
  const act = (label, type, title, kind = "b-sec", ic, extra) => taskAction(t, label, type, title, kind, ic, extra);
  const resume = (kind = "b-sec") => { const b = act("Resume", "resume", stage ? "Not while its Finish is under way" : resumeHint(t), kind); b.disabled = !!stage; return b; };

  if (t.state === "queued") {
    const start = act("Start", "start", startHint(t) + (scheduledNow(t) ? ". Starting it now cancels its scheduled start" : ""), "b-pri");
    start.disabled = !freeSlot() || (!state.trusted && !!t.provider) || waiting(t); main.push(start);
    if (scheduling() && PROVIDER_NAMES[t.provider]) {
      if (t.schedule) main.push(act("Cancel schedule", "schedule", "Cancel its scheduled start. It stays queued, and Start works as before.", "b-sec", "clock", { how: "cancel" }));
      else if (partOn("act.schedule")) rest.push(act("Schedule after reset", "schedule", "Wait and start this task by itself after its sign-in’s next known reset. Start stays available.", "b-sec", "clock", { how: "reset" }),
        act("Start at a time…", "schedule", "Start this task by itself at a time you type, once a slot is free and an editor window has this board open. Start stays available.", "b-sec", "clock", { how: "at" }));
    }
  } else if (isRunning(t) && t.ticket) {
    if (t.provider === "claude" && t.place === "panel") main.push(taskAction(t, "Open panel", "start", "Open it in Claude’s panel in this window", "b-pri"));
    if ((t.provider === "antigravity" && t.place === "panel" && agyPanels()) || codexPanelTask(t) || grokPanelTask(t)) main.push(act("Start", "start", `Open it in ${panelName(t)} in this window`, "b-pri"));
  } else if (isRunning(t) && t.held) {
    main.push(act("Focus", "show", "Watch it and type to it. Closing that terminal leaves it running.", lead, "term"));
    rest.push(act("Message…", "send", "Typed in when it is waiting at its prompt, or left for it to read", "b-sec", "send"));
  } else if (isRunning(t)) {
    if (renderOwnSet.has(t.id)) main.push(act("Focus terminal", "show", "Type to it or stop it there", lead, "term"));
    else if (showsSession(t)) main.push(act("Open panel", "show", `Show this conversation in ${panelName(t)}${agyLive(t) ? ". Board commands it runs are not fenced." : ""}`, lead));
  } else if (t.state === "interrupted") {
    if (t.place === "panel" && t.sessionId) main.push(act("Open panel", "show", `Show this conversation in ${panelName(t)}`, lead));
  } else if (t.state === "failed") main.push(resume("b-pri"));
  else if (t.state === "review" || t.state === "done") {
    if (inReview && t.place === "panel" && t.sessionId) main.push(act("Open panel", "show", t.provider === "grok"
      ? "Open Grok’s panel, at the conversation it has in front. Resume opens this one again."
      : `Open this conversation in ${panelName(t)}, to read it or to write to it. Nothing is sent.`));
    main.push(resume());
  }
  if (t.state === "done" && grading()) {
    const grade = (word, label = word) => act(label, "grade", `${word === "Pass" ? "The work was good" : "The work was not good enough"}. Long Horizon keeps your answer beside the model and effort it ran with. Optional, and you can change it later.`, "b-sec", word === "Pass" ? "done" : "x", { verdict: word.toLowerCase() });
    if (!t.grade) main.push(grade("Pass"), grade("Miss"));
    else rest.push(t.grade === "pass" ? grade("Miss", "Change grade to Miss") : grade("Pass", "Change grade to Pass"));
  }
  if (inReview && isRunning(t)) main.push(resume());
  const carryOn = mayCarryOn(t) ? carryOnButton(t) : null, limited = t.flag === "limited";
  if (carryOn && limited && inReview) main.push(carryOn);
  const c = changesOf(t)?.data, branch = c?.has_branch, pendingFin = state.pendingFinishes?.[t.id];
  if (stage) main[inReview ? "push" : "unshift"](act("Finishing…", "finish", `Finish in progress: ${stage}. Click to show what it says.`, "b-pri", "spin"));
  else if (pendingFin) main.push(act("Cancel auto-finish", "cancelPendingFinish", "Stop waiting to automatically finish this card once its conflicts are committed", "b-sec", "stop"));
  else if (finishing() && (needsYou || inReview)) {
    const push = finishPush(), fin = act(related || (t.isolated && push === "ask") ? "Finish…" : "Finish", "finish", (related ? "Related work is active. You confirm first. " : asks ? "Its question is left unanswered. " : "") + (!t.isolated
      ? "End its session, close its panel and mark it done. It worked in the project folder, so nothing is merged or pushed."
      : `End its session and close its panel, commit its work, merge it once its checks pass${push === "push" ? ", push" : ""}${pruneWorktreeOnFinish() ? ", remove its folder and branch" : ""} and mark it done.${push === "local" ? " Nothing is pushed." : push === "ask" ? " You choose first whether to push." : ""}`),
      needsYou || related ? "b-sec" : "b-pri", "done", related ? { related: true } : undefined);
    (related ? rest : main).push(fin);
  } else if (finishing() && t.isolated && !inSession(t) && (branch === true || (branch === undefined && t.runs >= 1 && t.state !== "done"))) {
    card.push(act("Finish…", "finish", "Commit its work, merge it once its checks pass and mark it done. You confirm first, and choose whether to push."));
  }

  const confirms = t.state !== "review", onlyDone = !finishing(), hasFolder = t.isolated && (c ? c.has_folder === true : t.state !== "done");
  const canReview = commandAtLeast("0.21.0") && t.isolated && t.runs >= 1 && !(c && c.has_branch === false);
  const pushAll = (list) => { for (const [on, dest, make] of list) if (on) dest.push(make()); };
  pushAll([
    [t.state === "review" || (stopsAnywhere() && (t.state === "queued" || t.state === "failed")), onlyDone && !confirms && !related ? main : rest,
      () => act(confirms ? "Mark done…" : "Mark done", "done", `Change its status to Done and nothing else. Nothing is committed, merged, deleted or published${t.isolated ? ", and its folder and branch stay" : ""}.${confirms ? " You confirm first." : ""}`, onlyDone && !confirms ? "b-pri" : "b-sec", "done")],
    [carryOn && limited && !inReview, main, () => carryOn],
    [carryOn && !limited && partOn("act.carryOn"), rest, () => asPart("act.carryOn", carryOn)],
    [!(isRunning(t) && t.held), rest, () => act("Message…", "send", "Left for the task to read when it next runs", "b-sec", "send")],
    [finishing() && t.checks === "failed" && detailOf(t)?.results?.passed === false && t.state !== "done", card, () => act("Fix it", "fixChecks", "Leave what its failed checks said for its session, asking it to fix the cause. A held session gets it typed in. Run checks again afterwards.")],
    [true, rest, () => asPart("act.addSubtask", button("Add subtask", (e) => { e.stopPropagation(); composeSubtask(t); }, "Queue a new task under this one", "b-sec", "branch"))],
    [!isRunning(t) || stopsAnywhere(), rest, () => act("Rename…", "rename", isRunning(t) && t.provider === "claude" ? "Give it a title of your own, which stays from then on. Its conversation in Claude Code keeps the name it was started with" : "Give it a title of your own, which stays from then on")],
    [finishing() && t.isolated && !(c && c.has_branch === false && !c.has_folder), rest, () => act("Review diff", "reviewDiff", "Open every file it changed in VS Code’s diff editor: each as it was where it started, beside the file in its folder. Nothing changes.")],
    [canReview, rest, () => act("Since my last review", "reviewOpen", "Open what it changed since you last marked it reviewed, in one read-only tab where you can leave notes for it. The first time, that is everything.", "b-sec", undefined, { title: t.title })],
    [canReview, rest, () => act("Review diff with…", "reviewDiffWith", "Pick a model to review its diff. A read-only task is added after you confirm, and starts only when you start it.", "b-sec", undefined, { title: t.title })],
  ]);
  if (t.isolated && !(c && c.has_branch === false) && ((typeof ensurePr === "function") || (typeof BoardPr === "object" && BoardPr.openCreate))) {
    const pr = button("Create pull request…", (e) => { e.stopPropagation(); if (typeof ensurePr === "function") ensurePr((p) => p.openCreate(t.n)); else BoardPr.openCreate(t.n); }, "Open a pull request from its branch. A form shows the title, the base branch and its commits first; it pushes only if you tick Push, and creates nothing until you press Create.", "b-sec");
    pr.dataset.cardAction = "prCreate"; pr.dataset.focusKey = `act:${t.id}:Create pull request`; rest.push(pr);
  }
  pushAll([
    [hasFolder, rest, () => act("Open folder in new window…", "openFolder", "Open its own folder in a new VS Code window. You confirm first.")],
    [hasFolder, rest, () => act("Copy folder path", "copyFolder", "Copy the path of its own folder")],
    [handing() && t.runs >= 1, rest, () => act("View transcript", "viewTranscript", "Open its prompts, the answers that ended its turns, and its timeline in a read-only tab, without starting or resuming a session")],
    [!isRunning(t), rest, () => asPart("act.edit", button("Edit…", (e) => { e.stopPropagation(); openTaskEditor(t); }, "Change its title, prompt, agent or where it opens", "b-sec"))],
    [!isRunning(t) && finishing() && t.state !== "interrupted" && hasChecks(t), card, () => act("Run checks", "check", "Run its checks where its work is, in a terminal you can watch")],
    [!isRunning(t), rest, () => act("Delete…", "delete", t.isolated ? "Take it off the board. You choose whether its folder and branch go too, and confirm first." : "Take it off the board with its history. You confirm first.", "b-ghost")],
  ]);
  return { main, card: full ? card : [], rest: full ? rest : [], all: [...card, ...rest], stop: cardStopButton(t) };
}

// ---- Card & context menus -----------------------------------------------------------------------
let openMenuEl = null, menuOpenedAt = 0, menuDismissed = false;
const closeMenu = () => { if (openMenuEl) { openMenuEl.remove(); openMenuEl = null; } };
const menuReturn = (back) => (back.node?.isConnected ? back.node : back.key ? firstShown(`[data-focus-key="${cssEsc(back.key)}"]`) : null)?.focus({ preventScroll: true });
function openMenu(anchor, items, { at = null, back = anchor, label = "" } = {}) {
  closeMenu(); if (!items.length) return;
  const menu = el("div", { cls: "vs menu", role: "menu", ...(label ? { ariaLabel: label } : {}) }, items.map((b) => { b.setAttribute("role", "menuitem"); b.className = "menu-item"; return b; }));
  const ret = { node: back, key: back?.dataset?.focusKey || "" };
  menu.addEventListener("click", () => setTimeout(() => { if (openMenuEl !== menu) return; const lost = !document.activeElement || document.activeElement === document.body || menu.contains(document.activeElement); closeMenu(); if (lost) menuReturn(ret); }), true);
  menu.addEventListener("keydown", (e) => {
    if (e.key === "Escape") { e.preventDefault(); e.stopPropagation(); closeMenu(); menuReturn(ret); return; }
    const list = [...menu.querySelectorAll("button:enabled")], i = list.indexOf(document.activeElement);
    const to = e.key === "ArrowDown" ? i + 1 : e.key === "ArrowUp" ? (i < 0 ? -1 : i - 1) : e.key === "Home" ? 0 : e.key === "End" ? list.length - 1 : null;
    if (to !== null && list.length) { e.preventDefault(); list[(to + list.length) % list.length].focus(); }
  });
  document.body.append(menu);
  for (const b of [...menu.children]) if (getComputedStyle(b).display === "none") b.remove();
  if (!menu.childElementCount) { menu.remove(); return; }
  clampPopup(menu, at || anchor, null, { gap: at ? 0 : 4, align: at ? "left" : "right", margin: 6 });
  openMenuEl = menu; menuOpenedAt = performance.now(); menu.querySelector("button:enabled")?.focus();
}
document.addEventListener("pointerdown", (e) => { menuDismissed = !!openMenuEl && !openMenuEl.contains(e.target); if (menuDismissed) closeMenu(); }, true);
window.addEventListener("blur", closeMenu);
const cardMenuEnd = () => [asPart("act.settings", settingsItem("act", "Choose which buttons and menu items a card has"))];
const cardMenuItems = (t) => { const { main, all, stop } = cardActions(t, true); return [...main, ...all, stop, ...cardMenuEnd()].filter(Boolean); };
function moreButton(t, onCard = false) {
  const more = el("button", { type: "button", cls: "b b-sec b-ico", ariaLabel: `More actions for ${t.title}`, title: "Everything else you can do with this card: carry on, edit, look at its diff, sync to main, delete and more", data: { focusKey: `more:${t.id}` }, attr: { "aria-haspopup": "menu" } }, icon("more"));
  more.onclick = (e) => { e.stopPropagation(); const live = renderTasksById.get(t.id); if (!live) return; const acts = cardActions(live, true); openMenu(more, [...(onCard ? acts.rest : acts.all), ...cardMenuEnd()]); };
  return more;
}
function summaryAt(node) {
  if (openMenuEl?.contains(node)) return null;
  const hit = node?.closest?.("[data-id]"), cardEl = node?.closest?.(".card[data-task]"), elHit = hit && (!cardEl || cardEl.contains(hit)) ? hit : cardEl;
  const t = elHit && renderTasksById.get(elHit.dataset.id || elHit.dataset.task); return t ? { hit: elHit, t } : null;
}
const typingInBox = (node) => !!node?.closest?.("input, textarea, select, [contenteditable]:not([contenteditable=false])");
function selectionOn(node) {
  const s = document.getSelection();
  if (!s || s.isCollapsed || !s.rangeCount || !s.toString().trim()) return false;
  for (let i = 0; i < s.rangeCount; i++) if (s.getRangeAt(i).intersectsNode(node)) return true;
  return false;
}
function openTargetMenu(target, at, back, guard = false) {
  const found = summaryAt(target), other = found ? null : boardMenuAt(target); if (!found && !other) return false;
  const recent = guard && performance.now() - menuOpenedAt < 500;
  if (other) { if (!(openMenuEl && recent)) openMenu(other.anchor, other.items, { at, back: back || other.anchor, label: other.label }); return true; }
  if (recent && openMenuEl?.dataset.task === found.t.id) return true;
  const active = document.activeElement, title = found.hit.querySelector("button.tt");
  openMenu(title || found.hit, cardMenuItems(found.t), { at, back: back || (active && active !== document.body && found.hit.contains(active) ? active : title || found.hit), label: `Actions for ${found.t.title}` });
  if (openMenuEl) openMenuEl.dataset.task = found.t.id; return true;
}
// Inside a card's terminal, or on selected text, leave the editor's own menu for Copy/Paste.
const inCardTerminal = (node) => !!node?.closest?.(".card-terminal, .xterm");
document.addEventListener("contextmenu", (e) => { if (openMenuEl?.contains(e.target)) return e.preventDefault(); if (!inCardTerminal(e.target) && partOn("keys.menu") && !typingInBox(e.target) && !selectionOn(e.target) && openTargetMenu(e.target, e.clientX || e.clientY ? { x: e.clientX, y: e.clientY } : null, null, true)) e.preventDefault(); });
document.addEventListener("keydown", (e) => { if (!e.defaultPrevented && !e.ctrlKey && !e.altKey && !e.metaKey && (e.key === "ContextMenu" || (e.shiftKey && e.key === "F10")) && document.activeElement && !typingInBox(document.activeElement) && openTargetMenu(document.activeElement, null, document.activeElement)) e.preventDefault(); });

// ---- Chips, summaries, watches, delivery & nowBlocks --------------------------------------------
const QUIET_FLAGS = new Set(["quiet", "quiet_severe", "unstarted"]);
function quietSince(t) {
  if (!QUIET_FLAGS.has(t.flag) || !isRunning(t) || t.ticket || t.attention === "asked" || t.attention === "idle" || heldForWork(t)) return 0;
  return t.updatedAt || 0;
}
function quietWhy(t) {
  const check = t.held ? "Use Focus" : renderOwnSet.has(t.id) ? "Use Focus terminal" : t.place === "panel" ? `Check ${panelName(t)}` : "Check the original terminal";
  return (t.beganAt ? "A long tool call can be this quiet." : "No report since launch.") + ` ${check} for progress or a question before stopping it.`;
}
function noticeChips(t) {
  const chips = [], flagged = FLAG_WORDS[t.flag], quiet = quietSince(t);
  if (quiet) { if (partOn("card.quiet")) chips.push(asPart("card.quiet", el("span", { cls: "chip warn", text: ageText(quiet, "quiet"), data: { age: String(quiet), ageForm: "quiet" }, title: quietWhy(t) }))); }
  else if (flagged) chips.push(keepChip(asPart("card.limit", chipEl(flagged[0], "warn", (t.flag === "billing" && limitText(t)) || flagged[1]))));
  if (handing() && t.openTodos > 0 && turnEnded(t) && partOn("card.todosLeft")) chips.push(asPart("card.todosLeft", chipEl(`Stopped with ${plural(t.openTodos, "open to-do")}`, "warn", `This task ended its turn with ${t.openTodos === 1 ? "1 unchecked agent to-do" : `${t.openTodos} unchecked agent to-dos`} still pending or in progress.`)));
  if (partOn("card.checks")) {
    if (t.checks === "passed") chips.push(asPart("card.checks", chipEl("Checks passed", "ok", "Its checks passed the last time they ran")));
    else if (t.checks === "failed") chips.push(asPart("card.checks", chipEl("Checks failed", "err", "A check failed the last time they ran. Its card shows what it said.")));
  }
  if (t.state === "done" && t.grade && grading() && partOn("card.grade")) chips.push(asPart("card.grade", t.grade === "pass" ? chipEl("Pass", "ok", "You graded this task Pass") : chipEl("Miss", "err", "You graded this task Miss")));
  if (partOn("card.pr") && typeof BoardPr === "object") chips.push(...BoardPr.chips(t).slice(0, 1).map((chip) => asPart("card.pr", chip)));
  if (t.state !== "done" && !state.finishing?.[t.id]) {
    const stopped = finishStopped(t);
    if (stopped) chips.push(keepChip(asPart("card.finishStopped", chipEl("Finish stopped", "err", stopped.text.split(/\r?\n/)[0]))));
    const cf = conflictOf(t);
    if (cf) {
      const mainFiles = Array.isArray(cf.conflicts_with_main) ? cf.conflicts_with_main : [], peers = Array.isArray(cf.conflicts_with) ? cf.conflicts_with : [], onto = state.conflicts?.onto || "main";
      if (mainFiles.length) chips.push(keepChip(asPart("card.conflicts", chipEl(`Conflicts with ${onto}`, "err", `Merge simulation shows conflicts with ${onto} in: ${mainFiles.join(", ")}. Open the card to resolve.`))));
      else if (peers.length) chips.push(keepChip(asPart("card.conflicts", chipEl(`May conflict with ${peers.map((p) => `#${p.id}`).join(", ")}`, "warn", `Simulated pairwise merge shows overlapping edits with ${peers.map((p) => `#${p.id} (${(p.files || []).join(", ")})`).join("; ")}. Finish one first.`))));
    }
  }
  return chips;
}
const modeMarks = (t, draw) => [
  t.goalMode && asPart("card.goal", draw("Goal", t.provider === "codex" ? "Starts with Codex’s native Goal mode active in Codex’s panel" : "Starts with /goal so Antigravity keeps working until the objective is complete")),
  t.swarmMode && asPart("card.swarm", draw("Swarm", "Starts with /swarm so Antigravity coordinates named workers and a verifier")),
].filter(Boolean);
function addonCardBadges(t) {
  if (!partOn("card.addonBadges") || !Array.isArray(state.addonSlots) || !state.addonSlots.length) return [];
  const out = [];
  for (const s of state.addonSlots) {
    if (!s || s.mount !== "card.badge" || String(s.taskId) !== t.id || s.descriptor?.kind !== "badge") continue;
    const d = s.descriptor;
    const tone = d.tone === "ok" || d.tone === "warn" ? d.tone : (d.tone === "error" ? "err" : "");
    out.push(asPart("card.addonBadges", chipEl(d.text, `addon-badge${tone ? " " + tone : ""}`, d.tooltip || d.text)));
  }
  return out;
}
function cardChips(t, notes = noticeChips(t)) {
  const next = continuedNext(t), doc = next && docName(next.handoff), was = typeof next?.from?.account === "string" ? next.from.account : "";
  return [
    asPart("card.number", chipEl(`#${t.id}`, "", `Task ${t.id}`)), ...notes, ...addonCardBadges(t), keepChip(asPart("card.openedBy", openedUnderChip(t))),
    waiting(t) && asPart("card.waitsFor", chipEl(`Waits for ${numbered(waitsFor(t))}`, "", "It can start once each of these is done")),
    next && asPart("card.newConversation", chipEl("Continues in a new conversation", "", [`Its next start is a new conversation${next.mode === "switch" ? ` on another sign-in${was ? `, not ${was}` : ""}` : ""},`, doc ? `given the handoff doc ${doc}.` : "given its last answer.", "Nothing starts until you press Start."].join(" "))),
    t.isolated && asPart("card.worktree", chipEl("Worktree", "", `Its own branch ${t.branch}, in ${t.worktree}`)),
    ...modeMarks(t, (word, tip) => chipEl(word, "", tip)),
    t.place !== "terminal" && asPart("card.place", chipEl(placeWords(t), "", t.place === "held" ? "The command keeps this session running when its terminal or the editor closes" : `It opens as a conversation in ${panelName(t)}`)),
    t.attempt > 1 && asPart("card.attempt", chipEl(`Attempt ${t.attempt}`)),
    t.unread && asPart("card.messages", chipEl(`${t.unread} message${t.unread === 1 ? "" : "s"}`, "warn", "Left for this task and not read by it yet")),
    t.permission === "bypass" ? keepChip(asPart("card.bypass", chipEl(permissionName(t.provider, "bypass"), "warn bypass", "This task was set to skip the provider’s permission prompts")))
      : t.permission && asPart("card.permission", chipEl(permissionName(t.provider, t.permission), "", permissionAbout(t.provider, t.permission) || "Its permission mode")),
  ].filter(Boolean);
}
function summaryOf(t, { allChips = false } = {}) {
  const { main, stop } = cardActions(t, false), notes = noticeChips(t);
  const chips = cardChips(t, notes).filter((c) => partOn(c.dataset.part));
  return { t, id: t.id, status: columnOf(t), title: t.title, age: t.statusAt || t.updatedAt, live: renderLiveSet.has(t.id) || isEffectivelyRunning(t), line: statusLine(t), chips: allChips ? chips : capChips(chips, partValue("card.chipsMost") ?? 4), notes, kids: [], main, stop, more: moreButton(t) };
}

const cardSection = (key, h3, ...blocks) => { const kids = blocks.flat().filter(Boolean); return kids.length ? el("section", { cls: "d-sec", data: { sec: key } }, h3, kids) : null; };
let activeVisibleCards = new Set(), watchedKey = "", detailCards = new Set(), detailKey = "";
const cardShowsTerminal = (t) => isRunning(t) && t.held && !t.ticket;
const noteVisibleCard = (t) => { if (!cardShowsTerminal(t)) cardTermFellBack.delete(t.id); if (cardShowsTerminal(t) && partOn("open.screen") && !cardTermOn(t)) activeVisibleCards.add(t.id); detailCards.add(t.id); };
const syncWatch = () => { const ids = [...activeVisibleCards].map(Number).sort((a, b) => a - b), k = ids.join(","); if (k !== watchedKey) { watchedKey = k; send("watch", { ids, lines: 40 }); } };
const syncDetail = () => { const ids = finishing() ? [...detailCards].map(Number).filter((n) => n > 0).sort((a, b) => a - b).slice(0, 8) : [], k = ids.join(","); if (k !== detailKey) { detailKey = k; send("detail", { ids }); } };
const paintScreens = () => { for (const pre of boardRoot.querySelectorAll("pre.screen[data-screen]")) { const shot = state.screens?.[pre.dataset.screen]; setText(pre, shot ? (shot.gone ? "The session’s screen cannot be read right now." : shot.text.replace(/\s+$/, "") || " ") : "Reading the session’s screen…"); } };
function answerView(t, buttons = true) {
  return el("div", { className: "asks plan-first" }, el("p", { className: "quote", textContent: t.said || t.line || "It is waiting for your answer." }),
    buttons ? el("div", { className: "acts" }, ...cardActions(t, false).main) : null);
}
const planFirstView = (t) => answerView(t);
function nowBlocks(t) {
  const blocks = [], flagged = FLAG_WORDS[t.flag], said = limitText(t);
  if (isRunning(t) && t.attention === "asked") blocks.push(answerView(t, false));
  else if (isRunning(t) && t.ticket) blocks.push(mutedP((t.provider === "antigravity" && t.place === "panel") || codexPanelTask(t) || grokPanelTask(t)
    ? `Nothing has started yet. Start opens it in ${panelName(t)} in this window. If it is not opened within two minutes, it returns to Queued.`
    : "Waiting for Claude’s panel to open it. Click Open panel to launch it in this window. If it is not opened within two minutes, it returns to Queued."));
  if (codexPanelTask(t) && t.state !== "done") blocks.push(codexConnectionView());
  if (grokPanelTask(t) && t.state !== "done") blocks.push(grokConnectionView());
  if (!state.trusted && t.state === "queued" && t.provider) blocks.push(mutedP("This board came from somewhere else, so the command will not start an agent from it until you run  entomatica trust  in this folder."));
  if (t.unread) blocks.push(mutedP(`${t.unread} message${t.unread === 1 ? " waits" : "s wait"} for this task. It reads them when it next runs.`));
  if (t.state === "interrupted") blocks.push(mutedP(`Check the original ${t.place === "panel" ? "panel" : "terminal"} to see if work is still running before starting another session.`));
  if (quietSince(t)) blocks.push(mutedP(quietWhy(t)));
  else if (flagged) blocks.push(mutedP(said ? `${flagged[1]}: ${said}` : flagged[1] + "."));
  if (waiting(t)) blocks.push(mutedP(startHint(t) + ". Start stays off until then."));
  if (scheduledNow(t)) {
    const held = scheduleHeldWhy(t);
    blocks.push(asPart("card.schedule", mutedP(`${scheduleWords(t)}. An editor window with this board open starts it by itself then, once a slot is free, as Start would. Start stays available, and starting it now cancels the schedule.`)));
    if (held) blocks.push(el("p", { cls: "warn", role: "status", text: `Its time has come, but ${held} It waits for your Start, and its schedule is kept.` }));
  }
  blocks.push(finishStopView(t), conflictRadarView(t));
  return blocks;
}

const DELIVER_TURNS = [[0, "Off"], [1, "After every turn"], [2, "Every 2 turns"], [3, "Every 3 turns"], [5, "Every 5 turns"]];
const deliverChoices = (now) => (DELIVER_TURNS.some(([n]) => n === now) || !Number.isInteger(now) ? DELIVER_TURNS : [...DELIVER_TURNS, [now, `Every ${now} turns`]].sort((a, b) => a[0] - b[0])).map(([n, w]) => [String(n), w]);
let conflictsRef = null, conflictsById = null;
function conflictOf(t) {
  if (!t || !t.isolated || t.state === "done") return null;
  const c = state.conflicts;
  if (!c || !Array.isArray(c.tasks)) return null;
  if (c !== conflictsRef) {
    conflictsRef = c; conflictsById = new Map();
    for (const row of c.tasks) if (row && row.id != null) conflictsById.set(row.id, row);
  }
  return conflictsById.get(t.n) || null;
}
function conflictRadarView(t) {
  if (!finishing() || finishStopped(t)) return null;
  const cf = conflictOf(t); if (!cf) return null;
  const onto = state.conflicts?.onto || "main", mainFiles = Array.isArray(cf.conflicts_with_main) ? cf.conflicts_with_main : [], peers = Array.isArray(cf.conflicts_with) ? cf.conflicts_with : [];
  if (!mainFiles.length && !peers.length) return null;
  const lines = [mainFiles.length && `Conflicts with ${onto}: ${mainFiles.join(", ")}`, peers.length && `May conflict with ${peers.map((p) => `#${p.id} (${(p.files || []).join(", ")})`).join("; ")}`].filter(Boolean);
  // Not while its session resolves them already: this would stop that session and begin again.
  const canResolve = mainFiles.length > 0 && !state.pendingFinishes?.[t.id] && t.state !== "done" && (!!t.sessionId || renderOwnSet.has(t.id));
  return el("div", { cls: "finish-stop" },
    el("p", { cls: mainFiles.length ? "ln err" : "ln warn" }, icon("alert"), el("span", { text: mainFiles.length ? `Merge conflict radar (${onto})` : "Pairwise conflict radar" })),
    mutedP(lines.join(" · ")),
    canResolve && el("div", { cls: "acts" }, taskAction(t, "Resolve conflicts", "resolveConflicts", `Commit loose work, mark ${onto} conflicts in this worktree, send them to this card’s own conversation, and auto-finish once committed`, "b-pri", "send")));
}
const REMOTE_FINISH_RE = /unrelated (?:git )?histories|while pushing|refused the push|could not fetch|follows no branch on a remote|non-fast-forward|protected branch/i;
// Whether the conflict that stopped a Finish is fixed: the radar, read after that stop, finds all of the
// project's branch in the task's. It counts 0 and 0 when git could not, so the task's own commits have to be there.
function conflictFixed(t, text, at) {
  const row = conflictOf(t), radar = state.conflicts;
  return !!row && radar.at > at && row.ahead > 0 && row.behind === 0 && text.includes(`: ${radar.onto} and entomatica/${t.id} changed the same places`);
}
// What the last Finish said when it stopped. Null when nothing stopped, while the task's own session resolves
// the conflict that did and Finish waits for that, and once it is fixed: a card that still showed it would have
// a new conversation sent to fix what is fixed, or is being fixed.
function finishStopped(t) {
  if (state.pendingFinishes?.[t.id]) return null;
  const fact = detailOf(t)?.finish, log = state.finishLogs?.[t.id], kept = fact?.ok === false && typeof fact.text === "string" ? fact.text.trim() : "";
  const seen = log?.ok === false ? [log.error, log.text].map((s) => (typeof s === "string" ? s.trim() : "")).find(Boolean) || "" : "";
  const text = kept || seen, at = (kept && fact.at) || (seen && log.at) || 0;
  return text && !conflictFixed(t, text, at) ? { text, at, kept: !!kept, seen: !!seen, remote: !!seen && log.canFinishLocal === true, auth: !!seen && log.canFinishInTerminal === true, noBranch: !!seen && log.canMarkDone === true } : null;
}
function finishStopView(t) {
  const stopped = finishStopped(t);
  if (!finishing() || (t.state === "done" && !(t.isolated && changesOf(t)?.data?.has_branch === true)) || !stopped) return null;
  const noBranch = stopped.noBranch || /has no branch/i.test(stopped.text);
  const nonRemoteStage = /(?:^|\n)\s*finish stopped while (?:running the checks|committing the work|merging\b|checking the task|stopping\b|bringing the work|removing the task|marking the task|switching the task|ending leftover)/i.test(stopped.text);
  const authText = !nonRemoteStage && /wincredman|unable to persist credentials|could not read (?:username|password)|terminal prompts disabled|failed to execute prompt script|\/dev\/tty|authentication failed|invalid username or token|support for password authentication was removed|permission denied\s*\(publickey[^)]*\)|host key verification failed|could not read from remote repository|gcm_interactive|cannot prompt because|interactivity has been disabled|credential-manager[^\n]*(?:interactive|prompt|failed|unable|cannot|could not|disabled|denied|error)|(?:interactive|prompt)[^\n]*credential-manager|could not open a connection to your authentication agent|logon failed|could not authenticate|interactive terminal/i.test(stopped.text);
  const canTerminal = !noBranch && t.isolated && (stopped.auth || (!stopped.seen && REMOTE_FINISH_RE.test(stopped.text) && authText));
  const canLocal = !noBranch && t.isolated && (canTerminal || stopped.remote || REMOTE_FINISH_RE.test(stopped.text) || landed(t));
  const canResumeFix = !noBranch && !canLocal && t.state !== "done" && (!!t.sessionId || renderOwnSet.has(t.id));
  return el("div", { cls: "finish-stop" }, el("p", { cls: "ln err" }, icon("alert"), el("span", { text: "The last Finish stopped" + (stopped.at ? ` at ${clock(stopped.at * 1000)}.` : ".") })),
    el("pre", { cls: "ev-tail", text: stopped.text }), el("div", { cls: "acts" },
      noBranch && t.state !== "done" && taskAction(t, "Mark done", "done", "This task has no branch left to merge. Mark it done.", "b-pri", "done"),
      canTerminal && taskAction(t, "Finish in Terminal", "finishInTerminal", "Open Finish in a VS Code integrated terminal so Git and VS Code can authenticate and push.", "b-pri", "term"),
      canLocal && taskAction(t, "Finish, no push", "finishLocal", "Bring its work into the project here, clear its folder away and mark it done. Nothing is pushed.", canTerminal ? "b-sec" : "b-pri", "done"),
      canResumeFix && taskAction(t, "Resume to fix", "resumeFixFinish", "Resume this task’s own conversation and ask it to read the Finish error, fix it and commit in its folder", "b-pri", "send"),
      stopped.kept && taskAction(t, "Leave this for the task", "leaveFinish", "Leave these words as a message the task reads when it next runs. Nothing is sent until you click.", "b-sec", "send"),
      button("Show output", (e) => { e.stopPropagation(); send("showFinishOutput"); }, "Open the verbose Entomatica: Finish output channel", "b-sec", "term"),
      handing() && t.runs >= 1 && !noBranch && carryOnButton(t, "Fix error…", "finish", "Have a new conversation find and fix what stopped it, on the agent, account and model you pick", canTerminal || canLocal || canResumeFix ? "b-sec" : "b-pri")));
}

// ---- Shared dialog builder for Carry on… & Edit -------------------------------------------------
function mountAgentDialog(cls, title, aria, headerExtra, afOpts, { onProvider, onAccount, onClose } = {}) {
  let panelNote = null;
  const dlgObj = dialogBox(cls, title, [], { headerExtra, onClose: () => { liveModelMenus.delete(panelNote); onClose?.(); dlgObj.dlg.remove(); } });
  dlgObj.dlg.ariaLabel = aria;
  const af = createAgentFields({ dialog: dlgObj.dlg, autoWire: false, ...afOpts });
  panelNote = panelPlaceNotes(() => af.providerOf(), () => af.place.value, () => af.permission.value);
  (af.placeField || af.fields[af.fields.length - 1])?.append(panelNote.el); liveModelMenus.add(panelNote); panelNote.sync();
  let lastP = af.providerOf();
  af.provider.addEventListener("change", () => {
    const p = af.providerOf(), a = af.accountOf();
    if (p !== lastP) { lastP = p; onProvider?.(af); }
    else {
      if (p === "codex" && a && af.place.value === "panel") af.place.value = "terminal";
      onAccount?.(af); af.fillAccounts(false);
    }
    panelNote.sync();
  });
  af.place.addEventListener("change", () => { af.sync(); panelNote.sync(); });
  af.permission.addEventListener("change", () => panelNote.sync());
  return { dlgObj, af };
}

let carryForm = null;
function carryStarts(t) {
  const d = detailOf(t), doc = docName(d?.handoff), fin = finishStopped(t) ? [["finish", "The error its last Finish gave", "It is asked to find and fix the cause. Then press Finish again."]] : [];
  return t.state === "done" ? fin : [...(doc || !d ? [["handoff", doc ? `Its handoff doc · ${doc}` : "Its handoff doc, else its last answer", "The new conversation reads that first."]] : []),
    ["answer", "Its last answer", "The new conversation is given its last answer and goes on from there."], ...(t.prompt.trim() ? [["prompt", "Its prompt, from the beginning", `As if it had never run.${t.isolated ? " Its folder keeps the work done so far." : ""}`]] : []), ...fin];
}
function openCarryOn(t, from = "") {
  const starts = t && t.runs >= 1 && !t.ticket && handing() ? carryStarts(t) : []; if (!starts.length) return;
  const live = inSession(t), limited = t.flag === "limited", start = choose("Start from", starts.map(([v, l]) => [v, l]));
  start.title = ""; start.value = starts.some(([v]) => v === from) ? from : starts[0][0];
  const startNote = mutedP(""), syncStart = () => { startNote.textContent = starts.find(([v]) => v === start.value)?.[2] || ""; };
  start.addEventListener("change", syncStart); syncStart();
  let suggested = null, touched = false, modelPicked = false, dlgObj = null, af = null;
  const same = () => af.providerOf() === t.provider, initProvider = PROVIDER_NAMES[t.provider] ? t.provider : AGENT_PROVIDERS[0][0], initSame = initProvider === t.provider;
  const go = button("Carry on", () => { const v = af.values(), next = suggested !== null && same() && !af.inCodexPanel() && v.account === suggested; dlgObj.close(); send("carryOn", { id: t.n, attempt: t.runs, state: t.state, choice: { from: start.value, ...v, ...(next ? { next: true } : {}) } }); }, live ? "End its session and start the new conversation. You confirm first." : "Start the new conversation", "b-pri");
  const handoff = isRunning(t) && button("Ask it for a handoff first", () => { dlgObj.close(); send("writeHandoff", { id: t.n }); }, "Ask its session to write a handoff doc in docs/handoffs. It is typed in when the session waits at its prompt, or left for it to read. Open Carry on… again once it is written.", "b-sec");
  const room = mutedP(`It stopped at a usage limit.${usageOn() ? " Looking for an account that has room…" : ""}`, { role: "status", hidden: !limited });
  const take = (m) => {
    const passed = (Array.isArray(m.passed) ? m.passed : []).filter((p) => typeof p?.called === "string").map((p) => p.called + (p.why ? `: ${p.why}` : ""));
    const to = m.next && typeof m.next.account === "string" && m.provider === t.provider && [...af.provider.options].some((o) => o.value === signInValue(t.provider, m.next.account)) ? m.next : null;
    if (m.unknown) room.textContent = "It stopped at a usage limit. Which account has room could not be read.";
    else if (to) { suggested = to.account; if (!touched) { af.setChoice(t.provider, to.account); af.fillAccounts(false); } room.textContent = `It stopped at a usage limit. ${to.called || choiceLabel(to.account)} has room.`; }
    else { room.textContent = `It stopped at a usage limit, and no other ${PROVIDER_NAMES[t.provider]} account can take it now${passed.length ? ` (${passed.join("; ")})` : ""}. ${m.smaller?.why || "Another agent may."}`; if (m.smaller?.model && !touched && !modelPicked && same()) { af.model.value = m.smaller.model; af.menu.sync(); } }
    room.title = passed.join("\n");
  };
  ({ dlgObj, af } = mountAgentDialog("task-editor carry-on", `Carry on #${t.id}`, `Carry on ${t.title}`, [handoff, button("Cancel", () => dlgObj.close(), "Close and change nothing.", "b-sec"), go],
    { initial: { provider: initProvider, model: initSame ? t.model : "", effort: initSame ? t.effort : "", permission: initSame ? t.permission : "", place: limited && codexPanelTask(t) ? "terminal" : t.place, account: initSame ? t.account : "" },
      keep: { provider: t.provider, account: t.account, effort: t.effort, permission: t.permission, place: t.place }, unset: { model: !t.model, effort: !t.effort, permission: !t.permission },
      providerTip: "Which agent and signed-in account go on with it.", modelTip: "Type a custom model ID.", effortTip: "How hard the model thinks before answering. Higher effort gives deeper reasoning at higher usage cost." },
    { onProvider: () => { touched = true; const s = same() ? t : providerStart(af.providerOf()); af.agentPicked({ ...s, account: af.accountOf() }); }, onAccount: () => { touched = true; }, onClose: () => { if (carryForm?.take === take) carryForm = null; } }));
  af.model.addEventListener("input", () => { modelPicked = true; });
  dlgObj.dlg.append(el("div", { cls: "form" }, room, field("Start from", start, startNote), el("div", { cls: "cmp-grid" }, af.fields), af.modelLine),
    mutedP([live ? "Its session is ended first. You confirm that." : !freeSlot() && `All ${state.limit} slots are in use, so it waits in Queued.`, t.schedule && "Its scheduled start is cancelled.", "Its old conversation is kept and is not copied."].filter(Boolean).join(" ")));
  carryForm = { id: t.id, take }; dlgObj.open(); start.focus(); if (limited && usageOn()) send("carryOnNext", { id: t.n });
}
const takeCarryOnNext = (m) => { if (carryForm?.id === String(m.id)) carryForm.take(m); };

// ---- Changes, checks, turns, activity, todos, terminal & open card ------------------------------
const changesAsked = new Map(), askChanges = (t, again = false) => { const d = detailOf(t), key = [t.updatedAt, t.state, d?.finish?.at || 0, d?.results?.at || 0].join(":"); if (again || changesAsked.get(t.id) !== key) { changesAsked.set(t.id, key); send("changes", { id: t.n }); } };
const fileList = (files, total, label, t) => el("ul", { cls: "ev-files", ariaLabel: label }, files.slice(0, 20).map((f) => {
  const path = typeof f?.path === "string" ? f.path : "", cnt = (v, s, cls) => el("span", { cls, text: Number.isInteger(v) ? s + v : "" });
  const name = t && path ? el("button", { type: "button", cls: "link ev-path", text: path, title: `Open the diff of ${path}: as it was where the task started, beside the file in its folder`, onclick: (e) => { e.stopPropagation(); send("reviewDiff", { id: t.n, path }); } }) : el("span", { cls: "ev-path", text: path });
  return el("li", { title: path }, el("span", { cls: "ev-st", text: typeof f?.state === "string" ? f.state : "" }), cnt(f?.added, "+", "ev-add"), cnt(f?.removed, "−", "ev-del"), name);
}), total > 20 && el("li", { cls: "muted ev-more", text: `and ${total - 20} more` }));
const openLoose = new Set();
function changesView(t) {
  if (!finishing() || !t.isolated || inSession(t)) return null;
  askChanges(t); const got = changesOf(t), c = got?.data, again = linkBtn("Look again", (e) => { e.stopPropagation(); askChanges(t, true); }, "Read what changed once more");
  if (!got) return [mutedP("Reading what changed…")];
  if (!c) return [mutedP(got.error || "What changed could not be read."), again];
  const branch = typeof c.branch === "string" && c.branch ? c.branch : t.branch, onto = typeof c.onto === "string" && c.onto ? c.onto : "the project’s branch";
  const files = Array.isArray(c.files) ? c.files : [], total = Number(c.total) || files.length, ahead = Number(c.ahead) || 0, behind = Number(c.behind) || 0, loose = Array.isArray(c.loose) ? c.loose : [];
  return [!c.has_branch ? mutedP(`There is no branch ${branch}: it has not been started, or its work was removed.`) : [el("p", { cls: "ev-head", text: [total ? `${plural(total, "file")} changed on ${branch}` : `Nothing changed on ${branch} yet`, ahead && `${plural(ahead, "commit")} not in ${onto}`, behind && `${onto} has ${plural(behind, "commit")} it lacks`].filter(Boolean).join(" · ") }), files.length && fileList(files, total, `Files changed on ${branch}`, t)],
    loose.length ? withToggle(el("details", { cls: "ev-loose" }, el("summary", { text: `${plural(loose.length, "file")} not committed in its folder`, title: "Show files in this task’s folder that have uncommitted changes." }), fileList(loose, loose.length, "Files not committed", t)), openLoose, t.id) : c.has_folder && mutedP("Everything in its folder is committed."), again].flat().filter(Boolean);
}
function checksView(t) {
  const d = detailOf(t); if (!finishing() || !d) return null;
  const commands = Array.isArray(d.checks) ? d.checks.filter((c) => typeof c === "string") : [], res = d.results && typeof d.results === "object" ? d.results : null, ran = Array.isArray(res?.ran) ? res.ran.filter((r) => r && typeof r === "object") : [];
  if (!commands.length && !res) return null;
  const of = Number(res?.of) || commands.length, used = new Set(), when = res && (res.at ? ` · ${stamp(res.at * 1000)}` : "") + (typeof res.rev === "string" && res.rev ? ` · on ${res.rev}` : "") + (res.uncommitted === true ? " · with work not committed" : "");
  return [res ? el("p", { cls: res.passed ? "ev-head ok" : "ev-head err", text: res.passed ? `Every check passed (${of})${when}` : `A check failed, after ${ran.length} of ${of}${when}` }) : mutedP("Not run since they were set or the work changed."),
    res && !t.checks && mutedP("That was before its checks or its work last changed."),
    el("ul", { cls: "ev-checks", ariaLabel: "Checks" }, (commands.length ? commands : ran.map((r) => String(r.command || ""))).map((cmd) => {
      const r = ran.find((x, i) => !used.has(i) && x.command === cmd && used.add(i));
      const how = !r ? "not run" : r.ok ? (Number.isFinite(r.seconds) ? `passed · ${r.seconds} s` : "passed") : r.code == null ? "stopped" : `failed · exit ${r.code}`;
      return el("li", { cls: !r ? "" : r.ok ? "ok" : "err" }, el("span", { cls: "ev-mark", text: !r ? "·" : r.ok ? "✓" : "✗" }), el("code", { text: cmd }), el("span", { cls: "muted", text: how }), r && !r.ok && typeof r.tail === "string" && r.tail.trim() && el("pre", { cls: "ev-tail", text: r.tail.replace(/\s+$/, "") }));
    }))].filter(Boolean);
}
function turnsView(t) {
  const turns = (Array.isArray(detailOf(t)?.turns) ? detailOf(t).turns : []).filter((u) => u && typeof u === "object").sort((a, b) => (b.id || 0) - (a.id || 0)); if (!turns.length) return null;
  const whole = turnsAll.has(t.id), shown = whole ? turns : turns.slice(0, 4);
  return [el("ol", { cls: "turns", ariaLabel: "Prompts, newest first, each with the start of its answer" }, shown.map((u) => {
    const ended = u.replied != null, p = typeof u.prompt === "string" ? u.prompt.trim() : "", r = typeof u.reply === "string" ? u.reply.trim() : "";
    return el("li", {}, el("div", { cls: "turn-p", text: p || "(no words)", title: u.at ? stamp(u.at * 1000) : "" }), el("div", { cls: r ? "turn-r" : "turn-r muted", text: r || (ended ? "It ended its turn without a word." : "No answer yet: this turn has not ended."), title: ended ? stamp(u.replied * 1000) : "" }));
  })), moreLink(turnsAll, t.id, turns.length, 4, "Switch between the latest 4 prompt/answer turns and the full history.", "Show the latest only"), whole && turns.length >= 20 && mutedP(`The newest 20, each cut short. In a terminal,  entomatica show ${t.id}  prints them whole.`)];
}
function sessionActivity(t) {
  const a = detailOf(t)?.activity; if (!a || typeof a !== "object") return null;
  const tools = Object.entries(a.tools && typeof a.tools === "object" ? a.tools : {}).filter(([, n]) => Number(n) > 0).sort((x, y) => y[1] - x[1] || x[0].localeCompare(y[0]));
  const files = Array.isArray(a.files) ? a.files.filter((f) => typeof f === "string") : [];
  const parts = [tools.length && tools.slice(0, 8).map(([n, c]) => `${n} ${c}`).join(", ") + (tools.length > 8 ? `, and ${tools.length - 8} more` : ""), a.failed > 0 && `${a.failed} failed`, a.agents > 0 && plural(a.agents, "sub-agent") + (a.agentsEnded > 0 ? `, ${a.agentsEnded} ended` : ""), files.length && `${plural(files.length, "file")} written`].filter(Boolean);
  return parts.length ? el("p", { cls: "act-line", text: parts.join(" · "), title: files.length ? "Files written, most recent first:\n" + files.slice(0, 20).join("\n") : "Tools its sessions used, and how often" }) : null;
}
function todoView(t) {
  const items = (Array.isArray(detailOf(t)?.todos) ? detailOf(t).todos : []).filter((x) => typeof x?.content === "string" && x.content.trim()), MARK = { completed: "✓", in_progress: "▸" };
  return items.length ? el("ul", { cls: "todos", ariaLabel: "The session’s own list" }, items.map((x) => el("li", { data: { status: typeof x.status === "string" ? x.status : "" } }, el("span", { cls: "ev-mark", text: MARK[x.status] || "○" }), el("span", { text: x.content.trim() })))) : null;
}

const cardTermFellBack = new Map(); let cardTerms = null;
const cardTermSettings = () => { const s = state.cardTerminal; return s && typeof s === "object" && s.enabled !== false ? s : null; };
const cardTermOn = (t) => commandAtLeast("0.19.0") && !!cardTermSettings() && typeof window.createCardTerminals === "function" && Number.isInteger(t.n) && t.n > 0 && !cardTermFellBack.has(t.id);
const cardTermView = (t) => (cardTerms || (cardTerms = window.createCardTerminals(send, { onFallback: (id, why) => { cardTermFellBack.set(id, why || "The terminal could not attach to this session."); detailRevs.set(id, (detailRevs.get(id) || 0) + 1); render(); } }))).view(t, cardTermSettings());
function disposeCardTerminals() { if (cardTerms) { cardTerms.dispose(); cardTerms = null; } }
window.addEventListener("pagehide", disposeCardTerminals);
function terminalView(t) {
  if (agyLive(t) || codexLive(t) || grokLive(t)) return typeInView(t, true);
  if (!cardShowsTerminal(t)) return null;
  const how = partValue("open.screen");
  if (how !== "hidden" && cardTermOn(t)) {
    if (how !== "collapsed") return cardTermView(t);
    const key = `screen:${t.id}`, det = el("details", { cls: "part-fold" }, el("summary", { title: "Expand or collapse the live interactive terminal for this running session." }, "Terminal"));
    det.open = partsOpen.has(key);
    if (det.open) det.append(cardTermView(t));
    det.ontoggle = () => {
      partsOpen[det.open ? "add" : "delete"](key);
      if (det.open) { if (!det.querySelector(".card-terminal")) { const live = renderTasksById.get(t.id) || t; det.append(cardTermView(live)); } }
      else det.querySelector(".card-terminal")?.remove();
    };
    return det;
  }
  const screen = how === "hidden" ? null : el("pre", { cls: "screen", data: { screen: t.id, scroll: `screen:${t.id}` }, attr: { tabindex: "0", "aria-label": `Screen of ${t.title}, read-only` } }), why = cardTermFellBack.get(t.id);
  return [how === "collapsed" ? foldSec("part-fold", "Screen", "Expand or collapse the read-only screen capture of this running session.", screen, partsOpen, `screen:${t.id}`) : screen, why && mutedP(why), typeInView(t)];
}

const TYPE_SENT_CAP = 64, typeDrafts = new Map(), typeSent = new Map(), TYPE_KEYS = [["Enter", "enter", "Press Enter in the session"], ["Esc", "esc", "Press Escape in the session"], ["Up", "up", "Press the up arrow in the session"], ["Down", "down", "Press the down arrow in the session"], ["Tab", "tab", "Press Tab in the session"], ["Ctrl+C", "ctrl-c", "Press Ctrl+C in the session. Most programs stop what they are doing."]];
let typeAsk = 0;
function typeInView(t, lineOnly = false) {
  const id = t.id, box = el("input", {
    type: "text", cls: "type-line", value: typeDrafts.get(id) || "", maxLength: 4000, placeholder: lineOnly ? "Write a message, then press Enter" : "Type a line, then press Enter",
    title: lineOnly ? "Type a follow-up message and press Enter to send it to this running panel conversation." : "Type a line and press Enter to send it directly into this running terminal session.",
    ariaLabel: lineOnly ? `Send a message to the conversation of ${t.title}` : `Type into the live session of ${t.title}`, data: { focusKey: `type:${id}` }, attr: { autocomplete: "off", spellcheck: "false" },
    on: { input: () => { if (box.value) typeDrafts.set(id, box.value); else typeDrafts.delete(id); }, keydown: (e) => { if (e.key !== "Enter" || e.isComposing || e.shiftKey || e.ctrlKey || e.altKey || e.metaKey || !box.value.trim()) return; e.preventDefault(); const text = box.value; typeAsk += 1; if (typeSent.size >= TYPE_SENT_CAP) typeSent.delete(typeSent.keys().next().value); typeSent.set(typeAsk, { id, text }); typeDrafts.delete(id); box.value = ""; send("typeIn", { id: t.n, text, ask: typeAsk }); } },
  });
  const keys = lineOnly ? [] : TYPE_KEYS.map(([l, key, title]) => { const b = button(l, (e) => { e.stopPropagation(); send("typeIn", { id: t.n, key }); }, title, "b-sec"); b.dataset.focusKey = `typekey:${id}:${key}`; return b; });
  const note = !lineOnly ? "This types into the live session, as if you typed in its terminal. Enter sends the line, and each key is pressed at once. Show opens the terminal itself."
    : t.provider === "codex" || t.provider === "grok" ? `Enter sends the line to its conversation in ${panelName(t)} as your own message, through the window that opened it, once no turn is running. Open panel shows the conversation.` : "Enter sends the line to its conversation in Antigravity’s panel as your own message, from the window that opened it. Open panel shows the conversation.";
  return el("div", { cls: "type-in", role: "group", ariaLabel: `${lineOnly ? "Send to" : "Type into"} ${t.title}` }, box, el("div", { cls: "type-keys" }, dictateButton(`type:${t.n}`, "b-sec"), keys), mutedP(note));
}
function typedAnswer(ask, ok) {
  const sent = typeSent.get(ask); typeSent.delete(ask);
  if (ok || !sent || typeDrafts.get(sent.id)) return;
  typeDrafts.set(sent.id, sent.text); for (const box of document.querySelectorAll(`input[data-focus-key="type:${cssEsc(sent.id)}"]`)) if (!box.value) box.value = sent.text;
}
const promptView = (t) => t.prompt ? foldSec("prompts", t.prompt.split("\n")[0], "Show the full prompt", el("div", { cls: "prompt-list" }, el("div", { cls: "prompt", text: t.prompt })), openPrompts, t.id) : null;
const activityView = (t) => { const all = t.timeline || []; return all.length ? [el("div", { cls: "timeline" }, (showAll.has(t.id) ? all : all.slice(-8)).slice().reverse().map((e) => el("div", { text: `${clock(e.t)}  ${e.text}${e.n > 1 ? `  ×${e.n}` : ""}`, title: e.tip ? `${e.tip}\n${stamp(e.t)}` : stamp(e.t) }))), moreLink(showAll, t.id, all.length, 8, "Switch between the latest 8 activity events and the full log.")] : null; };
const openTimelines = new Set();
const timelineView = (t) => { const rows = (handing() && Array.isArray(detailOf(t)?.timeline) ? detailOf(t).timeline : []).filter((x) => typeof x?.text === "string" && x.text.trim()); return rows.length ? foldSec("timeline-sec", `Timeline (${rows.length})`, "What its sessions did, newest last", el("div", { cls: "timeline", role: "list", ariaLabel: "Timeline, newest last" }, rows.map((x) => el("div", { role: "listitem", text: `${typeof x.time === "string" && x.time ? x.time : Number.isFinite(x.at) ? clock(x.at * 1000) : ""}  ${x.text.trim()}`, title: Number.isFinite(x.at) ? stamp(x.at * 1000) : "" }))), openTimelines, t.id) : null; };
function detailsView(t) {
  const ran = detailOf(t)?.ran, ranId = typeof ran?.id === "string" ? ran.id.trim() : "", moved = taskUsageLine(t);
  const facts = [["Task", `#${t.id}`], ["Opens in", t.provider || t.place !== "terminal" ? placeWords(t) : "A terminal, with the program you pick"], ["Works in", t.isolated ? `${t.worktree} on branch ${t.branch}` : "The project folder"],
    t.provider && ["Agent", [providerLabel(t), t.model, t.effort && `${effortName(t.provider, t.effort)} effort`, t.ultracode && `Ultracode ${t.ultracode}`].filter(Boolean).join(" · ")], t.provider && ranId && ranId !== t.model && ran.name === t.model && ["Started as", ranId],
    t.agyOrchestrator && agyOrchSummary(t.agyOrchestrator) && ["Orchestrator", agyOrchSummary(t.agyOrchestrator)],
    (t.goalMode || t.swarmMode) && ["Modes", [t.goalMode && "Goal", t.swarmMode && "Swarm"].filter(Boolean).join(" · ")],
    t.account ? ["Account", t.account] : moved && ["Account", "This computer’s sign-in"], moved && ["Account usage", moved.text, moved.title], t.permission && ["Permissions", permissionName(t.provider, t.permission)],
    delegationFacts(t), backgroundFacts(t), t.sessionId && ["Conversation", t.sessionId], t.attempt > 1 && ["Attempt", String(t.attempt)], t.pid && ["Process", String(t.pid)], t.exitSignal && ["Ended by", `Killed by ${t.exitSignal}`], t.exitCode != null && ["Exit code", String(t.exitCode)],
    ["Created", stamp(t.createdAt)], ["Changed", stamp(t.updatedAt)]].filter(Boolean);
  return [el("dl", { cls: "facts" }, facts.flatMap(([k, v, title]) => [el("dt", { text: k }), el("dd", { ...(k === "Account usage" ? { data: { part: "card.usage" } } : {}), ...(title ? { title } : {}), ...(typeof v === "string" ? { text: v } : {}) }, typeof v === "string" ? null : v)])),
    typeof ran?.note === "string" && ran.note.trim() && mutedP(ran.note.trim(), { cls: "muted ran-note" })];
}

const INNER_SCROLL_SEL = "pre.screen, .ev-tail, .prompt-list, .turn-r, .ag-tree";
function saveInnerScrolls(root) {
  const saved = [];
  for (const el of root.querySelectorAll(INNER_SCROLL_SEL)) {
    if (el.scrollTop > 0) saved.push({ cls: el.className, key: el.dataset.screen || el.dataset.agentsTree || "", top: el.scrollTop });
  }
  return saved;
}
function restoreInnerScrolls(root, saved) {
  if (!saved.length) return;
  const byCls = new Map();
  for (const el of root.querySelectorAll(INNER_SCROLL_SEL)) {
    const k = `${el.className}|${el.dataset.screen || el.dataset.agentsTree || ""}`;
    (byCls.get(k) || byCls.set(k, []).get(k)).push(el);
  }
  for (const s of saved) {
    const list = byCls.get(`${s.cls}|${s.key}`);
    if (list?.length) { const el = list.shift(); if (el.scrollTop !== s.top) el.scrollTop = s.top; }
  }
}
// Show recorded evidence only. A PID or saved conversation alone cannot confirm a live connection.
function sessionHealth(t) {
  const mode = t.state === "interrupted" ? "Interrupted" : t.ticket ? "Awaiting launch" : t.attention === "asked" ? "Waiting for reply"
    : heldForWork(t) ? "Background work" : !quietSince(t) && t.attention === "working" && !closingNow(t) ? "Working" : "";
  const evidence = t.ticket ? "" : renderOwnSet.has(t.id) ? "Terminal in this window" : t.pid ? `Recorded PID ${t.pid}` : t.provider && !t.sessionId ? "No session ID yet" : "";
  const count = typeof BoardAgents === "object" && BoardAgents.runningCount(t.id);
  const text = [mode, evidence, count && runningWhyWords({ kind: "agents", count }), t.provider && !t.account && "Default sign-in"].filter(Boolean).join(" · ");
  return text && el("div", { cls: "session-health", text });
}
function cardHeadEl(t, { nohead = false, pager = null } = {}) {
  const column = columnOf(t), sid = sessionShort(t), tree = taskTreeInfo(t), chips = cardChips(t);
  const ageForm = column === "needs-input" && isRunning(t) && t.attention === "asked" && t.turnedAt ? "wait" : column === "review" ? "review" : "full";
  const fmt = sid && (typeof BoardCardBadges === "object" && BoardCardBadges.formatSessionLabel ? BoardCardBadges.formatSessionLabel(providerLabel(t), t.provider ? modelName(t) : "", t.sessionId || sid) : { text: `${[providerLabel(t), t.provider ? modelName(t) : ""].filter(Boolean).join(" ")} Session ID: ${sid}`, title: t.sessionId });
  return el("header", { cls: "d-head" }, !nohead && el("div", { cls: "d-top" }, statusPill(column), ageSpan(ageForm === "wait" ? t.statusAt : t.updatedAt, ageForm), pager),
    el("div", { cls: "d-meta" }, agentTag(t, "full"), chips.length && el("div", { cls: "chips" }, chips)),
    column !== "review" && inSession(t) && sessionHealth(t),
    !nohead && tree?.parentId && treeOrigin(tree, true), openedUnderLine(t), fmt?.text && el("div", { cls: "session-label", text: fmt.text, title: fmt.title }),
    !nohead && el("h2", { cls: "d-title", text: t.title, title: "Triple-click to show its session", on: { click: (e) => { if (e.detail === 3) send("show", { id: t.n }); } } }));
}
function cardActsEl(t) {
  const { main, card: cardBtns, stop } = cardActions(t, true);
  return el("div", { cls: "acts" }, main, stopInRow(t) ? stop : null, cardBtns, el("span", { cls: "sp" }), el("span", { cls: "acts-end" }, moreButton(t, true), stopInRow(t) ? null : stop));
}
function cardSectionSpecs(t, sSig = summarySig(t)) {
  const id = t.id, det = detailOf(t) || {}, dRev = detailRevs.get(id) || 0, cRev = changesRevs.get(id) || 0;
  const prRev = typeof BoardPr === "object" ? BoardPr.rev(id) || 0 : 0, goalData = state.goals?.[id] || det.goal || null;
  const B = typeof BoardCardBadges === "object" ? BoardCardBadges : null;
  const sec = (key, title, body, part) => { const s = cardSection(key, title ? (typeof title === "string" ? el("h3", { text: title }) : title) : null, body); return part ? cardPart(part, s, t) : s; };
  const mainSpecs = [
    { key: "goal", sig: `${rawHash(goalData)}|d${dRev}|p${partValue("open.goal")}`, build: () => { const pg = goalData && typeof BoardGoalBadge === "object" && BoardGoalBadge.parseGoalFact ? BoardGoalBadge.parseGoalFact(goalData) : null; return pg && BoardGoalBadge.renderGoalBadge ? sec("goal", "Goal", BoardGoalBadge.renderGoalBadge(pg, { controls: true, onAction: (action) => send(action, { id, objective: pg.objective }) }), "open.goal") : null; } },
    { key: "context", sig: `d${dRev}|${t.state}|${t.runs}|${t.provider}|${partValue("open.contextWarm")}|${partValue("open.contextHot")}`, build: () => (B?.renderContextWarmth ? B.renderContextWarmth(det.context_budget || (det.context && (typeof det.context.percent === "number" || det.context.tier) ? det.context : null), { warmAt: partValue("open.contextWarm"), hotAt: partValue("open.contextHot"), onCarryOn: mayCarryOn(t) ? () => openCarryOn(renderTasksById.get(id) || t) : undefined }) : null) },
    { key: "now", sig: `${sSig}|d${dRev}|c${cRev}|fl${state.finishLogs?.[id]?.at || 0}:${state.finishLogs?.[id]?.canFinishInTerminal ? 1 : 0}:${state.finishLogs?.[id]?.canFinishLocal ? 1 : 0}|${state.codexPanel || ""}|${state.grokPanel || ""}`, build: () => sec("now", "Now", nowBlocks(t)) },
    { key: "run", sig: `ag${BoardAgents.has(id) || renderKidsByParent.has(id) ? 1 : 0}|sw${BoardAgents.swarmSig?.(id, t.swarm) || ""}|p${partValue("open.subtasks")}`, build: () => { const hasSw = !!(t.swarm || BoardAgents.hasSwarm?.(id)), hasOther = !!(BoardAgents.hasNonSwarm?.(id) || renderKidsByParent.has(id)); return sec("run", hasSw ? (hasOther ? "Swarm & Subtasks" : "Swarm") : "Subtasks", BoardAgents.section(t), "open.subtasks"); } },
    { key: "processes", sig: `${t.runs > 0 ? 1 : 0}|p${partValue("open.processes")}`, build: () => BoardAgents.watchProcs(sec("processes", "Processes", t.runs > 0 && BoardAgents.procSection(id), "open.processes")) },
    { key: "activityStrip", sig: `d${dRev}|p${partValue("open.activityStrip")}`, build: () => { const st = B?.renderActivityStrip?.(det.activity_strip, [], { onOpenTask: (kidId) => openCard(String(kidId)) }); return st ? sec("activityStrip", "Activity strip", st, "open.activityStrip") : null; } },
    { key: "reply", sig: `${t.reply || ""}|${t.state}|${t.attention}|d${dRev}|p${partValue("open.reply")}`, build: () => { const r = t.reply && !(isRunning(t) && t.attention === "asked") && el("div", { cls: "reply quote", text: `↩ ${t.reply}`, title: "The last thing it said" }); return sec("reply", "Latest reply", [isRunning(t) && B?.renderPartialReply?.(det.partial_reply), r], "open.reply"); } },
    { key: "terminal", sig: `${cardShowsTerminal(t) ? 1 : 0}|${agyLive(t) ? 1 : 0}|${codexLive(t) ? 1 : 0}|${grokLive(t) ? 1 : 0}|${cardTermOn(t) ? 1 : 0}|${cardTermFellBack.get(id) || ""}|${t.attempt}|${partValue("open.screen")}|${rawHash(cardTermSettings())}`, build: () => sec("terminal", agyLive(t) || codexLive(t) || grokLive(t) ? panelName(t) : "Terminal", terminalView(t)) },
    { key: "work", sig: `${t.isolated ? 1 : 0}|${t.state}|${t.updatedAt}|c${cRev}|d${dRev}|l${openLoose.has(id) ? 1 : 0}|p${partValue("open.work")}`, build: () => sec("work", "What changed", changesView(t), "open.work") },
    { key: "checks", sig: `d${dRev}|${t.checks || ""}|p${partValue("open.checks")}`, build: () => sec("checks", "Checks", checksView(t), "open.checks") },
    { key: "pr", sig: `pr${prRev}|p${partValue("open.pr")}`, build: () => (typeof BoardPr === "object" ? sec("pr", "Pull request", BoardPr.section(t), "open.pr") : null) },
    { key: "todos", sig: `d${dRev}|${t.openTodos || 0}|p${partValue("open.todos")}`, build: () => sec("todos", el("h3", {}, el("span", { text: "Its own list" }), handing() && t.openTodos > 0 && el("span", { cls: "muted todo-open", text: `${t.openTodos} open`, title: "Left pending or in progress when its last turn ended" })), todoView(t), "open.todos") },
  ];
  const extraSpecs = [
    { key: "turns", sig: `d${dRev}|${turnsAll.has(id) ? 1 : 0}|p${partValue("open.turns")}`, build: () => sec("turns", "Prompts and answers", turnsView(t), "open.turns") },
    { key: "prompts", sig: `${t.prompt || ""}|${openPrompts.has(id) ? 1 : 0}|p${partValue("open.prompt")}`, build: () => sec("prompts", "Prompt", promptView(t), "open.prompt") },
    { key: "activity", sig: partValue("open.activity") === "hidden" ? "hidden" : `${t._evSig || ""}|${showAll.has(id) ? 1 : 0}|d${dRev}|p${partValue("open.activity")}`, build: () => (partValue("open.activity") === "hidden" ? null : sec("activity", "Activity", [sessionActivity(t), activityView(t)], "open.activity")) },
    { key: "timeline", sig: `d${dRev}|${openTimelines.has(id) ? 1 : 0}|p${partValue("open.timeline")}`, build: () => sec("timeline", null, timelineView(t), "open.timeline") },
    { key: "delegation", sig: `dl${delegationRevs.get(id) || 0}|${delegationSeen.get(id) || 0}|${t.delegatedUnder || ""}|${t.delegation?.total || 0}|${openDelegationLogs.has(id) ? 1 : 0}`, build: () => sec("delegation", null, delegationLogView(t)) },
    { key: "details", sig: `${sSig}|d${dRev}|r${state.readsItself ? 1 : 0}|${detailOpen.has(id) ? 1 : 0}|p${partValue("open.details")}`, build: () => sec("details", "Details", detailsView(t), "open.details") },
  ];
  return { mainSpecs, extraSpecs };
}
function reconcileCardSpecs(container, specs, cache, end = null) {
  const desired = [], nextKeys = new Set();
  let changed = false;
  for (const sp of specs) {
    nextKeys.add(sp.key);
    const prev = cache.get(sp.key);
    if (prev && prev.sig === sp.sig && (!prev.node || prev.node.parentNode === container)) {
      if (prev.node) desired.push(prev.node);
      continue;
    }
    changed = true;
    const saved = prev?.node ? saveInnerScrolls(prev.node) : [];
    const node = sp.build();
    if (node) { node.dataset.slotKey = sp.key; restoreInnerScrolls(node, saved); desired.push(node); }
    cache.set(sp.key, { sig: sp.sig, node });
  }
  for (const k of [...cache.keys()]) if (!nextKeys.has(k)) { cache.delete(k); changed = true; }
  reconcileChildren(container, desired, null, end);
  return changed;
}
const setCardMeta = (node, t, column, tree) => {
  node.dataset.status = column; node.dataset.provider = providerKey(t);
  if (tree?.rootId) { node.dataset.treeRoot = tree.rootId; if (tree.tone >= 0) node.dataset.treeTone = String(tree.tone); else delete node.dataset.treeTone; }
  else { delete node.dataset.treeRoot; delete node.dataset.treeTone; }
};
const briefMoreEl = (extraBody, id) => withToggle(el("details", { cls: "more" }, el("summary", { title: "Expand or collapse this card’s full prompt, turn history, activity log, timeline, and technical details." }, icon("right"), el("span", { text: "Prompt and details" })), extraBody), briefOpen, id);
const cardHeaderSigs = (t, sSig, nohead, pagerSig, tree) => {
  const dRev = detailRevs.get(t.id) || 0, cRev = changesRevs.get(t.id) || 0, prRev = typeof BoardPr === "object" ? BoardPr.rev(t.id) || 0 : 0;
  return {
    headSig: `${sSig}|${nohead ? 1 : 0}|${pagerSig}|d${dRev}|c${cRev}|pr${prRev}|${tree ? treeSig({ depth: 0, guides: [], ...tree }) : ""}`,
    actsSig: `${sSig}|d${dRev}|c${cRev}|pr${prRev}|${state.codexPanel || ""}|${state.grokPanel || ""}`,
  };
};
function syncBriefMore(st, t, extraSpecs) {
  if (!st.extraBody) st.extraBody = el("div", { cls: "d-body" });
  const secChanged = reconcileCardSpecs(st.extraBody, extraSpecs, st.extraCache);
  let mutated = secChanged;
  if (st.extraBody.childNodes.length) {
    if (!st.moreEl) { st.moreEl = briefMoreEl(st.extraBody, t.id); mutated = true; }
    else st.moreEl.open = briefOpen.has(t.id);
    if (st.moreEl.parentNode !== st.body || st.body.lastChild !== st.moreEl) { st.body.append(st.moreEl); mutated = true; }
  } else if (st.moreEl) { st.moreEl.remove(); st.moreEl = null; mutated = true; }
  return { secChanged, mutated };
}
function card(t, opts = {}) {
  const agent = BoardAgents.card(t); if (agent) return agent;
  const { brief = false, nohead = false, pager = null, pagerSig = "" } = opts, sSig = opts.sSig ?? summarySig(t);
  const line = statusLine(t), node = el("div", { cls: "card d", data: { task: t.id } });
  const st = {
    brief, nohead, head: cardHeadEl(t, { nohead, pager }), lineNode: statusLineEl(line, null), acts: cardActsEl(t),
    body: el("div", { cls: "d-body" }), moreEl: null, extraBody: null, mainCache: new Map(), extraCache: new Map(),
    headSig: "", lineSig: rawHash(line), actsSig: "",
  };
  node.append(st.head, st.lineNode, st.acts, st.body);
  node._cardState = st;
  patchOpenCard(node, t, { ...opts, sSig }, true);
  return node;
}
function patchOpenCard(node, t, opts = {}, fresh = false) {
  const st = node?._cardState, { brief = false, nohead = false, pager = null, pagerSig = "" } = opts;
  if (!st || node.classList.contains("ag-card") || st.brief !== brief || st.nohead !== nohead) return false;
  const tree = taskTreeInfo(t), sSig = opts.sSig ?? summarySig(t);
  setCardMeta(node, t, columnOf(t), tree); noteVisibleCard(t);
  const { headSig, actsSig } = cardHeaderSigs(t, sSig, nohead, pagerSig, tree);
  let mutated = fresh, actsChanged = fresh;
  if (fresh) { st.headSig = headSig; st.actsSig = actsSig; }
  else {
    if (headSig !== st.headSig) { st.headSig = headSig; const n = cardHeadEl(t, { nohead, pager }); st.head.replaceWith(n); st.head = n; mutated = true; }
    const line = statusLine(t), lineSig = rawHash(line);
    if (lineSig !== st.lineSig) { st.lineSig = lineSig; const n = statusLineEl(line, null); st.lineNode.replaceWith(n); st.lineNode = n; mutated = true; }
    if (actsSig !== st.actsSig) { st.actsSig = actsSig; actsChanged = mutated = true; const n = cardActsEl(t); st.acts.replaceWith(n); st.acts = n; }
  }
  const { mainSpecs, extraSpecs } = cardSectionSpecs(t, sSig);
  let secChanged = reconcileCardSpecs(st.body, brief ? mainSpecs : [...mainSpecs, ...extraSpecs], st.mainCache, brief && st.moreEl?.parentNode === st.body ? st.moreEl : null);
  if (brief) { const b = syncBriefMore(st, t, extraSpecs); secChanged ||= b.secChanged; mutated ||= b.mutated; }
  if (secChanged) mutated = true;
  if (actsChanged || secChanged) { node.querySelector(".ea-strip")?.remove(); eaCardTools(node, t, st.acts); }
  if (mutated && !fresh) scrollDirty = true;
  return true;
}

// ---- Model menus --------------------------------------------------------------------------------
const OTHER_MODEL = "\u0001other", SYNC_MODELS = "\u0001sync", liveModelMenus = new Set();
const FALLBACK_MODEL_CHOICES = { claude: [["opus", "Opus"], ["sonnet", "Sonnet"], ["haiku", "Haiku"], ["fable", "Fable"]].map(([value, label]) => ({ value, id: value, label, efforts: ["low", "medium", "high", "xhigh", "max"] })) };
const listedModels = (provider) => (handing() && state.models && PROVIDER_NAMES[provider] ? state.models[provider] || { at: 0, choices: [] } : null);
function modelMenu(providerOf, input, effort, keepEffort = "", { keepFor = "", shown = () => true, ownDefault = null, unset = {} } = {}) {
  const pick = choose("Model", [], "Choose which AI model this agent uses."); pick.hidden = true;
  const ask = Object.assign(button("", () => send("modelsSync", { provider: providerOf() })), { className: "link" });
  const askAll = Object.assign(button("", () => send("modelsSync", { provider: "all" })), { className: "link" });
  const note = el("span", {}), asks = el("span", {}, " ", ask, " · ", askAll), line = el("p", { className: "muted cmp-models", hidden: true }, note, asks);
  const firstModel = (choices, def) => (def ? choices.find(def.is) : choices.find((c) => c.default) || choices.find((c) => !c.hidden) || choices[0]);
  const effortTip = effort.title;
  let other = false, sig = "", wanted = "", lastProvider = "", showing = "", lastListRef = null, lastListSig = "";
  function fillEfforts(provider, choices, value, drop, def) {
    if (provider === "antigravity" && isAgyOrchestrator(value)) {
      const was = effort.value;
      refillSelect(effort, [["", "Configured below"]], { drop: true });
      effort.value = ""; effort.disabled = true; effort.title = AGY_ORCH_EFFORT_TIP;
      if (was) effort.dispatchEvent(new Event("change"));
      return;
    }
    effort.disabled = false; effort.title = effortTip;
    const chosen = choices.find((c) => c.value === value) || (!value ? firstModel(choices, def) : null), all = agentRow(provider)?.efforts;
    const efforts = chosen && choices.some((c) => c.efforts?.length) ? chosen.efforts || [] : all?.length ? all : Object.keys(EFFORT_NAMES);
    const named = (e) => effortName(provider, e), was = effort.value, none = !PROVIDER_NAMES[provider] || (unset.effort && provider === keepFor) ? NOT_SET : efforts.length ? "" : "No effort levels";
    refillSelect(effort, [...(none ? [["", none]] : []), ...efforts.map((e) => [e, named(e)])], { drop, keep: provider === keepFor ? keepEffort : "", name: named });
    if (!effort.value && !none) effort.value = !def && efforts.includes(chosen?.defaultEffort) ? chosen.defaultEffort : !def && efforts.includes("high") ? "high" : efforts[efforts.length - 1];
    if (was && effort.value !== was) effort.dispatchEvent(new Event("change"));
  }
  function sync(drop = false) {
    if (!shown() && !drop) return;
    const provider = providerOf(), list = listedModels(provider), want = list && shown() ? provider : "";
    if (want !== wanted) { wanted = want; if (want) send("modelsWanted", { provider: want }); }
    if (provider !== lastProvider) { lastProvider = provider; other = false; }
    const name = PROVIDER_NAMES[provider], def = name && ownDefault ? ownDefault() : null, asked = state.modelAsks || [], asking = asked.includes(provider), failed = state.modelFails?.[provider] || "";
    const synced = list ? list.choices.filter((c) => c && typeof c.value === "string") : [], choices = synced.length ? synced : FALLBACK_MODEL_CHOICES[provider] || [], asItIs = !!unset.model && provider === keepFor;
    if (name && !def && !other && !asItIs && !input.value.trim() && choices.length) input.value = firstModel(choices).value;
    if (list !== lastListRef) { lastListRef = list; lastListSig = `${typeof modelsRev === "number" ? modelsRev : 0}:${list ? list.at || 0 : 0}:${synced.length}`; }
    const value = input.value.trim(), key = `${provider}|${lastListSig}|${value}|${other ? 1 : 0}|${effort.value}|${asked.join(",")}|${failed}|${def ? `${def.label}:${def.tip}` : ""}`;
    if (key === sig && !drop) return; sig = key;
    if (!name) { line.hidden = true; pick.hidden = true; input.hidden = false; fillEfforts(provider, [], value, drop, null); return; }
    line.hidden = !list; asks.hidden = asking;
    if (list) {
      const age = list.at ? shortAge(list.at * 1000) : "", rest = asked.map((p) => PROVIDER_NAMES[p]).filter(Boolean);
      setText(note, asking ? `Asking ${name} which models it has…` : failed ? `${name} did not list its models: ${failed}` : !synced.length ? "Exact models not fetched yet." : age ? `Listed ${age === "now" ? "just now" : age + " ago"}.` : "Listed by the command.");
      setText(ask, failed ? "Try again" : synced.length ? "Refresh" : `Fetch ${name} models`);
      ask.title = `Ask ${name}’s own program which models it has. It starts for a few seconds, sends no prompt and calls no model. It is asked by itself when you pick ${name} and its list is missing or a day old.`;
      setText(askAll, rest.length ? `Asking ${rest.join(", ")}…` : synced.length ? "Refresh all" : "Fetch all"); askAll.disabled = rest.length > 0;
      askAll.title = "Ask every agent’s own program which models it has (Claude, Codex, Grok, Antigravity), one at a time. Sends no prompt and calls no model.";
    }
    const matched = choices.find((c) => c.value === value) || choices.find((c) => c.id === value), chosen = matched ? matched.value : value, kept = value && !matched && !other, own = !value && def ? firstModel(choices, def) : null;
    fillSelect(pick, [...(asItIs ? [["", NOT_SET]] : !value && !own && !other ? [["", def ? def.label : "Model · not listed yet", false, def ? def.tip : `${name} has not listed its models yet`]] : []),
      ...choices.map((c) => [c.value, c.label + (c.hidden ? " · hidden" : ""), false, `Runs ${c.id || c.value}`]), ...(kept ? [[value, `${value} · custom`, false, "Not in the fetched list. Passed to the agent as entered."]] : []),
      ...(list && !asking ? [[SYNC_MODELS, synced.length ? "↻ Refresh models" : `↻ Fetch ${name} models`, false, `Ask ${name}’s own program which models it has (sends no prompt, calls no model)`]] : []), [OTHER_MODEL, "Custom model ID…", false, "Type a model ID that is not in this list"]]);
    pick.value = showing = other ? OTHER_MODEL : own ? own.value : chosen; pick.hidden = false; input.hidden = !other;
    fillEfforts(provider, choices, chosen, drop, def);
  }
  pick.addEventListener("change", () => { if (pick.value === SYNC_MODELS) { pick.value = showing; send("modelsSync", { provider: providerOf() }); return; } other = pick.value === OTHER_MODEL; if (!other) input.value = pick.value; sync(!other); input.dispatchEvent(new Event("input")); if (other) input.focus(); });
  input.addEventListener("input", () => sync());
  return { pick, line, sync: () => sync(), fromList: () => { other = false; }, agentPicked: (own = {}) => { other = false; input.value = own.model || ""; setSelect(effort, own.effort); sync(true); } };
}

// ---- New task composer --------------------------------------------------------------------------
const draft = savedDrafts.draft || {}, MODEL_HINTS = { claude: ["fable", "opus", "sonnet", "haiku"], codex: [], grok: [], antigravity: [] };
let formOwn = BoardStart.own(savedDrafts.draft), startPick = null, startSig = "", parentId = formOwn && typeof draft.parentId === "string" ? draft.parentId : "", filledTitle = "";
const showTitleBox = () => partOn("new.title");
const titleLabel = el("label", { cls: "vh", htmlFor: "task-title", text: "Task title", hidden: !showTitleBox() });
const titleBox = el("input", { type: "text", id: "task-title", cls: "cmp-title", placeholder: "Title (optional: the prompt’s first line is used)", maxLength: 200, value: draft.title || "", ariaLabel: "Task title", hidden: !showTitleBox() });
const promptBox = el("textarea", { id: "task-prompt", rows: 4, placeholder: "What should it do?", title: "Describe what you want the agent to do. Press Ctrl+Enter to add and start right away, or click Queue task to hold it in Queued.", value: draft.prompt || "", attr: { "aria-describedby": "ea-prompt-hint ea-reason" } });
function panelAvailable(provider) {
  return provider === "claude" || (provider === "antigravity" && agyPanels())
    || (provider === "codex" && codexPanels()) || (provider === "grok" && grokPanels());
}
const providerStart = (provider) => {
  const defs = boardPref("defaults", null), s = BoardStart.forProvider(provider, { defaults: defs, last: boardPref("last." + provider, null), recent: boardPref("new-task", null) }), kept = boardPref("account." + provider, null);
  if (!s.account && typeof kept === "string" && !("account" in BoardStart.setFor(defs, provider))) s.account = kept;
  return s;
};
const composerFields = createAgentFields({
  allowEmpty: true, datalistId: "task-models", autoWire: false, providerLabel: "", shown: () => !!boardUi.compose,
  initial: { provider: PROVIDER_NAMES[draft.provider] ? draft.provider : "", account: draft.account || "", model: draft.model || "", effort: draft.effort || "", permission: draft.permission || "" },
  providerTip: "Choose which AI agent and signed-in account run this task, or pick No agent to open a plain terminal with a program you choose.", effortTip: "How hard the model thinks before answering. Higher effort gives deeper reasoning but takes longer and uses more quota.",
});
const { provider: providerBox, providerOf: composerProvider, accountOf: composerAccount, setChoice: setComposerChoice, agentField, model: modelBox, modelList, effort: effortBox, permission: permissionBox, place: placeBox, accountRoom, accountNote, menu: modelPicker, allowed: permissionPicker } = composerFields;
const composerPanelNotes = panelPlaceNotes(composerProvider, () => placeBox.value, () => permissionBox.value);

const afterBox = el("input", { type: "text", cls: "cmp-after", placeholder: "After · task numbers, such as 3, 5", ariaLabel: "Wait for these tasks", maxLength: 200, title: "Wait to start until these task numbers are marked Done (for example: 3, 5). Leave blank to start right away.", value: draft.after || "" });
const checksBox = el("textarea", { rows: 2, cls: "cmp-checks", placeholder: "Checks · one command a line, run in its folder", ariaLabel: "Checks", value: draft.checks || "", title: "Shell commands (one per line) run in the task’s folder before Finish accepts the work. They run under your own user account." });
const orderRow = el("div", { cls: "cmp-more", hidden: true }, asPart("new.after", field("", afterBox)), asPart("new.checks", field("", checksBox)));
function toggleButton(checked, onText, offText, title) {
  let on = !!checked; const b = el("button", { type: "button", cls: "b b-sec tgl", title }), paint = () => { b.textContent = on ? onText : offText; b.setAttribute("aria-pressed", String(on)); };
  Object.defineProperty(b, "checked", { get: () => on, set: (v) => { on = !!v; paint(); } }); b.addEventListener("click", () => { on = !on; paint(); b.dispatchEvent(new Event("change")); }); paint(); return b;
}
const worktreeBox = asPart("new.worktree", toggleButton(!!draft.worktree, "Own worktree", "In the project’s folder", "Own worktree: creates an isolated Git branch and folder so this task won’t disturb your main workspace. In the project’s folder: edits your current workspace directly. Click to switch."));
const GOAL_TIP_CODEX = "Goal mode (Codex’s panel): activates Codex’s native Goal mode on the new thread so it keeps working toward the objective until done or paused. Opens in Codex’s panel.";
const GOAL_TIP_AGY = "Goal mode (/goal): starts the prompt with /goal so Antigravity keeps working and verifying until the objective is complete. Can be combined with Swarm.";
const SWARM_TIP_AGY = "Swarm mode (/swarm): starts the prompt with /swarm so Antigravity coordinates named workers and a verifier on a shared board. Can be combined with Goal.";
function syncModeToggles(p, place, goalBtn, swarmBtn, modeRow, { goalOn = true, swarmOn = true, onPanel } = {}) {
  const codexGoalOk = p === "codex" && codexPanels(), agyOn = p === "antigravity";
  goalBtn.hidden = !(codexGoalOk || agyOn) || !goalOn;
  goalBtn.title = agyOn ? GOAL_TIP_AGY : GOAL_TIP_CODEX;
  if (goalBtn.hidden) goalBtn.checked = false;
  if (codexGoalOk && goalBtn.checked && place.value !== "panel") { place.value = "panel"; onPanel?.(); }
  swarmBtn.hidden = !agyOn || !swarmOn;
  if (swarmBtn.hidden) swarmBtn.checked = false;
  if (modeRow) modeRow.hidden = goalBtn.hidden && swarmBtn.hidden;
}
const goalBox = Object.assign(toggleButton(!!draft.goalMode, "Goal: On", "Goal: Off", GOAL_TIP_CODEX), { hidden: true });
const swarmBox = Object.assign(toggleButton(!!draft.swarmMode, "Swarm: On", "Swarm: Off", SWARM_TIP_AGY), { hidden: true });
// F230 Ultracode toggle.
const ultracodeBox = Object.assign(asPart("new.ultracode", toggleButton(draft.ultracode === "on", "Ultracode: On", "Ultracode: Off", `${ULTRACODE_TIP} Click to switch.`)), { hidden: true });
const ultracodeSet = () => (ultracodeBox.hidden ? "" : ultracodeBox.checked ? "on" : "off");
const agyOrchPicker = agyOrchestratorMenu(composerProvider, () => modelBox.value, draft.agyOrchestrator, () => { rememberDraft(); syncComposer(); });
liveModelMenus.add(agyOrchPicker);

const subtaskName = el("span", {}), subtaskOf = el("div", { cls: "cmp-sub", hidden: true }, icon("branch"), subtaskName, Object.assign(iconButton("Not a subtask", "x", () => { parentId = ""; syncComposer(); rememberDraft(); }), { title: "Detach from the parent task and create this as a standalone top-level task instead." }));
const eaRun = el("div", { cls: "ea-run", id: "ea-run" }), eaReason = el("p", { cls: "ea-reason", id: "ea-reason", role: "status" });
const taskButton = button("Add task", () => submitTask(true), "Adds this task and starts it right away in the chosen place (Ctrl+Enter). If all slots are full or it waits on another task, it stays in Queued.", "b-pri");
taskButton.classList.add("task-btn"); taskButton.setAttribute("aria-describedby", "ea-run ea-reason");
const queueButton = button("Queue task", () => submitTask(false), "Adds this task to Queued without starting it, so you can review, edit, or start it later.", "queue-task-btn");
queueButton.setAttribute("aria-describedby", "ea-run ea-reason");
const loadButton = button("Load handoff…", () => send("loadHandoff"), "Pick a handoff doc from docs/handoffs/ and put its text in the prompt box. Nothing starts.");
const previousButton = button("Previous task…", () => askPreviousTask(), "Name a done task by its title. You can also type @task followed by a space.");
const planButton = button("Run a plan…", () => ensurePlanSetup(), "Pick one of the project’s plans, choose its agent and settings, and add its tasks to Queued. Nothing is started.");
const plansShown = () => commandAtLeast("0.22.0");
const startFrom = el("div", { cls: "cmp-tpl cmp-from", hidden: true }, el("span", { text: "Start from" }), loadButton, previousButton, planButton);

// ---- Dictate, attachments, peer draft sync (F229), saved prompts & alike ------------------------
let dictationNow = { state: "", target: "", elsewhere: false }, dictating = null;
const dictationBox = (t) => (t === "prompt" ? (boardUi.compose && promptBox.isConnected ? promptBox : null) : t === "setup" ? (typeof BoardSpeechSetup === "object" ? BoardSpeechSetup.box() : null) : /^type:(\d+)$/.test(t) ? document.querySelector(`input.type-line[data-focus-key="type:${t.slice(5)}"]`) : null);
const dictateButton = (target, kind) => { const b = button("Dictate", (e) => { e.stopPropagation(); pressDictate(target); }, "", kind, "mic"); b.classList.add("dictate-btn"); b.dataset.dictate = target; paintDictateButton(b); return b; };
function paintDictateButton(b) {
  const now = dictationNow, mine = !!now.state && now.target === b.dataset.dictate, busy = !!now.state && !mine;
  const [ic, text, title] = !mine ? ["mic", "Dictate", busy ? "A recording is running for another box. Stop it first." : "Speak, and your words go in this box where the caret is. A speech program on this computer writes them."]
    : now.state === "recording" ? ["stop", "Stop", "Stop and put your words here"] : now.state === "starting" ? ["mic", "Starting\u2026", "Starting the microphone\u2026"] : ["spin", "Finishing\u2026", "Finishing dictation\u2026"];
  const off = busy || (mine && now.state !== "recording"), key = [ic, text, title, off].join("|");
  if (b.dataset.paint !== key) { b.dataset.paint = key; b.replaceChildren(icon(ic), text); b.title = title; b.disabled = off; b.setAttribute("aria-pressed", String(mine && now.state === "recording")); }
}
const paintDictateButtons = () => document.querySelectorAll("button[data-dictate]").forEach(paintDictateButton);
function pressDictate(target) {
  if (dictationNow.state) { if (dictationNow.state === "recording" && dictationNow.target === target) send("dictate", { target }); return; }
  const box = dictationBox(target); if (!box) return;
  dictating = { target, before: box.value, at: typeof box.selectionEnd === "number" ? box.selectionEnd : box.value.length };
  dictationNow = { state: "starting", target, elsewhere: false }; paintDictateButtons(); send("dictate", { target });
}
function dictationWords(m) {
  const d = dictating; if (!d || m.target !== d.target || typeof m.text !== "string" || !m.text.trim()) return;
  dictating = null; const box = dictationBox(d.target); if (!box) return announce("The box you dictated into has gone, so the words were dropped.");
  if (box.value !== d.before) { d.before = box.value; d.at = box.value.length; }
  const head = d.before.slice(0, d.at), tail = d.before.slice(d.at), words = m.text.trim(), lead = head && !/\s$/.test(head) ? " " : "", trail = tail && !/^\s/.test(tail) ? " " : "";
  box.value = head + lead + words + trail + tail; const caret = head.length + lead.length + words.length;
  box.focus(); box.setSelectionRange(caret, caret); if (d.target === "prompt") settlePrompt(); else box.dispatchEvent(new Event("input")); announce("Your words are in the box.");
}
const dictationState = (m) => { dictationNow = { state: typeof m.state === "string" ? m.state : "", target: typeof m.target === "string" ? m.target : "", elsewhere: m.elsewhere === true }; if (!dictationNow.state) dictating = null; paintDictateButtons(); };
const dropDictation = (target) => { if (dictating?.target === target) { dictating = null; send("dictateCancel"); } };
// Its box has gone, with a card or New task that closed: so has its Stop button, so the microphone stops.
const dropLostDictation = () => { if (dictating && !dictationBox(dictating.target)) dropDictation(dictating.target); };
const promptDictate = asPart("new.dictate", dictateButton("prompt", "")), settlePrompt = () => { promptBox.dispatchEvent(new Event("input")); titleBox.dispatchEvent(new Event("input")); };
const withComposer = (fn, msg) => { if (!boardUi.compose) openComposer(); fn(); promptBox.focus(); settlePrompt(); if (msg) announce(msg); };
const appendLines = (text) => { const now = promptBox.value.replace(/\s+$/, ""); promptBox.value = now ? `${now}\n\n${text}` : text; promptBox.setSelectionRange(promptBox.value.length, promptBox.value.length); };

const attachButton = asPart("new.attach", button("Attach…", () => send("attach"), "Pick files. Each file’s path goes in the prompt on a line of its own, for the session to open. Nothing is copied.", "", "file"));
if (typeof BoardDrafts === "object" && BoardDrafts.wirePasteAttachment) BoardDrafts.wirePasteAttachment(promptBox, { target: "new", send, wanted: () => partOn("new.pasteFiles") });
function attachPasted(target, paths) {
  if (target !== "new" || typeof BoardDrafts !== "object") return;
  const text = BoardDrafts.formatAttachmentLines(paths); if (!text) return;
  const n = text.split("\n").length;
  withComposer(() => { const { value, caret } = BoardDrafts.insertAttachedAtCaret(promptBox.value, promptBox.selectionEnd, text); promptBox.value = value; promptBox.setSelectionRange(caret, caret); }, n === 1 ? "Attached a pasted file to the prompt." : `Attached ${n} pasted files to the prompt.`);
}
const noAgentNote = mutedP("With no agent, the prompt is not kept: the task opens a terminal with the program you pick. Choose an agent to keep it.", { hidden: true });
const promptUndo = Object.assign(button("Undo", () => undoBuiltPrompt(), "Put back what was in the box before the prompt was written"), { hidden: true });
const peerCopy = button("Copy sidebar draft", () => peerSync?.requestCopy(), "", "b-sec"), peerNote = el("span", { cls: "muted", role: "status" }), peerRow = el("div", { cls: "cmp-tpl cmp-peer", hidden: true }, peerCopy, peerNote);
const composerDraft = () => ({ title: titleBox.value, prompt: promptBox.value, provider: composerProvider(), model: modelBox.value, effort: effortBox.value, permission: permissionBox.value,
  ultracode: ultracodeBox.checked ? "on" : "off", place: placeBox.value, account: composerAccount(), after: afterBox.value, checks: checksBox.value, parentId, worktree: worktreeBox.checked,
  goalMode: goalBox.checked, swarmMode: swarmBox.checked, agyOrchestrator: agyOrchPicker.value() || null, own: formOwn });
const promptGate = rpcGate(), prevTaskGate = rpcGate();
const peerSync = typeof BoardDrafts === "object" && BoardDrafts.createPeerDraftSync ? BoardDrafts.createPeerDraftSync({
  send, isIdle: () => !promptGate.busy && !(dictating && dictating.target === "prompt"), getDraft: composerDraft, controlsCompatible: (d) => !d.provider || !!PROVIDER_NAMES[d.provider],
  applyDraft: (d) => withComposer(() => {
    const p = PROVIDER_NAMES[d.provider] ? d.provider : "";
    titleBox.value = d.title; promptBox.value = d.prompt; modelBox.value = d.model; modelPicker.fromList();
    setSelect(effortBox, d.effort); setSelect(permissionBox, d.permission); draft.place = d.place; draft.account = p ? (d.account || "") : ""; placeBox.value = d.place;
    setComposerChoice(p, draft.account); lastComposerProvider = p; composerPickFree = false;
    afterBox.value = d.after; checksBox.value = d.checks; worktreeBox.checked = d.worktree;
    goalBox.checked = d.goalMode === true; swarmBox.checked = d.swarmMode === true; ultracodeBox.checked = d.ultracode === "on";
    agyOrchPicker.set(d.agyOrchestrator || null);
    parentId = d.parentId && renderTasksById.has(d.parentId) ? d.parentId : "";
    composerSig = ""; composerFor = null; formOwn = true; startPick = null; syncComposer(); rememberDraft();
  }),
  onUpdate: (ui) => { peerRow.hidden = ui.buttonHidden && !ui.notice; peerCopy.hidden = ui.buttonHidden; setText(peerCopy, ui.buttonLabel); peerCopy.title = ui.buttonTooltip; peerCopy.disabled = ui.buttonDisabled; setText(peerNote, ui.notice || ""); },
}) : null;
const peerDraftReceive = (m) => peerSync?.handleMessage(m);

const promptRow = el("div", { cls: "cmp-tpl cmp-prompts", role: "group", ariaLabel: "Prompts", hidden: true }), promptNote = el("div", { cls: "cmp-tpl cmp-built", role: "status", hidden: true });
let builtPrompt = null, promptRowKey = "";
const promptTip = (p) => (typeof p.description === "string" && p.description.trim()) || (() => { const f = typeof p.prompt === "string" ? p.prompt.split(/\r?\n/).map((l) => l.trim()).find(Boolean) || "" : ""; return f.length > 140 ? f.slice(0, 139).trimEnd() + "…" : f; })();
function syncPromptRow() {
  const shown = handing() && Array.isArray(state.prompts), on = shown ? state.prompts.filter((p) => p.enabled) : [];
  const manage = shown && state.prompts.length > 0 && partOn("new.managePrompts"), save = shown && partOn("new.savePrompt");
  const key = JSON.stringify([shown, on.map((p) => [p.id, p.name, promptTip(p)]), manage, save]);
  if (key !== promptRowKey) {
    promptRowKey = key; promptRow.hidden = !on.length && !manage && !save;
    replaceKids(promptRow, shown ? [el("span", { text: "Prompts" }), ...on.map((p) => button(p.name, () => requestPrompt(p), promptTip(p))),
      save && asPart("new.savePrompt", button("Save as prompt…", () => send("promptSave", { text: promptBox.value }), "Save the words in the prompt box as a prompt with a button of its own. Write {{subject}} where the subject goes: the words in the box when you press its button.")),
      manage && asPart("new.managePrompts", button("Manage…", () => send("promptManage"), "Switch saved prompts on or off, or delete one. You confirm a delete first.")), promptUndo] : []);
  }
  paintPromptNote();
}
const requestPrompt = (p) => { const previous = builtPrompt && promptBox.value === builtPrompt.text ? builtPrompt.previous : promptBox.value; promptGate.reset(); promptGate.start({ value: promptBox.value, previous }, "promptBuild", { prompt: p.id, subject: previous.trim() }); };
function promptBuilt(m) {
  const hit = promptGate.match(m); if (!hit || typeof m.text !== "string" || !m.text.trim()) return;
  if (promptBox.value !== hit.action.value) return announce("The prompt box changed while the prompt was written, so it was left as it is.");
  builtPrompt = { previous: hit.action.previous, text: m.text.replace(/\s+$/, ""), name: typeof m.name === "string" ? m.name : "Saved", parts: (Array.isArray(m.parts) ? m.parts : []).filter((p) => typeof p?.label === "string").map((p) => ({ label: p.label, guess: !!p.guess })) };
  withComposer(() => { promptBox.value = builtPrompt.text; builtPrompt.text = promptBox.value; promptBox.setSelectionRange(0, 0); promptBox.scrollTop = 0; }, `${builtPrompt.name} prompt written in the box. Nothing was added or started.`);
}
const undoBuiltPrompt = () => { if (!builtPrompt) return; const prev = builtPrompt.previous; builtPrompt = null; promptBox.value = prev; promptBox.focus(); settlePrompt(); announce("Put back what was in the box."); };
function paintPromptNote() {
  if (builtPrompt && promptBox.value !== builtPrompt.text) builtPrompt = null;
  promptUndo.hidden = !builtPrompt; const b = builtPrompt, key = b ? JSON.stringify([b.name, b.parts]) : "";
  if (promptNote.dataset.key === key) return; promptNote.dataset.key = key; promptNote.hidden = !b;
  if (!b) return promptNote.replaceChildren();
  const guessed = b.parts.filter((p) => p.guess).length;
  replaceKids(promptNote, [el("span", { text: b.parts.length ? `${b.name} prompt written from your words, with:` : `${b.name} prompt written from your words. Nothing else was added.` }),
    b.parts.map((p) => chipEl(p.guess ? `${p.label} · found by words` : p.label, p.guess ? "warn" : "", p.guess ? "Found by matching words. It may not bear on this." : "Named in your words")),
    guessed && el("span", { text: guessed === b.parts.length ? "These were found by matching words and may not bear on it." : "Those marked were found by matching words and may not bear on it." })]);
}
promptBox.addEventListener("input", paintPromptNote); peerSync?.syncOffer();

const alikeLine = el("div", { cls: "cmp-alike muted", hidden: true, role: "status", attr: { "aria-live": "polite" } }); let alikeKey = "", alikeTimer = null;
function paintAlike() {
  if (alikeTimer !== null) { clearTimeout(alikeTimer); alikeTimer = null; }
  if (!boardUi.compose) return;
  const prompt = promptBox.value.trim(), first = prompt.split("\n").find((l) => l.trim() && !/^<!--.*-->$/.test(l.trim())) || "";
  const title = ((showTitleBox() ? titleBox.value.trim() : "") || first).replace(/\s+/g, " ").slice(0, 120).trim();
  const hits = title || prompt ? BoardAlike.overlap(title, composerProvider() ? prompt : "", state.tasks || [], parentId) : [], key = JSON.stringify(hits.map((h) => [h.t.n, h.t.title, h.t.state, h.reasons]));
  if (key === alikeKey) return; alikeKey = key; alikeLine.hidden = !hits.length;
  replaceKids(alikeLine, hits.map((h) => el("p", { text: `Looks like #${h.t.n} ${h.t.title} (${h.t.state}): both name ${h.reasons.join("; ")}.` })));
}
function scheduleAlike() {
  if (!boardUi.compose) return;
  if (alikeTimer !== null) clearTimeout(alikeTimer);
  alikeTimer = setTimeout(() => { alikeTimer = null; paintAlike(); }, 150);
}

const recipeBarSlot = el("details", { cls: "cmp-recipes", hidden: true });
const composerAddonSlot = asPart("new.addonAdvisor", el("div", { cls: "addon-advisor-wrap", hidden: true }));
let lastComposerAddonSig = "";
function syncComposerAddonSlots() {
  const items = partOn("new.addonAdvisor")
    ? (state.addonSlots || []).filter((s) => s && (s.mount === "composer.advisor" || s.mount === "composer.action") && s.descriptor)
    : [];
  const sig = rawHash(items);
  if (sig === lastComposerAddonSig) return;
  lastComposerAddonSig = sig;
  composerAddonSlot.hidden = !items.length;
  replaceKids(composerAddonSlot, items.map((s) => {
    const d = s.descriptor;
    if (d.kind === "advisor") {
      const tone = d.tone && d.tone !== "neutral" ? ` tone-${d.tone}` : "";
      const head = el("div", { cls: "addon-advisor-head" },
        el("strong", { text: d.headline }),
        el("span", { cls: "chip", text: d.status }));
      const rows = Array.isArray(d.rows) && d.rows.length
        ? el("div", { cls: "addon-advisor-rows" }, d.rows.map((r) => el("div", { cls: "addon-advisor-row" },
          el("span", { cls: "muted", text: r.label }), el("span", { text: String(r.value ?? "") }))))
        : null;
      const acts = Array.isArray(d.actions) && d.actions.length
        ? el("div", { cls: "addon-advisor-acts" }, d.actions.map((a) => button(
          a.label || a.type.replace(/_/g, " "),
          () => {
            if (a.type === "open_panel" && a.panel_id) send("addon", { action: "open-panel", id: s.addonId, panelId: a.panel_id });
            else send("addon", { action: "slot-event", id: s.addonId, slotId: s.slotId, event: a.type, payload: {} });
          },
          a.label || a.type,
          "b-sec",
        )))
        : null;
      return el("div", { cls: `addon-advisor${tone}` }, head, rows, acts);
    }
    if (d.kind === "button") {
      return el("div", { cls: "addon-advisor addon-composer-action" }, button(
        d.label,
        () => send("addon", { action: "slot-event", id: s.addonId, slotId: s.slotId, event: d.event, payload: {} }),
        d.tooltip || d.label,
        "b-sec",
      ));
    }
    return null;
  }));
}
const taskForm = el("section", { cls: "form cmp" }, subtaskOf, recipeBarSlot,
  el("div", { cls: "cmp-box" }, titleLabel, titleBox, alikeLine, el("label", { cls: "vh", htmlFor: "task-prompt", text: "Task prompt" }), promptBox,
    el("div", { cls: "cmp-tools" }, el("span", { cls: "muted", id: "ea-prompt-hint", text: "Ctrl+Enter adds and starts the task" }), el("div", { cls: "row prompt-row" }, promptDictate, attachButton)), startFrom, promptRow, promptNote, peerRow),
  noAgentNote,
  el("div", { cls: "cmp-grid" }, agentField, field("", modelPicker.pick, modelBox, modelList), field("", effortBox), field("", permissionBox, permissionPicker.note), field("", placeBox, composerPanelNotes.el)),
  agyOrchPicker.el, modelPicker.line, orderRow, el("div", { cls: "cmp-opts" }, worktreeBox, goalBox, swarmBox, ultracodeBox), composerAddonSlot, eaRun, eaReason, el("div", { className: "add" }, queueButton, taskButton));
asPart("new.goal", goalBox); asPart("new.swarm", swarmBox); asPart("new.runPlan", planButton);
asPart("new.loadHandoff", loadButton); asPart("new.previousTask", previousButton);
asPart("new.permission", permissionBox); asPart("new.place", placeBox); asPart("new.agent", providerBox);
asPart("new.add", taskButton); asPart("new.account", accountRoom);
const OWN_BOXES = new Set([titleBox, promptBox, providerBox, modelBox, modelPicker.pick, effortBox, permissionBox, placeBox, afterBox, checksBox, ...agyOrchPicker.boxes]);
for (const type of ["input", "change"]) taskForm.addEventListener(type, (e) => { if (e.isTrusted && OWN_BOXES.has(e.target)) markFormOwn(); }, true);
for (const toggle of [worktreeBox, goalBox, swarmBox, ultracodeBox]) toggle.addEventListener("click", (e) => { if (e.isTrusted) markFormOwn(); });
const composerBox = el("div", { cls: "cmp-wrap" }, el("div", { cls: "cmp-h" }, el("h3", { text: "New task" }), agentLegend(), Object.assign(iconButton("Close", "x", () => closeComposer()), { title: "Close the New task form. Your unfinished draft stays saved." })), taskForm);

const currentComposerRecipe = () => ({ provider: composerProvider(), model: modelBox.value.trim(), effort: effortBox.value, permission: permissionBox.value,
  ultracode: ultracodeSet(), goalMode: goalBox.checked, swarmMode: swarmBox.checked, agyOrchestrator: agyOrchPicker.value(), place: placeBox.value, account: composerAccount() });
function applyRecipeToComposer(r) {
  if (!r || typeof r !== "object") return; markFormOwn();
  const p = PROVIDER_NAMES[r.provider] ? r.provider : "";
  modelBox.value = typeof r.model === "string" ? r.model : ""; modelPicker.fromList(); setSelect(effortBox, r.effort); setSelect(permissionBox, r.permission);
  ultracodeBox.checked = r.ultracode === "on"; goalBox.checked = r.goalMode === true; swarmBox.checked = r.swarmMode === true; agyOrchPicker.set(r.agyOrchestrator);
  draft.place = typeof r.place === "string" ? r.place : ""; if (draft.place) placeBox.value = draft.place; draft.account = p === "antigravity" ? (r.account || "") : (p && !r.account && typeof bestFreeAccount === "function" ? bestFreeAccount(p) : (r.account || ""));
  setComposerChoice(p, draft.account); lastComposerProvider = p; composerPickFree = false;
  composerSig = ""; composerFor = null; if (!boardUi.compose) openComposer(); syncComposer();
  if (r.place && [...placeBox.options].some((o) => o.value === r.place)) placeBox.value = r.place;
  if (r.effort && [...effortBox.options].some((o) => o.value === r.effort)) effortBox.value = r.effort;
  setComposerChoice(p, draft.account);
  rememberDraft(); syncComposer(); promptBox.focus();
}
let draftTimer = null;
function rememberDraft() {
  if (draftTimer !== null) { clearTimeout(draftTimer); draftTimer = null; }
  vscode.setState({ ...(vscode.getState?.() || {}), draft: { title: titleBox.value, prompt: promptBox.value, provider: composerProvider(), model: modelBox.value, effort: effortBox.value, permission: permissionBox.value,
    ultracode: ultracodeBox.checked ? "on" : "off", place: placeBox.value, account: composerAccount(), worktree: worktreeBox.checked,
    goalMode: goalBox.checked, swarmMode: swarmBox.checked, agyOrchestrator: agyOrchPicker.value() || null, after: afterBox.value, checks: checksBox.value, parentId, own: formOwn } });
  peerSync?.syncOffer();
}
function flushDraft() { if (draftTimer !== null) { clearTimeout(draftTimer); draftTimer = null; rememberDraft(); } }
function scheduleRememberDraft() { if (draftTimer !== null) clearTimeout(draftTimer); draftTimer = setTimeout(() => { draftTimer = null; rememberDraft(); }, 220); }
window.addEventListener("pagehide", flushDraft);
let lastComposerProvider = composerProvider(), composerPickFree = true;
function startWhereLeft() {
  if (parentId || BoardStart.own({ own: formOwn, title: titleBox.value, prompt: promptBox.value, after: afterBox.value, checks: checksBox.value })) return;
  const last = BoardStart.take(boardPref("new-task", null)); if (!last) return;
  const start = last.provider ? providerStart(last.provider) : { ...last }, sig = JSON.stringify([last.provider, last.worktree, start]);
  if (sig === startSig) return; startSig = sig; worktreeBox.checked = last.worktree; setComposerChoice(last.provider, start.account); startOn(last.provider, start, { pickFree: true }); syncComposer({ force: true }); rememberDraft();
}
function startOn(provider, start = providerStart(provider), { pickFree = true } = {}) {
  composerPickFree = pickFree;
  startPick = pickFree ? { provider, account: start.account } : null;
  modelPicker.agentPicked(start); agyOrchPicker.set(provider === "antigravity" ? start.agyOrchestrator : null);
  setSelect(permissionBox, start.permission); permissionPicker.agentPicked(); ultracodeBox.checked = start.ultracode === "on";
  placeBox.value = start.place; draft.place = start.place; draft.account = start.account; lastComposerProvider = provider;
  if (provider !== "codex" && provider !== "antigravity") goalBox.checked = false;
  if (provider !== "antigravity") swarmBox.checked = false;
  composerSig = ""; composerFor = null;
}
const markFormOwn = () => { if (!formOwn) { formOwn = true; startPick = null; rememberDraft(); } };

let composerSig = "", composerFor = null, accountSwap = "", composerDirty = true;
function syncComposerText({ debounceAlike = false } = {}) {
  const { provider, account } = parseSignInValue(providerBox.value), parent = parentId && renderTasksById.get(parentId);
  const showTitle = showTitleBox();
  titleLabel.hidden = !showTitle;
  titleBox.hidden = !showTitle;
  const hasText = !!(promptBox.value.trim() || (showTitle && titleBox.value.trim()));
  taskForm.classList.toggle("has-text", hasText);
  if (debounceAlike) scheduleAlike(); else if (alikeTimer === null) paintAlike();
  noAgentNote.hidden = !!provider || !promptBox.value.trim();
  const ordering = finishing(); orderRow.hidden = !ordering;
  const after = ordering ? pageTaskList(orderText("after")) : [], checks = ordering ? pageCheckList(orderText("checks")) : [];
  const reason = !snapshotReady ? "Loading board…" : !hasText ? "Write a task first" : !after ? "After takes task numbers, such as 3, 5" : !checks ? "At most 20 checks, each one line" : "";
  taskButton.disabled = queueButton.disabled = !!reason;
  taskButton.title = reason || "Adds this task and starts it right away in the chosen place (Ctrl+Enter). If all slots are full or it waits on another task, it stays in Queued.";
  queueButton.title = reason || "Adds this task to Queued without starting it, so you can review, edit, or start it later.";
  setText(eaReason, reason); eaReason.hidden = !reason;
  const word = (box) => box.selectedOptions[0]?.textContent?.trim() || "", holds = (after || []).filter((n) => { const k = renderTasksById.get(String(n)); return k && k.state !== "done"; });
  const action = holds.length ? `Both buttons queue it until ${numbered(holds)} ${holds.length === 1 ? "is" : "are"} done. Start it then.`
    : !freeSlot() ? `Both buttons queue it. All ${state.limit} slots are in use.`
    : provider && !state.trusted ? "This board needs trust before an agent can start. Queue task saves it for later."
    : (provider ? "Add task tries to start now." : "Add task asks you to pick a program.") + " Queue task saves it for later.";
  const orchChosen = agyOrchPicker.value();
  const settings = [provider ? PROVIDER_NAMES[provider] : "No agent", provider && modelBox.value.trim(),
    provider && !effortBox.disabled && effortBox.value && `${word(effortBox)} effort`,
    orchChosen && agyOrchSummary(orchChosen), !goalBox.hidden && goalBox.checked && "Goal", !swarmBox.hidden && swarmBox.checked && "Swarm", ultracodeSet() === "on" && "Ultracode",
    word(placeBox), provider && account, worktreeBox.checked ? "Worktree in a separate folder and branch" : "Current project folder",
    parent && `Subtask of ${parent.title}`,
    after?.length && !holds.length && `After ${numbered(after)}`, checks?.length && plural(checks.length, "check")].filter(Boolean).join(" · ");
  const mode = provider && permissionBox.value, panelMode = placeBox.value === "panel" && agentRow(provider)?.panelPermission === false;
  const about = mode && (permissionAbout(provider, mode) || (mode === "bypass" && "Can run commands without asking"));
  const permission = !provider ? "" : panelMode ? "Permissions set in the panel" : [word(permissionBox) || "Default permissions", about].filter(Boolean).join(" · ");
  const warn = !panelMode && mode === "bypass";
  const runSig = JSON.stringify([action, settings, permission, warn]);
  if (eaRun.dataset.signature !== runSig) {
    eaRun.dataset.signature = runSig;
    eaRun.replaceChildren(el("strong", { text: action }), el("div", { text: settings, cls: "muted" }));
    if (permission) eaRun.append(el("div", { text: permission, cls: warn ? "warn" : "muted" }));
  }
}
function syncComposer({ force = false } = {}) {
  if (!boardUi.compose && !force) { composerDirty = true; return; }
  composerDirty = false;
  const { provider, account: boxAccount } = parseSignInValue(providerBox.value);
  const allAccounts = (state.accounts || []).map((a) => `${a.provider}:${a.name}`), reading = usageOn();
  const sig = JSON.stringify([provider, allAccounts, reading ? [state.usage, state.limits, state.look?.meters, Math.floor(Date.now() / 60_000)] : null, agyPanels(), codexPanels(), grokPanels()]);
  if (sig !== composerSig) {
    composerSig = sig; const fresh = `${provider}|${reading}` !== composerFor, first = composerFor === null; composerFor = `${provider}|${reading}`;
    const place = placeBox.value || draft.place || "terminal"; let account = boxAccount || draft.account || "", fromBoard = false; if (fresh) accountSwap = "";
    const names = (state.accounts || []).filter((a) => a.provider === provider).map((a) => a.name);
    if (startPick?.provider === provider && (fresh || startPick.unseen)) { account = startPick.account; startPick.unseen = !!account && !names.includes(account); fromBoard = true; }
    else if (fresh && composerPickFree && reading && provider && !(first && draft.account)) { const saved = boardPref("account." + provider, null); if (typeof saved === "string") account = saved; }
    const places = placeOptions(provider);
    fillSelect(placeBox, places); placeBox.value = places.some(([v]) => v === place) ? place : "terminal";
    fillAgentSignInSelect(providerBox, [["", "No agent · a terminal"], ...AGENT_PROVIDERS]);
    let resolved = provider && names.includes(account) ? account : "";
    if (((fresh && composerPickFree) || fromBoard) && reading && provider) { const pick = signInPick(provider, resolved); resolved = pick.name; accountSwap = pick.note; }
    if (provider && account && !names.includes(account)) accountSwap = `“${account}” left the list. This draft now uses ${resolved || "this computer’s sign-in"}.`;
    composerPickFree = false;
    setComposerChoice(provider, resolved); lastComposerProvider = composerProvider(); draft.account = composerAccount();
    replaceKids(modelList, (MODEL_HINTS[provider] || []).map((value) => el("option", { value })));
    if (provider) agentField.dataset.provider = provider; else delete agentField.dataset.provider;
  }
  const curProvider = composerProvider();
  syncModeToggles(curProvider, placeBox, goalBox, swarmBox, null, { goalOn: partOn("new.goal"), swarmOn: partOn("new.swarm"), onPanel: () => { draft.place = "panel"; } });
  if (composerFields.inCodexPanel() && composerAccount()) {
    const cleared = composerAccount();
    setComposerChoice("codex", ""); draft.account = "";
    accountSwap = `Codex’s panel uses this window’s sign-in; cleared account “${cleared}”.`;
  } else if (!composerFields.inCodexPanel() && accountSwap.startsWith("Codex’s panel uses this window’s sign-in;")) {
    accountSwap = "";
  }
  paintSignInHints(curProvider, composerAccount(), accountRoom, accountNote, accountSwap);
  for (const box of [modelBox, effortBox, permissionBox]) box.closest(".fld").hidden = !curProvider;
  composerPanelNotes.sync(); if (typeof syncRefine === "function") syncRefine();
  for (const menu of liveModelMenus) menu.sync();
  ultracodeBox.hidden = !takesUltracode(curProvider, modelBox.value.trim());
  const parent = parentId && renderTasksById.get(parentId); if (parentId && !parent && snapshotReady) parentId = "";
  subtaskOf.hidden = !parent; if (parent) setText(subtaskName, `Subtask of ${parent.title}`);
  const rows = partValue("new.promptRows") || 4; if (promptBox.rows !== rows) promptBox.rows = rows;
  const namedByClaude = curProvider === "claude" && commandAtLeast("0.7.0");
  const titleHint = namedByClaude ? "Title (optional: Claude Code names it after its first reply)" : curProvider && commandAtLeast("0.7.0") ? "Title (optional: uses provider default title)" : "Title (optional: the prompt’s first line is used)";
  if (titleBox.placeholder !== titleHint) {
    titleBox.placeholder = titleHint;
    titleBox.title = namedByClaude ? "Left empty, the prompt’s first line stands in until Claude Code names the task after its first reply. A title you type stays." : curProvider && commandAtLeast("0.7.0") ? "Left empty, the prompt’s first line stands in and the provider keeps its default IDE tab title. A title you type stays." : "Optional title for this card. Leave blank to use the first line of your prompt.";
  }
  loadButton.hidden = !handing() || !partOn("new.loadHandoff");
  previousButton.hidden = !handing() || !partOn("new.previousTask");
  planButton.hidden = !plansShown() || !partOn("new.runPlan");
  startFrom.hidden = loadButton.hidden && previousButton.hidden && planButton.hidden;
  syncPromptRow();
  syncComposerAddonSlots();
  syncComposerText();
}
let lastSubmittedDraft = null, lastEditSnapshot = null, pendingEditorDetail = null;
const orderText = (which) => (partOn("new." + which) ? (which === "after" ? afterBox : checksBox).value.trim() : "");
function submitTask(startNow = true) {
  const start = startNow !== false, prompt = promptBox.value.trim(), { provider, account } = parseSignInValue(providerBox.value);
  const first = prompt.split("\n").find((line) => line.trim() && !/^<!--.*-->$/.test(line.trim())) || "";
  const typed = showTitleBox() ? titleBox.value.trim() : "", untitled = !typed || typed === filledTitle;
  const title = (typed || first).replace(/\s+/g, " ").slice(0, 120).trim();
  if (!title) { promptBox.focus(); return; }
  const order = finishing() ? { after: orderText("after") || undefined, checks: orderText("checks") || undefined } : {};
  const longHorizon = provider && typeof activeHorizonAttachment === "function" ? activeHorizonAttachment(prompt) : undefined;
  const agyOrchestrator = agyOrchPicker.value(), ultracode = ultracodeSet();
  const goalMode = !goalBox.hidden && goalBox.checked, swarmMode = !swarmBox.hidden && swarmBox.checked;
  const effortVal = provider && !effortBox.disabled ? effortBox.value : "";
  lastSubmittedDraft = { title: titleBox.value, prompt: promptBox.value, provider, account: provider ? account : "", model: provider ? modelBox.value.trim() : "",
    effort: effortVal, permission: provider ? permissionBox.value : "", ultracode, place: placeBox.value, worktree: worktreeBox.checked,
    goalMode, swarmMode, agyOrchestrator, after: afterBox.value, checks: checksBox.value, parentId, filledTitle };
  send("add", { title, untitled, prompt: provider ? prompt : "", provider, model: provider ? modelBox.value.trim() : "", effort: effortVal, permission: provider ? permissionBox.value : "",
    ultracode, place: placeBox.value, account: provider ? account : "", worktree: worktreeBox.checked, start, parent: parentId ? Number(parentId) : undefined, ...order,
    ...(goalMode ? { goalMode: true } : {}), ...(swarmMode ? { swarmMode: true } : {}), ...(agyOrchestrator ? { agyOrchestrator } : {}),
    ...(longHorizon ? { longHorizon } : {}) });
  const used = BoardStart.of({ provider, account: provider ? account : "", model: provider ? modelBox.value.trim() : "", effort: effortVal, permission: provider ? permissionBox.value : "", ultracode, place: placeBox.value, worktree: worktreeBox.checked, start, ...(agyOrchestrator ? { agyOrchestrator } : {}) });
  saveBoardPref("new-task", used);
  if (provider) saveBoardPref("last." + provider, { account: used.account, model: used.model, effort: used.effort, permission: used.permission, ultracode: used.ultracode, place: used.place, ...(used.agyOrchestrator ? { agyOrchestrator: used.agyOrchestrator } : {}) });
  formOwn = false; startSig = ""; titleBox.value = ""; promptBox.value = ""; parentId = ""; afterBox.value = ""; checksBox.value = ""; filledTitle = "";
  goalBox.checked = false; swarmBox.checked = false;
  if (typeof dropRefinement === "function") dropRefinement(); if (typeof clearHorizonAttachment === "function") clearHorizonAttachment();
  startWhereLeft(); rememberDraft(); announce(`${start ? "Added" : "Queued"} ${title}`); closeComposer();
}
function restoreFailedAdd(m) {
  const d = lastSubmittedDraft; lastSubmittedDraft = null;
  if (!d) return;
  const err = typeof m?.error === "string" && m.error.trim() ? m.error.trim() : "Could not add task. Your draft was restored.";
  if (promptBox.value.trim() || titleBox.value.trim()) { announce(err); return; }
  titleBox.value = d.title; promptBox.value = d.prompt; modelBox.value = d.model; modelPicker.fromList(); afterBox.value = d.after; checksBox.value = d.checks;
  parentId = d.parentId; filledTitle = d.filledTitle; worktreeBox.checked = d.worktree; goalBox.checked = d.goalMode; swarmBox.checked = d.swarmMode;
  ultracodeBox.checked = d.ultracode === "on"; agyOrchPicker.set(d.agyOrchestrator || null); draft.place = d.place; draft.account = d.account;
  setComposerChoice(d.provider, d.account); setSelect(effortBox, d.effort); setSelect(permissionBox, d.permission);
  formOwn = true; startPick = null; composerSig = ""; composerFor = null;
  openComposer(); syncComposer({ force: true }); setText(eaReason, err); eaReason.hidden = false; rememberDraft();
}
const composeSubtask = (t) => { parentId = t.id; openComposer(); };
for (const box of [titleBox, promptBox, afterBox, checksBox]) box.addEventListener("input", () => { scheduleRememberDraft(); syncComposerText({ debounceAlike: true }); });
modelBox.addEventListener("input", () => { scheduleRememberDraft(); syncComposer(); });
providerBox.addEventListener("change", () => {
  const { provider, account } = parseSignInValue(providerBox.value);
  accountSwap = ""; startPick = null; draft.account = account;
  if (usageOn() && provider) saveBoardPref("account." + provider, account);
  if (provider !== lastComposerProvider) {
    const start = providerStart(provider);
    start.account = account;
    if (provider === "codex" && account && start.place === "panel") start.place = "terminal";
    startOn(provider, start, { pickFree: false });
  } else if (provider === "codex" && account && placeBox.value === "panel") {
    placeBox.value = "terminal"; draft.place = "terminal";
  }
});
goalBox.addEventListener("change", () => {
  if (goalBox.checked && composerProvider() === "codex" && codexPanels()) { placeBox.value = "panel"; draft.place = "panel"; }
});
placeBox.addEventListener("change", () => {
  if (composerProvider() === "codex" && placeBox.value !== "panel" && goalBox.checked) goalBox.checked = false;
});
for (const box of [providerBox, effortBox, permissionBox, placeBox, worktreeBox, goalBox, swarmBox, ultracodeBox]) box.addEventListener("change", () => { syncComposer(); rememberDraft(); });
taskForm.addEventListener("keydown", (e) => { if (e.key === "Enter" && (e.ctrlKey || e.metaKey) && !taskButton.disabled) { e.preventDefault(); submitTask(true); } });

// ---- Prompt insertion, previous task, selection bar & Edit dialog -------------------------------
function insertPrompt(prompt, title) {
  if (typeof prompt !== "string" || !prompt.trim()) return;
  withComposer(() => {
    const had = promptBox.value.trim(); promptBox.value = had ? `${prompt.replace(/\s+$/, "")}\n\n${had}` : prompt.replace(/\s+$/, "");
    promptBox.setSelectionRange(promptBox.value.length, promptBox.value.length);
    if (showTitleBox() && !titleBox.value.trim() && typeof title === "string" && title.trim()) { titleBox.value = title.trim().slice(0, 200); filledTitle = titleBox.value.trim(); }
  }, "Loaded the handoff doc into the prompt. Nothing was added or started.");
}
function attachPaths(paths) {
  const lines = (Array.isArray(paths) ? paths : []).filter((p) => typeof p === "string" && p.trim() && !/[\r\n]/.test(p)).map((p) => `Attached file: ${p}`);
  if (lines.length) withComposer(() => appendLines(lines.join("\n")), lines.length === 1 ? "Attached a file to the prompt." : `Attached ${lines.length} files to the prompt.`);
}
const askPreviousTask = (replace = null) => { if (handing()) { prevTaskGate.reset(); prevTaskGate.start({ value: promptBox.value, replace }, "previousTask"); } };
function previousTaskAnswer(requestId, text) {
  const hit = prevTaskGate.match({ requestId }); if (!hit || typeof text !== "string" || !text) return;
  withComposer(() => {
    const { value, replace } = hit.action;
    if (promptBox.value !== value || !replace) appendLines(text);
    else { const [s, e] = replace, b = promptBox.value.slice(0, s), a = promptBox.value.slice(e); promptBox.setRangeText((b && !/\s$/.test(b) ? " " : "") + text + (a && !/^\s/.test(a) ? " " : ""), s, e, "end"); }
  });
}
promptBox.addEventListener("input", (e) => { if (handing() && partOn("new.mention") && e.inputType === "insertText" && e.data === " " && /(?:^|\s)@task $/i.test(promptBox.value.slice(0, promptBox.selectionEnd))) askPreviousTask([promptBox.selectionEnd - 6, promptBox.selectionEnd]); });

let selFrom = null, selPending = 0;
const selBar = el("div", { cls: "vs sel-action", hidden: true, on: { pointerdown: (e) => e.preventDefault() } }, button("New card from selection", (e) => { e.preventDefault(); const from = selFrom; hideSelBar(); if (from) newTaskFromSelection(from.id, from.text); }, "Open New task with the selected text quoted, as a subtask of this task. Nothing is added until you press Add task or Queue task.", "b-sec"));
const hideSelBar = () => { selBar.hidden = true; selFrom = null; };
function placeSelBar() {
  selPending = 0;
  const sel = window.getSelection(), text = sel && !sel.isCollapsed && sel.rangeCount ? sel.toString().trim() : "", range = text.length >= 3 ? sel.getRangeAt(0) : null;
  const node = range?.commonAncestorContainer, at = node?.nodeType === 1 ? node : node?.parentElement, host = at?.closest?.(".reply, .turn-r, .turn-p, .prompt")?.closest(".card[data-task]");
  if (!host || at.closest("input, textarea, [contenteditable], .xterm") || !renderTasksById.get(host.dataset.task)) return hideSelBar();
  selFrom = { id: host.dataset.task, text }; if (!selBar.isConnected) document.body.append(selBar); selBar.hidden = false;
  clampPopup(selBar, range.getBoundingClientRect(), null, { gap: 6, align: "left", margin: 6 });
}
document.addEventListener("selectionchange", () => { if (!selPending) selPending = requestAnimationFrame(placeSelBar); });
document.addEventListener("keydown", (e) => { if (e.key === "Escape" && !selBar.hidden) hideSelBar(); });
window.addEventListener("blur", hideSelBar);
function newTaskFromSelection(sourceId, excerpt) {
  const t = renderTasksById.get(String(sourceId)); if (!t || typeof excerpt !== "string" || !excerpt.trim()) return;
  const quoted = excerpt.trim().replace(/^↩\s*/, "").slice(0, 4000).split(/\r?\n/).map((l) => `> ${l}`).join("\n");
  parentId = t.id; withComposer(() => appendLines(`From task #${t.id} "${t.title}"${t.isolated ? ` (branch ${t.branch})` : ""}:\n\n${quoted}\n\n`)); window.getSelection()?.removeAllRanges();
}

function editorDetailArrived(id, d) {
  if (pendingEditorDetail && pendingEditorDetail.id === id) pendingEditorDetail.onDetail(d);
}
function restoreFailedEdit(m) {
  const snap = lastEditSnapshot; lastEditSnapshot = null;
  if (!snap || (m?.id != null && String(m.id) !== snap.t.id)) return;
  openTaskEditor(snap.t, snap);
}
function openTaskEditor(t, restored = null) {
  const title = el("input", { type: "text", value: restored ? restored.title : t.title, maxLength: 200, title: "Title shown on this card across the board." });
  const prompt = el("textarea", { rows: 6, value: restored ? restored.prompt : t.prompt, title: "Instructions sent to the agent when this task starts." });
  const ordering = finishing();
  let known = detailOf(t), had = Array.isArray(known?.checks) ? known.checks.filter((c) => typeof c === "string") : [];
  const after = el("input", { type: "text", value: restored ? restored.after : t.needs.join(", "), placeholder: "Task numbers, such as 3, 5. Empty: it waits for none", title: "Wait to start until these task numbers are Done (for example: 3, 5). Clear to remove dependencies.", maxLength: 200 });
  let checksChanged = !!(restored && restored.checksChanged), dlgObj = null, af = null, editOrch = null, ultracodeShown = null;
  const checks = el("textarea", { rows: 3, value: restored ? restored.checks : had.join("\n"), disabled: !known, placeholder: known ? "One command a line, run in its folder. Empty: no checks" : "Reading checks…", title: "Shell commands (one per line) run in the task’s folder before Finish accepts the work.", on: { input: () => { checksChanged = true; } } });
  const problem = el("p", { cls: "ln err", role: "alert", hidden: !restored?.error, text: restored?.error || "" });
  const ultracode = choose("Ultracode", [["", "Claude’s own setting"], ["on", "On"], ["off", "Off"]], ULTRACODE_TIP); ultracode.value = restored ? restored.ultracode : t.ultracode;
  const ultracodeField = field("Ultracode", ultracode);
  const editGoal = toggleButton(restored ? restored.goalMode : !!t.goalMode, "Goal: On", "Goal: Off", GOAL_TIP_CODEX);
  const editSwarm = toggleButton(restored ? restored.swarmMode : !!t.swarmMode, "Swarm: On", "Swarm: Off", SWARM_TIP_AGY);
  const editModes = el("div", { cls: "cmp-opts" }, editGoal, editSwarm);
  const save = button("Save", () => {
    const vals = af.values();
    const now = { title: title.value.trim(), prompt: prompt.value, ...vals, ultracode: ultracodeField.hidden ? "" : ultracode.value };
    const changes = Object.fromEntries(Object.entries(now).filter(([k, v]) => v !== t[k] && !(k === "title" && !v)));
    const nextGoal = !editGoal.hidden && editGoal.checked, nextSwarm = !editSwarm.hidden && editSwarm.checked, nextOrch = editOrch.value() || null;
    if (nextGoal !== !!t.goalMode) changes.goalMode = nextGoal;
    if (nextSwarm !== !!t.swarmMode) changes.swarmMode = nextSwarm;
    if (JSON.stringify(nextOrch) !== JSON.stringify(t.agyOrchestrator || null)) changes.agyOrchestrator = nextOrch;
    if (ordering) {
      const waitFor = pageTaskList(after.value), cmds = known && checksChanged ? pageCheckList(checks.value) : had;
      if (!waitFor || !cmds) { problem.textContent = !waitFor ? "After takes task numbers, such as 3, 5." : "At most 20 checks, each one line."; problem.hidden = false; return; }
      if (waitFor.join(",") !== t.needs.join(",")) changes.after = waitFor.join(",");
      if (known && checksChanged && cmds.join("\n") !== had.join("\n")) changes.checks = cmds;
    }
    if (Object.keys(changes).length) {
      lastEditSnapshot = { t, title: title.value, prompt: prompt.value, ...vals, ultracode: ultracode.value, goalMode: nextGoal, swarmMode: nextSwarm, agyOrchestrator: nextOrch, after: after.value, checks: checks.value, checksChanged, error: "Could not save edits. Your changes were restored." };
      send("edit", { id: t.n, changes });
    }
    dlgObj.close();
  }, "Save your edits to this task.", "b-pri");
  const syncEditModes = () => {
    syncModeToggles(af.providerOf(), af.place, editGoal, editSwarm, editModes, { onPanel: () => af.sync() });
    editOrch.sync(); ultracodeShown.sync();
  };
  const initVals = restored || t;
  ({ dlgObj, af } = mountAgentDialog("task-editor", `Edit #${t.id}`, `Edit ${t.title}`, [button("Cancel", () => dlgObj.close(), "Close without saving changes.", "b-sec"), save],
    { allowEmpty: true, initial: { provider: initVals.provider, model: initVals.model, effort: initVals.effort, permission: initVals.permission, place: initVals.place, account: initVals.account },
      keep: { provider: t.provider, account: t.account, effort: t.effort, permission: t.permission, place: t.place }, unset: { model: !initVals.model, effort: !initVals.effort, permission: !initVals.permission },
      providerTip: "Choose which AI agent and signed-in account run this task, or No agent to run a terminal program you pick.", modelTip: "Type a custom model ID.", effortTip: "How hard the model thinks before answering. Higher effort gives deeper reasoning at higher usage cost." },
    { onProvider: () => {
        const p = af.providerOf(), s = p === t.provider ? t : providerStart(p);
        af.agentPicked({ ...s, account: af.accountOf() }); editOrch.set(p === "antigravity" ? s.agyOrchestrator : null);
        ultracode.value = s.ultracode || ""; syncEditModes();
      },
      onClose: () => { if (pendingEditorDetail?.id === t.id) pendingEditorDetail = null; liveModelMenus.delete(editOrch); liveModelMenus.delete(ultracodeShown); } }));
  if (ordering && !known) {
    pendingEditorDetail = {
      id: t.id,
      onDetail: (d) => {
        known = d; had = Array.isArray(d?.checks) ? d.checks.filter((c) => typeof c === "string") : [];
        if (!checksChanged) checks.value = had.join("\n");
        checks.disabled = false; checks.placeholder = "One command a line, run in its folder. Empty: no checks";
        pendingEditorDetail = null;
      },
    };
    send("detail", { ids: [t.n] });
  }
  ultracodeShown = { sync: () => { const p = af.providerOf(), asItWas = p === t.provider && af.model.value.trim() === t.model; ultracodeField.hidden = !takesUltracode(p, af.model.value.trim()) && !(asItWas && t.ultracode); } };
  editOrch = agyOrchestratorMenu(() => af.providerOf(), () => af.model.value, initVals.agyOrchestrator);
  liveModelMenus.add(editOrch).add(ultracodeShown);
  af.model.addEventListener("input", () => { editOrch.sync(); ultracodeShown.sync(); });
  editGoal.addEventListener("change", () => { if (editGoal.checked && af.providerOf() === "codex" && codexPanels()) { af.place.value = "panel"; af.place.dispatchEvent(new Event("change")); } });
  af.place.addEventListener("change", () => { if (af.providerOf() === "codex" && af.place.value !== "panel" && editGoal.checked) editGoal.checked = false; });
  syncEditModes();
  dlgObj.dlg.append(el("div", { cls: "form" }, field("Title", title), field("Prompt", prompt), el("div", { cls: "cmp-grid" }, af.fields.slice(0, 3), ultracodeField, af.fields.slice(3)), editOrch.el, editModes, af.modelLine, ordering && field("After", after), ordering && field("Checks", checks)), problem);
  dlgObj.open(); title.focus();
}
