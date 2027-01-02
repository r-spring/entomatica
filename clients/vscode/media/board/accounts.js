// Entomatica board page, sign-ins: Accounts popover, usage meters, limits, headroom & Daily usage.
const USAGE_STALE = 1_800_000, LIMIT_KEPT = 604_800_000;
const usageOn = () => Array.isArray(state.usage), usageLevel = (p) => (p >= (partValue("acct.hot") || 85) ? "lv-hot" : p >= (partValue("acct.warm") || 75) ? "lv-warm" : "lv-ok");
const usageMs = (s) => (typeof s === "number" && Number.isFinite(s) && s > 0 ? s * 1000 : 0);
const isOwnSignIn = (r) => !!r && r.default === true;
const signInNames = (r) => Array.isArray(r.accounts) ? r.accounts.filter((n) => typeof n === "string" && n) : [];
const signInName = (r) => signInNames(r).join(", ") || (isOwnSignIn(r) ? "This computer’s sign-in" : "Account");
const accountEmail = (s) => typeof s === "string" && /^[^\s@]+@[^\s@]+$/.test(s);
function signInIdentity(r, now, selected = "") {
  if (r.missing) return { text: `${PROVIDER_NAMES[r.provider]} is not installed on this computer.` };
  if (r.signed_in === false && !r.error) return { text: "Signed out" };
  const email = accountEmail(r.email) ? r.email : "", asked = usageMs(r.asked);
  // A failed refresh can leave the last login in the cache. Grok and
  // Antigravity may supply an address from local files instead of a live check.
  if (r.error || r.signed_in !== true || !asked || asked > now || now - asked > USAGE_STALE)
    return { text: email ? `Identity unknown · Last reported ${email}` : "Identity unknown · Refresh to check", email, uncertain: true };
  if (!email) return { text: "Signed in · Email unknown", uncertain: true };
  if (r.provider !== "claude" && r.provider !== "codex") return { text: `Unconfirmed email · ${email}`, email, uncertain: true };
  const expected = accountEmail(selected) ? [selected] : signInNames(r).filter(accountEmail);
  if (expected.length && !expected.some((n) => n.toLowerCase() === email.toLowerCase()))
    return { text: `Signed in as ${email}. To use ${expected[0]}, choose Sign in again in Accounts.`, email, mismatch: true };
  return { text: expected.length === 1 ? "Signed in · Email matches account name" : `Signed in as ${email}`, email };
}
const signInAccount = (r) => (isOwnSignIn(r) ? "" : (Array.isArray(r.accounts) && r.accounts[0]) || "");
const windowSpan = (minutes) => { const m = Number(minutes); return !Number.isFinite(m) || m <= 0 ? "Usage" : m === 300 ? "5-hour" : m === 10080 ? "Weekly" : m === 1440 ? "Daily" : m % 1440 === 0 ? `${m / 1440}-day` : m % 60 === 0 ? `${m / 60}-hour` : `${m}-minute`; };
const windowOf = (w) => (typeof w.of === "string" ? w.of.trim() : ""), scopedWindow = (p, w) => (p === "claude" || p === "antigravity") && !!windowOf(w);
const windowLabel = (p, w) => { const s = windowSpan(w.minutes), of = windowOf(w); return !of ? `${s} limit` : p === "claude" ? `${of} ${s.toLowerCase()} limit` : `${of} · ${s} limit`; };
const windowWord = (p, w) => (windowOf(w) ? `${windowOf(w)} ${windowSpan(w.minutes).toLowerCase()}` : windowSpan(w.minutes));
const LIMIT_LONG_OPTS = { weekday: "short", month: "short", day: "numeric", hour: "2-digit", minute: "2-digit" };
const LIMIT_SHORT_OPTS = { weekday: "short", hour: "2-digit", minute: "2-digit" };
const limitTime = (at, now = Date.now()) => (new Date(at).toDateString() === new Date(now).toDateString() ? clock(at) : formatHostDate(at, null, "toLocaleString", Math.abs(at - now) > 6 * 86_400_000 ? LIMIT_LONG_OPTS : LIMIT_SHORT_OPTS));
const resetText = (at) => `Resets ${formatHostDate(at, null, "toLocaleString", LIMIT_LONG_OPTS)}`;
const agoText = (at) => { const a = shortAge(at); return a === "now" ? "just now" : `${a} ago`; };
const meterKey = (p, w) => `${p}|${windowOf(w)}|${Number(w.minutes) || 0}`;
const meterDefault = (p, w) => !windowOf(w) || (p === "antigravity" && /gemini/i.test(windowOf(w)));
const meterShown = (p, w) => { const picked = state.look?.meters?.[meterKey(p, w)]; return typeof picked === "boolean" ? picked : meterDefault(p, w); };
function setMeter(p, w, on) { const m = { ...(state.look?.meters || {}) }, k = meterKey(p, w); if (on === meterDefault(p, w)) delete m[k]; else m[k] = on; saveLook({ meters: Object.keys(m).length ? m : undefined }); }
const acPush = (m, k, v) => (m.get(k) || m.set(k, []).get(k)).push(v);
const acNote = (text, cls = "ac-x") => (text ? el("p", { cls, text }) : null);

function windowReading(r, w, now) {
  const used = typeof w.used === "number" && Number.isFinite(w.used) ? Math.max(0, Math.min(100, w.used)) : undefined;
  const resets = usageMs(w.resets), passed = !!resets && resets <= now, out = usageMs(w.runs_out), runsOut = !passed && used !== undefined && out > now ? out : 0;
  return { label: windowLabel(r.provider, w), word: windowWord(r.provider, w), scoped: scopedWindow(r.provider, w), of: windowOf(w), shown: meterShown(r.provider, w), pct: used === undefined || passed ? undefined : Math.round(used), resets: passed ? 0 : resets, passed, runsOut, rate: runsOut && typeof w.rate === "number" && Number.isFinite(w.rate) ? w.rate : 0 };
}
const runsOutText = (x, now = Date.now()) => (x.runsOut ? `runs out ~${commandTime(x.runsOut, now)}` : "");
const runsOutTip = (x) => (x.runsOut ? `When ${x.label.toLowerCase()} runs out at the present rate${x.rate ? `, about ${Math.round(x.rate * 10) / 10} points an hour` : ""}: a straight line through its last readings. It changes with use.` : "");
const signInReadings = (r, now) => (Array.isArray(r?.windows) ? r.windows.filter((w) => w && typeof w === "object") : []).map((w) => windowReading(r, w, now));
const shownReadings = (r, now) => signInReadings(r, now).filter((x) => x.shown);
const hiddenLimits = (r, now) => { const shown = new Set(shownReadings(r, now).map((x) => x.of)); return scopedLimits(r, now).filter((g) => !shown.has(g.name)); };
const signInRow = (p, name) => (usageOn() ? state.usage.find((r) => r.provider === p && (name ? Array.isArray(r.accounts) && r.accounts.includes(name) : isOwnSignIn(r))) : undefined);
const provAccountNames = (p) => ["", ...(state.accounts || []).filter((a) => a.provider === p).map((a) => a.name)];

function scopedLimits(r, now = Date.now()) {
  if (!r || !Array.isArray(r.windows)) return [];
  const groups = new Map(), out = [];
  for (const w of r.windows) if (w && typeof w === "object" && scopedWindow(r.provider, w)) acPush(groups, windowOf(w), w);
  for (const [name, list] of groups) { const full = list.filter((w) => typeof w.used === "number" && w.used >= 100 && (!usageMs(w.resets) || usageMs(w.resets) > now)); if (full.length) out.push({ name, until: Math.max(0, ...full.map((w) => usageMs(w.resets))) }); }
  return out;
}
function signInLimit(r, now = Date.now()) {
  if (!r) return null;
  const all = Array.isArray(r.windows) ? r.windows.filter((w) => w && typeof w === "object") : [];
  const wide = all.filter((w) => !scopedWindow(r.provider, w) && typeof w.used === "number"), full = wide.filter((w) => w.used >= 100 && (!usageMs(w.resets) || usageMs(w.resets) > now));
  if (full.length) return { until: Math.max(0, ...full.map((w) => usageMs(w.resets))) };
  if (r.provider === "antigravity" && !wide.length) {
    const groups = new Set(all.filter((w) => scopedWindow(r.provider, w)).map(windowOf)), capped = scopedLimits(r, now);
    if (groups.size > 0 && capped.length >= groups.size) return { until: Math.max(0, ...capped.map((g) => g.until)) };
  }
  const room = usageMs(r.at) && (wide.length ? wide.every((w) => w.used < 100) : all.some((w) => typeof w.used === "number" && w.used < 100)) ? usageMs(r.at) : 0;
  const cutoff = Math.max(room, now - LIMIT_KEPT);
  let stop = null;
  for (const l of state.limits || []) if (l.provider === r.provider && l.dir === r.dir && usageMs(l.at) > cutoff && (!stop || l.at > stop.at)) stop = l;
  return stop ? { seen: usageMs(stop.at), text: typeof stop.text === "string" ? stop.text.trim() : "" } : null;
}
const limitWords = (lim, now = Date.now()) => (lim.seen ? `seen at a limit ${agoText(lim.seen)}` : lim.until ? `at a limit until ${limitTime(lim.until, now)}` : "at a limit");
const signInAble = (r) => !r.missing && (r.signed_in === true || (r.signed_in !== false && Array.isArray(r.windows) && r.windows.length > 0));

function stripEntry(provider, now = Date.now()) {
  if (!usageOn()) return null;
  const name = PROVIDER_NAMES[provider], able = state.usage.filter((r) => r.provider === provider && signInAble(r));
  if (!able.length) return { count: 0, bars: [], capped: false, tip: `No ${name} sign-in is known to be signed in.` };
  const most = (xs) => (xs.length ? Math.max(...xs) : -1);
  const scored = able.map((r, idx) => { const read = signInReadings(r, now), models = read.filter((x) => x.scoped && x.shown); return { r, idx, lim: signInLimit(r, now), read, wide: most(read.filter((x) => !x.scoped && x.pct !== undefined).map((x) => x.pct)), scoped: models.length && models.every((x) => x.pct === undefined) ? 101 : most(models.filter((x) => x.pct !== undefined).map((x) => x.pct)) }; })
    .sort((a, b) => (!!a.lim - !!b.lim) || (a.wide < 0 ? 101 : a.wide) - (b.wide < 0 ? 101 : b.wide) || a.scoped - b.scoped || a.idx - b.idx);
  const best = scored[0], capped = scored.every((s) => s.lim), shown = best.read.filter((x) => x.shown), known = shown.filter((x) => x.pct !== undefined);
  const keep = new Set([...known].sort((a, b) => b.pct - a.pct).slice(0, partValue("strip.barsMost") || 4)), bars = known.filter((x) => keep.has(x)).map((x) => ({ word: x.word, label: x.label, pct: x.pct }));
  const who = signInName(best.r), head = able.length > 1 ? `${able.length} ${name} sign-ins. Most room on ${who}.` : `${name} on ${who}.`;
  const detail = shown.map((x) => `${x.word} ${x.pct !== undefined ? `${x.pct}%` : "not read"}${x.resets ? `, resets ${limitTime(x.resets, now)}` : ""}${x.runsOut ? `, ${runsOutText(x, now)}` : ""}`).join(" · ");
  const first = scored.map((s) => s.lim?.until).filter(Boolean).sort((a, b) => a - b)[0];
  const tip = [head, capped ? `Every one is at a limit${first ? `; the first comes back ${limitTime(first, now)}` : ""}.` : best.lim ? `It is ${limitWords(best.lim, now)}.` : "", detail ? `${detail}.` : best.read.length ? "Its usage meters are turned off." : "Nothing read yet."].filter(Boolean).join(" ");
  return { count: able.length, bars, capped, tip, bestAccount: isOwnSignIn(best.r) ? "" : (best.r.accounts?.[0] || "") };
}
const bestFreeAccount = (p, now = Date.now()) => { if (!p || p === "antigravity") return ""; const e = stripEntry(p, now); return e && !e.capped && typeof e.bestAccount === "string" ? e.bestAccount : ""; };
const stripMeters = (e) => (!e?.count ? null : e.capped ? el("span", { cls: "up-cap", text: "capped" }) : !e.bars.length ? null
  : el("span", { cls: "up-bars", data: { count: String(e.bars.length) } }, e.bars.map((b) => el("span", { cls: `up-bar ${usageLevel(b.pct)}`, data: { window: b.word } }, el("i", { data: b.pct === 0 ? { zero: "" } : undefined, style: { width: `${b.pct}%` } })))));

const signInMark = (r, now) => { if (!r) return ""; const lim = signInLimit(r, now); return lim ? ` · ${limitWords(lim, now)}` : r.signed_in === false ? " · nobody signed in" : ""; };
const signInLeft = (r, now) => { const read = r ? shownReadings(r, now).filter((x) => x.pct !== undefined) : []; return read.length ? ` · ${Math.max(0, 100 - read.reduce((a, b) => (b.pct > a.pct ? b : a)).pct)}% left` : ""; };
function buildSignInChoices(provider, { now = Date.now(), label = "", keepAccount = "", alwaysUsage = false } = {}) {
  const reading = alwaysUsage || usageOn(), free = [], limited = [], seen = new Set([""]);
  const add = (n, r) => {
    const identity = r && signInIdentity(r, now, n), email = identity?.email;
    const who = [n || (!label || !email ? "This computer’s sign-in" : ""), email && email !== n ? email : "", identity?.mismatch ? "email mismatch" : identity?.uncertain && email ? "unconfirmed" : ""].filter(Boolean).join(" · ");
    const suffix = reading ? (signInMark(r, now) || signInLeft(r, now)) : "";
    (reading && signInLimit(r, now) ? limited : free).push([label ? signInValue(provider, n) : n, `${label ? `${label} · ` : ""}${who}${suffix}`]);
  };
  add("", reading ? signInRow(provider, "") : null);
  for (const a of state.accounts || []) {
    if (a.provider !== provider || seen.has(a.name)) continue;
    seen.add(a.name);
    add(a.name, reading ? signInRow(provider, a.name) : null);
  }
  if (keepAccount && !seen.has(keepAccount)) free.push([label ? signInValue(provider, keepAccount) : keepAccount, label ? `${label} · ${keepAccount}` : keepAccount]);
  return [...free, ...limited];
}
const signInChoices = (provider, now = Date.now()) => buildSignInChoices(provider, { now, alwaysUsage: true });
const agentSignInChoices = (provider, label = PROVIDER_NAMES[provider] || provider, now = Date.now(), keepAccount = "") => buildSignInChoices(provider, { now, label, keepAccount });
function fillAgentSignInSelect(box, providers, { keepProvider = "", keepAccount = "", now = Date.now() } = {}) {
  const nodes = [];
  for (const [p, label] of providers) {
    if (!p) { nodes.push(el("option", { value: "", textContent: label })); continue; }
    nodes.push(el("optgroup", { label }, optList(agentSignInChoices(p, label, now, p === keepProvider ? keepAccount : ""))));
  }
  box.replaceChildren(...nodes);
  return box;
}
const choiceLabel = (n) => n || "This computer’s sign-in";
const freeSignIn = (p, now = Date.now()) => provAccountNames(p).find((n) => { const r = signInRow(p, n); return !r || (!signInLimit(r, now) && r.signed_in !== false && !r.missing); });
function signInHeadroom(provider, name, now = Date.now()) {
  const r = signInRow(provider, name), read = r ? shownReadings(r, now).filter((x) => x.pct !== undefined) : [], full = hiddenLimits(r, now).map((g) => `${g.name} at 100%`);
  if (!read.length) return { text: full.join(" · ") || "Usage unknown", high: full.length > 0 };
  const top = read.reduce((a, b) => (b.pct > a.pct ? b : a));
  return { text: [`Headroom: ${top.word} ${top.pct}% (${100 - top.pct}% left)`, top.resets ? resetText(top.resets) : "", runsOutText(top, now), ...full].filter(Boolean).join(" · "), high: top.pct >= 80 };
}
function signInNote(provider, name, now = Date.now()) {
  const lim = signInLimit(signInRow(provider, name), now); if (!lim) return "";
  const free = freeSignIn(provider, now), said = `${choiceLabel(name)} is ${limitWords(lim, now)}.`;
  if (free !== undefined) return `${said} ${choiceLabel(free)} is free.`;
  const first = provAccountNames(provider).map((n) => signInLimit(signInRow(provider, n), now)?.until).filter(Boolean).sort((a, b) => a - b)[0];
  return `Every ${PROVIDER_NAMES[provider]} sign-in is at a limit.${first ? ` The first comes back ${limitTime(first, now)}.` : ""}`;
}
const signInPick = (p, name, now = Date.now()) => { const lim = signInLimit(signInRow(p, name), now), free = lim ? freeSignIn(p, now) : undefined; return free === undefined || free === name ? { name, note: "" } : { name: free, note: `${choiceLabel(name)} is ${limitWords(lim, now)}, so this uses ${choiceLabel(free)}.` }; };
function paintSignInHints(provider, name, headroom, note, swapped = "") {
  const on = usageOn() && !!provider; headroom.hidden = !on; if (!on) { note.hidden = true; return; }
  const now = Date.now(), room = signInHeadroom(provider, name, now), row = signInRow(provider, name);
  const identity = row && signInIdentity(row, now, name);
  const said = [swapped || signInNote(provider, name, now), identity?.mismatch ? identity.text : ""].filter(Boolean).join(" ");
  setText(headroom, room.text); headroom.classList.toggle("warn", room.high); setText(note, said); note.hidden = !said;
}
const signInHintEls = () => [el("p", { cls: "cmp-headroom", hidden: true, attr: { "aria-live": "polite" } }), el("p", { cls: "cmp-limit-note warn", hidden: true, role: "status" })];

const dailySignIns = new Set();
const signInRefresh = asPart("acct.refresh", iconButton("Refresh", "refresh", () => send("accountSync")));
signInRefresh.title = "Ask each sign-in’s own program who is signed in and how much is used. No prompt is sent and no model is called."; signInRefresh.dataset.focusKey = "ac-refresh";
let signInAge = el("span", { cls: "age", hidden: true }), signInAgeKey = "", dailyAsked = false, dailyBusy = false, dailyKey = "", metersOpen = false, signInsKey = "", signInsDeps = null;
const signInTabs = el("div", { cls: "ac-tabs", ariaLabel: "Show one provider’s sign-ins", attr: { role: "tablist" }, hidden: true }), signInList = el("div", { cls: "ac-list" });
const signInAdd = asPart("acct.add", el("select", { ariaLabel: "Add account", title: "Add a sign-in or restore a removed account.", data: { focusKey: "ac-add" },
  onchange() {
    const p = signInAdd.value; signInAdd.value = "";
    if (boardUi.accountsProvider && boardUi.accountsProvider !== p) setUi({ accountsProvider: PROVIDER_NAMES[p] ? p : "" });
    if (p === "restore") send("accountRestore");
    else if (PROVIDER_NAMES[p]) send("accountAdd", { provider: p });
  } },
  el("option", { value: "", text: "Add account" }),
  AGENT_PROVIDERS.map(([value, text]) => el("option", { value, text: value === "antigravity" ? "Antigravity · Sign in" : text })),
  el("option", { value: "restore", text: "Restore removed…" })));

const dailyRefresh = button("Refresh", () => askDaily(), "Read the days again from what this computer kept. No provider is asked.", "b-sec", "refresh"); dailyRefresh.dataset.focusKey = "ac-daily-refresh";
const dailyBody = el("div", { cls: "ac-daily-b" });
const dailyBox = el("details", { cls: "ac-daily", hidden: true }, el("summary", { text: "Daily usage", title: "What each sign-in’s windows moved while tasks ran, day by day, for the last 14 days", data: { focusKey: "ac-daily" } }), el("div", { cls: "ac-daily-h" }, dailyRefresh), dailyBody);
dailyBox.ontoggle = () => { if (!dailyBox.open) return; if (!dailyAsked) askDaily(); else paintDaily(); };
const resetDaily = () => { dailyAsked = dailyBusy = dailyBox.open = false; };
function askDaily() { dailyAsked = true; dailyBusy = true; send("usageDaily"); paintDaily(); }
const dailyMoved = (ws) => { const m = (Array.isArray(ws) ? ws : []).filter((w) => w && typeof w.window === "string" && typeof w.points === "number" && Number.isFinite(w.points)); return m.length ? m.map((w) => `${pointsWord(w.points)} ${w.window}`).join(" · ") : "unknown"; };
function dailyMarks(x) {
  const runs = Number.isInteger(x.runs) ? x.runs : 0, marks = [runs === 1 ? "1 run" : `${runs} runs`];
  if (Number.isInteger(x.unknown) && x.unknown > 0) marks.push(`${x.unknown} unknown`);
  if (x.concurrent === true) marks.push("concurrent"); if (x.crossed_midnight === true) marks.push("crossed midnight");
  for (const w of Array.isArray(x.windows) ? x.windows : []) if (w && Number.isInteger(w.reset) && w.reset > 0 && typeof w.window === "string") marks.push(`${w.reset} crossed a ${w.window} reset`);
  return marks.join(", ");
}
function dailyParts() {
  if (state.dailyError) return [acNote(state.dailyError, "ac-x warn")];
  const d = state.daily; if (!d) return dailyBusy ? [acNote("Reading the days…")] : [];
  const days = (Array.isArray(d.days) ? d.days : []).filter((x) => x && typeof x.day === "string" && Array.isArray(x.sign_ins) && x.sign_ins.length);
  if (!days.length) return [acNote("No daily usage recorded yet.")];
  return [
    ...days.map((x) => el("div", { cls: "ac-day" }, el("div", { cls: "ac-day-h", text: x.day }),
      x.sign_ins.filter((s) => s && typeof s === "object").map((s) => {
        const id = `${x.day}|${s.provider}|${s.dir}`, tasks = (Array.isArray(s.tasks) ? s.tasks : []).filter((k) => k && Number.isInteger(k.id));
        const called = typeof s.called === "string" && s.called ? s.called : PROVIDER_NAMES[s.provider] || String(s.provider || "");
        return withToggle(el("details", { cls: "ac-dsi", data: { provider: s.provider } },
          el("summary", { data: { focusKey: `ac-daily:${id}` }, title: tasks.length ? "Open for its tasks" : "" }, el("span", { cls: "ac-dsi-n", text: called }), el("span", { cls: "ac-dsi-m", text: dailyMoved(s.windows) }), el("span", { cls: "ac-dsi-r", text: dailyMarks(s) })),
          tasks.map((k) => { const n = `#${k.id} ${typeof k.title === "string" ? k.title : ""}${k.deleted === true ? " (deleted)" : ""}`; return el("div", { cls: "ac-dtask" }, el("span", { cls: "ac-dtask-n", text: n, title: k.deleted === true ? "This task was deleted from the board" : n }), el("span", { cls: "ac-dtask-m", text: dailyMoved(k.windows) }), el("span", { cls: "ac-dtask-r", text: dailyMarks(k) })); })), dailySignIns, id);
      }))),
    acNote(typeof d.note === "string" ? d.note.trim() : "", "ac-x ac-daily-note"),
  ].filter(Boolean);
}
function paintDaily() { dailyBox.hidden = !scheduling(); if (dailyBox.hidden || !dailyBox.open) return; dailyRefresh.disabled = dailyBusy; const k = stateHash([state.daily, state.dailyError, dailyBusy, [...dailySignIns]]); if (k !== dailyKey) { dailyKey = k; dailyBody.replaceChildren(...dailyParts()); } }
const takeDaily = (m) => { dailyBusy = false; state = { ...state, daily: m.daily && typeof m.daily === "object" ? m.daily : null, dailyError: typeof m.error === "string" ? m.error : "" }; };

const metersBox = el("div", { cls: "ac-meters", hidden: true, ariaLabel: "Usage meters to show", attr: { role: "group" } });
const metersButton = asPart("acct.meters", button("Meters", () => { metersOpen = !metersOpen; paintSignIns(); }, "Choose which usage meters are shown, for each provider.", "b-ghost")); metersButton.dataset.focusKey = "ac-meters";
const openMeters = (provider = "") => { metersOpen = true; setUi({ accounts: true, accountsProvider: provider, filtersOpen: false }); };
function paintMeters(rows, filter) {
  metersButton.setAttribute("aria-expanded", String(metersOpen)); metersBox.hidden = !metersOpen; if (!metersOpen) return;
  const byProv = new Map();
  for (const r of rows) if (!filter || r.provider === filter) { const ws = byProv.get(r.provider) || byProv.set(r.provider, new Map()).get(r.provider); for (const w of Array.isArray(r.windows) ? r.windows : []) if (w && typeof w === "object") ws.set(meterKey(r.provider, w), w); }
  const groups = AGENT_PROVIDERS.filter(([k]) => byProv.has(k)).map(([k, name]) => {
    const ws = byProv.get(k);
    return el("div", { cls: "ac-mg", data: { provider: k } }, el("b", { text: name }),
      ws.size ? [...ws].map(([id, w]) => { const b = el("input", { type: "checkbox", checked: meterShown(k, w), data: { focusKey: `meter:${id}` }, onchange: () => setMeter(k, w, b.checked) }); return el("label", { cls: "toggle", title: `Show or hide ${name}’s ${windowLabel(k, w)}.` }, b, windowWord(k, w)); }) : el("span", { cls: "ac-x", text: "No usage read yet" }));
  });
  metersBox.replaceChildren(...(groups.length ? groups : [el("span", { cls: "ac-x", text: "No usage read yet" })]));
}

const signInsBox = el("section", { cls: "accounts" },
  el("header", {}, el("h3", { text: "Accounts" }), signInAge, metersButton, signInRefresh, iconButton("Close", "x", () => toggleAccounts(false))),
  signInTabs, el("div", { cls: "ac-scroll", data: { scroll: "sign-ins" } }, metersBox, signInList, dailyBox,
    acNote("Entomatica keeps the address, plan and usage reported by each program. Passwords and tokens stay with the provider.", "ac-x ac-privacy")),
  el("footer", {}, signInAdd));

function shownSignIns() {
  const ap = new Set((state.accounts || []).map((a) => a.provider)), tp = new Set((state.tasks || []).map((t) => t.provider));
  return (state.usage || []).filter((r) => !isOwnSignIn(r) || !r.missing || usageMs(r.asked) || (Array.isArray(r.accounts) && r.accounts.length) || ap.has(r.provider) || tp.has(r.provider));
}
function signInMeter(x) {
  const said = x.pct !== undefined ? `${x.pct}% used` : x.passed ? "Reset time passed · Refresh usage" : "Usage unknown";
  const reset = x.resets ? resetText(x.resets) : "Reset time unknown";
  const title = [x.label, said, x.passed ? "" : reset, runsOutText(x)].filter(Boolean).join(" · ");
  if (x.pct === undefined) return el("div", { cls: "ac-m", title }, el("span", { text: x.label }), el("span", { cls: "ac-x", text: said }), x.resets ? el("span", { cls: "ac-eta", text: reset }) : null);
  return el("div", { cls: `ac-m ${usageLevel(x.pct)}`, title }, el("span", { text: x.label }),
    el("span", { cls: "meter", attr: { role: "meter", "aria-valuemin": "0", "aria-valuemax": "100", "aria-valuenow": String(x.pct), "aria-label": `${x.label}: ${x.pct}% used` } }, el("i", { data: x.pct === 0 ? { zero: "" } : undefined, style: { width: `${x.pct}%` } })),
    el("b", { text: said }), el("span", { cls: "ac-eta", text: `${100 - x.pct}% left · ${reset}` }), x.runsOut ? el("span", { cls: "ac-eta ac-out", text: runsOutText(x), title: runsOutTip(x) }) : null);
}
function signInOrder(r, account, id, peers) {
  const list = peers || state.usage.filter((o) => o.provider === r.provider), place = list.indexOf(r);
  if (list.length < 2 || (!isOwnSignIn(r) && !account)) return null;
  const arrow = (by, ic, label, tip) => { const b = iconButton(label, ic, () => send("accountMove", { provider: r.provider, ...(account ? { account } : {}), by })); b.title = tip; b.disabled = place + by < 0 || place + by >= list.length; b.dataset.focusKey = `${id}:${by}`; return b; };
  return el("span", { cls: "account-order" }, arrow(-1, "up", "Move up the list", "Move this account higher in priority so it is chosen earlier when switching at a usage limit."), arrow(1, "down", "Move down the list", "Move this account lower in priority so other accounts are tried before it."));
}
const runningNow = () => (state.tasks || []).filter((t) => renderLiveSet.has(t.id));
const runWord = (t) => {
  const why = runningWhyOf(t);
  return t.ticket ? "Waiting for its panel to open"
    : t.attention === "asked" ? "Waiting for your answer"
    : heldForWork(t) ? waitsWords(t)
    : t.attention === "idle" ? why ? `Turn ended · ${runningWhyWords(why)}` : "Turn ended"
    : t.state === "starting" ? "Starting" : t.provider ? "Working" : "Running";
};
const runSig = (t) => [t.id, t.title, t.provider, t.account, columnOf(t), runWord(t), agentModel(t)];
const runningList = (tasks, where) => el("div", { cls: "ac-run", ariaLabel: "Open sessions", attr: { role: "group" } }, el("span", { cls: "ac-run-h", text: tasks.length === 1 ? "1 open session" : `${tasks.length} open sessions` }),
  tasks.map((t) => el("button", { type: "button", cls: "ac-task", title: `Open #${t.id} ${t.title}`, data: { focusKey: `ac-task:${t.id}` }, onclick: () => eaPeek(t) },
    statusIcon(columnOf(t)), el("span", { cls: "ac-task-t" }, el("b", { text: `#${t.id}` }), ` ${t.title}`), el("span", { cls: "ac-task-s", text: [agentModel(t), where ? where(t) : "", runWord(t)].filter(Boolean).join(" · ") }))));
const looseRunning = (k, tasks) => {
  const name = PROVIDER_NAMES[k], lbl = name || "Terminal";
  return el("div", { cls: "account", data: { provider: k } }, el("div", { cls: "ac-h" }, el("span", { cls: "pb", title: lbl, text: lbl[0] }), el("div", { cls: "ac-n" }, el("b", { text: name ? "A sign-in that is not in this list" : "No agent" }), el("span", {}, name ? el("span", { cls: "provider-name", text: name }) : "A program you picked, in a terminal. It uses no sign-in."))), runningList(tasks, name ? (t) => (t.account ? `on ${t.account}` : "on its own sign-in") : null));
};
function signInEl(r, now, mine = [], peers) {
  const provider = r.provider, name = PROVIDER_NAMES[provider], own = isOwnSignIn(r), account = signInAccount(r), id = `${provider}:${r.dir}`, lim = signInLimit(r, now), read = shownReadings(r, now), at = usageMs(r.at), who = signInName(r), reachable = own || !!account, signedIn = r.signed_in === true;
  const names = signInNames(r), login = signInIdentity(r, now);
  const act = (label, type, tip, target = account) => {
    const b = button(label, () => send(type, { provider, ...(target || type === "accountSync" ? { account: target } : {}) }), tip, "b-sec");
    b.dataset.focusKey = `${id}:${type}:${target}`; return b;
  };
  const actions = [
    !r.missing && reachable && asPart("acct.refresh", act("Refresh usage", "accountSync", `Ask ${name} about this sign-in only. No model is called.`)),
    !r.missing && signedIn && (provider === "claude" || provider === "codex") && accountSettingsButton({ provider }),
    !r.missing && reachable && act(signedIn ? "Sign in again" : "Sign in", "accountLogin", `Open ${name} sign-in in a terminal.`),
    !r.missing && reachable && signedIn && act("Log out", "accountLogout", `Sign out with ${name} in a terminal after confirmation.`),
    ...names.map((n) => act(own || names.length > 1 ? `Remove ${n}` : "Remove", "accountRemove", `Remove ${n} from Accounts. You’ll see what happens before confirming.`, n)),
  ].filter(Boolean);
  const manage = actions.length ? el("div", { cls: "account-login", attr: { role: "group", "aria-label": `Manage ${name} · ${who}` } }, actions) : null;
  const sub = [own && names.length ? "This computer’s sign-in" : "", typeof r.plan === "string" ? r.plan : ""].filter(Boolean), order = signInOrder(r, account, id, peers);
  const readText = at ? `Read ${agoText(at)}${now - at > USAGE_STALE ? " · stale reading" : ""}` : "";
  const limText = !lim ? "" : lim.seen ? `Seen at a limit ${agoText(lim.seen)}${lim.text ? `: ${lim.text}` : "."}` : lim.until ? `At its limit until ${limitTime(lim.until, now)}.` : "At its limit.";
  const partialNote = !lim ? scopedLimits(r, now).filter((g) => read.some((x) => x.of === g.name)).map((g) => `${g.name} at 100%${g.until ? ` until ${limitTime(g.until, now)}` : ""}; other models still have room.`).join(" ") : "";
  const identity = who.split(/(?=@)/).map((part, i) => i ? [el("wbr"), part] : part);
  return el("div", { cls: "account", data: { provider } },
    el("div", { cls: "ac-h" }, el("span", { cls: "pb", title: name, text: name[0] }), el("div", { cls: "ac-n" }, el("b", { title: who }, identity), el("span", {}, el("span", { cls: "provider-name", text: name }), sub.map((s) => ` · ${s}`))), order ? el("span", { cls: "ac-a" }, order) : null),
    acNote(login.text, login.mismatch ? "ac-x ac-identity warn" : "ac-x ac-identity"),
    read.map(signInMeter), acNote(limText, "ac-x warn"), acNote(partialNote), acNote(!r.missing && typeof r.error === "string" ? r.error : "", "ac-x warn"),
    readText || manage ? el("div", { cls: "account-status" }, readText ? el("span", { text: readText, title: stamp(at) }) : null, manage) : null,
    mine.length ? runningList(mine, names.length > 1 || (own && names.length) ? (t) => choiceLabel(t.account) : null) : null);
}
function paintSignIns() {
  if (!usageOn() || !boardUi.accounts) return;
  const now = Date.now(), busy = state.usageBusy === true;
  signInRefresh.disabled = busy; signInRefresh.ariaLabel = busy ? "Refreshing usage" : "Refresh";
  signInRefresh.title = busy ? "Refreshing usage…" : "Ask each sign-in\u2019s own program who is signed in and how much is used. No prompt is sent and no model is called.";
  signInRefresh.querySelector?.(".ic")?.classList.toggle("spin", busy);
  const filter = boardUi.accountsProvider || "", rows = shownSignIns(), visible = filter ? rows.filter((r) => r.provider === filter) : rows;
  const ageRows = filter && filter !== "none" ? visible : state.usage;
  const newest = Math.max(0, ...ageRows.map((r) => usageMs(r.at)));
  const ageKey = busy ? "busy" : String(newest || "");
  if (ageKey !== signInAgeKey) {
    signInAgeKey = ageKey;
    const age = busy ? el("span", { cls: "age", text: "Refreshing\u2026" }) : newest ? ageSpan(newest, "short") : el("span", { cls: "age", hidden: true });
    signInAge.replaceWith(age); signInAge = age;
  }
  paintDaily();
  const live = runningNow(), minBucket = Math.floor(now / 60_000);
  const deps = [state.usage, state.limits, state.accounts, state.live, state.tasks, busy, filter, minBucket, rows.length, modelsRev, metersOpen, state.look?.meters, partsSig()];
  if (signInsDeps && sameRefs(deps, signInsDeps)) return;
  const key = rawHash([state.usage, state.limits, state.accounts, busy, filter, minBucket, rows.length, live.map(runSig), modelsRev, metersOpen, state.look?.meters, partsSig()]);
  signInsDeps = deps;
  if (key === signInsKey) return;
  signInsKey = key;
  const focusKey = signInsBox.contains(document.activeElement) ? document.activeElement.dataset.focusKey : undefined;
  const present = new Set(rows.map((r) => r.provider)), terminal = filter === "none" || live.some((t) => providerKey(t) === "none"), showTabs = present.size > 1 || !!filter || terminal;
  signInTabs.hidden = !showTabs;
  signInTabs.replaceChildren(...(showTabs ? [["", "All"], ...AGENT_PROVIDERS.filter(([k]) => present.has(k) || filter === k), ...(terminal ? [["none", "Terminal"]] : [])].map(([k, lbl]) => el("button", {
    type: "button", cls: filter === k ? "ac-tab on" : "ac-tab", text: lbl, title: k ? `Show only ${lbl} accounts and open sessions.` : "Show accounts and open sessions for every provider.",
    data: { ...(k ? { provider: k } : {}), focusKey: `ac-tab:${k || "all"}` }, attr: { role: "tab", "aria-selected": String(filter === k) }, onclick: () => setUi({ accountsProvider: k }),
  })) : []));
  paintMeters(rows, filter);
  const peersByProv = new Map(), tasksByRow = new Map(), looseByProv = new Map(), countByProv = new Map();
  for (const r of state.usage) acPush(peersByProv, r.provider, r);
  const visSet = new Set(visible);
  for (const t of live) {
    const pk = providerKey(t); countByProv.set(pk, (countByProv.get(pk) || 0) + 1);
    const row = t.provider ? signInRow(t.provider, t.account) : null;
    if (row && visSet.has(row)) acPush(tasksByRow, row, t);
    else if (!filter || filter === pk) acPush(looseByProv, pk, t);
  }
  const n = countByProv.get(filter) || 0, nm = PROVIDER_NAMES[filter], cnt = n === 1 ? "1 open session" : `${n} open sessions`;
  const entries = [];
  if (filter) {
    const sumText = nm ? `${cnt} on ${nm}.` : `${cnt} with no agent.`;
    entries.push({ key: "sum", sig: sumText, render: () => acNote(sumText, "ac-sum") });
  }
  if (visible.some((r) => peersByProv.get(r.provider).length > 1)) {
    const tip = "The arrows set priority at a limit. Reordering leaves open sessions as they are. Use Carry on… to start a new conversation on another account.";
    entries.push({ key: "switching", sig: tip, render: () => acNote(tip, "ac-x ac-switching") });
  }
  for (const r of visible) {
    const mine = tasksByRow.get(r) || [], peers = peersByProv.get(r.provider);
    entries.push({ key: `r:${r.provider}:${r.dir}`, sig: rawHash([r, mine.map(runSig), signInLimit(r, now), peers?.length || 0, peers?.indexOf(r) ?? -1, minBucket, state.look?.meters, modelsRev]), render: () => signInEl(r, now, mine, peers) });
  }
  for (const k of [...AGENT_PROVIDERS.map(([p]) => p), "none"]) {
    const mine = looseByProv.get(k);
    if (mine?.length) entries.push({ key: `loose:${k}`, sig: rawHash([k, mine.map(runSig), modelsRev]), render: () => looseRunning(k, mine) });
  }
  if (!entries.some((e) => !e.key.startsWith("sum"))) {
    const msg = filter === "none" ? "A task with no agent uses no sign-in." : filter ? `No ${PROVIDER_NAMES[filter]} sign-ins yet. Use Add account below.` : "No sign-ins yet. Use Add account below.";
    entries.push({ key: "empty", sig: msg, render: () => acNote(msg, "ac-empty muted") });
  }
  reconcileKeyed(signInList, entries, (e) => e.key, (e) => e.sig, (e) => e.render());
  if (focusKey !== undefined && !signInsBox.contains(document.activeElement)) [...signInsBox.querySelectorAll("[data-focus-key]")].find((e) => e.dataset.focusKey === focusKey)?.focus({ preventScroll: true });
}
