// Portable workspace recipe editor (data only, never evaluated source).
// Adapted from r-spring/entomatical (development/entomatica at 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee,
// GNU GPL version 3 by its LICENSE file): media/board/workspaces/customize.js
// Changed: uses shared dialogBox() and el() helpers; header stands at top or bottom; order/reset hold dialog open.
const WorkspaceEditor = (() => {
  const sources = new Map(), statuses = ["needs-input", "review", "running", "queued", "done"];
  const choices = { font: ["system", "serif", "mono"], density: ["compact", "regular", "roomy"], navigation: ["top", "bottom", "left", "right"], inspector: ["right", "left", "wide"], composer: ["center", "right", "bottom"], sort: ["board", "title", "recent"] };
  const LAYOUT = { font: "Type", density: "Density", navigation: "Header", sort: "Task order", inspector: "Inspector", composer: "Composer" };
  const COLOR_LABELS = { "needs-input": "Needs you", ink: "Text", button: "Button text" };
  let currentSource;
  const receive = ({ workspace, files }) => { if (files) sources.set(workspace, files); if (currentSource?.id === workspace) currentSource.show(files); };
  const display = (s) => s[0].toUpperCase() + s.slice(1);
  const base = (d) => ({
    version: 1, base: d.id, name: d.name, colors: { ...d.colors }, textSize: 15, font: "system", density: "regular",
    navigation: "top", inspector: "right", composer: "center", sort: "board", order: [...statuses], toolbar: ["search", "customize", "create", "tools"],
    keys: { previous: "[", next: "]", search: "/", open: "o", create: "n", customize: "c" },
    options: Object.fromEntries(Object.entries(d.options || {}).map(([k, o]) => [k, o.values[0]])), ...structuredClone(d.defaults || {}),
  });
  const exact = (a, ks, lbl) => { if (!Array.isArray(a) || a.length !== ks.length || ks.some((k) => !a.includes(k))) throw Error(`${lbl} needs one of each of ${ks.join(", ")}.`); };
  function validate(d, p) {
    const exp = base(d), chk = (ok, msg) => { if (!ok) throw Error(msg); };
    chk(p && p.base === d.id && p.version === 1, `Use a version 1 recipe for ${d.name}.`);
    exact(Object.keys(p), Object.keys(exp), "Theme recipe");
    chk(typeof p.name === "string" && p.name.trim() && p.name.length <= 20, "Use a theme name of 1 to 20 characters.");
    chk(Number.isInteger(p.textSize) && p.textSize >= 13 && p.textSize <= 21, "Text size must be between 13 and 21.");
    for (const [k, vals] of Object.entries(choices)) chk(vals.includes(p[k]), `${k} must be one of ${vals.join(", ")}.`);
    for (const k of ["colors", "keys", "options"]) exact(Object.keys(p[k] || {}), Object.keys(exp[k]), k);
    for (const k of ["order", "toolbar"]) exact(p[k], exp[k], k);
    for (const [k, v] of Object.entries(p.colors)) chk(typeof v === "string" && /^#[0-9a-f]{6}$/i.test(v), `${k} needs a color like #21d4c5.`);
    for (const [k, v] of Object.entries(p.options)) chk(d.options[k].values.includes(v), `Check the value of ${k}.`);
    const ks = Object.values(p.keys);
    chk(new Set(ks).size === ks.length && !ks.some((v) => typeof v !== "string" || !/^[a-z,./;[\]\-=]$/.test(v) || "jkp".includes(v)), "Choose different lowercase keys or punctuation. J, K and P are reserved.");
    return p;
  }
  const resolve = (d, p) => { if (p) try { const r = validate(d, structuredClone(p)); if (r.navigation !== "bottom") r.navigation = "top"; return r; } catch { /* fallback */ } return base(d); };

  function open(ui) {
    const { box, text, btn, tool, icon, def, root } = ui;
    let draft = structuredClone(ui.profile), tab = "edit", applied = false;
    const toolbar = box("ws-edit-tabs"), body = box("ws-edit-body"), note = el("div", { role: "alert", cls: "ws-error", hidden: true });
    const json = el("textarea", { cls: "ws-json", spellcheck: false, ariaLabel: "Theme JSON", wrap: "off" }), status = el("span", { role: "status" });
    const fail = (e) => { note.hidden = false; note.textContent = e.message; };
    const sample = (p) => { for (const [k, v] of Object.entries(p.colors)) root.style.setProperty(`--w-${k}`, v); root.style.setProperty("--w-size", `${p.textSize}px`); };
    const label = (word, ctrl) => el("label", {}, el("span", { text: word }), ctrl);
    const select = (word, key, items, target = draft) => label(word, el("select", { ariaLabel: word, onchange: (e) => { target[key] = e.target.value; } }, items.map((v) => el("option", { value: v, text: display(v), selected: target[key] === v }))));
    const read = () => { try { if (tab === "code") draft = validate(def, JSON.parse(json.value)); note.hidden = true; return true; } catch (e) { fail(e); return false; } };
    const copy = (v) => { if (typeof window.entomaticaSampleCopy === "function") window.entomaticaSampleCopy(v, status); else { send("copyText", { text: v }); setText(status, "Copy requested"); } };

    function showSources() {
      const show = (files) => {
        if (tab !== "source") return;
        if (!files) { body.replaceChildren(text("", "Source files unavailable.", "p")); return; }
        const code = el("textarea", { cls: "ws-json", readOnly: true, ariaLabel: "Source", wrap: "off" });
        const sel = el("select", { ariaLabel: "Theme source", onchange: () => { code.value = files[sel.value] || ""; code.scrollTop = code.scrollLeft = 0; } }, Object.keys(files).map((k) => el("option", { text: k })));
        sel.onchange();
        body.replaceChildren(box("ws-tools-title", sel, btn("Author guide", () => { sel.value = "Author guide"; sel.onchange(); code.focus(); }), btn("Copy", () => copy(code.value))), code);
      };
      const files = sources.get(def.id);
      if (files) return show(files);
      currentSource = { id: def.id, show }; body.replaceChildren(text("", "Loading source files…", "p")); send("workspaceSources", { workspace: def.id });
    }
    function orderControls(title, items, names) {
      const group = box("ws-order");
      const list = () => group.replaceChildren(...items.map((key, i) => {
        const word = names[key] || display(key);
        const move = (dir) => {
          const target = i + dir; items.splice(i, 1); items.splice(target, 0, key); holdDialog(dlg); list();
          const bs = group.children[target].querySelectorAll("button"), pref = bs[dir < 0 ? 0 : 1];
          (pref.disabled ? bs[dir < 0 ? 1 : 0] : pref).focus();
        };
        return box("ws-order-entry", el("span", { text: word }), Object.assign(tool(`Move earlier · ${word}`, icon("left"), () => move(-1)), { disabled: i === 0 }), Object.assign(tool(`Move later · ${word}`, icon("right"), () => move(1)), { disabled: i === items.length - 1 }));
      }));
      list(); return box("", text("ws-kicker", title, "h3"), group);
    }
    function draw() {
      toolbar.replaceChildren(...[["edit", "Appearance & layout"], ["code", "Theme JSON"], ["controls", "Controls"], ["source", "Source files"]].map(([id, lbl]) => {
        const b = btn(lbl, () => { if (!read()) return; tab = id; draw(); toolbar.querySelector('[aria-pressed="true"]')?.focus(); });
        b.setAttribute("aria-pressed", String(id === tab)); return b;
      }));
      setText(status, ""); body.scrollTop = 0;
      if (tab === "code") { json.value = JSON.stringify(draft, null, 2); body.replaceChildren(text("", "Use the same base workspace. Change colors, controls, order and keyboard shortcuts here.", "p"), json, btn("Copy theme code", () => copy(json.value))); return; }
      if (tab === "source") return showSources();
      if (tab === "controls") {
        body.replaceChildren(box("ws-edit-grid", orderControls("Toolbar order", draft.toolbar, {}), orderControls("Status order", draft.order, ui.names)),
          text("ws-kicker", "Keyboard shortcuts", "h3"), box("ws-edit-grid ws-bindings", Object.entries(draft.keys).map(([k, value]) => label(display(k), el("input", { type: "text", value, maxLength: 1, spellcheck: false, autocapitalize: "off", onfocus: (e) => e.target.select(), oninput: (e) => { draft.keys[k] = e.target.value.toLowerCase(); } })))));
        return;
      }
      body.replaceChildren(
        box("ws-edit-grid", label("Theme name", el("input", { type: "text", value: draft.name, maxLength: 20, oninput: (e) => { draft.name = e.target.value; } })),
          label("Text size", el("input", { type: "number", min: 13, max: 21, value: draft.textSize, oninput: (e) => { draft.textSize = e.target.valueAsNumber; if (e.target.validity.valid && draft.textSize) sample(draft); } }))),
        text("ws-kicker", "Colors", "h3"), box("ws-swatches", Object.entries(draft.colors).map(([k, v]) => label(COLOR_LABELS[k] || display(k), el("input", { type: "color", value: v, oninput: (e) => { draft.colors[k] = e.target.value; sample(draft); } })))),
        text("ws-kicker", "Layout", "h3"), box("ws-edit-grid", Object.entries(LAYOUT).map(([k, v]) => select(v, k, k === "navigation" ? ["top", "bottom"] : choices[k])), Object.entries(def.options || {}).map(([k, o]) => select(o.label, k, o.values, draft.options))));
    }
    const d = dialogBox("ws-dialog ws-editor", `Customize ${def.name}`, [toolbar, body, note, box("ws-edit-actions",
      btn("Restore defaults", () => { holdDialog(d.dlg); draft = base(def); note.hidden = true; sample(draft); tab = "edit"; draw(); }), status, btn("Cancel", () => d.close()),
      btn("Apply changes", () => { if (!read()) return; try { validate(def, draft); } catch (e) { fail(e); return; } applied = true; d.close(); Entomatica.updateProfile(def.id, draft); announce("Theme applied"); }, "ws-primary"))],
    { onClose: () => { if (currentSource?.id === def.id) currentSource = null; if (!applied && root.dataset.workspace === def.id) sample(ui.profile); d.dlg.remove(); if (document.activeElement === document.body) firstShown(".ws-custom, [data-focus-key=ws-tools]")?.focus(); } });
    const dlg = d.dlg; draw(); d.open();
  }
  return { open, receive, resolve, validate, base };
})();
