// Entomatica board page: Settings, one page for everything that can be set. Every part of the board has
// a row here (parts.js, parts.json), beside what new tasks start on, what Finish does, the agents' own
// panels and this extension's settings in VS Code. It takes the place of the Controls window, whose
// layout and slot rows were adapted from the original board (see bar.js). New to this project. This
// file is GPLv3, as the rest of the page.

const eaDialog = el("dialog", { className: "vs ea-dialog settings", ariaLabel: "Settings" });
// While the page is open, each row paints itself again on every redraw, from what is kept now.
let settingsLive = [];
const syncSettings = () => { if (eaDialog.open) for (const sync of settingsLive) sync(); };

// Each agent's own panel: whether tasks can open in it. A switch changes one setting of that agent's
// own extension. The editor names the setting and asks first, so a switch shows how things stand and
// never the click: it moves once the editor says it did.
const PANEL_SWITCHES = [
  { id: "claude", name: "Claude’s panel", agent: "Claude", extension: "Claude Code", relay: "entomatica-claude", how: () => state.claudePanel, reach: "in this VS Code profile" },
  { id: "codex", name: "Codex’s panel", agent: "Codex", extension: "Codex", relay: "entomatica-codex", how: () => state.codexPanel, reach: "in every VS Code profile on this PC" },
  { id: "grok", name: "Grok’s panel", agent: "Grok", extension: "Grok", relay: "entomatica-grok", how: () => (commandAtLeast("0.22.0") ? state.grokPanel : ""), reach: "in every VS Code profile on this PC" },
];
function panelControls() {
  const rows = PANEL_SWITCHES.map((panel) => {
    const box = el("input", { type: "checkbox", data: { focusKey: `panel:${panel.id}` } });
    box.onchange = () => { const on = box.checked; box.checked = !on; send(panel.id + (on ? "Connect" : "Disconnect")); };
    const note = el("span", { className: "muted", role: "status" });
    const restart = button("Restart extensions…", () => send("restartExtensions"), "Restart every extension in this window. The editor says what that does and asks first. Terminals keep running.", "b-sec");
    const again = button("Connect again…", () => send(panel.id + "Connect"), "Point the setting at the program where it is now. The editor asks first.", "b-sec");
    const row = el("div", { className: "set-panel" },
      el("label", { title: `Let tasks open in ${panel.name} ${panel.reach}. The editor names the one setting it changes, and asks first.` }, box, ` ${panel.name}`), note, restart, again);
    const sync = () => {
      const how = panel.how();
      row.hidden = !how;
      box.checked = how === "connected" || how === "restart" || how === "broken";
      box.disabled = how === "missing";
      restart.hidden = how !== "restart"; again.hidden = how !== "broken";
      setText(note, how === "missing" ? `The ${panel.extension} extension is not installed in this VS Code profile.`
        : how === "restart" ? `Connected, but ${panel.agent} in this window has not started through ${panel.relay} yet.`
        : how === "broken" ? `${panel.relay} is not where the setting says, so nothing opens in this panel.`
        : how === "connected" ? `Tasks can open in it, ${panel.reach}.` : "Tasks cannot open in it.");
    };
    sync(); settingsLive.push(sync);
    return row;
  });
  return [el("h3", { textContent: "Agents’ own panels" }), ...rows];
}

// ---- The rows ---------------------------------------------------------------------------------------

// One thing that can be set: its name, its control, and a way back to its default.
function settingRow({ id, name, about, box, control = box, paint, changed, reset }) {
  const back = iconButton(`${name}: back to its default`, "refresh", () => { reset(); });
  back.classList.add("set-back");
  back.dataset.focusKey = `set-back:${id}`;
  box.id = `set-${id}`;
  const label = el("label", { htmlFor: box.id, textContent: name });
  const row = el("div", { className: "set-row", title: about, data: { setting: id } }, ...(box.type === "checkbox" ? [box, label] : [label, control]), back);
  const sync = () => { paint(); back.disabled = !changed(); row.classList.toggle("set-own", !back.disabled); };
  sync(); settingsLive.push(sync);
  return row;
}
// A box that is typed in keeps what is being typed, and says what it takes when that does not fit.
function typedBox(box, fits, says, save) {
  box.onchange = () => {
    const text = box.value.trim(), value = !text && !box.validity.badInput ? undefined : box.type === "number" ? box.valueAsNumber : text;
    const wrong = value !== undefined && !fits(value);
    box.setCustomValidity(wrong ? says : "");
    if (wrong) box.reportValidity(); else save(value);
  };
  box.oninput = () => box.setCustomValidity("");
  return (value) => { if (document.activeElement !== box) { box.value = value ?? ""; box.setCustomValidity(""); } };
}
const partDrawn = (p) => (p.theme ? BoardTheme.TOKENS[p.theme] : p.var) || "";
function partRow(p, swatches) {
  const save = (value) => savePart(p.id, value), about = [p.tip, p.id].filter(Boolean).join("\n");
  const row = (box, paint, control) => settingRow({ id: p.id, name: p.name, about, box, control, paint, changed: () => partChanged(p.id), reset: () => save(undefined) });
  if (!p.kind) { const box = el("input", { type: "checkbox", onchange: () => save(box.checked) }); return row(box, () => { box.checked = partValue(p.id); }); }
  if (p.kind === "number") {
    const box = el("input", { type: "number", min: p.min, max: p.max, step: 1, placeholder: partDefault(p) ?? "Theme’s" });
    const show = typedBox(box, (v) => partFits(p, v), `Use a whole number from ${p.min} to ${p.max}.`, save);
    return row(box, () => show(partKept(p)));
  }
  if (p.kind === "font") {
    const box = el("input", { type: "text", maxLength: 160, spellcheck: false, placeholder: "Theme’s" });
    const show = typedBox(box, (v) => partFits(p, v), "Use font names with commas between them.", save);
    return row(box, () => show(partKept(p)));
  }
  if (p.kind === "color") {
    const box = el("input", { type: "text", maxLength: 9, spellcheck: false, placeholder: "Theme’s" }), swatch = el("input", { type: "color", ariaLabel: p.name });
    const show = typedBox(box, (v) => partFits(p, v), "Use #RRGGBB or #RRGGBBAA.", save);
    // What the picker does not know, how clear a color is, stays as it was.
    swatch.onchange = () => save(swatch.value + String(partValue(p.id) || "").slice(7));
    swatches.push([p, swatch]);
    return row(box, () => show(partValue(p.id)), el("span", { className: "theme-color" }, swatch, box));
  }
  const box = choose(p.name, []);
  let sig = "";
  const items = () => (p.kind === "theme" ? BoardTheme.choices(state.look) : partChoices(p));
  box.onchange = () => save(box.value);
  return row(box, () => {
    const now = items(), key = JSON.stringify(now), value = partValue(p.id);
    if (key !== sig) { sig = key; fillSelect(box, now); }
    box.value = now.some(([v]) => v === value) ? value : partDefault(p);
  });
}
const settingsGrid = (rows) => el("div", { className: "set-grid" }, ...rows);
function partGrid(parts) {
  const swatches = [], grid = settingsGrid(parts.map((p) => partRow(p, swatches)));
  if (swatches.length) {
    // A color that is not set shows what the board draws now.
    const sync = () => {
      const drawn = BoardTheme.drawnColors(swatches.filter(([p]) => !partValue(p.id)).map(([p]) => partDrawn(p)));
      for (const [p, swatch] of swatches) if (document.activeElement !== swatch) swatch.value = (partValue(p.id) || drawn[partDrawn(p)] || "#000000").slice(0, 7);
    };
    sync(); settingsLive.push(sync);
  }
  return grid;
}

// ---- The groups -------------------------------------------------------------------------------------

const partGroup = (p) => p.id.slice(0, p.id.indexOf("."));
const partsIn = (group) => PART_LIST.parts.filter((p) => partGroup(p) === group);
const changedParts = (parts = PART_LIST.parts) => parts.filter((p) => partChanged(p.id));
const SETTINGS_OWN = { start: "What new tasks start on", finish: "Finish and sync", panels: "Agents’ own panels", folder: "This folder", editor: "This extension in VS Code" };
const settingsHeading = (name, parts) => {
  const back = button("Put these back", () => saveParts(Object.fromEntries(parts.map((p) => [p.id, undefined]))), "Set everything under this heading back to its default", "b-ghost");
  const sync = () => { back.hidden = !changedParts(parts).length; };
  sync(); settingsLive.push(sync);
  return el("div", { className: "row set-head" }, el("h3", { textContent: name }), el("span", { className: "sp" }), back);
};
const settingsClose = () => eaDialog.close();
const thenClose = (fn) => () => { settingsClose(); fn(); };
// What stands beside a group's rows: things to open or do, not to set.
const GROUP_MORE = {
  layout: () => [button("Appearance…", thenClose(() => BoardTheme.openEditor()), "Make, save, import and export whole themes.", "b-sec", "layout"),
    button("Open board in a tab", thenClose(() => send("openTab")), "Open a wide copy of this board in an editor tab beside your code.", "b-sec")],
  color: () => [button("Appearance…", thenClose(() => BoardTheme.openEditor()), "Make, save, import and export whole themes. A color set here goes before the theme’s.", "b-sec", "layout")],
  strip: () => [button(`${state.occupied} of ${state.limit} slots…`, thenClose(() => send("limit")), "Change the maximum number of tasks allowed to run at the same time.", "b-sec")],
  acct: () => [button("Usage meters…", thenClose(() => openMeters("")), "Choose which of each account’s usage meters are shown.", "b-sec")],
  card: () => {
    const back = button("Put every lane back in its own order", () => { saveLayout({ order: Object.fromEntries(BoardOrder.LANES.map((k) => [k, null])) }); back.disabled = true; },
      "Forget the order you set in every lane by dragging a card, or with Alt+Up and Alt+Down on it. Only the order shown changes.", "b-sec");
    back.disabled = !Object.keys(boardUi.order).length;
    return [back];
  },
};
function groupBlocks(group, name, parts = partsIn(group), whole = true) {
  const set = parts.filter((p) => !p.always), always = whole ? parts.filter((p) => p.always) : [], more = whole ? GROUP_MORE[group]?.() : null;
  return [settingsHeading(name, set), partGrid(set), more ? el("div", { className: "row" }, ...more) : null,
    always.length ? el("p", { className: "muted", textContent: `Always shown: ${always.map((p) => p.name).join(", ")}.` }) : null,
    group === "keys" && whole ? el("p", { className: "muted", textContent: "Shift + Left / Right changes lane in Lanes. Escape closes what is open. The menu key opens a card’s menu." }) : null];
}
function folderControls() {
  return [el("h3", { textContent: state.folder ? `This folder · ${state.folder}` : "This folder" }),
    el("p", { className: "muted", textContent: [state.command ? `entomatica ${state.command}` : "", state.pushed ? "Live updates from the command" : "Reading the board every two seconds"].filter(Boolean).join(" · ") }),
    el("div", { className: "row" },
      button(`${state.occupied} of ${state.limit} slots…`, thenClose(() => send("limit")), "Change the maximum number of tasks allowed to run at the same time.", "b-sec"),
      // F110 / F224: the capability profiles a task may use (profile-editor.js).
      typeof openProfileEditor === "function" ? button("Capability profiles…", thenClose(() => openProfileEditor()), "Create, check and apply the capability profiles tasks use. Nothing is applied until you choose to.", "b-sec") : null,
      state.entomaticalTasks > 0 ? button(`Import from Entomatical (${state.entomaticalTasks})…`, thenClose(() => send("importEntomatical")), "Convert open and done Entomatical cards with their history into this board. Leaves .entomatical/ untouched.", "b-sec") : null,
      button("Turn off in this folder", thenClose(() => send("off")), "Stop showing and reading this folder’s board. Tasks and running sessions are left alone.", "b-ghost"))];
}

// ---- This extension's settings in VS Code -----------------------------------------------------------

// The editor sends them when Settings opens and when one changes, and writes what is set here where
// VS Code keeps it: in the workspace when it has a value of its own there, else for every folder.
let editorSettings = null, editorShape = "";
function takeEditorSettings(list) {
  editorSettings = Array.isArray(list) ? list.filter((s) => s && typeof s.key === "string" && typeof s.name === "string") : [];
  const shape = JSON.stringify(editorSettings.map((s) => [s.key, s.type, s.choices]));
  if (shape === editorShape) { syncSettings(); return; }
  editorShape = shape;
  if (eaDialog.open && (settingsAt === "editor" || settingsWords().length)) paintSettings();
}
function editorRow(first) {
  const { key, name, type } = first, now = () => editorSettings.find((s) => s.key === key) || first;
  const save = (value) => send("vscodeSetting", { key, value });
  const row = (box, paint) => settingRow({ id: key, name, about: [first.about, key].filter(Boolean).join("\n"), box, paint, changed: () => !!now().own, reset: () => save(undefined) });
  if (type === "boolean") { const box = el("input", { type: "checkbox", onchange: () => save(box.checked) }); return row(box, () => { box.checked = now().value === true; }); }
  if (first.choices) { const box = choose(name, first.choices); box.onchange = () => save(box.value); return row(box, () => { box.value = now().value; }); }
  if (type === "number" || type === "integer") {
    const { min, max } = first, box = el("input", { type: "number", ...(min !== undefined ? { min } : {}), ...(max !== undefined ? { max } : {}), step: type === "integer" ? 1 : "any" });
    const says = min !== undefined && max !== undefined ? `Use a number from ${min} to ${max}.` : min !== undefined ? `Use a number from ${min} up.` : "Use a number.";
    const show = typedBox(box, (v) => Number.isFinite(v) && (type !== "integer" || Number.isInteger(v)) && (min === undefined || v >= min) && (max === undefined || v <= max), says, save);
    return row(box, () => show(now().value));
  }
  if (type === "array") {
    const box = el("textarea", { rows: 3, spellcheck: false });
    box.onchange = () => save(box.value.split("\n").map((l) => l.trim()).filter(Boolean));
    const it = row(box, () => { if (document.activeElement !== box) box.value = (Array.isArray(now().value) ? now().value : []).join("\n"); });
    it.classList.add("set-wide");
    return it;
  }
  const box = el("input", { type: "text", spellcheck: false, placeholder: "Not set" }), show = typedBox(box, () => true, "", save);
  return row(box, () => show(now().value));
}
function editorBlocks(list = editorSettings, whole = true) {
  return [el("h3", { textContent: SETTINGS_OWN.editor }), list ? settingsGrid(list.map(editorRow)) : el("p", { className: "muted", textContent: "Asking VS Code…" }),
    whole ? el("div", { className: "row" }, button("Open in VS Code Settings", thenClose(() => send("openSettings", { about: "all" })), "The same settings, on VS Code’s own page.", "b-sec", "gear")) : null];
}

// ---- The page ---------------------------------------------------------------------------------------

let settingsAt = "layout";
const settingsFind = el("input", { type: "search", placeholder: "Search", title: "Search every setting", ariaLabel: "Search settings", data: { focusKey: "set-find" }, oninput: () => paintSettings() });
const settingsNav = el("nav", { className: "set-nav", ariaLabel: "Groups of settings" });
const settingsPick = choose("Group of settings", []);
settingsPick.classList.add("set-pick");
settingsPick.onchange = () => goSettings(settingsPick.value);
const settingsBody = el("div", { className: "set-body", attr: { tabindex: "-1" } });
const settingsWords = () => settingsFind.value.trim().toLowerCase().split(/\s+/).filter(Boolean);
// The groups in the order they are listed: how the board looks as a whole, what is set once, then its parts.
const settingsGroups = () => [["changed", "What you changed"], PART_LIST.groups.find(([id]) => id === "layout"), ...Object.entries(SETTINGS_OWN), ...PART_LIST.groups.filter(([id]) => id !== "layout")].filter(Boolean);
const ownBlocks = (id) => (id === "start" ? agentDefaultControls() : id === "finish" ? [...deliveryControls(), ...finishControls()] : id === "panels" ? panelControls() : id === "folder" ? folderControls() : editorBlocks());
function groupsWith(parts) {
  return PART_LIST.groups.flatMap(([id, name]) => { const mine = parts.filter((p) => partGroup(p) === id); return mine.length ? groupBlocks(id, name, mine, false) : []; });
}
function settingsFound(words) {
  const has = (text) => { const low = text.toLowerCase(); return words.every((w) => low.includes(w)); };
  const names = Object.fromEntries(PART_LIST.groups);
  const out = groupsWith(PART_LIST.parts.filter((p) => !p.always && has(`${names[partGroup(p)]} ${p.name} ${p.tip || ""} ${p.id}`)));
  for (const id of Object.keys(SETTINGS_OWN)) {
    if (id === "editor") { const list = (editorSettings || []).filter((s) => has(`${SETTINGS_OWN.editor} ${s.name} ${s.about || ""} ${s.key}`)); if (list.length) out.push(...editorBlocks(list, false)); continue; }
    const block = el("div", {}, ...ownBlocks(id));
    if (has(`${SETTINGS_OWN[id]} ${block.textContent}`)) out.push(block);
  }
  return out.length ? out : [el("p", { className: "muted", textContent: "No setting matches." })];
}
function goSettings(id) { settingsAt = id; settingsFind.value = ""; paintSettings(); settingsBody.scrollTop = 0; }
function paintSettings() {
  settingsLive = [];
  const words = settingsWords(), groups = settingsGroups();
  if (!groups.some(([id]) => id === settingsAt)) settingsAt = "layout";
  settingsBody.replaceChildren(...(words.length ? settingsFound(words)
    : settingsAt === "changed" ? (changedParts().length ? groupsWith(changedParts()) : [el("p", { className: "muted", textContent: "Every part of the board is as it came." })])
    : Object.hasOwn(SETTINGS_OWN, settingsAt) ? ownBlocks(settingsAt) : groupBlocks(settingsAt, groups.find(([id]) => id === settingsAt)[1])).filter(Boolean));
  const links = groups.map(([id, name]) => {
    const count = el("span", { className: "count" }), b = el("button", { type: "button", onclick: () => goSettings(id), data: { focusKey: `set-go:${id}` } }, el("span", { textContent: name }), count);
    return { id, name, b, count };
  });
  if (settingsNav.childElementCount !== links.length) settingsNav.replaceChildren(...links.map((l) => l.b));
  const sync = () => {
    const changed = {};
    for (const p of changedParts()) changed[partGroup(p)] = (changed[partGroup(p)] || 0) + 1;
    const all = Object.values(changed).reduce((a, n) => a + n, 0), many = (id) => (id === "changed" ? all : changed[id] || 0);
    [...settingsNav.children].forEach((b, i) => {
      const { id } = links[i], n = many(id);
      setAttr(b, "aria-current", String(!words.length && id === settingsAt));
      setText(b.lastElementChild, n ? String(n) : "");
      b.lastElementChild.title = n ? `${n} set by you` : "";
    });
    const items = links.map(({ id, name }) => [id, many(id) ? `${name} · ${many(id)} set` : name]), key = JSON.stringify(items);
    if (settingsPick.dataset.items !== key) { settingsPick.dataset.items = key; fillSelect(settingsPick, items); }
    settingsPick.value = settingsAt;
  };
  sync(); settingsLive.push(sync);
}
// Open it, at a group when one is named: that of a card's menu, or of what the editor asked for.
function openSettings(at = "") {
  if (at) { settingsAt = at; settingsFind.value = ""; }
  if (!eaDialog.childElementCount) {
    eaDialog.append(el("header", { className: "row" }, el("h2", { textContent: "Settings" }), settingsFind, settingsPick, button("Close", settingsClose, "Everything is kept as you set it.", "b-sec")),
      el("div", { className: "set-page" }, settingsNav, settingsBody));
  }
  send("vscodeSettings");
  paintSettings();
  openDialog(eaDialog, { live: true });
  settingsNav.querySelector('[aria-current="true"]')?.scrollIntoView({ block: "nearest" });
}
