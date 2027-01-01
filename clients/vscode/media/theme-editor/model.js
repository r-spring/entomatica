// The theme being made in the theme editor: what it holds, how each change is kept, undone and saved. It draws
// nothing. `Design` is design.js, `Theme` the board's own theme code (theme.js) and `list` its parts (parts.json).
//
// A draft is { id, name, properties, design }: id is that of the saved theme it changes, or "" for a new one. What a
// row of Settings also shows, hides or sizes is kept in properties under that row's name, all else in the design.
// A value set in Settings goes before a theme, so saving takes away the values of the rows this theme sets itself.
(function (root) {
  const HISTORY = 200, FILE_LIMIT = 64 * 1024;
  function createThemeModel({ Design, Theme, list, changed = () => {} }) {
    const parts = new Map(list.parts.map((p) => [p.id, p])), { copy } = Design, text = (v) => JSON.stringify(v);
    let look = {}, draft = null, saved = "", undo = [], redo = [], merging = "";
    const blank = (name) => ({ id: "", name, properties: {}, design: { elements: {}, place: {} } });
    const whole = (d) => ({ id: d.id || "", name: d.name, properties: { ...d.properties }, design: { ...(d.design?.base ? { base: d.design.base } : {}), elements: copy(d.design?.elements || {}), place: copy(d.design?.place || {}) } });
    const shallowDraft = (d) => ({ ...d, properties: { ...d.properties }, design: { ...(d.design?.base ? { base: d.design.base } : {}), elements: { ...d.design?.elements }, place: { ...d.design?.place } } });
    const sameMap = (a, b) => {
      if (a === b) return true;
      const ka = Object.keys(a), kb = Object.keys(b);
      if (ka.length !== kb.length) return false;
      for (const k of ka) { if (!Object.hasOwn(b, k)) return false; if (a[k] !== b[k] && text(a[k]) !== text(b[k])) return false; }
      return true;
    };
    const sameDraft = (a, b) => a.id === b.id && a.name === b.name && a.design.base === b.design.base
      && sameMap(a.properties, b.properties) && sameMap(a.design.elements, b.design.elements) && sameMap(a.design.place, b.design.place);
    const rowOf = (id) => Theme.readThemes(look).find((r) => r.id === id);
    const asSaved = (row) => whole({ id: row.id, ...row.theme, design: Theme.designOf(look, row.id) });
    function open(next, was) { draft = whole(next); saved = was ?? text(draft); undo = []; redo = []; merging = ""; changed(); }

    // A saved theme by "theme:" and its id, or a new one that starts from a built-in palette ("" is VS Code's colors).
    function start(choice) {
      const row = String(choice).startsWith("theme:") && rowOf(choice.slice(6));
      if (row) return open(asSaved(row));
      const next = blank(Theme.freeName(look, "My theme"));
      if (Theme.isPalette(choice)) next.design.base = choice;
      return open(next);
    }
    // A template can be picked again, so only ask to keep it after an edit. Imports and duplicates start unsaved.
    const adopt = (d, { template = false } = {}) => open({ ...d, id: "", name: Theme.freeName(look, d.name) }, template ? undefined : "");
    // One that was being made when the editor closed. What it changed may be gone by now.
    function restore(kept) {
      let read;
      try { read = Theme.readFile(text(Theme.fileOf({ ...kept, name: String(kept.name || "").trim() || "My theme" }))); } catch { return false; }
      const row = rowOf(kept.id);
      open({ ...read, id: row ? row.id : "" }, row ? text(asSaved(row)) : "");
      return true;
    }
    const dirty = () => !!draft && text(draft) !== saved;
    // The look as the board has it now. A theme with no change of its own follows what another board made of it.
    function takeLook(next) {
      look = next && typeof next === "object" ? next : {};
      if (!draft) return;
      const row = draft.id && rowOf(draft.id);
      if (draft.id && !row) { draft = { ...draft, id: "" }; saved = ""; }
      else if (row && !dirty() && text(asSaved(row)) !== saved) { start("theme:" + row.id); return; }
      changed();
    }

    // Changes with the same `merge`, one after the other, are undone as one: a drag, or a slider.
    function change(fn, merge = "") {
      const next = shallowDraft(draft);
      fn(next);
      if (sameDraft(next, draft)) return false;
      if (!merge || merge !== merging) { undo.push(draft); if (undo.length > HISTORY) undo.shift(); }
      merging = merge; redo = []; draft = next;
      changed();
      return true;
    }
    const settle = () => { merging = ""; };
    // The id stays what it is: a theme saved since is still that theme.
    function step(from, to) { if (!from.length) return false; to.push(draft); draft = { ...from.pop(), id: draft.id }; merging = ""; changed(); return true; }
    const baseProps = (d = draft) => (d.design.base ? { ...Theme.source({ palette: d.design.base }, "light")[0], ...Theme.source({ palette: d.design.base }, "dark")[0] } : {});
    // Settings without the rows this theme sets itself.
    function beside(d = draft) {
      const sets = { ...baseProps(d), ...d.properties }, kept = { ...(look.parts || {}) };
      for (const p of list.parts) if ((p.theme && p.theme in sets) || Object.hasOwn(sets, "part." + p.id)) delete kept[p.id];
      return kept;
    }

    // ---- One part -----------------------------------------------------------------------------------
    const keyOf = (id, state) => (state ? `${id}:${state}` : id);
    // The property a size with a row in Settings is kept as.
    function linkOf(id, prop) {
      const row = parts.get(Design.get(id)?.links?.[prop]);
      return row ? { key: row.theme || "part." + row.id, row } : null;
    }
    const allows = (id, prop, state = "") => { const e = Design.get(id); return !!e && (state ? e.states.includes(state) && Design.canState(e, prop) : e.can.has(prop) || !!linkOf(id, prop)); };
    function spec(id, prop) {
      const link = linkOf(id, prop), own = Design.PROPS[prop];
      return link ? { ...own, min: link.row.min, max: link.row.max } : own;
    }
    function value(id, prop, state = "") {
      const link = !state && linkOf(id, prop);
      return link ? draft.properties[link.key] : draft.design.elements[keyOf(id, state)]?.[prop];
    }
    function put(d, id, prop, v, state) {
      const link = !state && linkOf(id, prop), key = keyOf(id, state);
      if (link) { if (v === undefined) delete d.properties[link.key]; else d.properties[link.key] = v; return; }
      const own = { ...d.design.elements[key] };
      if (v === undefined) delete own[prop]; else own[prop] = v;
      if (Object.keys(own).length) d.design.elements[key] = own; else delete d.design.elements[key];
    }
    // Sets some of what a part has. A number out of range goes to the nearest that is in it.
    function set(id, values, { state = "", merge = "" } = {}) {
      return change((d) => {
        for (const [prop, given] of Object.entries(values)) {
          if (!allows(id, prop, state)) continue;
          const s = spec(id, prop), v = given !== undefined && s.kind === "int" ? Math.max(s.min, Math.min(s.max, Math.round(given))) : given;
          if (v === undefined || (s.kind === "int" ? Number.isFinite(v) : s.ok(v))) put(d, id, prop, v, state);
        }
      }, merge);
    }
    const rowKey = (id) => { const e = Design.get(id); return e?.part ? "part." + e.part : ""; };
    // Why a part cannot be turned off, or nothing.
    function kept(id) {
      const e = Design.get(id), key = rowKey(id);
      if (e.keep) return e.keep;
      if (key ? !Object.hasOwn(Theme.CONTROLS, key) : !e.can.has("off")) return "It changes how a task is started, so only Settings turns it off.";
      return "";
    }
    const onAs = (row) => (row.kind === "section" ? ["shown", "hidden"] : ["on", "off"]);
    const inSettings = (row) => { const v = look.parts?.[row.id] ?? row.default ?? true; return v !== false && v !== "hidden"; };
    function shown(id) {
      const e = Design.get(id), key = rowKey(id);
      if (!key) return !draft.design.elements[id]?.off;
      const own = draft.properties[key];
      return own === undefined ? inSettings(parts.get(e.part)) : own !== "off" && own !== "hidden";
    }
    function show(id, on) {
      if (kept(id) || shown(id) === on) return false;
      const e = Design.get(id), key = rowKey(id);
      return change((d) => {
        if (!key) return put(d, id, "off", on ? undefined : true, "");
        const row = parts.get(e.part), [yes, no] = onAs(row);
        // Said by the theme only when it differs from what it would be without a word.
        if (on === inSettings(row)) delete d.properties[key]; else d.properties[key] = on ? yes : no;
      });
    }
    const keysOf = (id) => [id, ...Design.get(id).states.map((s) => keyOf(id, s))];
    const linkKeys = (id) => Object.keys(Design.get(id).links || {}).map((prop) => linkOf(id, prop)?.key).filter(Boolean);
    const touched = (id) => keysOf(id).some((k) => draft.design.elements[k]) || [rowKey(id), ...linkKeys(id)].some((k) => k && Object.hasOwn(draft.properties, k));
    const reset = (id) => change((d) => { for (const k of keysOf(id)) delete d.design.elements[k]; for (const k of [rowKey(id), ...linkKeys(id)]) delete d.properties[k]; });

    // ---- Places and the whole board -----------------------------------------------------------------
    const place = (pid) => Design.placeOf(draft.design, pid);
    const move = (pid, item, to) => change((d) => {
      const next = Design.move(pid, d.design.place[pid], item, to), usual = Design.fullPlace(Design.PLACES[pid], Design.PLACES[pid].usual);
      if (Design.same(next, usual)) delete d.design.place[pid]; else d.design.place[pid] = next;
    });
    const unplace = (pid) => change((d) => { delete d.design.place[pid]; });
    const setBoard = (key, v, merge = "") => {
      if (v !== undefined && Theme.propertyError(v, Theme.CONTROLS[key])) return false;
      return change((d) => { if (v === undefined) delete d.properties[key]; else d.properties[key] = v; }, merge);
    };
    const setBase = (base) => change((d) => { if (Theme.isPalette(base)) d.design.base = base; else delete d.design.base; });
    // A saved theme may still have rules of the Appearance dialog, by selector. They are kept, or cleared all at once.
    const older = () => Object.keys(draft.properties).filter((k) => k.startsWith("style."));
    const clearOlder = () => change((d) => { for (const k of older()) delete d.properties[k]; });
    // Without a check: a name half typed is not wrong yet. Saving is where it must be right.
    const rename = (name) => change((d) => { d.name = name; }, "name");

    // ---- The board drawn with it, and the look once it is saved -------------------------------------
    function preview(layout) {
      const { id: _id, name: _name, ...rest } = draft;
      return { ...look, layout, palette: "theme:draft", themes: [{ id: "draft", theme: { version: 1, name: "Draft", properties: rest.properties } }], designs: { draft: rest.design }, parts: { ...beside(), "layout.tab": layout } };
    }
    function file() {
      const name = draft.name.trim();
      if (!name) throw new Error("Give the theme a name first.");
      if ([...name].length > Theme.NAME_LIMIT) throw new Error(`A theme's name has at most ${Theme.NAME_LIMIT} characters.`);
      const out = `${JSON.stringify(Theme.fileOf({ ...draft, name }), null, 2)}\n`;
      if (new TextEncoder().encode(out).length > FILE_LIMIT) throw new Error("This theme is larger than 64 KiB. Reset a few parts first.");
      return { name, text: out };
    }
    // Saves it, and gives the whole look with this theme in use. `layout` goes with it when it is given.
    function save(layout) {
      const { name } = file(), rows = Theme.readThemes(look);
      if (rows.some((r) => r.id !== draft.id && r.theme.name.toLowerCase() === name.toLowerCase())) throw new Error("Another saved theme has this name.");
      const id = draft.id || Theme.newId(rows), kept = beside(), next = { ...look, ...Theme.withTheme(look, id, { ...draft, name }), palette: "theme:" + id };
      if (Object.keys(kept).length) next.parts = kept; else delete next.parts;
      if (layout) next.layout = layout;
      look = next; draft = whole({ ...draft, id, name }); saved = text(draft); merging = "";
      changed();
      return next;
    }
    // Takes the saved theme away. A board that has it on follows VS Code again.
    function remove() {
      if (!draft.id) return null;
      const next = { ...look, ...Theme.withoutTheme(look, draft.id) };
      if (next.palette === "theme:" + draft.id) next.palette = "editor";
      look = next; start("");
      return next;
    }

    return {
      get draft() { return draft; }, get look() { return look; }, get canUndo() { return undo.length > 0; }, get canRedo() { return redo.length > 0; },
      start, adopt, restore, dirty, takeLook, settle, undo: () => step(undo, redo), redo: () => step(redo, undo), beside,
      allows, spec, value, set, kept, shown, show, touched, reset, place, move, unplace, setBoard, setBase, older, clearOlder, rename, preview, file, save, remove,
    };
  }
  if (typeof module === 'object' && module.exports) module.exports = { createThemeModel };
  else root.createThemeModel = createThemeModel;
})(typeof globalThis !== 'undefined' ? globalThis : this);
