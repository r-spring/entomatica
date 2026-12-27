// Entomatica board page: every part of the board that can be shown, hidden or set. The list is
// parts.json, which the command reads too (`entomatica look parts`), so the Settings page, the
// command and the page know the same parts by the same names. New to this project. This file is
// GPLv3, as the rest of the page.
//
// A value is kept in the shared look, so every board and client shows it. Most parts are hidden by
// one style rule each (applyParts). A script asks partOn or partValue where a part is not only drawn:
// a key, a menu's item, a number, or a control whose use must stop with it.
const PART_LIST = (() => {
  try { const list = JSON.parse(document.getElementById("board-parts").textContent); if (Array.isArray(list.parts) && Array.isArray(list.groups)) return list; } catch { /* a page without the list shows everything */ }
  return { groups: [], parts: [] };
})();
const PARTS = new Map(PART_LIST.parts.map((p) => [p.id, p]));
const PART_SECTIONS = [["shown", "Shown"], ["collapsed", "Collapsed"], ["hidden", "Hidden"]];
const partChoices = (p) => (p.kind === "section" ? PART_SECTIONS : p.choices || []);
let themeParts = {}, previewParts = false;
function setThemeParts(values, preview) {
  themeParts = values; previewParts = preview; partsOf = undefined;
}
const partDefault = (p) => themeParts[p.id] ?? p.default ?? (!p.kind ? true : p.kind === "section" ? "shown" : null);
const PART_FONT = /^(?:[-\w][-\w ]*|"[-\w][-\w ]*"|'[-\w][-\w ]*')(?:\s*,\s*(?:[-\w][-\w ]*|"[-\w][-\w ]*"|'[-\w][-\w ]*'))*$/;
// Whether a value is one this part takes, by the rules the command checks it with (src/look.rs).
function partFits(p, value) {
  if (!p.kind) return typeof value === "boolean";
  if (p.kind === "number") return Number.isInteger(value) && value >= p.min && value <= p.max;
  if (typeof value !== "string") return false;
  if (p.kind === "color") return /^#(?:[0-9a-f]{6}|[0-9a-f]{8})$/i.test(value);
  if (p.kind === "font") return value.length <= 160 && PART_FONT.test(value.trim());
  if (p.kind === "theme") return !!value.trim();
  return partChoices(p).some(([key]) => key === value);
}
const partKept = (p) => (p.at ? state.look?.[p.at] : state.look?.parts?.[p.id]);
function partValue(id) {
  const p = PARTS.get(id);
  if (!p) return undefined;
  const kept = previewParts && Object.hasOwn(themeParts, id) ? themeParts[id] : partKept(p);
  return !p.always && partFits(p, kept) ? kept : partDefault(p);
}
// Shown, or collapsed to its heading. A part the list does not have is shown.
const partOn = (id) => { const value = partValue(id); return value !== false && value !== "hidden"; };
const partChanged = (id) => { const p = PARTS.get(id); return !!p && partValue(id) !== partDefault(p); };
// Set parts, by id. One at its default is not kept, so it follows the default from then on. The
// command changes these and nothing else of the look; `look` is for one too old to know them.
function saveParts(values) {
  const look = { ...(state.look || {}) }, parts = { ...(look.parts || {}) }, set = {}, unset = [];
  for (const [id, value] of Object.entries(values)) {
    const p = PARTS.get(id);
    if (!p || p.always) continue;
    const home = p.at ? look : parts, key = p.at || id;
    if (value !== undefined && value !== partDefault(p) && partFits(p, value)) home[key] = set[id] = value;
    else { delete home[key]; unset.push(id); }
  }
  if (Object.keys(parts).length) look.parts = parts; else delete look.parts;
  state = { ...state, look };
  send("lookParts", { set, unset, look });
  if (typeof render === "function") render();
}
const savePart = (id, value) => saveParts({ [id]: value });
// Say which part a node is, for its style rule and for whoever looks for it.
function asPart(id, node) {
  if (node && id) node.dataset.part = node.dataset.part ? `${node.dataset.part} ${id}` : id;
  return node;
}
// A node of a part that is on, else nothing. For what must not be there at all, as in a menu.
const ifPart = (id, node) => (partOn(id) ? asPart(id, node) : null);

// Changes with every part that is set: what a drawn card is kept by (shell.js).
let partsOf, partsText = "";
function partsSig() {
  if (partsOf !== state.look) { partsOf = state.look; partsText = JSON.stringify([state.look?.parts ?? null, themeParts, previewParts]); }
  return partsText;
}

// One rule for each part that is off, so that a selector an editor does not know loses only its own.
const partsOff = () => PART_LIST.parts.filter((p) => !p.always && !p.at && (!p.kind || p.kind === "section") && !partOn(p.id));
const partWhere = (p) => p.css || `[data-part~="${p.id}"]`;
const partRules = () => partsOff().map((p) => `${partWhere(p)} { ${p.rule || "display: none !important"} }`);
// What the parts that are off hide, for a theme's design to hide it too (design.js).
const partsHidden = () => partsOff().filter((p) => !p.rule).map(partWhere);
let partSheet = null, partsDrawn;
function applyParts() {
  const now = partsSig() + (state.look?.motion === false ? "|still" : "");
  if (now === partsDrawn) return;
  partsDrawn = now;
  if (!partSheet && typeof CSSStyleSheet === "function" && Array.isArray(document.adoptedStyleSheets)) {
    partSheet = new CSSStyleSheet();
    document.adoptedStyleSheets = [...document.adoptedStyleSheets, partSheet];
  }
  partSheet?.replaceSync(partRules().join("\n"));
  boardRoot.dataset.cardSize = partValue("card.size") || "normal";
  // Sizes and colors that are a style variable of their own. The rest go through the theme (theme.js).
  for (const p of PART_LIST.parts) {
    if (!p.var) continue;
    const value = partValue(p.id), on = value !== null && value !== undefined;
    if (on) document.body.style.setProperty(p.var, value + (p.unit || "")); else document.body.style.removeProperty(p.var);
    if (p.flag) { if (on) document.body.dataset[p.flag] = "1"; else delete document.body.dataset[p.flag]; }
  }
}
// The parts without those a saved theme now sets itself (theme.js).
function partsBeside(properties) {
  const parts = { ...(state.look?.parts || {}) };
  for (const p of PART_LIST.parts) if ((p.theme && p.theme in properties) || Object.hasOwn(properties, "part." + p.id)) delete parts[p.id];
  return parts;
}
// The values set for a theme's own properties, which go before the theme's.
function partTheme() {
  const out = {};
  for (const p of PART_LIST.parts) if (p.theme) { const value = partValue(p.id); if (value !== null && value !== undefined && value !== "") out[p.theme] = value; }
  return out;
}

// Earlier versions kept some of these for one board. The first board opened gives them to the look,
// unless it has its own by then, and forgets them.
const BOARD_PREF_PARTS = { "card-size": (v) => ({ "card.size": v }), "title-field": (v) => ({ "new.title": v }),
  "card-parts": (v) => {
    const names = { prompts: ["open.turns", "open.prompt"], work: ["open.work"], checks: ["open.checks"], subtasks: ["open.subtasks"], activity: ["open.activity"],
      timeline: ["open.timeline"], screen: ["open.screen"], todos: ["open.todos"], details: ["open.details"] };
    return Object.fromEntries(Object.entries(v && typeof v === "object" ? v : {}).flatMap(([part, how]) => (names[part] || []).map((id) => [id, how])));
  } };
let lookArrived = false;
function takeBoardParts() {
  if (!lookArrived) return;
  const values = {}, prefs = { ...(state.prefs || {}) };
  for (const [name, read] of Object.entries(BOARD_PREF_PARTS)) {
    if (typeof prefs["ui." + name] !== "string") continue;
    for (const [id, value] of Object.entries(read(boardPref(name, null)))) {
      const p = PARTS.get(id);
      if (p && partKept(p) === undefined && partFits(p, value) && value !== partDefault(p)) values[id] = value;
    }
    delete prefs["ui." + name];
    send("pref", { key: "ui." + name, clear: true });
  }
  state = { ...state, prefs };
  if (Object.keys(values).length) saveParts(values);
}
