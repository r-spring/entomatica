/*
 * Adapted from Robert's own Entomatical board (r-spring/entomatical, the reference snapshot in this repository, imported
 * from development/entomatica at 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee, GNU GPL version 3 by its LICENSE file):
 *   src/appearance.ts (colour presets, resolveAppearance)
 *   src/board-theme.ts (HARBOUR, validateBoardTheme, resolveBoardTheme, currentThemeSeed, THEME_COLOR_TOKENS)
 *   media/board/theme.schema.json (the theme controls, embedded below)
 *   media/board/theme-editor.js (the Appearance dialog)
 *   media/board/ui.js (applyAppearance, applyAgentColors)
 * Changed: the host's theme resolution, validation and library run in the page over the look store, Harbour and the
 * colour presets are built-in palettes, and the dialog gains a Board group for animations and optional marks. A click
 * elsewhere on the board closes the dialog while it holds no theme that is not in use (layer).
 */
const BoardTheme = (() => {
  const HEX = "^#(?:[0-9a-fA-F]{6}|[0-9a-fA-F]{8})$";
  const FONT_NAME = `(?:[-A-Za-z0-9][ A-Za-z0-9_-]*|"[-A-Za-z0-9][ A-Za-z0-9_-]*"|'[-A-Za-z0-9][ A-Za-z0-9_-]*')`;
  const FONT = `^${FONT_NAME}(?: *, *${FONT_NAME})*$`;
  const NAME_PATTERN = "^(?!\\s*$)[^\\u0000-\\u001F\\u007F]+$", NAME_LIMIT = 80, VERSION = 1, FILE_LIMIT = 64 * 1024;
  const G_COLORS = "Colors", G_BORDERS = "Borders and corners", G_STATES = "Interactive states", G_STATUS = "Status and provider colors", G_TYPE = "Typography and spacing";
  const color = (title, group) => ({ title, "x-group": group, type: "string", pattern: HEX, "x-control": "color" });
  const int = (title, group, minimum, maximum) => ({ title, "x-group": group, type: "integer", minimum, maximum });
  const font = (title) => ({ title, "x-group": G_TYPE, type: "string", pattern: FONT, maxLength: 160, "x-control": "font" });
  // theme.schema.json properties.properties, in the schema's order: it sets the order of the groups and their fields.
  const CONTROLS = {
    boardBackground: color("Board background", G_COLORS), columnBackground: color("Column background", G_COLORS),
    cardBackground: color("Card background", G_COLORS), popupBackground: color("Pop-up and settings background", G_COLORS),
    inputBackground: color("Field background", G_COLORS), text: color("Text", G_COLORS), mutedText: color("Secondary text", G_COLORS),
    titleText: color("Titles", G_COLORS), link: color("Links", G_COLORS),
    border: color("Border color", G_BORDERS), borderWidth: int("Border width (px)", G_BORDERS, 0, 4), cornerRadius: int("Corner radius (px)", G_BORDERS, 0, 24),
    accent: color("Primary button", G_STATES), accentText: color("Primary button text", G_STATES), accentHover: color("Primary button hover", G_STATES),
    hoverBackground: color("Hover background", G_STATES), selectionBackground: color("Selection background", G_STATES),
    focus: color("Focus outline", G_STATES), error: color("Errors and destructive actions", G_STATES),
    needsYou: color("Needs you color", G_STATUS), review: color("Review color", G_STATUS), running: color("Running color", G_STATUS),
    queued: color("Queued color", G_STATUS), done: color("Done color", G_STATUS), claude: color("Claude color", G_STATUS),
    codex: color("Codex color", G_STATUS), grok: color("Grok color", G_STATUS), antigravity: color("Antigravity color", G_STATUS),
    fontFamily: font("Board font stack"), monoFontFamily: font("Monospace font stack"), scale: int("Board scale (%)", G_TYPE, 50, 250),
    density: { title: "Density", "x-group": G_TYPE, type: "string", enum: ["compact", "comfortable", "spacious"] },
    composerWidth: int("Composer width (px)", G_TYPE, 360, 2000),
    statusStripeWidth: int("Status stripe width (px)", G_BORDERS, 0, 12), providerEdgeWidth: int("Provider stripe width (px)", G_BORDERS, 0, 8),
    needsYouTint: int("Needs you tint (%)", G_STATUS, 0, 60),
  };

  const harbourBase = { density: "comfortable", scale: 105, statusStripeWidth: 4, providerEdgeWidth: 0, needsYouTint: 6, cornerRadius: 6, borderWidth: 1 };
  const HARBOUR = {
    dark: { ...harbourBase, boardBackground: "#10171F", columnBackground: "#10171F", cardBackground: "#1B2632", popupBackground: "#202E3B",
      inputBackground: "#111C26", text: "#E0E8F0", mutedText: "#B4C4D4", titleText: "#F5F8FC", link: "#9CD5FF", border: "#566B7D",
      accent: "#9DDCF8", accentText: "#0C2332", accentHover: "#BBE7FB", hoverBackground: "#273947", selectionBackground: "#294658",
      focus: "#E2BCFF", error: "#FFA69C", needsYou: "#FFCF74", review: "#73DDC5", running: "#93C9FF", queued: "#BECADB", done: "#ADBEBC",
      claude: "#E8BDAB", codex: "#AECDF0", grok: "#AED8B8", antigravity: "#CDBEEE" },
    light: { ...harbourBase, boardBackground: "#EDF2F6", columnBackground: "#EDF2F6", cardBackground: "#FFFFFF", popupBackground: "#FFFFFF",
      inputBackground: "#F6F9FC", text: "#243844", mutedText: "#495C6D", titleText: "#132533", link: "#005E90", border: "#8799A7",
      accent: "#075779", accentText: "#FFFFFF", accentHover: "#084562", hoverBackground: "#E6EFF5", selectionBackground: "#D6E9F4",
      focus: "#7025A3", error: "#A62328", needsYou: "#814400", review: "#006250", running: "#185995", queued: "#4B6075", done: "#455F5C",
      claude: "#82452D", codex: "#335B83", grok: "#31654A", antigravity: "#654983" },
  };
  // appearance.ts COLOR_PRESETS: status and agent colours only, over the editor's own surfaces.
  const PRESETS = {
    vivid: { dark: { needsYou: "#ff8c1a", review: "#3ddc84", running: "#3d9bff", queued: "#9aa4b2", done: "#6b7280", claude: "#ff7a45", codex: "#2f9bff", grok: "#22c55e", antigravity: "#c084fc" },
      light: { needsYou: "#c2410c", review: "#15803d", running: "#1d4ed8", queued: "#6b7280", done: "#9ca3af", claude: "#c2410c", codex: "#0369a1", grok: "#15803d", antigravity: "#7e22ce" } },
    soft: { dark: { needsYou: "#f4b183", review: "#a8d5ba", running: "#9cc3f5", queued: "#b8bcc4", done: "#7d838c", claude: "#f0a58a", codex: "#93c5fd", grok: "#a7d7b0", antigravity: "#d4bff9" },
      light: { needsYou: "#b4622d", review: "#3f7f55", running: "#3b6fb6", queued: "#7b8089", done: "#a1a6ad", claude: "#b5603f", codex: "#3a73b0", grok: "#3f7f55", antigravity: "#7c5cb8" } },
    colorblind: { dark: { needsYou: "#e69f00", review: "#009e73", running: "#56b4e9", queued: "#999999", done: "#6e6e6e", claude: "#d55e00", codex: "#4a9fe0", grok: "#f0e442", antigravity: "#cc79a7" },
      light: { needsYou: "#b86e00", review: "#007a5a", running: "#0072b2", queued: "#6e6e6e", done: "#9a9a9a", claude: "#b84a00", codex: "#005a8c", grok: "#8a7f00", antigravity: "#a8558a" } },
    mono: { dark: { needsYou: "#f5f5f5", review: "#c8c8c8", running: "#a8a8a8", queued: "#808080", done: "#5c5c5c", claude: "#d0d0d0", codex: "#b0b0b0", grok: "#909090", antigravity: "#707070" },
      light: { needsYou: "#111111", review: "#333333", running: "#555555", queued: "#777777", done: "#9a9a9a", claude: "#222222", codex: "#444444", grok: "#666666", antigravity: "#888888" } },
  };
  const PALETTES = [["editor", "Follow VS Code"], ["harbour", "Harbour · Auto"], ["harbour-dark", "Harbour Dark"], ["harbour-light", "Harbour Light"],
    ["vivid", "Vivid"], ["soft", "Soft"], ["colorblind", "Color-blind safe"], ["mono", "Monochrome"]];
  const AGENTS = ["claude", "codex", "grok", "antigravity"];
  const SHOW_PARTS = [
    ["ages", "Ages", "Show how long ago each card changed, on tiles and rows."],
    ["providerBadges", "Agent badges", "Show the agent's initial badge in a small colored box before the agent's name on cards."],
    ["providerStrip", "Usage pills", "Show each agent's usage meter pill in the top bar. Off: only the All accounts button stays there."],
    ["agentKey", "Agent key", "Show the agent color key in the New task pop-up."],
  ];

  // The appearance.ts rows a theme property reaches. Colours: [property, vars, derive, flag].
  const COLOR_VARS = [
    ["needsYou", ["--needs", "--status-needs-input"]], ["review", ["--review", "--status-review"]], ["running", ["--running", "--status-running"]],
    ["queued", ["--queued", "--status-queued"]], ["done", ["--done", "--status-done"]],
    ["accent", ["--btn", "--accent"], { "--btn-hover": "color-mix(in srgb, $ 85%, var(--strong))" }, "accent"],
    ["accentText", ["--btn-fg"], null, "accentText"], ["boardBackground", ["--side", "--editor"]],
    ["cardBackground", ["--card-side", "--card-ed"]], ["popupBackground", ["--raise"]],
    ["border", ["--hair", "--line"], { "--hair2": "color-mix(in srgb, $ 70%, var(--fg))", "--sec-b": "color-mix(in srgb, $ 80%, var(--fg))" }],
    ["text", ["--text", "--fg"], null, "text"], ["mutedText", ["--text-muted", "--muted"]], ["titleText", ["--strong"]],
    ["link", ["--link"], null, "link"], ["focus", ["--focus"], { "--selbg": "color-mix(in srgb, $ 16%, transparent)" }, "focus"],
    ["error", ["--err"], null, "error"],
  ];
  // Numbers: [property, default, var, unit, data flag]. A value equal to the default sets nothing.
  const NUMBERS = [["composerWidth", 740, "--composer-w", "px", "composer"], ["cornerRadius", 6, "--r-card", "px", "radius"],
    ["statusStripeWidth", 3, "--stripe-w", "px", "stripe"], ["providerEdgeWidth", 2, "--edge-h", "px", "edge"],
    ["needsYouTint", 8, "--needs-tint", "%", "tint"], ["scale", 100, "--ui-scale", "", "scale"]];
  const FONTS = [["fontFamily", "--font-ui", "font"], ["monoFontFamily", "--font-mono"]];
  const EXTRA = { columnBackground: "--theme-column", inputBackground: "--input", accentHover: "--btn-hover", hoverBackground: "--theme-hover", selectionBackground: "--selbg" };
  const TOKENS = {
    boardBackground: "--bg", columnBackground: "--bg", cardBackground: "--card", popupBackground: "--raise", inputBackground: "--input",
    text: "--fg", mutedText: "--muted", titleText: "--strong", border: "--hair", accent: "--btn", accentText: "--btn-fg", accentHover: "--btn-hover",
    hoverBackground: "--sec", selectionBackground: "--selbg", focus: "--focus", link: "--link", error: "--err",
    needsYou: "--needs", review: "--review", running: "--running", queued: "--queued", done: "--done",
    claude: "--claude-color", codex: "--codex-color", grok: "--grok-color", antigravity: "--antigravity-color",
  };

  const record = (v) => !!v && typeof v === "object" && !Array.isArray(v);
  const compiled = new Map();
  const matches = (v, pattern) => {
    if (!compiled.has(pattern)) compiled.set(pattern, new RegExp(pattern));
    return compiled.get(pattern).exec(v)?.[0] === v;
  };
  function propertyError(value, c) {
    if (c.type === "integer") {
      if (typeof value !== "number" || !Number.isInteger(value) || value < c.minimum || value > c.maximum) return `use a whole number from ${c.minimum} to ${c.maximum}.`;
    } else if (c.enum) {
      if (typeof value !== "string" || !c.enum.includes(value)) return `choose ${c.enum.join(", ")}.`;
    } else if (typeof value !== "string" || (c.maxLength && value.length > c.maxLength) || !matches(value, c.pattern)) {
      return c["x-control"] === "color" ? "use #RRGGBB or #RRGGBBAA." : `use a comma-separated font stack of up to ${c.maxLength} characters.`;
    }
  }
  function validate(value) {
    if (!record(value)) throw new Error("A theme file must contain a JSON object.");
    for (const key of Object.keys(value)) if (!["version", "name", "properties"].includes(key)) throw new Error(`${key}: unknown field.`);
    if (value.version !== VERSION) throw new Error(`version: expected ${VERSION}.`);
    const name = value.name;
    if (typeof name !== "string" || !matches(name, NAME_PATTERN) || [...name].length > NAME_LIMIT) throw new Error(`name: enter a theme name up to ${NAME_LIMIT} characters.`);
    if (!record(value.properties)) throw new Error("properties: use an object.");
    const properties = {};
    for (const [key, entry] of Object.entries(value.properties)) {
      if (!Object.hasOwn(CONTROLS, key)) throw new Error(`properties.${key}: unknown property.`);
      const error = propertyError(entry, CONTROLS[key]);
      if (error) throw new Error(`properties.${key}: ${error}`);
      properties[key] = entry;
    }
    return { version: VERSION, name: name.trim(), properties };
  }
  function readThemes(look) {
    const themes = [];
    for (const row of Array.isArray(look?.themes) ? look.themes : []) {
      if (!record(row) || typeof row.id !== "string" || !row.id.trim() || themes.some((t) => t.id === row.id)) continue;
      try { themes.push({ id: row.id, theme: validate(row.theme) }); } catch { /* malformed row */ }
    }
    return themes;
  }
  const choices = (look) => [...PALETTES, ...readThemes(look).map((r) => ["theme:" + r.id, r.theme.name])];
  const kind = () => (isHighContrast() ? "hc" : document.body.classList.contains("vscode-light") ? "light" : "dark");

  // A palette as [theme properties, whether it is a theme]. Presets and Follow VS Code are not themes (no data-board-theme).
  function source(look, k) {
    const p = typeof look?.palette === "string" ? look.palette : "editor";
    if (!p || p === "editor") return [{}, false];
    if (Object.hasOwn(PRESETS, p)) return [k === "hc" ? {} : PRESETS[p][k === "light" ? "light" : "dark"], false];
    const saved = p.startsWith("theme:") && readThemes(look).find((r) => r.id === p.slice(6));
    if (saved) return [saved.theme.properties, true];
    // A palette of another version, or a theme since deleted: the pickers say Follow VS Code, so it is drawn.
    if (!PALETTES.some(([v]) => v === p)) return [{}, false];
    return [HARBOUR[p === "harbour-light" || (p !== "harbour-dark" && k === "light") ? "light" : "dark"], true];
  }
  function resolveWith(props, k, theme, look) {
    const hc = k === "hc", colors = [], vars = {}, data = {}, agentColors = {};
    // High contrast keeps VS Code's colours and status stripe, for built-ins as for imported themes.
    const get = (key) => (hc && (CONTROLS[key]["x-control"] === "color" || key === "statusStripeWidth") ? undefined : props[key]);
    for (const [key, names, derive, flag] of COLOR_VARS) {
      const value = typeof get(key) === "string" ? get(key).trim() : "";
      if (value) colors.push({ value, vars: names, ...(derive ? { derive } : {}), ...(flag ? { flag } : {}) });
    }
    for (const [key, def, name, unit, flag] of NUMBERS) {
      const v = get(key), n = typeof v === "number" ? v : def;
      if ((key === "needsYouTint" && hc) || n === def) continue;
      vars[name] = key === "scale" ? String(n / 100) : `${n}${unit}`;
      data[flag] = key === "needsYouTint" && n === 0 ? "0" : "1";
    }
    if (vars["--r-card"]) { vars["--r-ctl"] = `${Math.round((props.cornerRadius * 2) / 3)}px`; vars["--r-pop"] = `${props.cornerRadius + 2}px`; }
    for (const [key, name, flag] of FONTS) {
      const v = typeof props[key] === "string" ? props[key].trim() : "";
      if (v) { vars[name] = v; if (flag) data[flag] = "1"; }
    }
    if (props.density === "compact" || props.density === "spacious") data.density = props.density;
    if (look?.motion === false) data.motion = "off";
    const hide = Array.isArray(look?.hide) ? look.hide : [], hidden = SHOW_PARTS.map(([part]) => part).filter((part) => hide.includes(part));
    if (hidden.length) data.hide = hidden.join(" ");
    if (theme) data.boardTheme = "1";
    if (!hc) {
      for (const key of AGENTS) if (typeof props[key] === "string") agentColors[key] = props[key];
      for (const [key, name] of Object.entries(EXTRA)) if (typeof props[key] === "string") vars[name] = props[key];
      if (props.border !== undefined) vars["--inb"] = String(props.border);
      if (props.cardBackground !== undefined) data.themeCard = "1";
      if (props.selectionBackground !== undefined) data.themeSelection = "1";
      if (props.borderWidth !== undefined) { vars["--theme-border-width"] = `${props.borderWidth}px`; data.themeBorder = "1"; }
      if (props.hoverBackground !== undefined) data.themeHover = "1";
      if (props.focus !== undefined) data.themeFocus = "1";
    }
    // 6 px is the board default, so the numbers above skip it; a theme that names it still pins the radius.
    if (props.cornerRadius === 6) { vars["--r-card"] = "6px"; vars["--r-ctl"] = "4px"; vars["--r-pop"] = "8px"; data.radius = "1"; }
    return { colors, vars, data, agentColors };
  }
  const resolve = (look, k) => { const [props, theme] = source(look, k); return resolveWith(props, k, theme, look); };

  // apply runs on every redraw: the input signature makes an unchanged look cost one JSON.stringify.
  let preview, lastIn = "", lastOut = "", setVars = [], setData = [];
  function apply(look) {
    look = record(look) ? look : {};
    const k = kind(), p = typeof look.palette === "string" ? look.palette : "editor";
    const rows = p.startsWith("theme:") && Array.isArray(look.themes) ? look.themes.filter((r) => record(r) && r.id === p.slice(6)) : null;
    const inSig = JSON.stringify([k, p, look.motion, look.hide, rows, preview]);
    if (inSig === lastIn) return false;
    lastIn = inSig;
    const a = preview?.properties ? resolveWith(preview.properties, k, true, look) : resolve(preview ? { ...look, palette: preview.palette } : look, k);
    const outSig = JSON.stringify(a);
    if (outSig === lastOut) return false;
    lastOut = outSig;
    const body = document.body, style = body.style;
    for (const name of setVars) style.removeProperty(name);
    for (const name of setData) delete body.dataset[name];
    setVars = []; setData = [];
    const putVar = (name, value) => { if (/^--[\w-]+$/.test(name)) { style.setProperty(name, value); setVars.push(name); } };
    const putData = (name, value) => { if (/^[a-z]\w*$/i.test(name)) { body.dataset[name] = String(value); setData.push(name); } };
    const okColor = (v) => !!v && !/[;{}]/.test(v) && (!window.CSS?.supports || CSS.supports("color", v));
    for (const c of a.colors) {
      const value = c.value.trim();
      if (!okColor(value)) continue;
      for (const name of c.vars) putVar(name, value);
      for (const [name, tpl] of Object.entries(c.derive || {})) putVar(name, tpl.split("$").join(value));
      if (c.flag) putData(c.flag, "1");
    }
    for (const [name, value] of Object.entries(a.vars)) if (!/[;{}]/.test(value)) putVar(name, value);
    for (const [name, value] of Object.entries(a.data)) putData(name, value);
    for (const [key, value] of Object.entries(a.agentColors)) if (okColor(value.trim())) putVar(`--${key}-color`, value.trim());
    if (dialog.open) { contrast.hidden = !isHighContrast(); syncBoard(look); }
    return true;
  }

  // The Appearance dialog: modeless, previews on this page only, and stores through saveLook.
  const dialog = el("dialog", { className: "vs theme-editor", ariaLabel: "Appearance" });
  const picker = el("select", { id: "board-theme-choice", title: "Preview a built-in or saved board theme live before saving.", onchange: () => loadDraft(picker.value) });
  const nameInput = el("input", { id: "board-theme-name", type: "text", placeholder: "Name this theme", title: "Name used when saving or exporting this custom theme.", required: true, maxLength: NAME_LIMIT,
    oninput: () => { nameInput.setCustomValidity(""); showError(); syncSaveLabel(); } });
  const groupsBox = el("div", { className: "theme-groups" });
  const status = el("p", { className: "theme-status", attr: { role: "status" } });
  const error = el("p", { className: "theme-error", hidden: true, attr: { role: "alert" } });
  const contrast = el("p", { className: "theme-contrast", hidden: true, textContent: "High contrast uses VS Code’s colors and outlines." });
  const closeBtn = button("Cancel preview", () => dialog.close(), "Discard unsaved preview changes and close Appearance.", "b-ghost");
  const importBtn = button("Import theme", () => { showError(); send("importTheme"); }, "Load a saved Entomatica theme JSON file from disk.");
  const exportBtn = button("Export theme", () => submit("export"), "Save the current theme settings to a JSON file on disk.");
  const restoreBtn = button("Restore default theme", () => {
    showError(); saveLook({ palette: "editor" }); loadDraft("editor");
    status.textContent = "Default theme restored."; picker.focus();
  }, "Reset board colors and typography back to the default VS Code theme.", "b-ghost");
  const saveBtn = el("button", { className: "b b-pri", type: "submit", textContent: "Save theme", title: "Save this theme and apply it across all Entomatica views." });
  const motionBox = el("input", { type: "checkbox", onchange: () => saveLook({ motion: motionBox.checked }) });
  const showBoxes = SHOW_PARTS.map(([part]) => el("input", { type: "checkbox", data: { part },
    onchange: () => saveLook({ hide: showBoxes.filter((b) => !b.checked).map((b) => b.dataset.part) }) }));
  const toggle = (box, text, title) => el("label", { className: "toggle", title }, box, text);
  const fieldFor = (label, control, id = control.id) => { const f = field(label, control), l = f.querySelector("label"); if (l) l.htmlFor = id; return f; };
  const fields = el("fieldset", { className: "theme-fields" },
    el("details", { className: "theme-group theme-board", open: true }, el("summary", { textContent: "Board" }),
      el("div", { className: "theme-toggles" },
        toggle(motionBox, "Animations", "Animate spinners and switches. Off stops them; with your system's reduce-motion setting on, they stop anyway.")),
      el("div", { className: "theme-toggles", attr: { role: "group", "aria-label": "Show" } }, el("span", { textContent: "Show" }),
        SHOW_PARTS.map(([, label, title], i) => toggle(showBoxes[i], label, title)))),
    el("div", { className: "theme-picker" }, fieldFor("Theme", picker), button("Duplicate theme", duplicate, "Make an editable copy of the currently selected theme."), importBtn, exportBtn),
    fieldFor("Theme name", nameInput), restoreBtn, contrast, groupsBox);
  dialog.append(
    el("header", { className: "row" }, el("h3", { textContent: "Appearance" }), el("span", { className: "sp" }), closeBtn),
    el("form", { className: "theme-form cmp", noValidate: true, onsubmit: (e) => { e.preventDefault(); submit("save"); } },
      el("div", { className: "theme-scroll" }, fields),
      el("footer", { className: "theme-footer" }, status, error, saveBtn)));
  dialog.addEventListener("keydown", (e) => { if (e.key === "Escape") { e.preventDefault(); e.stopPropagation(); dialog.close(); } });
  dialog.addEventListener("cancel", (e) => { e.preventDefault(); dialog.close(); });
  dialog.addEventListener("close", () => { clearTimeout(timer); preview = undefined; render(); });

  let draft, library = [], timer;
  const inputs = new Map();
  const showError = (message = "") => { error.textContent = message; error.hidden = !message; };
  const label = (choice) => PALETTES.find(([v]) => v === choice)?.[1] || "Default theme";
  const same = () => !draft.unsaved && nameInput.value === draft.baseName && JSON.stringify(draft.properties) === draft.baseJson;
  const syncSaveLabel = () => { saveBtn.textContent = same() ? "Use theme" : "Save theme"; };
  function syncBoard(look) {
    const hide = Array.isArray(look.hide) ? look.hide : [];
    motionBox.checked = look.motion !== false;
    for (const box of showBoxes) box.checked = !hide.includes(box.dataset.part);
  }
  function openEditor() {
    if (dialog.open) { picker.focus(); return; }
    if (!inputs.size) buildInputs();
    if (!dialog.isConnected) document.body.append(dialog);
    dialog.show();
    const look = record(state.look) ? state.look : {};
    contrast.hidden = !isHighContrast(); syncBoard(look); showError();
    loadDraft(typeof look.palette === "string" ? look.palette : "editor");
    picker.focus();
  }
  function loadDraft(choice, lib = readThemes(state.look)) {
    if (choice === "draft") return;
    library = lib;
    const saved = lib.find((r) => "theme:" + r.id === choice);
    if (saved) { setDraft({ choice, id: saved.id, name: saved.theme.name, properties: saved.theme.properties }); return; }
    // A built-in is seeded with its own properties for the current kind, as currentThemeSeed seeded from settings.
    const builtin = PALETTES.some(([v]) => v === choice) ? choice : "editor";
    setDraft({ choice: builtin, properties: source({ palette: builtin }, kind())[0] });
  }
  function setDraft({ choice = "draft", id = "", name = "", properties, unsaved = false }) {
    draft = { choice: unsaved ? "draft" : choice, id, unsaved, properties: { ...properties }, baseName: name, baseJson: JSON.stringify(properties) };
    nameInput.value = name;
    fillSelect(picker, [...PALETTES, ...library.map((r) => ["theme:" + r.id, r.theme.name]), ...(unsaved ? [["draft", "Unsaved theme"]] : [])]);
    picker.value = draft.choice;
    for (const [key, { input }] of inputs) { input.value = draft.properties[key] ?? ""; input.setCustomValidity(""); input.removeAttribute("aria-invalid"); }
    nameInput.setCustomValidity(""); syncSaveLabel(); showError();
    status.textContent = "Previewing on this board";
    schedulePreview();
  }
  function schedulePreview() {
    // An untouched built-in previews as the palette itself, so Harbour · Auto still follows the editor's kind.
    const pristine = !draft.id && !draft.unsaved && JSON.stringify(draft.properties) === draft.baseJson;
    preview = pristine ? { palette: draft.choice } : { properties: { ...draft.properties } };
    clearTimeout(timer);
    timer = setTimeout(() => { if (dialog.open) { render(); requestAnimationFrame(sampleColors); } }, 40);
  }
  function duplicate() {
    const base = nameInput.value.trim() || label(draft.choice), names = new Set(library.map((r) => r.theme.name.toLowerCase()));
    let suffix = " copy", name = base.slice(0, NAME_LIMIT - suffix.length) + suffix;
    for (let n = 2; names.has(name.toLowerCase()); n++) { suffix = ` copy ${n}`; name = base.slice(0, NAME_LIMIT - suffix.length) + suffix; }
    setDraft({ ...draft, id: "", name, unsaved: true });
    nameInput.focus(); nameInput.select();
  }
  function buildInputs() {
    const groups = new Map();
    for (const [key, spec] of Object.entries(CONTROLS)) {
      const id = `board-theme-${key}`;
      const input = spec.enum ? el("select", { id }) : el("input", spec.type === "integer"
        ? { id, type: "number", min: spec.minimum, max: spec.maximum, step: 1, placeholder: "Default" }
        : { id, type: "text", maxLength: spec.maxLength ?? 9, placeholder: "Default", spellcheck: false });
      if (spec.enum) fillSelect(input, [["", "Default"], ...spec.enum.map((v) => [v, v[0].toUpperCase() + v.slice(1)])]);
      const swatch = spec["x-control"] === "color" ? el("input", { type: "color", ariaLabel: spec.title, title: spec.title }) : undefined;
      const entry = { input, swatch, spec };
      inputs.set(key, entry);
      input.oninput = () => updateField(key, entry);
      if (swatch) swatch.oninput = () => { input.value = swatch.value + (draft.properties[key]?.slice(7) ?? ""); updateField(key, entry); };
      const group = spec["x-group"];
      if (!groups.has(group)) groups.set(group, el("details", { className: "theme-group", open: group === G_COLORS }, el("summary", { textContent: group }), el("div", { className: "theme-grid" })));
      groups.get(group).lastElementChild.append(fieldFor(spec.title, swatch ? el("span", { className: "theme-color" }, swatch, input) : input, id));
    }
    groupsBox.replaceChildren(...groups.values());
  }
  function updateField(key, { input, swatch, spec }) {
    showError();
    const value = input.value.trim(), matched = !spec.pattern || matches(value, spec.pattern);
    input.setCustomValidity(!value || matched ? "" : swatch ? "Use #RRGGBB or #RRGGBBAA." : "Enter a comma-separated font stack.");
    input.setAttribute("aria-invalid", String(!input.validity.valid));
    if (!input.validity.valid) return;
    if (value === "") delete draft.properties[key];
    else draft.properties[key] = spec.type === "integer" ? input.valueAsNumber : value;
    if (swatch && value) swatch.value = value.slice(0, 7);
    syncSaveLabel(); schedulePreview();
  }
  // Colour inputs of properties the draft leaves unset show what the page draws now (the reference's canvas sampling).
  function sampleColors() {
    if (!dialog.open || !draft) return;
    const probe = el("span", { hidden: true }), ctx = el("canvas", { width: 1, height: 1 }).getContext("2d", { willReadFrequently: true });
    boardRoot.append(probe);
    for (const [key, { swatch }] of inputs) {
      if (!swatch) continue;
      let value = draft.properties[key];
      if (!value && ctx) {
        probe.style.color = `var(${TOKENS[key]})`;
        ctx.clearRect(0, 0, 1, 1); ctx.fillStyle = getComputedStyle(probe).color; ctx.fillRect(0, 0, 1, 1);
        value = "#" + [...ctx.getImageData(0, 0, 1, 1).data].slice(0, 3).map((n) => n.toString(16).padStart(2, "0")).join("");
      }
      swatch.value = (value || "#000000").slice(0, 7);
    }
    probe.remove();
  }
  function fail(message, target) { showError(message); (message.startsWith("name:") ? nameInput : target).focus(); }
  function newId(lib) {
    for (;;) {
      const id = Array.from(crypto.getRandomValues(new Uint8Array(8)), (b) => (b % 36).toString(36)).join("");
      if (!lib.some((r) => r.id === id)) return id;
    }
  }
  function submit(action) {
    if (!draft) return;
    showError();
    if (action === "save" && same() && !draft.id) {
      saveLook({ palette: draft.choice }); status.textContent = "Theme saved."; picker.focus(); return;
    }
    const name = nameInput.value.trim() || (action === "export" ? label(draft.choice) : "");
    nameInput.required = action === "save";
    nameInput.setCustomValidity(name ? "" : "Enter a theme name.");
    const invalid = [nameInput, ...[...inputs.values()].map(({ input }) => input)].find((input) => !input.checkValidity());
    if (invalid) { const group = invalid.closest("details"); if (group) group.open = true; invalid.reportValidity(); invalid.focus(); return; }
    let theme;
    try { theme = validate({ version: VERSION, name, properties: draft.properties }); }
    catch (e) { fail(e.message, action === "export" ? exportBtn : saveBtn); return; }
    if (action === "export") { send("exportTheme", { name: theme.name, text: `${JSON.stringify(theme, null, 2)}\n` }); return; }
    const lib = readThemes(state.look), prev = draft.id ? lib.find((r) => r.id === draft.id) : undefined;
    if (draft.id && !prev) { fail("This theme is no longer in the library.", saveBtn); return; }
    if (lib.some((r) => r !== prev && r.theme.name.toLowerCase() === theme.name.toLowerCase())) { fail("name: a saved theme already uses this name.", nameInput); return; }
    const id = prev ? prev.id : newId(lib), entry = { id, theme }, themes = prev ? lib.map((r) => (r === prev ? entry : r)) : [...lib, entry];
    saveLook({ themes, palette: "theme:" + id });
    loadDraft("theme:" + id, themes);
    status.textContent = "Theme saved."; picker.focus();
  }
  function receive(message) {
    if (message?.type !== "importedTheme") return false;
    if (!dialog.open || !draft) return true;
    if (message.error) { showError(String(message.error)); importBtn.focus(); return true; }
    if (typeof message.text !== "string") return true;
    try {
      if (new TextEncoder().encode(message.text).length > FILE_LIMIT) throw new Error("Theme files must be 64 KiB or smaller.");
      let json;
      try { json = JSON.parse(message.text.replace(/^\uFEFF/, "")); } catch (e) { throw new Error(`Invalid theme JSON: ${e.message}`); }
      const theme = validate(json);
      setDraft({ name: theme.name, properties: theme.properties, unsaved: true });
      nameInput.focus();
    } catch (e) { showError(e.message); importBtn.focus(); }
    return true;
  }

  // The open dialog, for a click elsewhere on the board to close (shell.js, openLayers). Not while it
  // holds a theme that is not in use yet: that one can be tried out on the board as you click around.
  const layer = () => (dialog.open && same() && draft.choice === (state.look?.palette || "editor") ? { el: dialog, close: () => dialog.close() } : null);

  return { PALETTES, choices, kind, resolve, apply, openEditor, receive, validate, layer };
})();
