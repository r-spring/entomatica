// Entomatica board page, sign-ins: the Accounts list (who is signed in on each sign-in, its plan,
// the meters of its allowances, its limits, Refresh, Sign in, Log out, Add account, Remove and the
// order), the meters on the provider strip's pills, and the marks and headroom of a Sign-in choice.
//
// Adapted from Robert's own Entomatical board (the reference snapshot in this repository, imported
// from Entomatical's repository r-spring/entomatical, branch development/entomatica, at
// 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee, GNU GPL version 3 by its LICENSE file):
//   media/board/accounts.js (a sign-in's row, its meters, Manage login, the
//                                                  order arrows, the provider tabs, the strip's
//                                                  sign-in with the most room and the headroom line)
//   media/usage.js          (the names of the windows, the reset times and the
//                                                  words for a limit)
//   media/board.js          (the Sign-in choice that falls back to a free
//                                                  sign-in, and the note when every one is limited)
// Changed: written again around the command's lines. A 0.6.0 command sends one `usage` row for each
// sign-in, with what its own program last said, and a `limits` row for each sign-in seen at a limit;
// nothing is read here, and Refresh asks the editor to have the command ask again. Times are the
// command's seconds. Use in IDE, the model chips, the folder notes and the Meters, Colors and Sync
// models buttons are left out; with a 0.16.0 command a window's "runs out" and Daily usage are here,
// as the command works them out (see each below). The meters' levels are fixed: 75 and 85
// percent. A provider's own sign-in is left out of the list only when its program is not on this
// computer and nothing else names it. An older command keeps the list it had (shell.js).
// New here, asked for by Robert on 20 December 2026: a click on a provider's pill opens this list on
// that provider (shell.js), and each sign-in lists the tasks running on it, which the original's
// list never did. A row opens its task's card. The tasks with no agent have a tab of their own.
const USAGE_WARM = 75, USAGE_HOT = 85, USAGE_STALE = 30 * 60_000, LIMIT_KEPT = 7 * 86_400_000;
// Whether the command sends sign-ins and their allowances (0.6.0 and later).
const usageOn = () => Array.isArray(state.usage);
const usageLevel = (pct) => (pct >= USAGE_HOT ? "lv-hot" : pct >= USAGE_WARM ? "lv-warm" : "lv-ok");
// The command's seconds, as milliseconds; 0 for never.
const usageMs = (s) => (typeof s === "number" && Number.isFinite(s) && s > 0 ? s * 1000 : 0);
// A provider's own sign-in here: the command marks it, and its folder may be one an environment
// variable names, so an empty folder alone does not tell.
const isOwnSignIn = (r) => !!r && r.default === true;
const signInName = (r) => (isOwnSignIn(r) ? "This computer’s sign-in" : (Array.isArray(r.accounts) && r.accounts.length ? r.accounts.join(", ") : "Account"));
const signInWho = (r) => (typeof r.email === "string" && r.email ? r.email : signInName(r));
// The name a page sends for a sign-in: none for a provider's own.
const signInAccount = (r) => (isOwnSignIn(r) ? "" : (Array.isArray(r.accounts) && r.accounts[0]) || "");

// A window's names: "5-hour limit" and "Weekly limit", "Fable weekly limit" for one of Claude's
// models, and "Gemini · Weekly limit" for one of Antigravity's groups.
function windowSpan(minutes) {
  const m = Number(minutes);
  if (!Number.isFinite(m) || m <= 0) return "Usage";
  return m === 300 ? "5-hour" : m === 7 * 1440 ? "Weekly" : m === 1440 ? "Daily" : m % 1440 === 0 ? `${m / 1440}-day` : m % 60 === 0 ? `${m / 60}-hour` : `${m}-minute`;
}
const windowOf = (w) => (typeof w.of === "string" ? w.of.trim() : "");
// A Claude window kept for one model, or an Antigravity window kept for one model group,
// does not stop the sign-in's other models.
const scopedWindow = (provider, w) => (provider === "claude" || provider === "antigravity") && !!windowOf(w);
function windowLabel(provider, w) {
  const span = windowSpan(w.minutes), of = windowOf(w);
  return !of ? `${span} limit` : provider === "claude" ? `${of} ${span.toLowerCase()} limit` : `${of} · ${span} limit`;
}
const windowWord = (provider, w) => (windowOf(w) ? `${windowOf(w)} ${windowSpan(w.minutes).toLowerCase()}` : windowSpan(w.minutes));
// When an allowance comes back, in this computer's time: the clock today, the day and time this
// week, the date further off.
function limitTime(at, now = Date.now()) {
  if (new Date(at).toDateString() === new Date(now).toDateString()) return clock(at);
  return formatHostDate(at, null, "toLocaleString", Math.abs(at - now) > 6 * 86_400_000
    ? { weekday: "short", month: "short", day: "numeric", hour: "2-digit", minute: "2-digit" } : { weekday: "short", hour: "2-digit", minute: "2-digit" });
}
const resetText = (at) => `Resets ${formatHostDate(at, null, "toLocaleString", { weekday: "short", month: "short", day: "numeric", hour: "2-digit", minute: "2-digit" })}`;
const agoText = (at) => { const age = shortAge(at); return age === "now" ? "just now" : `${age} ago`; };
// Which windows are shown, on the pills, in Accounts and in a Sign-in choice. The person's picks are
// in the shared look (`meters`), only where they differ from these: a window for the whole sign-in is
// shown, and so are Antigravity's Gemini ones; one kept for other models is not until it is turned on.
// Limits are worked out from every window, shown or not.
const meterKey = (provider, w) => `${provider}|${windowOf(w)}|${Number(w.minutes) || 0}`;
const meterDefault = (provider, w) => !windowOf(w) || (provider === "antigravity" && /gemini/i.test(windowOf(w)));
function meterShown(provider, w) {
  const picked = state.look?.meters?.[meterKey(provider, w)];
  return typeof picked === "boolean" ? picked : meterDefault(provider, w);
}
function setMeter(provider, w, on) {
  const meters = { ...(state.look?.meters || {}) }, key = meterKey(provider, w);
  if (on === meterDefault(provider, w)) delete meters[key]; else meters[key] = on;
  saveLook({ meters: Object.keys(meters).length ? meters : undefined });
}
function windowReading(r, w, now) {
  const used = typeof w.used === "number" && Number.isFinite(w.used) ? Math.max(0, Math.min(100, w.used)) : undefined;
  const resets = usageMs(w.resets), passed = !!resets && resets <= now;
  // With a 0.16.0 command: when it runs out at the present rate, only when the command gives one
  // still ahead, and the rate in points an hour.
  const out = usageMs(w.runs_out), runsOut = !passed && used !== undefined && out > now ? out : 0;
  return { label: windowLabel(r.provider, w), word: windowWord(r.provider, w), scoped: scopedWindow(r.provider, w), of: windowOf(w), shown: meterShown(r.provider, w),
    pct: used === undefined || passed ? undefined : Math.round(used), resets: passed ? 0 : resets, passed,
    runsOut, rate: runsOut && typeof w.rate === "number" && Number.isFinite(w.rate) ? w.rate : 0 };
}
// "runs out ~HH:MM", with the day when it is not today, as `entomatica account list` says it. After
// the original app's F213 (docs/parity/FEATURES.md, burnRateEta and its
// "runs out ~HH:MM"; r-spring/entomatical development/entomatica at 1a7e7f0, GNU GPL v3). Changed:
// the command works it out from the readings it keeps; this only shows it.
const runsOutText = (x, now = Date.now()) => (x.runsOut ? `runs out ~${commandTime(x.runsOut, now)}` : "");
const runsOutTip = (x) => (x.runsOut ? `When ${x.label.toLowerCase()} runs out at the present rate${x.rate ? `, about ${Math.round(x.rate * 10) / 10} points an hour` : ""}: a straight line through its last readings. It changes with use.` : "");
const signInReadings = (r, now) => (Array.isArray(r.windows) ? r.windows.filter((w) => w && typeof w === "object") : []).map((w) => windowReading(r, w, now));

const shownReadings = (r, now) => signInReadings(r, now).filter((x) => x.shown);
// The model groups at 100% that are not shown, for the places where a model is being chosen.
const hiddenLimits = (r, now) => { const shown = new Set(shownReadings(r, now).map((x) => x.of)); return scopedLimits(r, now).filter((g) => !shown.has(g.name)); };

// A sign-in's row: a provider's own, or the one an account names.
function signInRow(provider, name) {
  const rows = usageOn() ? state.usage.filter((r) => r.provider === provider) : [];
  return name ? rows.find((r) => Array.isArray(r.accounts) && r.accounts.includes(name)) : rows.find(isOwnSignIn);
}
// Group-scoped windows that are at 100% with their reset still ahead (for example Antigravity's
// "Claude and GPT models" while "Gemini Models" still has room).
function scopedLimits(r, now = Date.now()) {
  if (!r || !Array.isArray(r.windows)) return [];
  const groups = new Map();
  for (const w of r.windows) {
    if (!w || typeof w !== "object" || !scopedWindow(r.provider, w)) continue;
    const key = windowOf(w);
    if (!groups.has(key)) groups.set(key, []);
    groups.get(key).push(w);
  }
  const out = [];
  for (const [name, list] of groups) {
    const full = list.filter((w) => typeof w.used === "number" && w.used >= 100 && (!usageMs(w.resets) || usageMs(w.resets) > now));
    if (full.length) out.push({ name, until: Math.max(0, ...full.map((w) => usageMs(w.resets))) });
  }
  return out;
}
// Whether a sign-in is at a limit: an account-wide window used up (or, for Antigravity, every
// model group used up) with its reset still ahead (until), or a turn on it that stopped at a
// limit after its last reading that showed room, in the last 7 days (seen).
function signInLimit(r, now = Date.now()) {
  if (!r) return null;
  const all = Array.isArray(r.windows) ? r.windows.filter((w) => w && typeof w === "object") : [];
  const wide = all.filter((w) => !scopedWindow(r.provider, w) && typeof w.used === "number");
  const full = wide.filter((w) => w.used >= 100 && (!usageMs(w.resets) || usageMs(w.resets) > now));
  if (full.length) return { until: Math.max(0, ...full.map((w) => usageMs(w.resets))) };
  if (r.provider === "antigravity" && !wide.length) {
    const groups = new Set(all.filter((w) => scopedWindow(r.provider, w)).map(windowOf));
    const capped = scopedLimits(r, now);
    if (groups.size > 0 && capped.length >= groups.size) return { until: Math.max(0, ...capped.map((g) => g.until)) };
  }
  const room = usageMs(r.at) && (wide.length ? wide.every((w) => w.used < 100) : all.some((w) => typeof w.used === "number" && w.used < 100)) ? usageMs(r.at) : 0;
  const stop = (state.limits || []).filter((l) => l.provider === r.provider && l.dir === r.dir && usageMs(l.at) > Math.max(room, now - LIMIT_KEPT))
    .sort((a, b) => b.at - a.at)[0];
  return stop ? { seen: usageMs(stop.at), text: typeof stop.text === "string" ? stop.text.trim() : "" } : null;
}
const limitWords = (lim, now = Date.now()) => (lim.seen ? `seen at a limit ${agoText(lim.seen)}` : lim.until ? `at a limit until ${limitTime(lim.until, now)}` : "at a limit");
// Signed in, or its program said how much is used.
const signInAble = (r) => !r.missing && (r.signed_in === true || (r.signed_in !== false && Array.isArray(r.windows) && r.windows.length > 0));

// ---- The strip ---------------------------------------------------------------------------------
// One provider's pill: the meters of its sign-in with the most room (one not at a limit first, then
// the least used across the account, then the least used by one model, then the first listed).
function stripEntry(provider, now = Date.now()) {
  if (!usageOn()) return null;
  const name = PROVIDER_NAMES[provider], able = state.usage.filter((r) => r.provider === provider && signInAble(r));
  if (!able.length) return { count: 0, bars: [], capped: false, tip: `No ${name} sign-in is known to be signed in.` };
  const scored = able.map((r, idx) => {
    const read = signInReadings(r, now), most = (list) => (list.length ? Math.max(...list) : -1);
    return { r, idx, lim: signInLimit(r, now), read, wide: most(read.filter((x) => !x.scoped && x.pct !== undefined).map((x) => x.pct)),
      scoped: most(read.filter((x) => x.scoped && x.shown && x.pct !== undefined).map((x) => x.pct)) };
  }).sort((a, b) => (!!a.lim - !!b.lim) || (a.wide < 0 ? 101 : a.wide) - (b.wide < 0 ? 101 : b.wide) || a.scoped - b.scoped || a.idx - b.idx);
  const best = scored[0], capped = scored.every((s) => s.lim), shown = best.read.filter((x) => x.shown), known = shown.filter((x) => x.pct !== undefined);
  // At most four bars: the fullest, in the order the program gave them.
  const keep = new Set([...known].sort((a, b) => b.pct - a.pct).slice(0, 4));
  const bars = known.filter((x) => keep.has(x)).map((x) => ({ word: x.word, label: x.label, pct: x.pct }));
  const who = signInWho(best.r), head = able.length > 1 ? `${able.length} ${name} sign-ins; most room on ${who}.` : `${name} on ${who}.`;
  const detail = shown.map((x) => `${x.word} ${x.pct !== undefined ? `${x.pct}%` : "not read"}${x.resets ? `, resets ${limitTime(x.resets, now)}` : ""}${x.runsOut ? `, ${runsOutText(x, now)}` : ""}`).join(" · ");
  const first = scored.map((s) => s.lim?.until).filter(Boolean).sort((a, b) => a - b)[0];
  const tip = [head, capped ? `Every one is at a limit${first ? `; the first comes back ${limitTime(first, now)}` : ""}.` : best.lim ? `It is ${limitWords(best.lim, now)}.` : "",
    detail ? `${detail}.` : best.read.length ? "Its usage meters are turned off." : "Nothing read yet."].filter(Boolean).join(" ");
  return { count: able.length, bars, capped, tip, bestAccount: isOwnSignIn(best.r) ? "" : (best.r.accounts?.[0] || "") };
}
function bestFreeAccount(provider, now = Date.now()) {
  if (!provider || provider === "antigravity") return "";
  const entry = stripEntry(provider, now);
  return entry && !entry.capped && typeof entry.bestAccount === "string" ? entry.bestAccount : "";
}
function stripMeters(entry) {
  if (!entry || !entry.count) return null;
  if (entry.capped) return el("span", { className: "up-cap", textContent: "capped" });
  if (!entry.bars.length) return null;
  return el("span", { className: "up-bars", data: { count: String(entry.bars.length) } }, ...entry.bars.map((b) => {
    const fill = el("i", { data: b.pct === 0 ? { zero: "" } : undefined });
    fill.style.width = `${b.pct}%`;
    return el("span", { className: `up-bar ${usageLevel(b.pct)}`, data: { window: b.word } }, fill);
  }));
}

// ---- A Sign-in choice --------------------------------------------------------------------------
// Its own sign-in first, then the provider's accounts, each with its address when that is not its
// name, and a mark when it is at a limit or nobody is signed in. Nothing is disabled: the person
// may still choose it. The values stay the bare names.
function signInMark(r, now) {
  if (!r) return "";
  const lim = signInLimit(r, now);
  return lim ? ` · ${limitWords(lim, now)}` : r.signed_in === false ? " · nobody signed in" : "";
}
// Each with its headroom, as the original app's form showed "account with its headroom"
// (media/board/accounts.js: its headroom line, "(N% left)"; r-spring/entomatical
// development/entomatica at 1a7e7f0, GNU GPL v3): what is left of its tightest window, from the
// usage its program last gave. Those at a limit come last. Changed: in the choice itself.
function signInLeft(r, now) {
  const read = r ? shownReadings(r, now).filter((x) => x.pct !== undefined) : [];
  if (!read.length) return "";
  const top = read.reduce((a, b) => (b.pct > a.pct ? b : a));
  return ` · ${Math.max(0, 100 - top.pct)}% left`;
}
function signInChoices(provider, now = Date.now()) {
  const free = [], limited = [];
  const add = (name, label, r) => {
    const mark = signInMark(r, now);
    (signInLimit(r, now) ? limited : free).push([name, `${label}${mark || signInLeft(r, now)}`]);
  };
  const own = signInRow(provider, "");
  add("", `This computer’s sign-in${own?.email ? ` · ${own.email}` : ""}`, own);
  for (const a of (state.accounts || []).filter((x) => x.provider === provider)) {
    const r = signInRow(provider, a.name);
    add(a.name, `${a.name}${r?.email && r.email !== a.name ? ` · ${r.email}` : ""}`, r);
  }
  return [...free, ...limited];
}
const choiceLabel = (name) => name || "This computer’s sign-in";
// How many sign-ins a provider has here: one for each the command read (a name that is the
// provider's own folder is the same sign-in), or its own and the names kept before readings came.
// Switch sign-in… on a card is offered from two (card.js).
function signInCount(provider) {
  if (usageOn()) return state.usage.filter((r) => r.provider === provider && !r.missing && (isOwnSignIn(r) || (Array.isArray(r.accounts) && r.accounts.length))).length;
  return 1 + new Set((state.accounts || []).filter((a) => a.provider === provider).map((a) => a.name)).size;
}
// The first sign-in of a provider, in the order of the choice, that is neither at a limit nor
// signed out. Undefined when there is none.
function freeSignIn(provider, now = Date.now()) {
  const names = ["", ...(state.accounts || []).filter((a) => a.provider === provider).map((a) => a.name)];
  return names.find((name) => { const r = signInRow(provider, name); return !r || (!signInLimit(r, now) && r.signed_in !== false && !r.missing); });
}
// The line under the choice: how much of the fullest allowance is used, and when it comes back.
function signInHeadroom(provider, name, now = Date.now()) {
  const r = signInRow(provider, name), read = r ? shownReadings(r, now).filter((x) => x.pct !== undefined) : [];
  const full = hiddenLimits(r, now).map((g) => `${g.name} at 100%`);
  if (!read.length) return { text: full.join(" · ") || "Usage unknown", high: full.length > 0 };
  const top = read.reduce((a, b) => (b.pct > a.pct ? b : a));
  return { text: [`Headroom: ${top.word} ${top.pct}% (${100 - top.pct}% left)`, top.resets ? resetText(top.resets) : "", runsOutText(top, now), ...full].filter(Boolean).join(" · "), high: top.pct >= 80 };
}
// The note when the chosen sign-in is at a limit: the first free one of the same provider, or,
// when every one is at a limit, when the first comes back.
function signInNote(provider, name, now = Date.now()) {
  const lim = signInLimit(signInRow(provider, name), now);
  if (!lim) return "";
  const free = freeSignIn(provider, now), said = `${choiceLabel(name)} is ${limitWords(lim, now)}.`;
  if (free !== undefined) return `${said} ${choiceLabel(free)} is free.`;
  const names = ["", ...(state.accounts || []).filter((a) => a.provider === provider).map((a) => a.name)];
  const first = names.map((n) => signInLimit(signInRow(provider, n), now)?.until).filter(Boolean).sort((a, b) => a - b)[0];
  return `Every ${PROVIDER_NAMES[provider]} sign-in is at a limit.${first ? ` The first comes back ${limitTime(first, now)}.` : ""}`;
}
// A remembered pick that is at a limit gives way to the first free sign-in, and says so.
function signInPick(provider, name, now = Date.now()) {
  const lim = signInLimit(signInRow(provider, name), now), free = lim ? freeSignIn(provider, now) : undefined;
  if (free === undefined || free === name) return { name, note: "" };
  return { name: free, note: `${choiceLabel(name)} is ${limitWords(lim, now)}, so this uses ${choiceLabel(free)}.` };
}
// Paints the headroom line and the limit note of a Sign-in choice.
function paintSignInHints(provider, name, headroom, note, swapped = "") {
  const on = usageOn() && !!provider;
  headroom.hidden = !on;
  if (!on) { note.hidden = true; return; }
  const now = Date.now(), room = signInHeadroom(provider, name, now), said = swapped || signInNote(provider, name, now);
  setText(headroom, room.text); headroom.classList.toggle("warn", room.high);
  setText(note, said); note.hidden = !said;
}
const signInHintEls = () => [el("p", { className: "cmp-headroom", hidden: true, attr: { "aria-live": "polite" } }), el("p", { className: "cmp-limit-note warn", hidden: true, role: "status" })];

// ---- The Accounts list -------------------------------------------------------------------------
const signInOpen = new Set();
const signInRefresh = iconButton("Refresh", "refresh", () => send("accountSync"));
signInRefresh.title = "Ask each sign-in’s own program who is signed in and how much is used. No prompt is sent and no model is called.";
signInRefresh.dataset.focusKey = "ac-refresh";
let signInAge = el("span", { className: "age", hidden: true });
const signInTabs = el("div", { className: "ac-tabs", ariaLabel: "Show one provider’s sign-ins", attr: { role: "tablist" }, hidden: true });
const signInList = el("div", { className: "ac-list" });
const signInAdd = el("select", {
  ariaLabel: "Add account", title: "Add a sign-in. Its own program’s sign-in opens in a terminal.", data: { focusKey: "ac-add" },
  onchange() {
    const provider = signInAdd.value;
    signInAdd.value = "";
    if (PROVIDER_NAMES[provider]) send("accountAdd", { provider });
  },
}, el("option", { value: "", textContent: "Add account" }), ...AGENT_PROVIDERS.map(([value, textContent]) =>
  el("option", { value, textContent, title: value === "antigravity" ? "Antigravity keeps one Google sign-in for this computer, so this signs it in." : "" })));
// ---- Daily usage (0.16.0) ----------------------------------------------------------------------
// After the original app's F173, Daily usage in its Accounts popover (docs/
// parity/FEATURES.md: "Daily usage", "No daily usage readings recorded yet.", "concurrent",
// "crossed midnight", "{} unknown"; r-spring/entomatical development/entomatica at 1a7e7f0, GNU GPL
// v3). Changed: the days, their sign-ins and tasks and the note are the command's (`usage daily
// --json`, read only when the section is opened and on its Refresh; it reads this computer's own
// files and asks no provider); a sign-in opens to its tasks; a reset crossed is named by its window.
let dailyAsked = false, dailyBusy = false, dailyKey = "";
const dailySignIns = new Set();
const dailyRefresh = button("Refresh", () => askDaily(), "Read the days again from what this computer kept. No provider is asked.", "b-sec", "refresh");
dailyRefresh.dataset.focusKey = "ac-daily-refresh";
const dailyBody = el("div", { className: "ac-daily-b" });
const dailyBox = el("details", { className: "ac-daily", hidden: true },
  el("summary", { textContent: "Daily usage", title: "What each sign-in’s windows moved while tasks ran, day by day, for the last 14 days", data: { focusKey: "ac-daily" } }),
  el("div", { className: "ac-daily-h" }, dailyRefresh), dailyBody);
dailyBox.ontoggle = () => { if (dailyBox.open && !dailyAsked) askDaily(); };
function askDaily() { dailyAsked = true; dailyBusy = true; send("usageDaily"); paintDaily(); }
const dailyMoved = (ws) => {
  const moved = (Array.isArray(ws) ? ws : []).filter((w) => w && typeof w.window === "string" && typeof w.points === "number" && Number.isFinite(w.points));
  return moved.length ? moved.map((w) => `${pointsWord(w.points)} ${w.window}`).join(" · ") : "unknown";
};
function dailyMarks(x) {
  const runs = Number.isInteger(x.runs) ? x.runs : 0, marks = [runs === 1 ? "1 run" : `${runs} runs`];
  if (Number.isInteger(x.unknown) && x.unknown > 0) marks.push(`${x.unknown} unknown`);
  if (x.concurrent === true) marks.push("concurrent");
  if (x.crossed_midnight === true) marks.push("crossed midnight");
  for (const w of Array.isArray(x.windows) ? x.windows : []) if (w && Number.isInteger(w.reset) && w.reset > 0 && typeof w.window === "string") marks.push(`${w.reset} crossed a ${w.window} reset`);
  return marks.join(", ");
}
function dailyTask(k) {
  const name = `#${k.id} ${typeof k.title === "string" ? k.title : ""}${k.deleted === true ? " (deleted)" : ""}`;
  return el("div", { className: "ac-dtask" }, el("span", { className: "ac-dtask-n", textContent: name, title: k.deleted === true ? "This task was deleted from the board" : name }),
    el("span", { className: "ac-dtask-m", textContent: dailyMoved(k.windows) }), el("span", { className: "ac-dtask-r", textContent: dailyMarks(k) }));
}
function dailySignIn(day, s) {
  const id = `${day}|${s.provider}|${s.dir}`, tasks = (Array.isArray(s.tasks) ? s.tasks : []).filter((k) => k && Number.isInteger(k.id));
  const called = typeof s.called === "string" && s.called ? s.called : PROVIDER_NAMES[s.provider] || String(s.provider || "");
  return withToggle(el("details", { className: "ac-dsi", data: { provider: s.provider } },
    el("summary", { data: { focusKey: `ac-daily:${id}` }, title: tasks.length ? "Open for its tasks" : "" },
      el("span", { className: "ac-dsi-n", textContent: called }), el("span", { className: "ac-dsi-m", textContent: dailyMoved(s.windows) }), el("span", { className: "ac-dsi-r", textContent: dailyMarks(s) })),
    ...tasks.map(dailyTask)), dailySignIns, id);
}
function dailyParts() {
  if (state.dailyError) return [el("p", { className: "ac-x warn", textContent: state.dailyError })];
  const d = state.daily;
  if (!d) return dailyBusy ? [el("p", { className: "ac-x", textContent: "Reading the days…" })] : [];
  const days = (Array.isArray(d.days) ? d.days : []).filter((x) => x && typeof x.day === "string" && Array.isArray(x.sign_ins) && x.sign_ins.length);
  if (!days.length) return [el("p", { className: "ac-x", textContent: "No daily usage recorded yet." })];
  return [...days.map((x) => el("div", { className: "ac-day" }, el("div", { className: "ac-day-h", textContent: x.day }), ...x.sign_ins.filter((s) => s && typeof s === "object").map((s) => dailySignIn(x.day, s)))),
    typeof d.note === "string" && d.note.trim() ? el("p", { className: "ac-x ac-daily-note", textContent: d.note.trim() }) : null];
}
function paintDaily() {
  dailyBox.hidden = !scheduling();
  if (dailyBox.hidden) return;
  dailyRefresh.disabled = dailyBusy;
  const key = stateHash([state.daily, state.dailyError, dailyBusy, [...dailySignIns]]);
  if (key === dailyKey) return;
  dailyKey = key;
  dailyBody.replaceChildren(...dailyParts().filter(Boolean));
}
// What the editor read for Daily usage (board.js, the `daily` line).
function takeDaily(m) {
  dailyBusy = false;
  state = { ...state, daily: m.daily && typeof m.daily === "object" ? m.daily : null, dailyError: typeof m.error === "string" ? m.error : "" };
}

// ---- Usage meters: which windows are shown ------------------------------------------------------
// One switch for each window any sign-in of a provider has, under the Meters button, the Settings
// gear's menu and a pill's menu. A switch works at once, on every board.
let metersOpen = false;
const metersBox = el("div", { className: "ac-meters", hidden: true, ariaLabel: "Usage meters to show", attr: { role: "group" } });
const metersButton = button("Meters", () => { metersOpen = !metersOpen; paintSignIns(); }, "Choose which usage meters are shown, for each provider.", "b-ghost");
metersButton.dataset.focusKey = "ac-meters";
function openMeters(provider = "") { metersOpen = true; setUi({ accounts: true, accountsProvider: provider, filtersOpen: false }); }
function paintMeters(rows, filter) {
  metersButton.setAttribute("aria-expanded", String(metersOpen));
  metersBox.hidden = !metersOpen;
  if (!metersOpen) return;
  const groups = AGENT_PROVIDERS.filter(([key]) => (!filter || filter === key) && rows.some((r) => r.provider === key)).map(([key, name]) => {
    const windows = new Map();
    for (const r of rows) if (r.provider === key && Array.isArray(r.windows)) for (const w of r.windows) if (w && typeof w === "object") windows.set(meterKey(key, w), w);
    return el("div", { className: "ac-mg", data: { provider: key } }, el("b", { textContent: name }),
      ...(windows.size ? [...windows].map(([id, w]) => {
        const box = el("input", { type: "checkbox", checked: meterShown(key, w), data: { focusKey: `meter:${id}` }, onchange: () => setMeter(key, w, box.checked) });
        return el("label", { className: "toggle", title: `Show or hide ${name}’s ${windowLabel(key, w)}.` }, box, windowWord(key, w));
      }) : [el("span", { className: "ac-x", textContent: "No usage read yet" })]));
  });
  metersBox.replaceChildren(...(groups.length ? groups : [el("span", { className: "ac-x", textContent: "No usage read yet" })]));
}

const signInsBox = el("section", { className: "accounts" },
  el("header", {}, el("h3", { textContent: "Accounts" }), signInAge, metersButton, signInRefresh, iconButton("Close", "x", () => toggleAccounts(false))),
  signInTabs, metersBox, signInList, dailyBox,
  el("footer", {}, signInAdd,
    el("p", { className: "ac-x", textContent: "Entomatica asks each program who is signed in and how much is used. It keeps the address, the plan and the percentages, never a password or token." })));

// A provider's own sign-in is left out when its program is not on this computer, it was never
// asked, and no account and no task names that provider.
function shownSignIns() {
  const tasks = state.tasks || [];
  return (state.usage || []).filter((r) => !isOwnSignIn(r) || !r.missing || usageMs(r.asked) || (Array.isArray(r.accounts) && r.accounts.length)
    || (state.accounts || []).some((a) => a.provider === r.provider) || tasks.some((t) => t.provider === r.provider));
}
function signInMeter(x) {
  const said = x.pct !== undefined ? `${x.pct}% used` : x.passed ? "has come back since it was read" : "not read";
  const title = [`${x.label}: ${said}`, x.resets ? resetText(x.resets) : "", runsOutText(x)].filter(Boolean).join(" · ");
  const name = el("span", { textContent: x.label });
  if (x.pct === undefined) return el("div", { className: "ac-m", title }, name, el("span", { className: "ac-x", textContent: x.passed ? "Has come back since it was read" : "Not read" }));
  const fill = el("i", { data: x.pct === 0 ? { zero: "" } : undefined });
  fill.style.width = `${x.pct}%`;
  return el("div", { className: `ac-m ${usageLevel(x.pct)}`, title }, name,
    el("span", { className: "meter", attr: { role: "meter", "aria-valuemin": "0", "aria-valuemax": "100", "aria-valuenow": String(x.pct), "aria-label": `${x.label}: ${x.pct}% used` } }, fill),
    el("b", { textContent: `${x.pct}%` }), x.resets ? el("span", { className: "ac-eta", textContent: resetText(x.resets) }) : null,
    x.runsOut ? el("span", { className: "ac-eta ac-out", textContent: runsOutText(x), title: runsOutTip(x) }) : null);
}
function signInOrder(r, account, id) {
  const peers = state.usage.filter((o) => o.provider === r.provider), place = peers.indexOf(r);
  if (peers.length < 2 || (!isOwnSignIn(r) && !account)) return null;
  const arrow = (by, iconName, label, tip) => {
    const b = iconButton(label, iconName, () => send("accountMove", { provider: r.provider, ...(account ? { account } : {}), by }));
    b.title = tip;
    b.disabled = place + by < 0 || place + by >= peers.length;
    b.dataset.focusKey = `${id}:${by}`;
    return b;
  };
  return el("span", { className: "account-order" },
    arrow(-1, "up", "Move up the list", "Move this account higher in priority so it is chosen earlier when switching at a usage limit."),
    arrow(1, "down", "Move down the list", "Move this account lower in priority so other accounts are tried before it."));
}
// ---- What is running on a sign-in ---------------------------------------------------------------
// The tasks whose session is running now, as the strip counts them. One whose turn has ended still
// holds its slot, so it is listed, and its row says where it stands.
const runningNow = () => (state.tasks || []).filter((t) => renderLiveSet.has(t.id));
// One kept in Running by work its turn left running (0.18.0) says what it waits on.
const runWord = (t) => (t.ticket ? "Waiting for its panel to open" : t.attention === "asked" ? "Waiting for your answer" : t.attention === "idle" ? "Turn ended"
  : heldForWork(t) ? waitsWords(t) : t.state === "starting" ? "Starting" : t.provider ? "Working" : "Running");
// What a row shows, so that the list is drawn again only when one of these changes.
const runSig = (t) => [t.id, t.title, t.provider, t.account, columnOf(t), runWord(t), agentModel(t)];
// Its lane's mark, its number and title, then its model and where it stands. A click opens its card.
function runningRow(t, where = "") {
  return el("button", { type: "button", className: "ac-task", title: `Open #${t.id} ${t.title}`, data: { focusKey: `ac-task:${t.id}` }, onclick: () => eaPeek(t) },
    statusIcon(columnOf(t)), el("span", { className: "ac-task-t" }, el("b", { textContent: `#${t.id}` }), ` ${t.title}`),
    el("span", { className: "ac-task-s", textContent: [agentModel(t), where, runWord(t)].filter(Boolean).join(" · ") }));
}
const runningList = (tasks, where) => el("div", { className: "ac-run", ariaLabel: "Running", attr: { role: "group" } },
  el("span", { className: "ac-run-h", textContent: tasks.length === 1 ? "Running: 1 task" : `Running: ${tasks.length} tasks` }),
  ...tasks.map((t) => runningRow(t, where ? where(t) : "")));
// Running tasks that sit under no sign-in in the list: those with no agent, which use none, and any
// whose sign-in the command no longer lists.
function looseRunning(key, tasks) {
  const name = PROVIDER_NAMES[key], label = name || "Terminal";
  return el("div", { className: "account", data: { provider: key } },
    el("div", { className: "ac-h" }, el("span", { className: "pb", title: label, textContent: label[0] }),
      el("div", { className: "ac-n" }, el("b", { textContent: name ? "A sign-in that is not in this list" : "No agent" }),
        el("span", {}, name ? el("span", { className: "provider-name", textContent: name }) : "A program you picked, in a terminal. It uses no sign-in."))),
    runningList(tasks, name ? (t) => (t.account ? `on ${t.account}` : "on its own sign-in") : null));
}
// The first line under a provider's tab: how many tasks are running on it, or that none is.
function runningSummary(key, live) {
  const n = live.filter((t) => providerKey(t) === key).length, name = PROVIDER_NAMES[key], count = n === 1 ? "1 task is" : `${n} tasks are`;
  return el("p", { className: "ac-sum", textContent: name ? (n ? `${count} running on ${name}.` : `Nothing is running on ${name}.`) : n ? `${count} running with no agent.` : "Nothing is running with no agent." });
}

function signInEl(r, now, mine = []) {
  const provider = r.provider, name = PROVIDER_NAMES[provider], own = isOwnSignIn(r), account = signInAccount(r), id = `${provider}:${r.dir}`;
  const lim = signInLimit(r, now), read = shownReadings(r, now), at = usageMs(r.at), who = signInWho(r);
  const act = (label, type, title) => {
    const b = button(label, () => send(type, { provider, ...(account ? { account } : {}) }), title, "b-sec");
    b.dataset.focusKey = `${id}:${type}`;
    return b;
  };
  const reachable = own || !!account, signedIn = r.signed_in === true;
  const actions = [
    !r.missing && signedIn && (provider === "claude" || provider === "codex") ? accountSettingsButton({ provider }) : null,
    !r.missing && reachable ? act(signedIn ? "Sign in again" : "Sign in", "accountLogin", `Opens ${name}’s own sign-in in a terminal you can see.`) : null,
    !r.missing && reachable && signedIn ? act("Log out", "accountLogout", `${name}’s own sign-out, in a terminal. You are asked first.`) : null,
    !own && account ? act("Remove", "accountRemove", "Forget this sign-in. You are asked first, and told what happens to its folder.") : null,
  ].filter(Boolean);
  const manage = actions.length ? withToggle(el("details", { className: "account-login" },
    el("summary", { textContent: "Manage login", title: "Sign in, log out, open web settings, or remove this account.", data: { focusKey: `${id}:manage` } }), el("div", { className: "row" }, ...actions)), signInOpen, id) : null;
  const state1 = r.missing ? "Its program is not on this computer." : !usageMs(r.asked) ? "Not asked yet. Choose Refresh to ask its program."
    : r.signed_in === false ? "Nobody is signed in." : "";
  const sub = [typeof r.email === "string" && r.email ? signInName(r) : "", typeof r.plan === "string" ? r.plan : ""].filter(Boolean);
  const order = signInOrder(r, account, id);
  const readText = at ? `Read ${agoText(at)}${now - at > USAGE_STALE ? " · stale reading" : ""}` : "";
  const limText = !lim ? "" : lim.seen ? `Seen at a limit ${agoText(lim.seen)}${lim.text ? `: ${lim.text}` : "."}` : lim.until ? `At its limit until ${limitTime(lim.until, now)}.` : "At its limit.";
  const partialNote = !lim ? scopedLimits(r, now).filter((g) => read.some((x) => x.of === g.name)).map((g) => `${g.name} at 100%${g.until ? ` until ${limitTime(g.until, now)}` : ""}; other models still have room.`).join(" ") : "";
  return el("div", { className: "account", data: { provider } },
    el("div", { className: "ac-h" },
      el("span", { className: "pb", title: name, textContent: name[0] }),
      el("div", { className: "ac-n" }, el("b", { textContent: who, title: who }),
        el("span", {}, el("span", { className: "provider-name", textContent: name }), ...sub.map((s) => ` · ${s}`))),
      order ? el("span", { className: "ac-a" }, order) : null),
    state1 ? el("p", { className: "ac-x", textContent: state1 }) : null,
    ...read.map(signInMeter),
    limText ? el("p", { className: "ac-x warn", textContent: limText }) : null,
    partialNote ? el("p", { className: "ac-x", textContent: partialNote }) : null,
    typeof r.error === "string" && r.error ? el("p", { className: "ac-x warn", textContent: r.error }) : null,
    mine.length ? runningList(mine) : null,
    readText || manage ? el("div", { className: "account-status" }, el("span", { textContent: readText, title: at ? stamp(at) : "" }), manage) : null);
}
// The tasks with no agent have a tab while one is running, or while their pill has the list open.
function paintSignInTabs(rows, live) {
  const filter = boardUi.accountsProvider || "", present = new Set(rows.map((r) => r.provider));
  const terminal = filter === "none" || live.some((t) => providerKey(t) === "none");
  const show = present.size > 1 || !!filter || terminal;
  signInTabs.hidden = !show;
  if (!show) { signInTabs.replaceChildren(); return; }
  signInTabs.replaceChildren(...[["", "All"], ...AGENT_PROVIDERS.filter(([k]) => present.has(k) || filter === k), ...(terminal ? [["none", "Terminal"]] : [])].map(([key, label]) => el("button", {
    type: "button", className: filter === key ? "ac-tab on" : "ac-tab", textContent: label,
    title: key ? `Show only ${label} accounts and running tasks.` : "Show accounts and running tasks for every provider.",
    data: { ...(key ? { provider: key } : {}), focusKey: `ac-tab:${key || "all"}` }, attr: { role: "tab", "aria-selected": String(filter === key) },
    onclick: () => setUi({ accountsProvider: key }),
  })));
}
let signInsKey = "";
function paintSignIns() {
  if (!usageOn()) return;
  const now = Date.now(), busy = state.usageBusy === true;
  signInRefresh.disabled = busy;
  signInRefresh.ariaLabel = busy ? "Asking each program" : "Refresh";
  signInRefresh.querySelector(".ic")?.classList.toggle("spin", busy);
  const newest = Math.max(0, ...state.usage.map((r) => usageMs(r.at)));
  if (String(newest || "") !== (signInAge.dataset.age || "")) {
    const age = newest ? ageSpan(newest, "full") : el("span", { className: "age", hidden: true });
    signInAge.replaceWith(age); signInAge = age;
  }
  paintDaily();
  if (!boardUi.accounts) return;
  const filter = boardUi.accountsProvider || "", rows = shownSignIns(), live = runningNow();
  const key = stateHash([state.usage, state.limits, state.accounts, busy, filter, [...signInOpen], Math.floor(now / 60_000), rows.length, live.map(runSig), modelsRev, metersOpen, state.look?.meters]);
  if (key === signInsKey) return;
  signInsKey = key;
  const focusKey = signInsBox.contains(document.activeElement) ? document.activeElement.dataset.focusKey : undefined;
  paintSignInTabs(rows, live);
  paintMeters(rows, filter);
  const visible = filter ? rows.filter((r) => r.provider === filter) : rows, placed = new Set();
  // Each sign-in with the tasks running on it: a task that names no account runs on its provider's own.
  const parts = visible.map((r) => {
    const mine = live.filter((t) => t.provider === r.provider && signInRow(r.provider, t.account) === r);
    for (const t of mine) placed.add(t.id);
    return signInEl(r, now, mine);
  });
  for (const k of [...AGENT_PROVIDERS.map(([p]) => p), "none"]) {
    const loose = filter && filter !== k ? [] : live.filter((t) => providerKey(t) === k && !placed.has(t.id));
    if (loose.length) parts.push(looseRunning(k, loose));
  }
  if (!parts.length) parts.push(el("p", { className: "ac-empty muted", textContent: filter === "none" ? "A task with no agent uses no sign-in."
    : filter ? `No ${PROVIDER_NAMES[filter]} sign-ins yet. Use Add account below.` : "No sign-ins yet. Use Add account below." }));
  signInList.replaceChildren(...(filter ? [runningSummary(filter, live)] : []), ...parts);
  if (focusKey !== undefined) [...signInsBox.querySelectorAll("[data-focus-key]")].find((e) => e.dataset.focusKey === focusKey)?.focus({ preventScroll: true });
}
// Limits come back and readings grow old by the minute, so the board is drawn again once a minute.
setInterval(() => { if (usageOn() && !document.hidden && typeof queueRender === "function") queueRender(); }, 60_000);
