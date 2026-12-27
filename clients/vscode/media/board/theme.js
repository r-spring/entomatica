// Adapted from r-spring/entomatical (development/entomatica at 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee,
// GNU GPL version 3): src/appearance.ts, src/board-theme.ts, media/board/theme.schema.json, theme-editor.js, ui.js.
// Changed: resolution, validation & library run in the page over the look store; compact palette tables;
// per-part Settings colors/sizes override theme defaults via partTheme/partsBeside.
const BoardTheme = (() => {
  const HEX = "^#(?:[0-9a-fA-F]{6}|[0-9a-fA-F]{8})$", FN = `(?:[-A-Za-z0-9][ A-Za-z0-9_-]*|"[-A-Za-z0-9][ A-Za-z0-9_-]*"|'[-A-Za-z0-9][ A-Za-z0-9_-]*')`;
  const FONT = `^${FN}(?: *, *${FN})*$`, NAME_PATTERN = "^(?!\\s*$)[^\\u0000-\\u001F\\u007F]+$", NAME_LIMIT = 80, VERSION = 1, FILE_LIMIT = 64 * 1024;
  const [G_C, G_B, G_S, G_P, G_T] = ["Colors", "Borders and corners", "Interactive states", "Status and provider colors", "Typography and spacing"];
  const CONTROLS = Object.fromEntries([
    ["boardBackground", "Board background", G_C, "c"], ["columnBackground", "Column background", G_C, "c"], ["cardBackground", "Card background", G_C, "c"],
    ["popupBackground", "Pop-up and settings background", G_C, "c"], ["inputBackground", "Field background", G_C, "c"], ["text", "Text", G_C, "c"],
    ["mutedText", "Secondary text", G_C, "c"], ["titleText", "Titles", G_C, "c"], ["link", "Links", G_C, "c"], ["border", "Border color", G_B, "c"],
    ["borderWidth", "Border width (px)", G_B, "i", 0, 4], ["cornerRadius", "Corner radius (px)", G_B, "i", 0, 24],
    ["accent", "Primary button", G_S, "c"], ["accentText", "Primary button text", G_S, "c"], ["accentHover", "Primary button hover", G_S, "c"],
    ["hoverBackground", "Hover background", G_S, "c"], ["selectionBackground", "Selection background", G_S, "c"], ["focus", "Focus outline", G_S, "c"], ["error", "Errors and destructive actions", G_S, "c"],
    ["needsYou", "Needs you color", G_P, "c"], ["review", "Review color", G_P, "c"], ["running", "Running color", G_P, "c"], ["queued", "Queued color", G_P, "c"], ["done", "Done color", G_P, "c"],
    ["claude", "Claude color", G_P, "c"], ["codex", "Codex color", G_P, "c"], ["grok", "Grok color", G_P, "c"], ["antigravity", "Antigravity color", G_P, "c"],
    ["fontFamily", "Board font stack", G_T, "f"], ["monoFontFamily", "Monospace font stack", G_T, "f"], ["scale", "Board scale (%)", G_T, "i", 50, 250],
    ["density", "Density", G_T, "e", ["compact", "comfortable", "spacious"]], ["composerWidth", "Composer width (px)", G_T, "i", 360, 2000],
    ["statusStripeWidth", "Status stripe width (px)", G_B, "i", 0, 12], ["providerEdgeWidth", "Provider stripe width (px)", G_B, "i", 0, 8], ["needsYouTint", "Needs you tint (%)", G_P, "i", 0, 60],
  ].map(([k, title, g, t, a, b]) => [k, t === "c" ? { title, "x-group": g, type: "string", pattern: HEX, "x-control": "color" }
    : t === "i" ? { title, "x-group": g, type: "integer", minimum: a, maximum: b }
    : t === "f" ? { title, "x-group": g, type: "string", pattern: FONT, maxLength: 160, "x-control": "font" } : { title, "x-group": g, type: "string", enum: a }]));

  const zip = (ks, vs, base = {}) => Object.assign({ ...base }, ...ks.map((k, i) => ({ [k]: vs[i] })));
  const H_KEYS = ["boardBackground", "columnBackground", "cardBackground", "popupBackground", "inputBackground", "text", "mutedText", "titleText", "link", "border", "accent", "accentText", "accentHover", "hoverBackground", "selectionBackground", "focus", "error", "needsYou", "review", "running", "queued", "done", "claude", "codex", "grok", "antigravity"];
  const H_BASE = { density: "comfortable", scale: 105, statusStripeWidth: 4, providerEdgeWidth: 0, needsYouTint: 6, cornerRadius: 6, borderWidth: 1 };
  const HARBOUR = {
    dark: zip(H_KEYS, ["#10171F", "#10171F", "#1B2632", "#202E3B", "#111C26", "#E0E8F0", "#B4C4D4", "#F5F8FC", "#9CD5FF", "#566B7D", "#9DDCF8", "#0C2332", "#BBE7FB", "#273947", "#294658", "#E2BCFF", "#FFA69C", "#FFCF74", "#73DDC5", "#93C9FF", "#BECADB", "#ADBEBC", "#E8BDAB", "#AECDF0", "#AED8B8", "#CDBEEE"], H_BASE),
    light: zip(H_KEYS, ["#EDF2F6", "#EDF2F6", "#FFFFFF", "#FFFFFF", "#F6F9FC", "#243844", "#495C6D", "#132533", "#005E90", "#8799A7", "#075779", "#FFFFFF", "#084562", "#E6EFF5", "#D6E9F4", "#7025A3", "#A62328", "#814400", "#006250", "#185995", "#4B6075", "#455F5C", "#82452D", "#335B83", "#31654A", "#654983"], H_BASE),
  };
  const P_KEYS = ["needsYou", "review", "running", "queued", "done", "claude", "codex", "grok", "antigravity"];
  const PRESETS = Object.fromEntries([
    ["vivid", ["#ff8c1a", "#3ddc84", "#3d9bff", "#9aa4b2", "#6b7280", "#ff7a45", "#2f9bff", "#22c55e", "#c084fc"], ["#c2410c", "#15803d", "#1d4ed8", "#6b7280", "#9ca3af", "#c2410c", "#0369a1", "#15803d", "#7e22ce"]],
    ["soft", ["#f4b183", "#a8d5ba", "#9cc3f5", "#b8bcc4", "#7d838c", "#f0a58a", "#93c5fd", "#a7d7b0", "#d4bff9"], ["#b4622d", "#3f7f55", "#3b6fb6", "#7b8089", "#a1a6ad", "#b5603f", "#3a73b0", "#3f7f55", "#7c5cb8"]],
    ["colorblind", ["#e69f00", "#009e73", "#56b4e9", "#999999", "#6e6e6e", "#d55e00", "#4a9fe0", "#f0e442", "#cc79a7"], ["#b86e00", "#007a5a", "#0072b2", "#6e6e6e", "#9a9a9a", "#b84a00", "#005a8c", "#8a7f00", "#a8558a"]],
    ["mono", ["#f5f5f5", "#c8c8c8", "#a8a8a8", "#808080", "#5c5c5c", "#d0d0d0", "#b0b0b0", "#909090", "#707070"], ["#111111", "#333333", "#555555", "#777777", "#9a9a9a", "#222222", "#444444", "#666666", "#888888"]],
  ].map(([k, d, l]) => [k, { dark: zip(P_KEYS, d), light: zip(P_KEYS, l) }]));
  // Full palettes include geometry and typography as well as status colors.
  const LOOKS = {
    paper: zip(H_KEYS, ["#F2EDE2", "#EAE4D7", "#FFFCF5", "#FFFCF5", "#FAF6EC", "#34312B", "#665F53", "#251F18", "#8B3922", "#BEB29F", "#963F26", "#FFFFFF", "#74311D", "#EFE5D5", "#EDDAC6", "#12665D", "#AD242E", "#9D4500", "#076A56", "#24558C", "#665F53", "#53654B", "#983B1C", "#265984", "#166442", "#754693"],
      { ...H_BASE, cornerRadius: 2, statusStripeWidth: 2, fontFamily: "Georgia, serif" }),
    spruce: zip(H_KEYS, ["#0E1C19", "#10221E", "#172D27", "#1D362F", "#10211C", "#DFEDE5", "#ACC6BA", "#F4FFF7", "#91E8CC", "#426358", "#BCE77D", "#14240F", "#D4F59B", "#274439", "#315345", "#FFD889", "#FFA7A3", "#FFC476", "#BCE77D", "#75D7F2", "#C6BDE9", "#A4B8AD", "#FFBE99", "#92D9FF", "#ABE99C", "#DEB7FF"],
      { ...H_BASE, scale: 100, cornerRadius: 11, statusStripeWidth: 3, borderWidth: 0 }),
    graphite: zip(H_KEYS, ["#151519", "#19191F", "#222229", "#282830", "#1B1B21", "#E3E3EA", "#B5B5C5", "#FFFFFF", "#C1B6FF", "#484857", "#BDAAFF", "#1C1332", "#D6CAFF", "#33323C", "#403856", "#A5D7FF", "#FF989F", "#FFBC69", "#8ADBC3", "#97C5FF", "#C1BBD6", "#ADADBD", "#FFAF8F", "#92CBFF", "#8AE2AA", "#D4A7FF"],
      { ...H_BASE, scale: 100, density: "compact", cornerRadius: 0, statusStripeWidth: 2, providerEdgeWidth: 1 }),
  };
  const PALETTES = [["editor", "Follow VS Code"], ["paper", "Paper"], ["spruce", "Spruce"], ["graphite", "Graphite"], ["harbour", "Harbour · Auto"], ["harbour-dark", "Harbour Dark"], ["harbour-light", "Harbour Light"], ["vivid", "Vivid"], ["soft", "Soft"], ["colorblind", "Color-blind safe"], ["mono", "Monochrome"]];
  const AGENTS = ["claude", "codex", "grok", "antigravity"];
  const COLOR_VARS = [
    ["needsYou", ["--needs", "--status-needs-input"]], ["review", ["--review", "--status-review"]], ["running", ["--running", "--status-running"]],
    ["queued", ["--queued", "--status-queued"]], ["done", ["--done", "--status-done"]],
    ["accent", ["--btn", "--accent"], { "--btn-hover": "color-mix(in srgb, $ 85%, var(--strong))" }, "accent"], ["accentText", ["--btn-fg"], null, "accentText"],
    ["boardBackground", ["--side", "--editor"]], ["cardBackground", ["--card-side", "--card-ed"]], ["popupBackground", ["--raise"]],
    ["border", ["--hair", "--line"], { "--hair2": "color-mix(in srgb, $ 70%, var(--fg))", "--sec-b": "color-mix(in srgb, $ 80%, var(--fg))" }],
    ["text", ["--text", "--fg"], null, "text"], ["mutedText", ["--text-muted", "--muted"]], ["titleText", ["--strong"]],
    ["link", ["--link"], null, "link"], ["focus", ["--focus"], { "--selbg": "color-mix(in srgb, $ 16%, transparent)" }, "focus"], ["error", ["--err"], null, "error"],
  ];
  const NUMBERS = [["composerWidth", 740, "--composer-w", "px", "composer"], ["cornerRadius", 6, "--r-card", "px", "radius"], ["statusStripeWidth", 3, "--stripe-w", "px", "stripe"], ["providerEdgeWidth", 2, "--edge-h", "px", "edge"], ["needsYouTint", 8, "--needs-tint", "%", "tint"], ["scale", 100, "--ui-scale", "", "scale"]];
  const EXTRA = { columnBackground: "--theme-column", inputBackground: "--input", accentHover: "--btn-hover", hoverBackground: "--theme-hover", selectionBackground: "--selbg" };
  const TOKENS = {
    ...Object.fromEntries(COLOR_VARS.map(([k, vs]) => [k, vs[0]])), ...Object.fromEntries(AGENTS.map((a) => [a, `--${a}-color`])),
    boardBackground: "--bg", columnBackground: "--bg", cardBackground: "--card", inputBackground: "--input", text: "--fg", mutedText: "--muted", accentHover: "--btn-hover", hoverBackground: "--sec", selectionBackground: "--selbg",
  };

  // Generate visual controls from the same catalog as Settings. A theme cannot
  // change shortcuts, notification delivery, approvals, or protected controls.
  const behavior = new Set(["strip.pillMenu", "card.drag", "new.pasteFiles", "new.mention", "control.dockDrop", "control.pods"]);
  // Hiding these fields also changes the launch payload. Only style them here.
  const launchFields = new Set(["new.title", "new.after", "new.checks", "new.worktree", "new.ultracode", "new.goal", "new.swarm"]);
  const visualParts = new Map();
  for (const p of PART_LIST.parts) {
    if (behavior.has(p.id) || launchFields.has(p.id) || p.always || p.person || p.theme || p.at || /^(keys|msg|vscode|layout)\./.test(p.id) || /^bell\.(finished|error|other|keep)$/.test(p.id)) continue;
    const key = "part." + p.id, group = PART_LIST.groups.find(([id]) => p.id.startsWith(id + "."))[1];
    const options = p.kind ? partChoices(p) : [["on", "Show"], ["off", "Hide"]];
    const spec = p.kind === "number" ? { type: "integer", minimum: p.min, maximum: p.max }
      : p.kind === "color" ? { type: "string", pattern: HEX, "x-control": "color" }
      : { type: "string", enum: options.map(([v]) => v), options };
    CONTROLS[key] = { ...spec, title: p.name, "x-group": group };
    if (p.var) TOKENS[key] = p.var;
    visualParts.set(key, p);
  }
  // Files contain known part ids and typed values only. Selectors stay in the client.
  const surfaces = new Map([
    ["header", ["Board header", ".ea-bar, .ws-header"]], ["tiles", ["Task cards", ".op-row, .st-task, .tile, .srow, .tb tr.r, .cd-card, .cd-pod, .cd-kid, .cd-dec-row, .orb-row, .orb-label, .tr-row, .ed-story, .dk-entry, .dk-monitor"]],
    ["board", ["Board", "#board"]], ["toolbar", ["Workspace footer", ".ws-footer"]],
    ["tools", ["Workspace tools", ".ws-tool"]], ["customize", ["Workspace Customize", ".ws-custom"]],
    ["dialogs", ["Dialogs", "dialog.vs, .ea-dialog, .pop"]], ["filters", ["Filters", ".flt-pop"]],
    ["dock", ["Provider dock heading", ".cd-dock-head"]], ["recipe", ["Recipe buttons", ".cd-recipe"]],
    ["decisions", ["Decision rows", ".cd-dec-row"]], ["columns", ["Columns", ".cd-col, .col, .f-col"]],
    ["actions", ["Action rows", ".role-actions, .acts, .cd-acts, .cd-dec-acts, .ws-actions"]],
    ["badges", ["Card badges", ".chip"]], ["icons", ["Icons", ".ic, .sti"]],
    ["agent", ["Agent labels", ".agent-tag, .cd-agent, .ws-agent"]],
    ["search", ["Search input", "#board-search"]], ["labels", ["Field labels", ".fld > label"]],
    ["status", ["Status labels", ".ws-state, .pill"]], ["headings", ["Headings", ".vs :is(h1,h2,h3)"]],
    ["orbit", ["Orbit · Task map", ".orb-map"]], ["tracks", ["Tracks · Timeline", ".tr-lane"]],
    ["rundown", ["Rundown · Session column", "[data-workspace=rundown] .tk-pane"]], ["rails", ["Rails · Log", "[data-workspace=rails] .tk-pane"]], ["timesheet", ["Timesheet · Table", "[data-workspace=timesheet] .tk-pane"]],
    ["edition", ["Edition · Article", ".ed-lead"]], ["deck", ["Deck · Session", ".dk-monitor"]],
    ["detail", ["Open card", ".card.d"]], ["composer", ["New task", "section.form.cmp"]],
    ["buttons", ["Buttons", ".b, .ws-btn"]], ["fields", ["Fields", ".vs :is(input, textarea, select)"]],
    ["menus", ["Menus", ".menu, .menu-item"]], ["accounts", ["Accounts", ".accounts, .account"]],
    ["chat", ["Chat", ".cb-drawer"]], ["notifications", ["Notifications", ".nf-pop"]],
    ["settings", ["Settings", "dialog.settings"]], ["editor", ["Theme editor", ".theme-editor"]],
    ["horizon", ["Long Horizon", ".lh-inspector"]], ["prs", ["Pull requests", ".pr-dialog"]],
  ]);
  const selectors = {
    "filter.none": ".none[data-ea-empty]", "card.agents": ".ag-strip", "notice.tips": ".ea-tip",
    "new.title": "#task-title", "act.cancelSchedule": '[data-card-action="schedule"][data-cancel]',
    "act.schedule": '[data-card-action="schedule"]:not([data-cancel])',
    "strip.newTask": ".task-btn", "card.title": ".tt, .orb-title, .ed-title, .ed-head, .tr-label strong, .dk-label strong", "card.question": ".asks, .cd-dec-q", "card.more": '[data-focus-key^="more:"]',
    "open.title": ".d-title", "open.now": '[data-sec="now"]', "open.typeBox": ".type-in textarea",
    "open.finishStop": ".finish-stop", "open.delegationLog": ".deleg-sec", "open.screen": ".screen",
    "new.model": '.cmp-grid [aria-label="Model"]', "new.effort": '.cmp-grid [aria-label="Effort"]',
    "new.agent": '.cmp-grid select:is([aria-label="Agent"], [aria-label="Agent and account"])',
    "new.permission": '.cmp-grid select[aria-label="Permissions"]', "new.place": '.cmp-grid select[aria-label="Opens in"]',
    "new.prompt": "#task-prompt", "new.reason": "#ea-reason", "new.orchestrator": ".cmp-orch",
    "acct.manage": ".account-login", "bell.needsYou": ".nf-item.k-needs-you", "notice.error": ".note.err",
  };
  for (const p of PART_LIST.parts) {
    const [group, name] = p.id.split(".");
    if ((p.kind && p.kind !== "section") || ["keys", "vscode", "motion", "msg"].includes(group)) continue;
    if (behavior.has(p.id)) continue;
    if (group === "bell" && !p.css && !selectors[p.id]) continue;
    const action = group === "act" && !["addSubtask", "edit", "settings"].includes(name);
    const css = p.css || selectors[p.id] || (action ? '[data-card-action="' + name + '"]' : '[data-part~="' + p.id + '"]');
    surfaces.set(p.id, [PART_LIST.groups.find(([id]) => id === group)[1] + " · " + p.name, css]);
  }
  const styles = {
    color: { title: "Text", pattern: HEX, "x-control": "color" },
    background: { title: "Background", pattern: HEX, "x-control": "color" },
    "font-size": { title: "Text size (px)", type: "integer", minimum: 10, maximum: 32 },
    "border-radius": { title: "Corners (px)", type: "integer", minimum: 0, maximum: 32 },
  };
  const styleKey = (id, property) => "style." + id + "." + property;
  // A picked element may have no catalog entry. Only accept a tag and a single
  // class token. Never persist a task id, user text, a DOM path or arbitrary CSS.
  const pickedToken = /^element:([a-z][a-z0-9]{0,19}):([a-z][a-z0-9-]{0,59})$/;
  function surface(id) {
    if (surfaces.has(id)) return surfaces.get(id);
    const match = pickedToken.exec(id);
    if (!match) return null;
    const [, tag, cls] = match;
    return [cls.replaceAll("-", " ") + " · " + tag, tag + "." + cls];
  }
  function styleSpec(key) {
    if (!key.startsWith("style.")) return null;
    const dot = key.lastIndexOf("."), prop = key.slice(dot + 1);
    return Object.hasOwn(styles, prop) && surface(key.slice(6, dot)) ? styles[prop] : null;
  }
  const pickedIds = (props) => new Set(Object.keys(props || {}).filter((key) => key.startsWith("style.element:")).map((key) => key.slice(6, key.lastIndexOf("."))));
  let styleSheet, previousStyles = "";
  function applyStyles(props, hc) {
    const rules = [];
    for (const id of [...surfaces.keys(), ...pickedIds(props)]) {
      const [, css] = surface(id);
      const declarations = [];
      for (const [property, spec] of Object.entries(styles)) {
        const value = props?.[styleKey(id, property)];
        if (value !== undefined && !(hc && spec.pattern)) declarations.push(property + ":" + value + (spec.pattern ? "" : "px") + " !important");
      }
      if (declarations.length) rules.push(":is(body.entomatica, #board) :is(" + css + "){" + declarations.join(";") + "}");
    }
    const text = rules.join("\n");
    if (previousStyles === text || typeof CSSStyleSheet !== "function") return;
    if (!styleSheet) {
      styleSheet = new CSSStyleSheet();
      document.adoptedStyleSheets = [...document.adoptedStyleSheets, styleSheet];
    }
    styleSheet.replaceSync(text); previousStyles = text;
  }
  const record = (v) => !!v && typeof v === "object" && !Array.isArray(v), compiled = new Map();
  const matches = (v, p) => { if (!compiled.has(p)) compiled.set(p, new RegExp(p)); return compiled.get(p).exec(v)?.[0] === v; };
  function propertyError(v, c) {
    if (c.type === "integer") return typeof v === "number" && Number.isInteger(v) && v >= c.minimum && v <= c.maximum ? "" : `use a whole number from ${c.minimum} to ${c.maximum}.`;
    if (c.enum) return typeof v === "string" && c.enum.includes(v) ? "" : `choose ${c.enum.join(", ")}.`;
    return typeof v === "string" && (!c.maxLength || v.length <= c.maxLength) && matches(v, c.pattern) ? "" : c["x-control"] === "color" ? "use #RRGGBB or #RRGGBBAA." : `use a comma-separated font stack of up to ${c.maxLength} characters.`;
  }
  function validate(value) {
    if (!record(value)) throw new Error("A theme file must contain a JSON object.");
    for (const k of Object.keys(value)) if (!["version", "name", "properties"].includes(k)) throw new Error(`${k}: unknown field.`);
    if (value.version !== VERSION) throw new Error(`version: expected ${VERSION}.`);
    if (typeof value.name !== "string" || !matches(value.name, NAME_PATTERN) || [...value.name].length > NAME_LIMIT) throw new Error(`name: enter a theme name up to ${NAME_LIMIT} characters.`);
    if (!record(value.properties)) throw new Error("properties: use an object.");
    const properties = {};
    for (const [k, e] of Object.entries(value.properties)) {
      const spec = Object.hasOwn(CONTROLS, k) ? CONTROLS[k] : styleSpec(k);
      if (!spec) throw new Error(`properties.${k}: unknown property.`);
      const err = propertyError(e, spec);
      if (err) throw new Error(`properties.${k}: ${err}`);
      properties[k] = e;
    }
    return { version: VERSION, name: value.name.trim(), properties };
  }
  let cachedThemesRef = null, cachedThemes = [], cachedChoices = null;
  const readThemes = (look) => {
    const raw = Array.isArray(look?.themes) ? look.themes : null;
    if (raw === cachedThemesRef) return cachedThemes;
    cachedThemesRef = raw;
    const out = [];
    for (const r of raw || []) {
      if (record(r) && typeof r.id === "string" && r.id.trim() && !out.some((t) => t.id === r.id)) try { out.push({ id: r.id, theme: validate(r.theme) }); } catch {}
    }
    cachedThemes = out; cachedChoices = null;
    return out;
  };
  const choices = (look) => {
    const lib = readThemes(look);
    if (!cachedChoices) cachedChoices = [...PALETTES, ...lib.map((r) => ["theme:" + r.id, r.theme.name])];
    return cachedChoices;
  };
  const kind = () => (isHighContrast() ? "hc" : document.body.classList.contains("vscode-light") ? "light" : "dark");
  function source(look, k) {
    const p = typeof look?.palette === "string" ? look.palette : "editor";
    if (!p || p === "editor") return [{}, false];
    if (Object.hasOwn(LOOKS, p)) return [LOOKS[p], true];
    if (Object.hasOwn(PRESETS, p)) return [k === "hc" ? {} : PRESETS[p][k === "light" ? "light" : "dark"], false];
    const saved = p.startsWith("theme:") && readThemes(look).find((r) => r.id === p.slice(6));
    if (saved) return [saved.theme.properties, true];
    return PALETTES.some(([v]) => v === p) ? [HARBOUR[p === "harbour-light" || (p !== "harbour-dark" && k === "light") ? "light" : "dark"], true] : [{}, false];
  }
  function resolveWith(props, k, theme, look) {
    const hc = k === "hc", colors = [], vars = {}, data = {}, agentColors = {};
    const get = (key) => (hc && (CONTROLS[key]["x-control"] === "color" || key === "statusStripeWidth") ? undefined : props[key]);
    for (const [key, names, derive, flag] of COLOR_VARS) { const value = typeof get(key) === "string" ? get(key).trim() : ""; if (value) colors.push({ value, vars: names, ...(derive ? { derive } : {}), ...(flag ? { flag } : {}) }); }
    for (const [key, def, name, unit, flag] of NUMBERS) {
      const v = get(key), n = typeof v === "number" ? v : def;
      if ((key === "needsYouTint" && hc) || n === def) continue;
      vars[name] = key === "scale" ? String(n / 100) : `${n}${unit}`; data[flag] = key === "needsYouTint" && n === 0 ? "0" : "1";
    }
    if (vars["--r-card"]) { vars["--r-ctl"] = `${Math.round((props.cornerRadius * 2) / 3)}px`; vars["--r-pop"] = `${props.cornerRadius + 2}px`; }
    for (const [key, name, flag] of [["fontFamily", "--font-ui", "font"], ["monoFontFamily", "--font-mono"]]) { const v = typeof props[key] === "string" ? props[key].trim() : ""; if (v) { vars[name] = v; if (flag) data[flag] = "1"; } }
    if (props.density === "compact" || props.density === "spacious") data.density = props.density;
    if (look?.motion === false) data.motion = "off";
    if (theme) data.boardTheme = "1";
    if (!hc) {
      for (const key of AGENTS) if (typeof props[key] === "string") agentColors[key] = props[key];
      for (const [key, name] of Object.entries(EXTRA)) if (typeof props[key] === "string") vars[name] = props[key];
      if (props.border !== undefined) vars["--inb"] = String(props.border);
      if (props.borderWidth !== undefined) { vars["--theme-border-width"] = `${props.borderWidth}px`; data.themeBorder = "1"; }
      for (const [p, f] of [["cardBackground", "themeCard"], ["selectionBackground", "themeSelection"], ["hoverBackground", "themeHover"], ["focus", "themeFocus"]]) if (props[p] !== undefined) data[f] = "1";
    }
    if (props.cornerRadius === 6) { vars["--r-card"] = "6px"; vars["--r-ctl"] = "4px"; vars["--r-pop"] = "8px"; data.radius = "1"; }
    if (!hc) {
      const workspace = { background: "boardBackground", surface: "cardBackground", ink: "text", muted: "mutedText", button: "accentText", accent: "accent", "needs-input": "needsYou" };
      for (const name of [...Object.keys(workspace), "review", "running", "queued", "done", ...AGENTS]) {
        const value = props[workspace[name] || name];
        if (value) vars["--theme-w-" + name] = value;
      }
    }
    return { colors, vars, data, agentColors };
  }
  const resolve = (look, k, own) => { const [props, theme] = source(look, k); return resolveWith({ ...props, ...own }, k, theme, look); };

  let lastProps, wasPreview, preview, lastIn = "", lastOut = "", setVars = [], setData = [], themeRev = 0, lastLookRef, lastKind, lastPreview, lastPartsSig;
  function apply(look) {
    look = record(look) ? look : {};
    const k = kind();
    const palette = (preview || look).palette;
    const props = preview?.properties || (typeof palette === "string" && palette.startsWith("theme:") ? source(look, k)[0] : null);
    if (props !== lastProps || k !== lastKind) applyStyles(props, k === "hc");
    if (props !== lastProps || !!preview !== wasPreview || k !== lastKind) {
      lastProps = props; wasPreview = !!preview;
      const values = {};
      for (const [key, p] of visualParts) if (props && Object.hasOwn(props, key) && !(k === "hc" && p.kind === "color")) values[p.id] = p.kind ? props[key] : props[key] === "on";
      setThemeParts(values, wasPreview);
    }
    const pSig = typeof partsSig === "function" ? partsSig() : "";
    if (look === lastLookRef && k === lastKind && preview === lastPreview && pSig === lastPartsSig) return false;
    lastLookRef = look; lastKind = k; lastPreview = preview; lastPartsSig = pSig;
    const p = typeof look.palette === "string" ? look.palette : "editor";
    const rows = p.startsWith("theme:") && Array.isArray(look.themes) ? look.themes.filter((r) => record(r) && r.id === p.slice(6)) : null;
    const own = preview ? {} : partTheme();
    const inSig = JSON.stringify([k, p, look.motion, own, rows, preview]);
    if (inSig === lastIn) return false;
    lastIn = inSig;
    const a = preview?.properties ? resolveWith(preview.properties, k, true, look) : resolve(preview ? { ...look, palette: preview.palette } : look, k, own);
    const outSig = JSON.stringify(a);
    if (outSig === lastOut) return false;
    lastOut = outSig;
    const body = document.body, style = body.style;
    for (const n of setVars) style.removeProperty(n);
    for (const n of setData) delete body.dataset[n];
    setVars = []; setData = [];
    const putVar = (n, v) => { if (/^--[\w-]+$/.test(n)) { style.setProperty(n, v); setVars.push(n); } };
    const putData = (n, v) => { if (/^[a-z]\w*$/i.test(n)) { body.dataset[n] = String(v); setData.push(n); } };
    const okColor = (v) => !!v && !/[;{}]/.test(v) && (!window.CSS?.supports || CSS.supports("color", v));
    for (const c of a.colors) {
      const v = c.value.trim();
      if (!okColor(v)) continue;
      for (const n of c.vars) putVar(n, v);
      for (const [n, tpl] of Object.entries(c.derive || {})) putVar(n, tpl.split("$").join(v));
      if (c.flag) putData(c.flag, "1");
    }
    for (const [n, v] of Object.entries(a.vars)) if (!/[;{}]/.test(v)) putVar(n, v);
    for (const [n, v] of Object.entries(a.data)) putData(n, v);
    for (const [key, v] of Object.entries(a.agentColors)) if (okColor(v.trim())) putVar(`--${key}-color`, v.trim());
    themeRev += 1;
    if (dialog.open) contrast.hidden = !isHighContrast();
    return true;
  }

  const picker = el("select", { id: "board-theme-choice", title: "Preview a built-in or saved board theme live before saving.", onchange: () => loadDraft(picker.value) });
  const nameInput = el("input", { id: "board-theme-name", type: "text", placeholder: "Name this theme", title: "Name used when saving or exporting this custom theme.", required: true, maxLength: NAME_LIMIT, oninput: () => { nameInput.setCustomValidity(""); showError(); syncSaveLabel(); } });
  const groupsBox = el("div", { cls: "theme-groups" }), status = el("p", { cls: "theme-status", attr: { role: "status" } });
  const error = el("p", { cls: "theme-error", hidden: true, attr: { role: "alert" } }), contrast = el("p", { cls: "theme-contrast", hidden: true, text: "High contrast uses VS Code’s colors and outlines." });
  const importBtn = button("Import theme", () => { showError(); send("importTheme"); }, "Load a saved Entomatica theme JSON file from disk.");
  const exportBtn = button("Export theme", () => submit("export"), "Save the current theme settings to a JSON file on disk.");
  const saveBtn = el("button", { cls: "b b-pri", type: "submit", text: "Save theme", title: "Save this theme and apply it across all Entomatica views." });
  const fieldFor = (l, c, id = c.id) => { const f = field(l, c), lb = f.querySelector("label"); if (lb) lb.htmlFor = id; return f; };
  const target = el("select", { id: "theme-target" });
  function selectPart(id) {
    const ids = new Set([...surfaces.keys(), ...pickedIds(draft.properties)]);
    if (surface(id)) ids.add(id);
    fillSelect(target, [...ids].map((key) => [key, surface(key)[0]]));
    target.value = ids.has(id) ? id : "header";
    showTarget();
  }
  const generic = ["board", "buttons", "fields", "icons", "labels", "headings", "badges", "dialogs"];
  const namedParts = [...surfaces].filter(([id]) => !generic.includes(id));
  function partAt(node) {
    for (let n = node; n && n !== document.body; n = n.parentElement) {
      if (n instanceof SVGElement) continue;
      const part = n.dataset.part?.split(" ").find((id) => surfaces.has(id));
      if (part) return part;
      for (const [id, [, css]] of namedParts) if (n.matches(css)) return id;
      for (const cls of n.classList) {
        if (["vs", "b", "ws-btn", "on", "selected", "hidden"].includes(cls)) continue;
        const id = "element:" + n.localName + ":" + cls;
        if (pickedToken.test(id)) return id;
      }
      for (const id of generic) if (n.matches(surface(id)[1])) return id;
    }
    return "";
  }
  function pickOnBoard() {
    const overlay = el("div", { cls: "theme-pick", tabIndex: -1, ariaLabel: "Pick a board part. Escape cancels." });
    const outline = el("span"), hint = el("strong", { text: "Pick a board part · Esc to cancel" });
    overlay.append(outline, hint);
    const at = (e) => document.elementsFromPoint(e.clientX, e.clientY).find((n) => !overlay.contains(n) && n.closest(".vs, .ea-dialog"));
    const finish = (id) => {
      dialog.removeEventListener("close", cancel);
      overlay.remove(); dialog.style.visibility = "";
      if (id) selectPart(id);
      target.focus();
    };
    const cancel = () => finish("");
    dialog.addEventListener("close", cancel);
    overlay.onpointermove = (e) => {
      const node = at(e), id = partAt(node);
      outline.hidden = !id;
      if (!id) return;
      const rect = node.getBoundingClientRect();
      Object.assign(outline.style, { left: rect.left + "px", top: rect.top + "px", width: rect.width + "px", height: rect.height + "px" });
      hint.textContent = surface(id)[0] + " · Esc to cancel";
      hint.style.top = e.clientY < 55 ? "auto" : "8px";
      hint.style.bottom = e.clientY < 55 ? "8px" : "auto";
    };
    overlay.onclick = (e) => { e.stopPropagation(); finish(partAt(at(e))); };
    overlay.onkeydown = (e) => { e.stopPropagation(); e.preventDefault(); if (e.key === "Escape") finish(""); };
    overlay.oncontextmenu = (e) => { e.preventDefault(); cancel(); };
    dialog.style.visibility = "hidden"; document.body.append(overlay); overlay.focus();
  }
  const styleGrid = el("div", { cls: "theme-grid" });
  const partInspector = el("details", { cls: "theme-group" }, el("summary", { text: "Style an individual part" }), button("Pick on board", pickOnBoard, "Click a board element to style similar parts. Escape cancels.", "b-sec"), fieldFor("Part", target), styleGrid);
  function showTarget() {
    styleGrid.replaceChildren();
    for (const [property, spec] of Object.entries(styles)) {
      const key = styleKey(target.value, property);
      const input = el("input", { id: "theme-" + property, type: spec.pattern ? "text" : "number", placeholder: "Default", value: draft.properties[key] ?? "" });
      if (spec.pattern) input.maxLength = 9;
      else { input.min = spec.minimum; input.max = spec.maximum; }
      const swatch = spec.pattern && el("input", { type: "color", ariaLabel: spec.title, value: draft.properties[key]?.slice(0, 7) || "#000000" });
      const entry = { input, swatch, spec };
      input.oninput = () => updateField(key, entry);
      if (swatch) swatch.oninput = () => { input.value = swatch.value; input.oninput(); };
      styleGrid.append(fieldFor(spec.title, swatch ? el("span", { cls: "theme-color" }, swatch, input) : input, input.id));
    }
  }
  target.onchange = showTarget;
  const dialog = el("dialog", { cls: "vs theme-editor", ariaLabel: "Appearance",
    on: { keydown: (e) => { if (e.key === "Escape") { e.preventDefault(); e.stopPropagation(); dialog.close(); } }, cancel: (e) => { e.preventDefault(); dialog.close(); }, close: () => { clearTimeout(timer); preview = undefined; render(); } } },
    el("header", { cls: "row" }, el("h3", { text: "Appearance" }), el("span", { cls: "sp" }), button("Cancel preview", () => dialog.close(), "Discard unsaved preview changes and close Appearance.", "b-ghost")),
    el("form", { cls: "theme-form cmp", noValidate: true, onsubmit: (e) => { e.preventDefault(); submit("save"); } },
      el("div", { cls: "theme-scroll" }, el("fieldset", { cls: "theme-fields" },
        el("div", { cls: "theme-picker" }, fieldFor("Theme", picker), button("Duplicate theme", duplicate, "Make an editable copy of the currently selected theme."), importBtn, exportBtn),
        fieldFor("Theme name", nameInput),
        button("Restore default theme", () => { showError(); saveLook({ palette: "editor" }); loadDraft("editor"); status.textContent = "Default theme restored."; picker.focus(); }, "Reset board colors and typography back to the default VS Code theme.", "b-ghost"),
        contrast, partInspector, groupsBox)),
      el("footer", { cls: "theme-footer" }, status, error, saveBtn)));

  let draft, library = [], timer;
  const inputs = new Map(), showError = (m = "") => { error.textContent = m; error.hidden = !m; };
  const label = (c) => PALETTES.find(([v]) => v === c)?.[1] || "Default theme";
  const same = () => !draft.unsaved && nameInput.value === draft.baseName && JSON.stringify(draft.properties) === draft.baseJson;
  const syncSaveLabel = () => { saveBtn.textContent = same() ? "Use theme" : "Save theme"; };
  function openEditor() {
    if (dialog.open) { picker.focus(); return; }
    if (!inputs.size) buildInputs();
    if (!dialog.isConnected) document.body.append(dialog);
    dialog.show();
    const find = groupsBox.querySelector("input[type=search]"); find.value = ""; find.oninput();
    const look = record(state.look) ? state.look : {};
    contrast.hidden = !isHighContrast(); showError(); loadDraft(typeof look.palette === "string" ? look.palette : "editor"); picker.focus();
  }
  function loadDraft(choice, lib = readThemes(state.look)) {
    if (choice === "draft") return;
    library = lib;
    const saved = lib.find((r) => "theme:" + r.id === choice);
    if (saved) { setDraft({ choice, id: saved.id, name: saved.theme.name, properties: saved.theme.properties }); return; }
    const builtin = PALETTES.some(([v]) => v === choice) ? choice : "editor";
    setDraft({ choice: builtin, properties: source({ palette: builtin }, kind())[0] });
  }
  function setDraft({ choice = "draft", id = "", name = "", properties, unsaved = false }) {
    draft = { choice: unsaved ? "draft" : choice, id, unsaved, properties: { ...properties }, baseName: name, baseJson: JSON.stringify(properties) };
    nameInput.value = name; selectPart(target.value);
    fillSelect(picker, [...PALETTES, ...library.map((r) => ["theme:" + r.id, r.theme.name]), ...(unsaved ? [["draft", "Unsaved theme"]] : [])]);
    picker.value = draft.choice;
    for (const [, { input }] of inputs) { input.setCustomValidity(""); input.removeAttribute("aria-invalid"); }
    for (const [k, { input }] of inputs) input.value = draft.properties[k] ?? "";
    nameInput.setCustomValidity(""); syncSaveLabel(); showError(); status.textContent = "Previewing on this board";
    preview = !draft.id && !draft.unsaved && JSON.stringify(draft.properties) === draft.baseJson ? { palette: draft.choice } : { properties: { ...draft.properties } };
    clearTimeout(timer); timer = setTimeout(() => { if (dialog.open) { render(); requestAnimationFrame(sampleColors); } }, 40);
  }
  function duplicate() {
    const base = nameInput.value.trim() || label(draft.choice), names = new Set(library.map((r) => r.theme.name.toLowerCase()));
    let suffix = " copy", name = base.slice(0, NAME_LIMIT - suffix.length) + suffix;
    for (let n = 2; names.has(name.toLowerCase()); n++) { suffix = ` copy ${n}`; name = base.slice(0, NAME_LIMIT - suffix.length) + suffix; }
    setDraft({ ...draft, id: "", name, unsaved: true }); nameInput.focus(); nameInput.select();
  }
  function buildInputs() {
    const groups = new Map();
    for (const [key, spec] of Object.entries(CONTROLS)) {
      const id = `board-theme-${key}`;
      const input = spec.enum ? fillSelect(el("select", { id }), [["", "Default"], ...(spec.options || spec.enum.map((v) => [v, v[0].toUpperCase() + v.slice(1)]))])
        : el("input", spec.type === "integer" ? { id, type: "number", min: spec.minimum, max: spec.maximum, step: 1, placeholder: "Default" } : { id, type: "text", maxLength: spec.maxLength ?? 9, placeholder: "Default", spellcheck: false });
      const swatch = spec["x-control"] === "color" ? el("input", { type: "color", ariaLabel: spec.title, title: spec.title }) : undefined;
      const entry = { input, swatch, spec }; inputs.set(key, entry);
      input.oninput = () => updateField(key, entry);
      if (swatch) swatch.oninput = () => { input.value = swatch.value + (draft.properties[key]?.slice(7) ?? ""); updateField(key, entry); };
      const g = spec["x-group"];
      if (!groups.has(g)) groups.set(g, el("details", { cls: "theme-group", open: g === G_C }, el("summary", { text: g }), el("div", { cls: "theme-grid" })));
      groups.get(g).lastElementChild.append(fieldFor(spec.title, swatch ? el("span", { cls: "theme-color" }, swatch, input) : input, id));
    }
    const find = el("input", { type: "search", ariaLabel: "Find theme controls", placeholder: "Find a color, button or board part…" });
    const rows = [...groups].map(([name, group]) => ({ name, group, fields: [...group.querySelectorAll(".fld")] }));
    find.oninput = () => {
      const q = find.value.trim().toLowerCase();
      for (const { name, group, fields } of rows) {
        for (const f of fields) f.hidden = !((name + " " + f.querySelector("label").textContent).toLowerCase().includes(q));
        group.hidden = fields.every((f) => f.hidden);
        group.open = q ? !group.hidden : name === G_C;
      }
    };
    groupsBox.replaceChildren(find, ...groups.values());
  }
  function updateField(key, { input, swatch, spec }) {
    showError();
    const v = input.value.trim(), ok = !v || !spec.pattern || matches(v, spec.pattern);
    input.setCustomValidity(ok ? "" : swatch ? "Use #RRGGBB or #RRGGBBAA." : "Enter a comma-separated font stack.");
    input.setAttribute("aria-invalid", String(!input.validity.valid));
    if (!input.validity.valid) return;
    if (!v) delete draft.properties[key]; else draft.properties[key] = spec.type === "integer" ? input.valueAsNumber : v;
    if (swatch && v) swatch.value = v.slice(0, 7);
    syncSaveLabel();
    preview = !draft.id && !draft.unsaved && JSON.stringify(draft.properties) === draft.baseJson ? { palette: draft.choice } : { properties: { ...draft.properties } };
    clearTimeout(timer); timer = setTimeout(() => { if (dialog.open) { render(); requestAnimationFrame(sampleColors); } }, 40);
  }
  function sampleColors() {
    if (!dialog.open || !draft) return;
    const drawn = drawnColors([...inputs].filter(([k, { swatch }]) => swatch && !draft.properties[k]).map(([k]) => TOKENS[k]));
    for (const [k, { swatch }] of inputs) if (swatch) swatch.value = (draft.properties[k] || drawn[TOKENS[k]] || "#000000").slice(0, 7);
  }
  let sampleCtx = null, drawnCacheKey = "", drawnCache = new Map();
  function drawnColors(names) {
    const out = {};
    if (!sampleCtx) sampleCtx = el("canvas", { width: 1, height: 1 }).getContext("2d", { willReadFrequently: true });
    const ctx = sampleCtx;
    if (!ctx) return out;
    const key = `${themeRev}|${kind()}|${typeof partsSig === "function" ? partsSig() : ""}`;
    if (key !== drawnCacheKey) { drawnCacheKey = key; drawnCache.clear(); }
    const unique = [...new Set(names.filter(Boolean))];
    const missing = unique.filter((n) => !drawnCache.has(n));
    if (missing.length) {
      const needBg = !drawnCache.has("--bg") && !missing.includes("--bg");
      const toRead = needBg ? ["--bg", ...missing] : missing;
      const frag = document.createDocumentFragment();
      const probes = toRead.map((n) => { const probe = el("span", { hidden: true }); probe.style.color = `var(${n})`; frag.append(probe); return [n, probe]; });
      boardRoot.append(frag);
      const computed = probes.map(([n, probe]) => [n, getComputedStyle(probe).color]);
      for (const [, probe] of probes) probe.remove();
      const bgColor = computed.find(([n]) => n === "--bg")?.[1] || drawnCache.get("--bg:raw") || "";
      if (bgColor) drawnCache.set("--bg:raw", bgColor);
      for (const [n, color] of computed) {
        ctx.clearRect(0, 0, 1, 1);
        if (bgColor) { ctx.fillStyle = bgColor; ctx.fillRect(0, 0, 1, 1); }
        ctx.fillStyle = color; ctx.fillRect(0, 0, 1, 1);
        drawnCache.set(n, "#" + [...ctx.getImageData(0, 0, 1, 1).data].slice(0, 3).map((x) => x.toString(16).padStart(2, "0")).join(""));
      }
    }
    for (const n of unique) out[n] = drawnCache.get(n);
    return out;
  }
  const fail = (m, t) => { showError(m); (m.startsWith("name:") ? nameInput : t).focus(); };
  function newId(lib) { for (;;) { const id = Array.from(crypto.getRandomValues(new Uint8Array(8)), (b) => (b % 36).toString(36)).join(""); if (!lib.some((r) => r.id === id)) return id; } }
  function submit(action) {
    if (!draft) return;
    showError();
    const stopAt = (list) => {
      const invalid = list.find((i) => !i.checkValidity()); if (!invalid) return false;
      const find = groupsBox.querySelector("input[type=search]"); find.value = ""; find.oninput(); const g = invalid.closest("details"); if (g) g.open = true; invalid.reportValidity(); invalid.focus(); return true;
    };
    // First, since a value that is not valid never reached the draft, which would then look unchanged.
    if (stopAt([...styleGrid.querySelectorAll("input"), ...[...inputs.values()].map(({ input }) => input)])) return;
    if (action === "save" && same() && !draft.id) {
      saveLook({ palette: draft.choice, parts: partsBeside(source({ palette: draft.choice }, kind())[0]) });
      status.textContent = "Theme saved."; picker.focus(); return;
    }
    const name = nameInput.value.trim() || (action === "export" ? label(draft.choice) : "");
    nameInput.required = action === "save"; nameInput.setCustomValidity(name ? "" : "Enter a theme name.");
    if (stopAt([nameInput])) return;
    let theme;
    try { theme = validate({ version: VERSION, name, properties: draft.properties }); } catch (e) { fail(e.message, action === "export" ? exportBtn : saveBtn); return; }
    if (action === "export") { send("exportTheme", { name: theme.name, text: `${JSON.stringify(theme, null, 2)}\n` }); return; }
    const lib = readThemes(state.look), prev = draft.id ? lib.find((r) => r.id === draft.id) : undefined;
    if (draft.id && !prev) { fail("This theme is no longer in the library.", saveBtn); return; }
    if (lib.some((r) => r !== prev && r.theme.name.toLowerCase() === theme.name.toLowerCase())) { fail("name: a saved theme already uses this name.", nameInput); return; }
    const id = prev ? prev.id : newId(lib), entry = { id, theme }, themes = prev ? lib.map((r) => (r === prev ? entry : r)) : [...lib, entry];
    saveLook({ themes, palette: "theme:" + id, parts: partsBeside(theme.properties) }); loadDraft("theme:" + id, themes); status.textContent = "Theme saved."; picker.focus();
  }
  function receive(m) {
    if (m?.type !== "importedTheme") return false;
    if (!dialog.open || !draft) return true;
    if (m.error) { showError(String(m.error)); importBtn.focus(); return true; }
    if (typeof m.text !== "string") return true;
    try {
      if (new TextEncoder().encode(m.text).length > FILE_LIMIT) throw new Error("Theme files must be 64 KiB or smaller.");
      let json; try { json = JSON.parse(m.text.replace(/^\uFEFF/, "")); } catch (e) { throw new Error(`Invalid theme JSON: ${e.message}`); }
      const theme = validate(json); setDraft({ name: theme.name, properties: theme.properties, unsaved: true }); nameInput.focus();
    } catch (e) { showError(e.message); importBtn.focus(); }
    return true;
  }
  const layer = () => (dialog.open && !dialog.style.visibility && same() && draft.choice === (state.look?.palette || "editor") ? { el: dialog, close: () => dialog.close() } : null);
  const rev = () => themeRev;
  return { PALETTES, TOKENS, choices, kind, resolve, apply, openEditor, receive, validate, layer, drawnColors, rev };
})();
