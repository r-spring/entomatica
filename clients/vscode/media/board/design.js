// The design of a theme: how each piece of the board looks, where it sits and whether it is shown. This file holds
// the list of those pieces, what may be said about each, the style sheet a design becomes and the order its places
// give. It touches no page, so the board and the tests share it, and an editor on a page of its own can.
//
// A design is data, { base, elements, place }:
//   base      the built-in palette a theme starts from ("harbour", "paper", …), so it still follows dark and light
//   elements  { "card.title": { size: 16 }, "card:needs": { fill: "#402000" } }, by the ids below, with a state after ":"
//   place     { "bar": ["bar.logo", "|", "bar.bell"], … }, by the places below; "|" pushes what follows to the far side
// What Settings can show, hide or size (parts.json) is not said here: a theme says it in its properties, as
// "part.card.age", and a value set in Settings goes before it. "part" and "links" below name those rows.
// A design is checked against these lists each time it is read. Nothing in it is run, and all that reaches the style
// sheet from it is whole numbers, words from fixed lists, colors as #RRGGBB, #RRGGBBAA or @name, and font names.
const BoardDesign = (() => {
  // ---- What may be said -----------------------------------------------------------------------------
  const FONT_NAME = `(?:[-A-Za-z0-9][ A-Za-z0-9_-]*|"[-A-Za-z0-9][ A-Za-z0-9_-]*"|'[-A-Za-z0-9][ A-Za-z0-9_-]*')`;
  const FONT = `^${FONT_NAME}(?: *, *${FONT_NAME})*$`, FONT_LIMIT = 160, FONT_RE = new RegExp(FONT);
  const HEX_RE = /^#(?:[0-9a-fA-F]{6}|[0-9a-fA-F]{8})$/, NAMED_RE = /^@([a-z]+)(?:\/(100|[1-9]?[0-9]))?$/;
  // The board's own colors by name. A part that takes one follows the theme's colors as they change. Each is
  // read from a copy made at the top of the board (ALIASES), so a card may take "@text" for its own text.
  const COLORS = {
    text: ["--fg", "Text"], title: ["--strong", "Titles"], muted: ["--muted", "Secondary text"],
    board: ["--bg", "Board background"], card: ["--card", "Card background"], popup: ["--raise", "Pop-ups"], input: ["--input", "Fields"], line: ["--hair2", "Borders"],
    accent: ["--btn", "Primary button"], accenttext: ["--btn-fg", "Primary button text"], link: ["--link", "Links"], focus: ["--focus", "Focus outline"], error: ["--err", "Errors"],
    needs: ["--needs", "Needs you"], review: ["--review", "Review"], running: ["--running", "Running"], queued: ["--queued", "Queued"], done: ["--done", "Done"],
    claude: ["--claude-color", "Claude"], codex: ["--codex-color", "Codex"], grok: ["--grok-color", "Grok"], antigravity: ["--antigravity-color", "Antigravity"],
  };
  // These two are read where they are used: the color of a card's status, and of its agent.
  const LIVE_COLORS = { status: ["var(--tone, var(--c, var(--d-text)))", "Its status color"], agent: ["var(--agent, var(--p, var(--d-text)))", "Its agent’s color"], none: ["transparent", "None"] };
  const ALIASES = `.vs { ${Object.entries(COLORS).map(([name, [v]]) => `--d-${name}: var(${v}${name === "board" ? ", var(--editor)" : name === "card" ? ", var(--card-ed)" : ""});`).join(" ")} }`;
  function colorCss(value) {
    if (typeof value !== "string") return "";
    if (HEX_RE.test(value)) return value;
    const m = NAMED_RE.exec(value);
    if (!m) return "";
    const css = Object.hasOwn(COLORS, m[1]) ? `var(--d-${m[1]})` : Object.hasOwn(LIVE_COLORS, m[1]) ? LIVE_COLORS[m[1]][0] : "";
    return !css || m[2] === undefined || m[2] === "100" ? css : `color-mix(in srgb, ${css} ${m[2]}%, transparent)`;
  }

  const whole = (v, min, max) => Number.isInteger(v) && v >= min && v <= max;
  const int = (title, min, max, unit, extra) => ({ title, kind: "int", min, max, unit, ...extra, ok: (v) => whole(v, min, max) });
  const color = (title) => ({ title, kind: "color", ok: (v) => !!colorCss(v) });
  const flag = (title) => ({ title, kind: "flag", ok: (v) => v === true });
  const pick = (title, choices) => ({ title, kind: "pick", choices, ok: (v) => choices.some(([k]) => k === v) });
  const SHADOW = { x: [-80, 80], y: [-80, 80], blur: [0, 160], spread: [-60, 60] };
  const shadowOk = (v) => v === "none" || (!!v && typeof v === "object" && !Array.isArray(v) && Object.keys(v).every((k) => k in SHADOW || k === "color" || k === "inset")
    && Object.entries(SHADOW).every(([k, [min, max]]) => whole(v[k], min, max)) && !!colorCss(v.color) && (v.inset === undefined || v.inset === true));
  const PROPS = {
    off: flag("Hidden"),
    text: color("Text color"), font: { title: "Font", kind: "font", ok: (v) => typeof v === "string" && v.length <= FONT_LIMIT && FONT_RE.test(v) },
    size: int("Size", 6, 96, "px"), weight: int("Weight", 100, 900, "", { step: 100 }), italic: flag("Italic"), caps: flag("Capitals"),
    spacing: int("Letter spacing", -10, 60, "%"), leading: int("Line height", 70, 300, "%"),
    align: pick("Align", [["left", "Left"], ["center", "Center"], ["right", "Right"]]), lines: int("Lines shown", 0, 40, ""),
    fill: color("Background"), fill2: color("Second color"), angle: int("Direction", 0, 360, "°"),
    border: color("Border color"), borderWidth: int("Border width", 0, 16, "px"),
    borderStyle: pick("Border style", [["solid", "Solid"], ["dashed", "Dashed"], ["dotted", "Dotted"], ["double", "Double"]]),
    sides: pick("On", [["all", "All sides"], ["top", "Top"], ["right", "Right"], ["bottom", "Bottom"], ["left", "Left"], ["sides", "Left and right"], ["ends", "Top and bottom"]]),
    radius: int("Corners", 0, 99, "px"), shadow: { title: "Shadow", kind: "shadow", ok: shadowOk },
    opacity: int("Opacity", 10, 100, "%"), padX: int("Space at the sides", 0, 120, "px"), padY: int("Space above and below", 0, 120, "px"), gap: int("Space between", 0, 120, "px"),
    zoom: int("Scale", 40, 300, "%"), width: int("Width", 16, 2400, "px"), height: int("Height", 2, 1600, "px"), icon: int("Icon size", 6, 120, "px"), share: int("Share of the width", 20, 500, "%"),
    x: int("Move sideways", -600, 600, "px"), y: int("Move up or down", -600, 600, "px"),
  };
  // What a letter in the list below allows.
  const LETTERS = {
    T: ["text", "font"], t: ["text", "font", "size", "weight", "italic", "caps", "spacing", "leading"], n: ["text", "font", "size", "weight", "italic", "caps", "spacing"], a: ["align"], l: ["lines"], f: ["fill", "fill2", "angle"],
    b: ["border", "borderWidth", "borderStyle", "sides"], r: ["radius"], s: ["shadow"], p: ["padX", "padY"], g: ["gap"], w: ["width"], h: ["height"], i: ["icon"], z: ["zoom"], q: ["share"],
  };
  // A state is a change of colors and lines: it never moves, resizes or hides anything.
  const STATE_PROPS = ["text", "weight", "italic", "fill", "fill2", "angle", "border", "borderWidth", "borderStyle", "shadow", "opacity"];
  const byStatus = (short, key) => `:is(.s-${short}, [data-status="${key}"], [data-phase="${key}"])`;
  const STATES = {
    needs: ["Needs you", byStatus("needs", "needs-input")], review: ["In review", byStatus("review", "review")], running: ["Running", byStatus("running", "running")],
    queued: ["Queued", byStatus("queued", "queued")], done: ["Done", byStatus("done", "done")], hover: ["Under the pointer", ":hover"], selected: ["Selected", ".on"],
  };
  const CARD_STATES = ["needs", "review", "running", "queued", "done", "hover", "selected"];

  // ---- The pieces -----------------------------------------------------------------------------------
  // [id, what it is called, the elements it is, what may be set (letters above), more]. In "more":
  //   keep    it cannot be turned off, and why                still   it cannot be nudged out of place
  //   box     it holds other parts, so its text color is theirs too
  //   vars    the board's own colors its background also is   soft    its background is only those, so tints for a status stay
  //   edged   it has a border already: true, or the sides     stripe  its left border is the status stripe, which stays
  //   quiet   elements whose own border and shadow say something (the selected card), which a plain rule leaves alone
  //   calm    marks that keep their own colors: warnings, errors and bypassed permissions
  //   hide    what turning it off hides, when that is not all of it
  //   kids    parts inside it with a font and color of their own, which follow it
  //   own     its icon size is its own size                   press   a button: it still answers the pointer
  //   w, h    how a width or height is set                    of      the wider kind it is one of
  //   part    its row in Settings, which shows and hides it   links   what else of it has a row there: { width: "size.drawerWidth" }
  const LOUD = ':is(.warn, .err, .bypass, [data-part~="card.limit"], [data-part~="card.conflicts"], [data-part~="card.openedBy"], [data-part~="card.schedule"], [data-part~="card.finishStopped"])';
  const CARD = ":is(.cd-card, .cd-pod, .tile, .st-task, .op-row)", ANY = ":is(.cd-card, .cd-pod, .tile, .st-task, .op-row, .srow, .tb tr.r)", ACTS = `:is(.cd-acts, .tile .acts, .c-act .acts, .role-actions)`;
  const MORE = '[data-focus-key^="more:"]';
  const LIST_GAP = ":is(&, & > .cd-col-list)";
  const PEEK = '[data-focus-key^="peek:"]';
  // What carries a name of the list Settings has (parts.json), given to it with asPart (parts.js).
  const tagged = (id) => `[data-part~="${id}"]`;
  const TASKS = "It is how a task is added.", AGENTS = "Every subtask and agent a session starts stays in sight.", ASKS = "It shows what is waiting for you.";
  const button = { edged: true, press: true, grow: true, states: ["hover"] };
  const LIST = [
    ["Whole board"],
    ["page", "Board background", "#board", "f", { keep: "It is the board itself.", still: true, vars: ["--bg"] }],
    ["content", "Space around everything", ".vs .scroll", "pg", { keep: "It holds the whole board.", still: true }],
    ["side.left", "Left side", '.d-side[data-side="left"]', "fbrspgw", { keep: "It is there while something is in it.", still: true, w: "panel" }],
    ["side.right", "Right side", '.d-side[data-side="right"]', "fbrspgw", { keep: "It is there while something is in it.", still: true, w: "panel" }],
    ["notice", "Notices", ".vs .note", "Tfbrsp", { keep: "Notices say when something needs fixing.", box: true, edged: true }],

    ["Top bar"],
    ["bar", "Top bar", ".ea-bar", "Tfbspg", { box: true, edged: "bottom", still: true, links: { height: "size.barHeight" }, warn: "Settings and Themes are in it. Both stay in the command list." }],
    ["bar.button", "Top bar buttons", ".ea-bar > .b", "tfbrspgiz", { ...button, kind: true }],
    ["bar.logo", "Logo", ".vs .ws-emblem", "i", { own: true, part: "bar.logo" }],
    ["bar.name", "Entomatica", ":is(.ea-bar, .ws-brand) > strong", "tfbrp", { part: "bar.name" }],
    ["bar.counts", "Counts", ".ea-bar > .ea-counts", "tfbrp", { part: "bar.counts" }],
    ...[["back", "Back"], ["undo", "Undo clear"], ["finishClean", "Finish clean"], ["horizon", "Long Horizon"], ["bell", "Notifications"], ["chat", "Chat"], ["prs", "Pull requests"], ["search", "Search"], ["theme", "Themes"], ["settings", "Settings"]]
      .map(([part, title]) => [`bar.${part}`, title, `.vs ${tagged(`bar.${part}`)}`, "tfbrspgiz", { ...button, of: "bar.button", ...(part === "settings" ? { keep: "It is the way back to every part you hide." } : { part: `bar.${part}` }) }]),

    ["Agents and starting work"],
    ["agents", "Agent strip", ".cd-fleet", "fbrspgz"],
    ["agent", "Agent boxes", ".cd-dock", "Tfbrspgwhz", { box: true, edged: true, vars: ["--card"], soft: true, quiet: ":is(.selected, .drag-over)", on: ".selected", states: ["hover", "selected"], w: "basis", h: "min", kind: true, part: "control.docks" }],
    ...[["claude", "Claude’s box"], ["codex", "Codex’s box"], ["grok", "Grok’s box"], ["antigravity", "Antigravity’s box"]]
      .map(([key, title]) => [`agent.${key}`, title, `.cd-dock[data-provider="${key}"]`, "Tfbrspgwhz", { box: true, edged: true, vars: ["--card"], soft: true, quiet: ":is(.selected, .drag-over)", on: ".selected", states: ["hover", "selected"], w: "basis", h: "min", of: "agent" }]),
    ["agent.head", "Name and allowance", ".cd-dock-head", "g"],
    ["agent.dot", "Agent color dot", ".cd-dock-head > .cd-dot", "fri", { own: true }],
    ["agent.name", "Agent name", ".cd-dock-name", "tfbrp"],
    ["agent.room", "Allowance left", ".cd-dock-room", "tfbrp", { part: "control.dockRoom" }],
    ["agent.meter", "Allowance bar", ".cd-dock > .cd-meter", "frh", { h: "fixed", part: "control.dockMeter" }],
    ["agent.level", "Allowance used", ".cd-dock > .cd-meter > i", "fr", { still: true }],
    ["agent.live", "Running task numbers", ".cd-live-dot", "tfbrspg", { edged: true, press: true, grow: true, states: ["hover"], part: "control.dockLive" }],
    ["agent.idle", "“Idle”", ".cd-dock-idle", "tfbrp"],
    ["tools", "Task, slots and accounts", ".cd-fleet-ctl", "fbrspgz", { keep: TASKS }],
    ["newtask", "New task button", ".vs .task-btn", "tfbrspgiz", { ...button, keep: TASKS }],
    ["slots", "Slots", `:is(.cd-fleet-ctl > ${tagged("strip.slots")}, .vs .slots-pill)`, "tfbrspz", { ...button, part: "strip.slots" }],
    ["accounts", "Accounts", ".vs :is([data-accounts-toggle], .up-all)", "tfbrspgiz", { ...button, part: "strip.accounts" }],
    ["recipes", "Run recipes", ".cd-recipes", "fbrspgz", { part: "control.recipes" }],
    ["recipes.label", "“Run recipes”", ".cd-recipes-label", "tfbrp"],
    ["recipe", "Recipe", ".vs .cd-recipe", "Tfbrspgz", { box: true, edged: true, vars: ["--card"], soft: true, states: ["hover"] }],
    ["recipe.name", "Recipe name", ".vs .cd-recipe-name", "t"],
    ["recipe.effort", "Recipe effort", ".vs .cd-recipe > .cd-effort", "z"],
    ["recipe.meta", "Recipe details", ".vs .cd-recipe-meta", "t"],
    ["usage", "Usage strip", ".vs .usage-strip", "fbrspgz"],
    ["usage.pill", "Usage pills", ".vs .up-pill:not(.task-pill, .slots-pill)", "tfbrspgz", { edged: true, press: true, grow: true, states: ["hover"], kind: true, part: "strip.agents" }],
    ...[["claude", "Claude’s usage"], ["codex", "Codex’s usage"], ["grok", "Grok’s usage"], ["antigravity", "Antigravity’s usage"]]
      .map(([key, title]) => [`usage.${key}`, title, `.vs .up-pill[data-provider="${key}"]`, "tfbrspgz", { edged: true, press: true, grow: true, states: ["hover"], of: "usage.pill" }]),

    ["Needs you"],
    ["decisions", "Needs-you panel", ".cd-decisions", "Tfbrspgz", { part: "control.decisions", warn: "What waits for you is still in the first column.", box: true, edged: true }],
    ["decisions.title", "Its heading", ".cd-decisions-head", "tfbrpgi", { keep: ASKS }],
    ["decision", "Question", ".cd-dec-row", "Tfbrspg", { keep: ASKS, box: true, edged: true, vars: ["--card"], soft: true, states: ["hover"] }],
    ["decision.main", "What it asks", ".cd-dec-main", "g", { keep: ASKS }],
    ["decision.title", "Question’s task", ".cd-dec-top .tt", "tl", { keep: ASKS }],
    ["decision.text", "Question text", ".cd-dec-q", "tfbrpl", { keep: ASKS }],
    ["decision.buttons", "Its buttons", ".cd-dec-acts", "fbrpg", { keep: ASKS }],

    ["Columns and lists"],
    ["column", "Columns", ":is(.cd-col, .cols > .col, .narrow-lanes > .col)", "fbrspg", { keep: "Its cards would be out of sight.", still: true, kind: true, gapAt: LIST_GAP }],
    ["column.title", "Column headings", ":is(.cd-col-h, .col-h)", "tfbrpgi", { grow: true }],
    ["column.count", "Column counts", ".cd-col-h > .count", "tfbrp", { part: "control.columnCounts" }],
    ["lane.count", "Column counts", ".col-h > .count", "tfbrp"],
    ["column.empty", "“Nothing here” boxes", ".cd-empty", "tfbrp", { edged: true }],
    ["column.tab", "Status tabs", ".counters > .ctr", "tfbrsp", { edged: true, press: true, kids: ":is(b, span)", on: '[aria-pressed="true"]', states: ["hover", "selected"] }],
    ["column.rail", "Folded columns", ".cols > .rail", "tfbrsp", { edged: true, keep: "It opens the folded column again.", still: true }],
    ["col.active", "Running & Needs You", '[data-col="active"]', "fbrspgq", { of: "column", still: true, gapAt: LIST_GAP, keep: "It holds what is running and what is waiting for you." }],
    ["col.needs", "Needs you", '[data-col="needs-input"]', "fbrspgq", { of: "column", still: true, gapAt: LIST_GAP, keep: "It holds what is waiting for you." }],
    ["col.running", "Running", '[data-col="running"]', "fbrspgq", { of: "column", still: true, gapAt: LIST_GAP, keep: "Running sessions stay in sight." }],
    ["col.review", "Review", '[data-col="review"]', "fbrspgq", { of: "column", still: true, gapAt: LIST_GAP, keep: "It holds work waiting for your review." }],
    ["col.queued", "Queued", '[data-col="queued"]', "fbrspgq", { of: "column", still: true, gapAt: LIST_GAP }],
    ["col.done", "Done", '[data-col="done"]', "fbrspgq", { of: "column", still: true, gapAt: LIST_GAP, part: "lanes.done" }],
    ["done", "Done heading", ".cd-done-head", "tfbrpgi", { part: "control.done", press: true, grow: true, states: ["hover"] }],
    ["group", "List headings", ".vs :is(.grp, .st-group)", "tfbrpgi", { still: true }],

    ["Cards"],
    ["card", "Cards", CARD, "Tfbrspghz", { h: "min", keep: "Cards are your tasks.", still: true, box: true, edged: true, stripe: ":is(.tile, .st-task, .op-row)", vars: ["--card"], soft: true, quiet: ".on", states: CARD_STATES }],
    ["row", "List rows", ".vs .srow", "Tfbrspghz", { h: "min", keep: "Rows are your tasks.", still: true, box: true, stripe: ".srow", vars: ["--card"], quiet: ".on", states: CARD_STATES }],
    ["trow", "Table rows", ".tb tr.r > td", "Tfp", { keep: "Rows are your tasks.", still: true, box: true, quiet: ".tb tr.r.on > td", states: ["needs", "review", "running", "queued", "done", "hover", "selected"], stateOf: ".tb tr.r" }],
    ["card.status", "Status icon", `:is(.cd-head, .srow, .cd-dec-top, .cd-kid-btn, .op-state) > .sti`, "i", { part: "card.status" }],
    ["card.word", "Status word", ".op-state > .op-state-word", "tfbrp", { keep: "It says what the task is doing." }],
    ["card.pill", "Status label", ".c-st > .pill", "tfbrpi", { part: "card.status", grow: true }],
    ["card.id", "Task number", `:is(:is(.cd-head, .cd-dec-top, .cd-kid-btn) > .cd-id, .op-id, .t-m > ${tagged("card.number")})`, "tfbrp", { part: "card.number" }],
    ["card.title", "Card title", ":is(.cd-head, .t-h > h3, .row-t, .c-task > div, .st-heading, .op-identity) > .tt", "ta", { links: { lines: "card.titleLines" }, keep: "It is what the task is called." }],
    ["card.age", "Age", `${ANY} .age`, "tfbrp", { part: "card.age" }],
    ["card.agent", "Agent and model", `${ANY} :is(.cd-agent, .agent-tag, .op-provider, .op-model, .st-meta > ${tagged("card.agent")})`, "tfbrpg", { part: "card.agent", kids: ":is(.provider-name, .provider-model)" }],
    ["card.badge", "Agent badge", `${ANY} .pb`, "tfbrz", { edged: true, part: "card.agentBadge" }],
    ["card.dot", "Agent dot", ":is(.cd-agent, .cd-dec-top, .cd-kid-btn) > .cd-dot", "fri", { own: true }],
    ["card.effort", "Effort bars", ":is(.cd-meta, .cd-dec-top, .cd-kid-btn) > .cd-effort", "z", { part: "card.effort" }],
    ["card.perm", "Permission mark", ".vs .cd-perm", "tfbrpi", { edged: true, grow: true, calm: ".bypass", part: "card.permission", warn: "Bypassed permissions are always marked." }],
    ["card.account", "Account", `.cd-meta > ${tagged("card.account")}`, "tfbrp", { part: "card.account" }],
    ["card.worktree", "Worktree", `:is(.cd-meta, .st-meta, .t-m, .op-context) > ${tagged("card.worktree")}`, "tfbrp", { part: "card.worktree" }],
    ["card.place", "Where it opens", `:is(.st-meta, .op-facts, .t-m) > ${tagged("card.place")}`, "tfbrp", { part: "card.place" }],
    ["card.chip", "Card labels", `${ANY} .chip`, "tfbrp", { edged: true, grow: true, calm: LOUD, hide: `:not(${LOUD})`, warn: "Warnings and errors are still shown." }],
    ["card.family", "Parent task", ".op-family", "tfbrp", { part: "operator.family" }],
    ["card.line", "What it is doing", `:is(.cd-line, .op-line, ${ANY} .ln)`, "tfbrpl", { calm: LOUD, part: "card.line", kids: "span:last-child", warn: "Warnings and errors are still shown." }],
    ["card.step", "Next step", ".st-step", "tfbrpl", { calm: LOUD, keep: "It says what to do next." }],
    ["card.said", "Its last words", `${ANY} .said`, "tfbrpl", { part: "card.said" }],
    ["card.agents", "Subtasks", `${ANY} .ag-strip`, "Tfbrpz", { keep: AGENTS, box: true, kids: ":is(.ag-head, .ag-open)" }],
    ["card.progress", "Subtask bar", ".cd-pod-bar", "fbrpgz", {}],
    ["card.track", "Subtask progress", ".cd-pod-track", "frh", { h: "fixed", part: "control.podTrack" }],
    ["card.facts", "Session details", ".op-facts", "tfbrpg", { part: "operator.facts" }],
    ["card.buttons", "Card buttons row", ACTS, "fbrpga", { keep: "It holds Stop.", flex: true }],
    ["card.button", "Card buttons", `:is(${ACTS}, .cd-acts-end, .tile .acts-end, .c-act .acts-end, .cd-dec-acts, .cd-kid) > .b`, "tfbrspgiz", { ...button, calm: ".b-danger", keep: "They start, answer and stop tasks." }],
    ["card.main", "Action buttons", `${ACTS} > .b:not(${PEEK}, ${MORE}, [data-card-action="stop"])`, "tfbrspgiz", { ...button, of: "card.button", part: "card.buttons", warn: "Start, and the way to its session, stay." }],
    ["card.peek", "Peek", `:is(${ANY}, .cd-kid) ${PEEK}`, "tfbrspgiz", { ...button, of: "card.button", part: "card.peek" }],
    ["card.more", "More", `:is(${ANY}, .cd-kid, .cd-dec-row) ${MORE}`, "tfbrsiz", { ...button, of: "card.button", keep: "It holds every other button." }],
    ["card.stop", "Stop", `:is(${ANY}, .cd-kid) [data-card-action="stop"]`, "tfbrspgiz", { ...button, of: "card.button", keep: "It stops a running session." }],
    ["card.end", "More and Stop", ":is(.cd-acts-end, .tile .acts-end, .c-act .acts-end)", "gz", { keep: "It holds Stop." }],
    ["card.kids", "Subtasks", ".cd-pod-kids", "fbrpg", { keep: "Subtasks are tasks too." }],
    ["subtask", "Subtask row", ".cd-kid", "Tfbrspgz", { keep: "Subtasks are tasks too.", still: true, box: true, edged: true, quiet: ".on", states: CARD_STATES }],

    ["Open card"],
    ["open", "Open card panel", ".vs .drawer", "fbrs", { links: { width: "size.drawerWidth" }, keep: "It is the card you opened.", still: true, edged: ["left", "bottom"], vars: ["--raise"] }],
    ["open.close", "Its Close bar", ".vs .dr-bar", "fbp", { keep: "It closes the card.", still: true, edged: "bottom" }],
    ["open.card", "Open card", ".vs .card[data-task]", "Tfbrspg", { keep: "It is the card you opened.", still: true, box: true, edged: true, stripe: ".card", vars: ["--card"], soft: true, states: ["needs", "review", "running", "queued", "done"] }],
    ["open.head", "Head of the card", ".card[data-task] > .d-head", "fbrpg", { keep: "It says which task this is." }],
    ["open.top", "Status and age", ".d-head > .d-top", "fbrpg", { keep: "It says what the task is doing." }],
    ["open.status", "Status", ".d-top > .pill", "tfbrpi", { part: "open.status", grow: true }],
    ["open.age", "Age", ".d-top > .age", "tfbrp", { part: "open.status" }],
    ["open.session", "Session name", ".d-head > .session-label", "tfbrp", { part: "open.session" }],
    ["open.title", "Title", ".d-head > .d-title", "tfbrpa", { keep: "It is what the task is called." }],
    ["open.meta", "Agent and labels", ".d-head > .d-meta", "fbrpg"],
    ["open.agent", "Agent and model", ".d-meta > .agent-tag", "tfbrpg", { part: "open.agent", kids: ":is(.provider-name, .provider-model)" }],
    ["open.chip", "Labels", ".d-meta .chip", "tfbrp", { edged: true, calm: LOUD, part: "open.chips", warn: "Warnings and errors are still shown." }],
    ["open.line", "What it is doing", ".card[data-task] > .ln", "tfbrpl", { calm: LOUD, part: "open.line", kids: "span:last-child", warn: "Warnings and errors are still shown." }],
    ["open.jumps", "Jump buttons", ".card[data-task] > .ea-strip", "fbrpgz", { edged: true, part: "open.jump" }],
    ["open.buttons", "Buttons", ".card[data-task] > .acts", "fbrpgza", { keep: "It holds Stop.", flex: true }],
    ["open.body", "Sections", ".card[data-task] > .d-body", "fbrpg", { keep: "It holds what the session says and asks." }],
    ["open.section", "Section", ".d-body > .d-sec", "Tfbrspg", { box: true, keep: "Turn off sections one at a time.", kind: true }],
    ["open.heading", "Section heading", ".d-sec > h3", "tfbrpa", { flex: true }],
    ["open.quote", "Quoted reply", ".card[data-task] .quote", "tfbrsp"],
    ["open.code", "Output", ".card[data-task] pre", "tfbrsp"],
    ...[["now", "Now", "", ASKS], ["goal", "Goal", "goal"], ["run", "Subtasks", "", `${AGENTS} Settings can fold it.`], ["processes", "Processes", "processes"], ["activityStrip", "Activity strip", "activityStrip"], ["reply", "Latest reply", "reply"], ["terminal", "Screen or terminal", "screen"],
      ["pr", "Pull request", "pr"], ["work", "What changed", "work"], ["checks", "Checks", "checks"], ["todos", "Its own list", "todos"], ["turns", "Prompts and answers", "turns"], ["prompts", "Prompt", "prompt"], ["activity", "Activity", "activity"], ["timeline", "Timeline", "timeline"],
      ["delegation", "Delegation", "", "It shows what the session did to other tasks."], ["details", "Details", "details"]]
      .map(([sec, title, part, keep]) => [`open.${sec}`, title, `.d-sec[data-sec="${sec}"]`, "Tfbrspg", { box: true, of: "open.section", ...(part ? { part: `open.${part}` } : { keep }) }]),

    ["New task form"],
    ["form", "New task form", ".vs .cmp-wrap", "Tfp", { keep: TASKS, still: true, box: true }],
    ["form.panel", "Its panel", ".vs :is(.cmp-pop, .modal)", "fbrs", { keep: TASKS, still: true, edged: true, vars: ["--raise"], links: { width: "size.composerWidth" } }],
    ["form.title", "“New task”", ".cmp-h > h3", "tfbrp"],
    ["form.key", "Agent key", ".vs .agent-key", "tfbrpg", { edged: true, part: "new.agentKey" }],
    ["form.recipes", "Recipes", ".cmp > .cmp-recipes", "fbrpgz", { part: "new.recipes" }],
    ["form.prompt", "Prompt box", ".cmp > .cmp-box", "Tfbrsp", { keep: "It is where the task is written.", edged: true, box: true }],
    ["form.hint", "Prompt hint", "#ea-prompt-hint", "t", { part: "new.hint" }],
    ["form.run", "What will run", ".cmp > .ea-run", "tfbrp", { part: "new.summary" }],
    ["form.fields", "Agent, model and the rest", ".cmp > .cmp-grid", "fbrpg", { keep: "It says how the task will run." }],
    ["form.field", "Pickers", ".cmp-grid select", "nfbrh", { edged: true, grow: true, h: "fixed" }],
    ["form.options", "Switches", ".cmp > .cmp-opts", "Tfbrpg", { box: true, keep: "It says where the task will work." }],
    ["form.add", "Add and start buttons", ".cmp > .add", "fbrpgz", { keep: TASKS }],

    ["Everywhere"],
    ["button", "Buttons", ".vs .b.b-sec", "tfbrsp", { ...button, kind: true }],
    ["button.main", "Main buttons", ".vs .b.b-pri", "tfbrsp", { ...button, keep: "They do the next thing a task needs." }],
    ["button.quiet", "Quiet buttons", ".vs .b.b-ghost", "tfbrsp", button],
    ["button.stop", "Stop buttons", ".vs .b.b-danger", "tfbrsp", { ...button, keep: "They stop a running session." }],
    ["chip", "Labels", ".vs .chip", "tfbrp", { edged: true, calm: LOUD, hide: `:not(${LOUD})`, warn: "Warnings and errors are still shown." }],
    ["count", "Counts", ".vs .count", "tfbrp"],
    ["field", "Search and text fields", ".vs :is(.find, input:not([type=checkbox], [type=radio], [type=range]), textarea, select)", "nfbr", { edged: true, still: true, keep: "It takes what you type." }],
    ["popup", "Pop-ups", ".vs .pop", "fbrs", { edged: true, still: true, vars: ["--raise"], keep: "It opens when you ask for it." }],

    ["Starter and Operator"],
    ["role.guide", "Getting started", ".st-guide", "tfbrp", { part: "starter.guide" }],
    ["role.tools", "Tool row", ".role-tools", "fbrpg", { keep: TASKS }],
    ["role.find", "Search", ".role-tools > .find", "fbrsw", { edged: true, w: "basis" }],
    ["role.filters", "Status filters", ".role-filters", "fbrpgz", { part: "filter.states" }],
    ["op.state", "Status", ".op-state", "fbrpgw", { still: true, w: "pane", keep: "It says what the task is doing." }],
    ["op.identity", "Number and title", ".op-identity", "fbrpg", { still: true, keep: "It says which task this is." }],
    ["op.agent", "Agent, model and effort", ".op-agent", "fbrpgw", { still: true, w: "pane" }],
    ["role.section", "Sections", ".st-section", "fbrp", { still: true, keep: "They hold your tasks." }],

    ["Inbox layout"],
    ["inbox.rail", "Sidebar", ".ib-rail", "Tfbspgw", { box: true, still: true, w: "pane", vars: ["--side"], keep: TASKS }],
    ["inbox.nav", "Filters", ".ib-nav button", "tfbrpgi", { part: "inbox.states", press: true, edged: true, grow: true, states: ["hover", "selected"], kids: "span:not(.sti, .count)" }],
    ["inbox.usage", "Usage", ".ib-usage", "Tfbrpg", { box: true, part: "inbox.usage" }],
    ["inbox.list", "Card list", ".ib-list", "fbs", { still: true, links: { width: "inbox.listWidth" }, keep: "It lists your tasks." }],
    ["inbox.find", "Search bar", ".ib-find", "fbpg", { keep: "Notices show in it." }],
    ["inbox.open", "Reading pane", ".ib-insp", "fbspq", { still: true, keep: "It is the card you opened." }],

    ["Focus layout"],
    ["focus.counts", "Counts", ".f-sum", "Tfbrpg", { box: true, part: "focus.counts" }],
    ["focus.count", "One count", ".f-ct", "tfbrpg", { kids: "span" }],
    ["focus.number", "Its number", ".f-ct > b", "t"],
    ["focus.main", "Card in focus", ".f-grid > .f-col:first-child", "fbrspgq", { still: true, keep: ASKS }],
    ["focus.side", "Everything else", ".f-grid > .f-col:last-child", "fbrspg", { still: true, part: "focus.side", links: { width: "focus.sideWidth" } }],
    ["focus.dock", "New task bar", ".vs .dock", "Tfbsp", { box: true, still: true, part: "focus.newTask" }],

    ["Table layout"],
    ["table.bar", "Tool bar", ".tb-bar", "fbrspg", { keep: TASKS }],
    ["table.filter", "Status filters", ".vs .fc", "tfbrpg", { part: "filter.states", edged: true, press: true, grow: true, kids: "b", states: ["hover", "selected"] }],
    ["table", "Table", ".tb", "Tfbrs", { box: true, still: true, keep: "It lists your tasks." }],
    ["table.head", "Column headings", ".tb th", "tfbpa", { still: true }],
    ...[["status", "Status", "c-st", "status"], ["task", "Task", "c-task", ""], ["agent", "Agent", "c-agent", "agent"], ["now", "Now", "c-now", "now"], ["age", "Updated", "c-age", "updated"], ["actions", "Actions", "c-act", "actions"]]
      .map(([key, title, cls, part]) => [`tcol.${key}`, `${title} column`, `.tb :is(th, td).${cls}`, key === "task" ? "Tfa" : "Tfaw", { box: true, still: true, w: "cell", ...(part ? { part: `table.${part}` } : { keep: "It says which task each row is." }) }]),

    ["Orbit, the timelines, Edition and Deck"],
    ["ws.header", "Header", ".ws-header", "Tfbspgh", { box: true, edged: "bottom", still: true, h: "min", vars: ["--w-surface"], keep: TASKS }],
    ["ws.find", "Search", ".ws-header .find", "fbrsw", { edged: true, w: "basis", part: "filter.search" }],
    ["ws.customize", "Customize", ".ws-header .ws-custom", "tfbrspgi", button],
    ["ws.tools", "Tools", '.ws-header [data-focus-key="ws-tools"]', "tfbrspi", { ...button, keep: "Settings are in it." }],
    ["ws.notices", "Notices", ".ws-notices", "p", { still: true, keep: "Notices say when something needs fixing." }],
    ["ws.footer", "Footer", ".ws-footer", "Tfbspgh", { box: true, edged: "top", still: true, h: "min" }],
    ["ws.counts", "Status filters", ".ws-counts", "fbrpg", { part: "ws.counts" }],
    ["ws.filter", "One status filter", ".ws-counts .ws-filter", "tfbrpgi", { ...button, on: '[aria-pressed="true"]', states: ["hover", "selected"] }],
    ["ws.utilities", "Usage and buttons", ".ws-utilities", "fbrpg"],
    ["ws.main", "Main area", ".ws-main", "f", { still: true, keep: "It holds the whole layout." }],
    ["ws.state", "Status", ".ws-frame .ws-state", "tfbrpgi", { keep: "It says what the task is doing." }],
    ["ws.agent", "Agent", ".ws-frame .ws-agent", "tfbrpg"],
    ["ws.model", "Model", ".ws-frame .ws-model", "tfbrp"],
    ["ws.age", "Age", ".ws-frame .age", "tfbrp"],
    ["ws.title", "Selected title", ".ws-info > .ws-heading", "tfbrpa", { keep: "It is what the task is called." }],
    ["ws.copy", "Selected text", ".ws-info > .ws-copy", "tfbrpl"],
    ["ws.actions", "Buttons", ".ws-frame .ws-actions", "fbrpga", { flex: true, keep: "It holds Stop." }],
    ["ws.open", "Open task", ".ws-frame .ws-open", "tfbrspgi", button],
    ["orbit.map", "Map", ".orb-map", "fbrsq", { still: true, keep: "It shows your tasks." }],
    ["orbit.info", "Selected task", ".orb-inspector", "Tfbrspw", { box: true, still: true, w: "pane", keep: ASKS }],
    ["orbit.heading", "Map title", ".orb-caption > h1", "tfbrp"],
    ["orbit.planet", "Planets", ".orb-planet", "fbrs", { keep: "Each one is a task.", still: true, states: ["hover"] }],
    ["orbit.title", "Planet names", ".orb-label > .orb-title", "tfbrp", { keep: "It is what the task is called." }],
    ["orbit.sub", "Planet agents", ".orb-label > .orb-sub", "tfbrp"],
    ["orbit.center", "Center", ".orb-center", "Tz", { box: true }],
    ["orbit.pages", "Page buttons", ".orb-pages", "fbrpg", { keep: "It turns to the rest of your tasks." }],
    ["time.bar", "Timeline bar", ".tk-bar", "Tfbpg", { box: true, still: true, keep: "It moves through time." }],
    ["time.heading", "Timeline title", ".tk-bar > h1", "tfbrp"],
    ["time.follow", "Follow", ".tk-bar .tk-follow", "tfbrspg", { ...button, part: "ws.timeFollow" }],
    ["time.legend", "What the colors mean", ".tk-legend", "fbrpg", { still: true, part: "ws.timeLegend" }],
    ["time.kind", "One kind of activity", ".tk-legend > .tk-chip", "tfbrpg", { edged: true, press: true, states: ["hover"] }],
    ["time.head", "Column headings", ".tk-head", "Tfb", { box: true, still: true, keep: "Columns are moved and sized here." }],
    ["time.pane", "Pane headings", ".tk-pane-top", "Tfb", { box: true, still: true, keep: "Panes are moved and folded here." }],
    ["tracks.row", "Sessions of Tracks", ".tr-row", "Tfb", { box: true, still: true, keep: "Rows are your tasks.", on: ".tr-on", states: CARD_STATES }],
    ["tracks.title", "Session names of Tracks", ".tr-label > strong", "tfbrp", { keep: "It is what the task is called." }],
    ["tracks.agent", "Agent and status of Tracks", ".tr-label > .tr-provider", "tfbrp"],
    ["tracks.log", "Event log of Tracks", ".tr-log", "Tf", { box: true, still: true, part: "ws.tracksLog" }],
    ["rundown.head", "Sessions of Rundown", ".rd-h", "Tfb", { box: true, still: true, keep: "Each one is a task." }],
    ["rundown.cell", "Slices of time", ".rd-cell", "Tfb", { box: true, still: true, keep: "They say what each session did." }],
    ["rails.row", "Lines of the log", ".ra-row", "Tfb", { box: true, still: true, keep: "They say what each session did." }],
    ["rails.now", "Now, below the log", ".ra-now", "Tfb", { box: true, still: true, keep: ASKS }],
    ["timesheet.sum", "Totals", ".ts-sum", "Tfb", { box: true, still: true, keep: "Folding it is on the board." }],
    ["timesheet.row", "Sessions of Timesheet", ".ts-row", "Tfb", { box: true, still: true, keep: "Rows are your tasks." }],
    ["edition.mast", "Masthead", ".ed-mast", "Tfbpg", { box: true, part: "ws.editionMasthead" }],
    ["edition.date", "Date", ".ed-mast > .ed-date", "tfbrp", { kids: ":is(strong, span)" }],
    ["edition.paper", "Paper’s name", ".ed-mast > .ed-paper", "tfbrpa"],
    ["edition.stats", "Counts", ".ed-mast > .ed-stats", "tfbrp", { kids: ":is(strong, span)" }],
    ["edition.article", "Lead story", ".ed-article", "Tfbrspq", { box: true, still: true, keep: ASKS }],
    ["edition.head", "Headline", ".ed-lead > .ed-head", "tfbrpa", { keep: "It is what the task is called." }],
    ["edition.request", "Its request", ".ed-lead > .ed-request", "tfbrpl"],
    ["edition.index", "Other stories", ".ed-index", "Tfbrspq", { box: true, still: true, keep: "It lists your other tasks." }],
    ["edition.story", "Story", ".ed-story", "Tfbrp", { box: true, still: true, keep: "Stories are your tasks.", states: CARD_STATES }],
    ["edition.number", "Story numbers", ".ed-ordinal", "tfbrp"],
    ["edition.title", "Story titles", ".ed-storyline > .ed-title", "tfbrpl", { keep: "It is what the task is called." }],
    ["edition.deck", "Story text", ".ed-storyline > .ed-deck", "tfbrpl"],
    ["deck.shelf", "Session list", ".dk-shelf", "Tfbrspw", { box: true, still: true, w: "pane", part: "ws.deckShelf" }],
    ["deck.entry", "Session", ".dk-entry", "Tfbrp", { box: true, still: true, keep: "Each one is a task.", on: ".dk-chosen", states: CARD_STATES }],
    ["deck.number", "Session numbers", ".dk-num", "tfbrp"],
    ["deck.title", "Session names", ".dk-label > strong", "tfbrp", { keep: "It is what the task is called." }],
    ["deck.bench", "Bench", ".dk-bench", "Tfbrspq", { box: true, still: true, keep: "It holds the sessions you picked." }],
    ["deck.bar", "Bench bar", ".dk-bar", "Tfbrpg", { box: true }],
    ["deck.monitor", "Monitor", ".dk-monitor", "Tfbrs", { box: true, still: true, edged: true, keep: "It is a session you picked.", on: ".dk-hot", states: ["hover", "selected", "needs", "review", "running", "queued", "done"] }],
    ["deck.head", "Monitor head", ".dk-monitor > .dk-head", "Tfbpg", { box: true, keep: "It says which session this is." }],
    ["deck.foot", "Monitor buttons", ".dk-monitor > .dk-foot", "fbpg", { keep: "It holds Stop." }],
  ];

  const GROUPS = [], ELEMENTS = new Map();
  for (const [id, title, sel, letters, more = {}] of LIST) {
    if (!sel) { GROUPS.push({ title: id, ids: [] }); continue; }
    const can = [...letters].flatMap((c) => LETTERS[c]);
    if (!more.keep && !more.part) can.push("off");
    can.push("opacity");
    if (!more.still) can.push("x", "y");
    ELEMENTS.set(id, { ...more, id, title, sel, group: GROUPS.at(-1).title, can: new Set(can), states: more.states || [] });
    GROUPS.at(-1).ids.push(id);
  }
  // The parts found all over the board come first in the style sheet, so a part with a place of its own wins.
  const RANKED = [...ELEMENTS].sort(([, a], [, b]) => (b.group === "Everywhere") - (a.group === "Everywhere"));
  const get = (id) => ELEMENTS.get(id) || null;
  const stateSel = (e, state) => (state === "selected" && e.on) || STATES[state][1];
  const canState = (e, prop) => STATE_PROPS.includes(prop) && e.can.has(prop);

  // ---- The places -----------------------------------------------------------------------------------
  // Where pieces sit in relation to each other. kind:
  //   order  the items of one flowing row or column, in any order; "|" pushes what follows to the far side
  //   panes  side by side panes with their own widths         stack  bands from top to bottom
  //   rows   the parts of one card, in any number of rows     cells  the columns of a table
  //   zones  blocks above, beside or below the board's own columns
  // An item is [id, how it is found inside the box, …more that goes with it].
  const parts = (home, list) => list.map(([id, sel]) => [id, home, sel]);
  const PLACES = {
    bar: { title: "Top bar", kind: "order", box: ".ea-bar", space: ".sp", items: [["bar.logo", ".ws-emblem"], ["bar.name", "strong"], ["bar.theme", tagged("bar.theme")], ["bar.back", tagged("bar.back")], ["bar.counts", ".ea-counts"], ["bar.undo", tagged("bar.undo")], ["bar.finishClean", tagged("bar.finishClean")],
      ["|"], ...["bar.horizon", "bar.bell", "bar.chat", "bar.prs", "bar.search", "bar.settings"].map((id) => [id, tagged(id)])] },
    agents: { title: "Agent strip", kind: "order", box: ".cd-fleet", push: true, items: [["agent.claude", '[data-provider="claude"]'], ["agent.codex", '[data-provider="codex"]'], ["agent.grok", '[data-provider="grok"]'],
      ["agent.antigravity", '[data-provider="antigravity"]'], ["|"], ["tools", ".cd-fleet-ctl"]] },
    dock: { title: "Agent boxes", kind: "order", box: ".cd-dock", down: true, items: [["agent.head", ".cd-dock-head"], ["agent.meter", ".cd-meter"], ["agent.live", ".cd-dock-live", ".cd-drop-hint"]] },
    "dock.head": { title: "Name and allowance", kind: "order", box: ".cd-dock-head", push: true, items: [["agent.dot", ".cd-dot"], ["agent.name", ".cd-dock-name"], ["|"], ["agent.room", ".cd-dock-room"]] },
    tools: { title: "Task, slots and accounts", kind: "order", box: ".cd-fleet-ctl", items: [["newtask", ".task-btn"], ["slots", tagged("strip.slots")], ["accounts", "[data-accounts-toggle]"]] },
    usage: { title: "Usage strip", kind: "order", box: ".usage-strip", also: ".usage-strip > .up-providers", items: [["newtask", ".task-pill"], ["slots", ".slots-pill"], ["usage.claude", '.up-pill[data-provider="claude"]'],
      ["usage.codex", '.up-pill[data-provider="codex"]'], ["usage.grok", '.up-pill[data-provider="grok"]'], ["usage.antigravity", '.up-pill[data-provider="antigravity"]'], ["accounts", ".up-all"]] },
    decision: { title: "Questions", kind: "order", box: ".cd-dec-row", items: [["decision.main", ".cd-dec-main"], ["decision.buttons", ".cd-dec-acts"]] },
    "decision.main": { title: "What it asks", kind: "order", box: ".cd-dec-main", down: true, items: [["decision.title", ".cd-dec-top"], ["decision.text", ".cd-dec-q"]] },
    "page.control": { title: "The board", kind: "zones", look: "control", box: ".cd-main", body: ".cd-body", items: [["agents", ".cd-fleet"], ["recipes", ".cd-recipes"], ["decisions", ".cd-decisions"]] },
    "page.lanes": { title: "The board", kind: "zones", look: "lanes", box: ".l-main", body: ".l-body", items: [["usage", ".ea-lanes-head"]] },
    "page.focus": { title: "The board", kind: "zones", look: "focus", box: ".f-main", body: ".f-body", items: [["focus.counts", ".f-sum"], ["usage", ".usage-strip"]] },
    "page.table": { title: "The board", kind: "zones", look: "table", box: ".tb-main", body: ".tb-body", items: [["table.bar", ".tb-bar"], ["usage", ".usage-strip"]] },
    columns: { title: "Columns", kind: "panes", box: ".cd-grid", grid: '.vs[data-look="control"][data-mode="wide"] .cd-grid', wide: 981, items: [["col.active", '[data-col="active"]', "fr"], ["col.review", '[data-col="review"]', "fr"], ["col.queued", '[data-col="queued"]', "fr"]] },
    lanes: { title: "Columns", kind: "panes", flex: true, box: ".cols", items: [["col.queued", '[data-col="queued"]', "fr"], ["col.running", '[data-col="running"]', "fr"], ["col.review", '[data-col="review"]', "fr"],
      ["col.needs", '[data-col="needs-input"]', "fr"], ["col.done", '[data-col="done"]', "fr"]] },
    inbox: { title: "Panes", kind: "panes", box: '.vs[data-look="inbox"][data-mode="wide"] .ib', items: [["inbox.rail", ".ib-rail", "208px", "168px"], ["inbox.list", ".ib-list", "min(var(--inbox-list-w, 380px), 50%)", "min(var(--inbox-list-w, 280px), 50%)"], ["inbox.open", ".ib-insp", "fr"]] },
    "inbox.rail": { title: "Sidebar", kind: "order", box: ".ib-rail", down: true, items: [["newtask", ".task-btn"], ["inbox.nav", ".ib-nav"], ["inbox.usage", ".ib-usage"]] },
    focus: { title: "Panes", kind: "panes", box: '.vs[data-look="focus"][data-mode="wide"] .f-grid', items: [["focus.main", ".f-col:first-child", "fr"], ["focus.side", ".f-col:last-child", "min(var(--focus-side-w, 340px), 50%)", "min(var(--focus-side-w, 280px), 50%)"]] },
    table: { title: "Table columns", kind: "cells", items: [["tcol.status", ".c-st"], ["tcol.task", ".c-task"], ["tcol.agent", ".c-agent"], ["tcol.now", ".c-now"], ["tcol.age", ".c-age"], ["tcol.actions", ".c-act"]] },
    card: { title: "Cards", kind: "rows", root: ".cd-card, .cd-pod", items: [...parts(".cd-head", [["card.status", ".sti"], ["card.id", ".cd-id"], ["card.title", ".tt"], ["card.age", ".age"]]),
      ...parts(".cd-meta", [["card.agent", ".cd-agent"], ["card.effort", ".cd-effort"], ["card.perm", ".cd-perm"], ["card.account", tagged("card.account")], ["card.worktree", tagged("card.worktree")], ["card.chip", "*"]]),
      ...parts("", [["card.line", ".cd-line"], ["card.said", ".said"], ["card.progress", ".cd-pod-bar"], ["card.agents", ".ag-strip"]]),
      ...parts(".cd-acts", [["card.peek", PEEK], ["card.main", "*"], ["card.end", ".cd-acts-end"]]), ["card.kids", "", ".cd-pod-kids"]],
      rows: [["card.agent", "card.effort", "card.perm", "card.account", "card.worktree", "card.chip"], ["card.status", "card.id", "card.title", "card.age"], ["card.line"], ["card.said"], ["card.progress"], ["card.agents"], ["card.peek", "card.main", "|", "card.end"], ["card.kids"]] },
    tile: { title: "Cards", kind: "rows", root: ".tile", items: [...parts(".t-h", [["card.title", "h3"], ["card.age", ".age"]]), ...parts("", [["card.line", ".ln"], ["card.said", ".said"], ["card.agents", ".ag-strip"]]),
      ...parts(".t-m", [["card.agent", ".agent-tag"], ["card.chip", "*"]]), ...parts(".acts", [["card.peek", PEEK], ["card.main", "*"], ["card.end", ".acts-end"]])],
      rows: [["card.agent", "card.chip"], ["card.title", "card.age"], ["card.line"], ["card.said"], ["card.agents"], ["card.peek", "card.main", "|", "card.end"]] },
    starter: { title: "Cards", kind: "rows", root: ".st-task", items: [...parts(".st-heading", [["card.title", ".tt"], ["card.age", ".age"]]), ["card.step", "", ".st-step"],
      ...parts(".st-meta", [["card.agent", tagged("card.agent")], ["card.place", tagged("card.place")], ["card.worktree", tagged("card.worktree")], ["card.chip", "*"]]),
      ...parts(".role-actions", [["card.peek", PEEK], ["card.stop", '[data-card-action="stop"]'], ["card.more", MORE], ["card.main", "*"]]), ["card.agents", "", ".ag-strip"]],
      rows: [["card.title", "card.age"], ["card.step"], ["card.agent", "card.place", "card.worktree", "card.chip"], ["card.peek", "card.main", "card.stop", "card.more"], ["card.agents"]] },
    row: { title: "List rows", kind: "rows", root: ".srow", at: ".row-m", items: [...parts(".row-t", [["card.title", ".tt"], ["card.age", ".age"], ["card.peek", PEEK]]),
      ...parts(".row-s", [["card.line", ".ln"], ["card.chip", "*"], ["card.agent", ".agent-tag"]]), ...parts("", [["card.said", ".said"], ["card.agents", ".ag-strip"]])],
      rows: [["card.title", "card.age", "card.peek"], ["card.line", "card.chip", "card.agent"], ["card.said"], ["card.agents"]] },
    open: { title: "Open card", kind: "order", box: ".vs .card[data-task]", down: true, items: [["open.head", ".d-head"], ["open.line", ".ln"], ["open.jumps", ".ea-strip"], ["open.buttons", ".acts"], ["open.body", ".d-body"]] },
    "open.head": { title: "Head of the open card", kind: "order", box: ".card[data-task] > .d-head", down: true, items: [["open.top", ".d-top"], ["open.session", ".session-label"], ["open.title", ".d-title"], ["open.meta", ".d-meta"]] },
    "open.body": { title: "Sections of the open card", kind: "order", box: ".card[data-task] > .d-body", down: true, items: [["open.goal", '[data-sec="goal"]', ".act-ctx"], ...["now", "run", "activityStrip", "reply", "terminal", "work", "checks", "pr", "todos", "turns", "prompts", "activity", "timeline", "delegation", "details"]
      .map((sec) => [`open.${sec}`, `[data-sec="${sec}"]`])] },
    form: { title: "New task form", kind: "order", box: ".vs .cmp", down: true, rest: "form.fields", items: [["form.recipes", ".cmp-sub", ".cmp-recipes"], ["form.prompt", ".cmp-box"], ["form.fields", ".cmp-grid"], ["form.options", ".cmp-opts"], ["form.run", ".ea-run"], ["form.add", ".ea-reason", ".add"]] },
    "ws.frame": { title: "Bands", kind: "stack", box: ".vs .ws-frame", items: [["ws.header", "head", "auto"], ["ws.notices", "activity", "auto"], ["ws.main", "work", "minmax(0, 1fr)"], ["ws.footer", "foot", "auto"]] },
    "role.tools": { title: "Tool row", kind: "order", box: ".role-tools", items: [["role.find", ".find"], ["role.filters", ".role-filters"], ["accounts", ".b-sec"], ["newtask", ".task-btn"]] },
    "ws.header": { title: "Header", kind: "order", box: ".ws-header", space: ".ws-history", items: [["bar.logo", ".ws-brand"], ["bar.theme", tagged("bar.theme")], ["|"], ["ws.find", ".find"], ["ws.customize", ".ws-custom"], ["newtask", ".ws-create"], ["ws.tools", '[data-focus-key="ws-tools"]']] },
    "ws.footer": { title: "Footer", kind: "order", box: ".ws-footer", items: [["ws.counts", ".ws-counts"], ["ws.utilities", ".ws-utilities"]] },
    "ws.utilities": { title: "Usage and buttons", kind: "order", box: ".ws-utilities", items: [["usage", ".usage-strip"], ...["bar.horizon", "bar.bell", "bar.chat", "bar.prs"].map((id) => [id, tagged(id)])] },
    operator: { title: "Task rows", kind: "panes", cols: true, box: '.vs[data-look="operator"][data-mode="wide"] .op-row', wide: 991, items: [["op.state", ".op-state", "90px"], ["op.identity", ".op-identity", "minmax(150px, 1fr)"], ["op.agent", ".op-agent", "minmax(135px, .72fr)"],
      ["card.facts", ".op-facts", "minmax(95px, .36fr)"], ["card.age", ".age", "48px"], ["card.buttons", ".role-actions", "minmax(290px, .8fr)"]] },
    orbit: { title: "Panes", kind: "panes", box: '.vs[data-look="orbit"][data-mode="wide"] .orb-work', items: [["orbit.map", ".orb-map", "fr"], ["orbit.info", ".orb-inspector", "clamp(318px, 28%, 440px)"]] },
    edition: { title: "Panes", kind: "panes", box: '.vs[data-look="edition"][data-mode="wide"] .ed-body', items: [["edition.article", ".ed-article", "fr", "", 162], ["edition.index", ".ed-index", "fr"]] },
    "edition.mast": { title: "Masthead", kind: "order", box: ".ed-mast", items: [["edition.date", ".ed-date"], ["edition.paper", ".ed-paper"], ["edition.stats", ".ed-stats"]] },
    deck: { title: "Panes", kind: "panes", box: '.vs[data-look="deck"][data-mode="wide"] .dk-grid', items: [["deck.shelf", ".dk-shelf", "clamp(232px, 21%, 372px)"], ["deck.bench", ".dk-bench", "fr"]] },
  };
  const ZONES = ["top", "left", "right", "bottom"];
  for (const [id, place] of Object.entries(PLACES)) {
    place.id = id;
    place.ids = place.items.map(([item]) => item);
    place.spaced = place.kind === "rows" || place.ids.includes("|") && place.kind === "order";
    // The board's own arrangement.
    place.usual = place.kind === "rows" ? place.rows : place.kind === "zones" ? { top: place.ids, left: [], right: [], bottom: [] } : place.ids;
  }
  const same = (a, b) => JSON.stringify(a) === JSON.stringify(b);
  const copy = (v) => (v === undefined ? undefined : JSON.parse(JSON.stringify(v)));

  // A list with each known item in it once. One it does not name goes beside what comes before it in the board's own order.
  function fullList(list, all) {
    const out = (Array.isArray(list) ? list : []).filter((x, i, a) => all.includes(x) && a.indexOf(x) === i);
    all.forEach((x, i) => {
      if (out.includes(x)) return;
      let at = -1;
      for (let j = i - 1; j >= 0 && at < 0; j--) at = out.indexOf(all[j]);
      out.splice(at + 1, 0, x);
    });
    return out;
  }
  function fullRows(rows, usual) {
    const all = usual.flat().filter((x) => x !== "|"), seen = new Set(), out = [];
    for (const row of Array.isArray(rows) ? rows : []) {
      let spaced = false;
      const kept = (Array.isArray(row) ? row : []).filter((x) => {
        if (x === "|") { if (spaced) return false; return (spaced = true); }
        if (!all.includes(x) || seen.has(x)) return false;
        seen.add(x); return true;
      });
      if (kept.some((x) => x !== "|")) out.push(kept);
    }
    usual.forEach((row, r) => row.forEach((x, i) => {
      if (x === "|" || seen.has(x)) return;
      seen.add(x);
      // Beside a neighbor of its own row, else in a row of its own under the last one that comes before it.
      for (let j = i - 1; j >= 0; j--) { const home = row[j] !== "|" && out.find((o) => o.includes(row[j])); if (home) { home.splice(home.indexOf(row[j]) + 1, 0, x); return; } }
      for (let j = i + 1; j < row.length; j++) { const home = row[j] !== "|" && out.find((o) => o.includes(row[j])); if (home) { home.splice(home.indexOf(row[j]), 0, x); return; } }
      let at = 0;
      for (let k = r - 1; k >= 0 && !at; k--) for (const y of usual[k]) at = Math.max(at, y === "|" ? 0 : out.findIndex((o) => o.includes(y)) + 1);
      out.splice(at, 0, [x]);
    }));
    return out;
  }
  function fullZones(value, all) {
    const out = {}, seen = new Set(), given = value && typeof value === "object" && !Array.isArray(value) ? value : {};
    for (const zone of ZONES) out[zone] = (Array.isArray(given[zone]) ? given[zone] : []).filter((x) => all.includes(x) && !seen.has(x) && seen.add(x));
    out.top = fullList(out.top, all.filter((x) => out.top.includes(x) || !seen.has(x)));
    return out;
  }
  const fullPlace = (place, value) => (place.kind === "rows" ? fullRows(value, place.usual) : place.kind === "zones" ? fullZones(value, place.ids) : fullList(value, place.ids));
  // A place as a design has it, whole; the board's own arrangement when the design leaves it alone.
  function placeOf(design, id) {
    const place = PLACES[id], value = design?.place?.[id];
    return value === undefined ? copy(place.usual) : fullPlace(place, value);
  }

  // Puts one item somewhere else in a place, and gives the whole place back. "to" is one of
  //   { beside: item, side: "before" | "after" }, and for rows also side "above" | "below": a row of its own
  //   { far: "start" | "end", in: item }  the near or far side of the row that "in" is in
  //   { zone: "left", at: 0 }             for zones
  function move(id, value, item, to) {
    const place = PLACES[id], now = value === undefined ? copy(place.usual) : fullPlace(place, value);
    if (!place.ids.includes(item)) return now;
    if (place.kind === "zones") {
      const next = Object.fromEntries(ZONES.map((z) => [z, now[z].filter((x) => x !== item)]));
      const zone = to.zone || ZONES.find((z) => now[z].includes(to.beside));
      if (!zone || to.beside === item) return now;
      const at = to.beside ? next[zone].indexOf(to.beside) + (to.side === "after" || to.side === "below" ? 1 : 0) : Math.max(0, Math.min(to.at ?? next[zone].length, next[zone].length));
      next[zone].splice(at, 0, item);
      return next;
    }
    if (to.beside === item) return now;
    if (place.kind !== "rows") {
      const next = now.filter((x) => x !== item);
      if (to.far) next.splice(to.far === "end" ? next.length : 0, 0, item);
      else next.splice(next.indexOf(to.beside) + (to.side === "after" || to.side === "below" ? 1 : 0), 0, item);
      return next;
    }
    const anchor = to.beside || to.in, next = now.map((row) => row.filter((x) => x !== item)).filter((row) => row.some((x) => x !== "|"));
    const r = next.findIndex((row) => row.includes(anchor));
    if (r < 0) return now;
    if (to.side === "above" || to.side === "below") { next.splice(r + (to.side === "below" ? 1 : 0), 0, [item]); return next; }
    const row = next[r];
    if (to.far === "end") { if (!row.includes("|")) row.push("|"); row.push(item); }
    else if (to.far === "start") row.unshift(item);
    else row.splice(row.indexOf(anchor) + (to.side === "after" ? 1 : 0), 0, item);
    return next;
  }

  // ---- Reading one ----------------------------------------------------------------------------------
  // What is not known, not allowed there or out of range is left out and counted, so a design of a later
  // version still gives all that this one can draw.
  const record = (v) => !!v && typeof v === "object" && !Array.isArray(v);
  function clean(raw) {
    const design = { elements: {}, place: {} };
    let dropped = 0;
    if (!record(raw)) return { design, dropped };
    if (typeof raw.base === "string" && /^[a-z][a-z-]{0,30}$/.test(raw.base)) design.base = raw.base; else if (raw.base !== undefined) dropped++;
    for (const [key, props] of Object.entries(record(raw.elements) ? raw.elements : {})) {
      const [id, state, extra] = key.split(":"), e = get(id);
      if (!e || !record(props) || extra !== undefined || (state !== undefined && !e.states.includes(state))) { dropped++; continue; }
      const kept = {};
      for (const [prop, value] of Object.entries(props)) {
        const allowed = Object.hasOwn(PROPS, prop) && (state === undefined ? e.can.has(prop) : canState(e, prop));
        if (allowed && PROPS[prop].ok(value)) kept[prop] = copy(value); else dropped++;
      }
      if (Object.keys(kept).length) design.elements[key] = kept;
    }
    for (const [id, value] of Object.entries(record(raw.place) ? raw.place : {})) {
      if (!Object.hasOwn(PLACES, id) || !value || typeof value !== "object") { dropped++; continue; }
      const place = PLACES[id], whole = fullPlace(place, value);
      if (!same(whole, fullPlace(place, place.usual))) design.place[id] = whole;
    }
    return { design, dropped };
  }
  const isEmpty = (design) => !design || (!Object.keys(design.elements || {}).length && !Object.keys(design.place || {}).length);
  // The parts a design turns off, by name, for the message after an import.
  const hidden = (design) => Object.entries(design?.elements || {}).filter(([key, p]) => p.off && get(key)).map(([key]) => get(key).title);

  // ---- The style sheet ------------------------------------------------------------------------------
  // Every rule weighs the same (:where() weighs nothing, and #_ matches nothing and weighs an id), so the order
  // here decides: a wide kind first, the one part after it, states after both, and what is turned off last. All
  // are !important, over the board's own and over a theme's "style." properties. What the board has hidden stays hidden.
  const END = ":not([hidden], #_ #_)";
  const rule = (sel, decls, state = "") => (decls.length ? `:where(${sel})${state}${END} { ${decls.map(([p, v]) => `${p}: ${v} !important;`).join(" ")} }` : "");
  const SIDES = { all: ["top", "right", "bottom", "left"], sides: ["left", "right"], ends: ["top", "bottom"], top: ["top"], right: ["right"], bottom: ["bottom"], left: ["left"] };
  const shadowCss = (s) => (s === "none" ? "none" : `${s.inset ? "inset " : ""}${s.x}px ${s.y}px ${s.blur}px ${s.spread}px ${colorCss(s.color)}`);

  function textDecls(e, p, hc) {
    const out = [], css = hc ? "" : colorCss(p.text);
    if (css) {
      if (e.box) for (const v of ["--fg", "--strong", "--w-ink"]) out.push([v, css]);
      if (e.box) for (const v of ["--muted", "--w-muted"]) out.push([v, `color-mix(in srgb, ${css} 74%, transparent)`]);
      out.push(["color", css]);
    }
    return out;
  }
  function typeDecls(e, p) {
    const out = [];
    if (p.font) { out.push(["font-family", p.font]); if (e.box) out.push(["--font-ui", p.font], ["--w-ui", p.font], ["--w-font", p.font]); }
    if (p.size) { out.push(["font-size", `${p.size}px`]); if (e.grow) out.push(["height", "auto"]); if (e.grow && !p.leading) out.push(["line-height", "1.35"]); }
    if (p.weight) out.push(["font-weight", p.weight]);
    if (p.italic) out.push(["font-style", "italic"]);
    if (p.caps) out.push(["text-transform", "uppercase"]);
    if (p.spacing !== undefined) out.push(["letter-spacing", `${p.spacing / 100}em`]);
    if (p.leading) out.push(["line-height", p.leading / 100]);
    return out;
  }
  function fillDecls(e, p, state, hc) {
    const a = hc ? "" : colorCss(p.fill), b = hc ? "" : colorCss(p.fill2), out = [];
    if (a) {
      for (const v of e.vars || []) out.push([v, a]);
      if (!e.soft || state) out.push(["background-color", a]);
    }
    if (b) out.push(["background-image", `linear-gradient(${p.angle ?? 180}deg, ${a || "transparent"}, ${b})`]);
    else if (a) out.push(["background-image", "none"]);
    return out;
  }
  function borderDecls(e, p, hc, sides) {
    const css = hc ? "" : colorCss(p.border), own = e.edged === true ? SIDES.all : Array.isArray(e.edged) ? e.edged : SIDES[e.edged] || [], out = [];
    // The sides it was given, else the ones it has, else all of them. A side with no line yet gets one.
    const on = p.sides ? SIDES[p.sides] : own.length ? own : SIDES.all, some = css || p.borderStyle || p.borderWidth !== undefined;
    for (const side of sides) {
      if (!on.includes(side)) { if (p.sides) out.push([`border-${side}-width`, "0"]); continue; }
      const bare = some && !own.includes(side), width = p.borderWidth ?? (bare ? 1 : undefined), style = p.borderStyle || (bare ? "solid" : "");
      if (width !== undefined) out.push([`border-${side}-width`, `${width}px`]);
      if (style) out.push([`border-${side}-style`, style]);
      if (css) out.push([`border-${side}-color`, css]);
    }
    return out;
  }
  function sizeDecls(e, p) {
    const out = [], w = p.width, h = p.height;
    if (p.align) out.push(["text-align", p.align], ...(e.flex ? [["justify-content", { left: "flex-start", center: "center", right: "flex-end" }[p.align]]] : []));
    if (p.padX !== undefined) out.push(["padding-left", `${p.padX}px`], ["padding-right", `${p.padX}px`]);
    if (p.padY !== undefined) out.push(["padding-top", `${p.padY}px`], ["padding-bottom", `${p.padY}px`]);
    if (p.zoom) out.push(["zoom", p.zoom / 100]);
    if (w && e.w !== "pane" && e.w !== "panel") {
      if (e.w === "basis") out.push(["flex", `0 1 ${w}px`], ["min-width", "0"], ["max-width", "100%"]);
      else if (e.w === "cell") out.push(["width", `${w}px`], ["box-sizing", "border-box"]);
      else out.push(["width", `${w}px`], ["max-width", "100%"], ["flex", "0 0 auto"], ["box-sizing", "border-box"]);
    }
    if (h) {
      if (e.h === "min") out.push(["min-height", `${h}px`]);
      else out.push(["height", `${h}px`], ["min-height", "0"], ["max-height", "none"], ["box-sizing", "border-box"]);
    }
    if (p.icon && e.own) out.push(["width", `${p.icon}px`], ["height", `${p.icon}px`]);
    if (p.x || p.y) out.push(["translate", `${p.x || 0}px ${p.y || 0}px`]);
    return out;
  }
  // Where a state is said: on the part itself, or for a table's cells on their row.
  function stateAt(e, state) {
    if (e.stateOf) return [`:is(${e.stateOf})${stateSel(e, state)} > td`, ":not(.d-never)"];
    return [e.calm ? `:is(${e.sel}):not(${e.calm})` : e.sel, stateSel(e, state) + (e.press && state === "hover" ? ":where(:enabled)" : "")];
  }
  function stateRule(e, state, decls, quiet = false) {
    const [sel, st] = stateAt(e, state);
    return rule(quiet && e.quiet ? `:is(${sel}):not(${e.quiet})` : sel, decls, st);
  }
  function baseRules(e, p, hc) {
    const out = [], { sel } = e, plain = e.calm ? `:is(${sel}):not(${e.calm})` : sel, still = e.quiet ? `:is(${plain}):not(${e.quiet})` : plain;
    out.push(rule(plain, textDecls(e, p, hc)), rule(sel, typeDecls(e, p)));
    if (e.kids && (p.text || p.font || p.size)) {
      const follow = [...(p.text && !hc ? [["color", "inherit"]] : []), ...(p.font ? [["font-family", "inherit"]] : []), ...(p.size ? [["font-size", "inherit"]] : [])];
      out.push(rule(`:is(${plain}) > ${e.kids}, :is(${plain}) :is(.provider-name, .provider-model)`, follow));
    }
    out.push(rule(e.soft ? plain : still, fillDecls(e, p, "", hc)));
    // What answers the pointer still does with a color of its own.
    if (p.fill && !e.soft && !hc && e.states.includes("hover")) out.push(stateRule(e, "hover", [["background-color", `color-mix(in srgb, ${colorCss(p.fill)} 86%, var(--d-text))`]], true));
    if (p.border !== undefined || p.borderWidth !== undefined || p.borderStyle || p.sides) {
      if (e.stripe) {
        out.push(rule(`:is(${still}):is(${e.stripe})`, borderDecls(e, p, hc, ["top", "right", "bottom"])));
        out.push(rule(`:is(${still}):not(${e.stripe})`, borderDecls(e, p, hc, SIDES.all)));
      } else out.push(rule(still, borderDecls(e, p, hc, SIDES.all)));
    }
    if (p.radius !== undefined) out.push(rule(sel, [["border-radius", `${p.radius}px`]]));
    if (p.shadow && !hc) out.push(rule(still, [["box-shadow", shadowCss(p.shadow)]]));
    if (p.opacity && !hc) out.push(rule(sel, [["opacity", p.opacity / 100]]));
    out.push(rule(sel, sizeDecls(e, p)));
    if (p.gap !== undefined) out.push(rule(e.gapAt ? e.gapAt.replaceAll("&", `:is(${sel})`) : sel, [["gap", `${p.gap}px`]]));
    // A panel is as wide as the side bar there, whatever its width in a tab.
    if (p.width && e.w === "panel") out.push(rule(`.vs[data-mode="wide"] :is(${sel})`, [["width", `min(${p.width}px, 100%)`], ["min-width", "0"], ["max-width", "100%"]]));
    if (p.lines !== undefined) out.push(rule(sel, p.lines ? [["display", "-webkit-box"], ["-webkit-box-orient", "vertical"], ["-webkit-line-clamp", p.lines], ["overflow", "hidden"], ["white-space", "normal"]] : [["-webkit-line-clamp", "none"], ["white-space", "normal"], ["overflow", "visible"]]));
    if (p.lines !== undefined && e.kids) out.push(rule(`:is(${sel}) > ${e.kids}`, [["white-space", "normal"], ["display", "inline"], ["-webkit-line-clamp", "none"]]));
    if (p.icon && !e.own) out.push(rule(`:is(${sel}) .ic`, [["width", `${p.icon}px`], ["height", `${p.icon}px`]]));
    return out;
  }
  function stateRules(e, state, p, hc) {
    if (hc) return [];
    const [sel, st] = stateAt(e, state);
    const decls = [...textDecls(e, p, hc), ...(p.weight ? [["font-weight", p.weight]] : []), ...(p.italic ? [["font-style", "italic"]] : []), ...fillDecls(e, p, state, hc),
      ...(p.shadow ? [["box-shadow", shadowCss(p.shadow)]] : []), ...(p.opacity ? [["opacity", p.opacity / 100]] : [])];
    const out = [rule(sel, decls, st)], lines = p.border !== undefined || p.borderWidth !== undefined || p.borderStyle;
    if (lines && e.stripe) out.push(rule(`:is(${sel}):is(${e.stripe})`, borderDecls(e, p, hc, ["top", "right", "bottom"]), st), rule(`:is(${sel}):not(${e.stripe})`, borderDecls(e, p, hc, SIDES.all), st));
    else if (lines) out.push(rule(sel, borderDecls(e, p, hc, SIDES.all), st));
    if (e.kids && p.text) out.push(rule(`:is(${sel})${st} > ${e.kids}`, [["color", "inherit"]]));
    return out;
  }

  // ---- Places as style ------------------------------------------------------------------------------
  const inBox = (place, sel) => [place.box, place.also].filter(Boolean).map((box) => `${box} > ${sel}`).join(", ");
  function orderRules(place, list, isOff) {
    // What has no place in the list goes last, or beside the part the place names, where it can be seen.
    const out = [rule(inBox(place, "*"), [["order", place.rest ? list.indexOf(place.rest) * 10 + 5 : 999]])], byId = new Map(place.items.map(([id, ...sels]) => [id, sels]));
    let push = false;
    const before = [];
    list.forEach((id, i) => {
      if (id === "|") { if (place.space) out.push(rule(inBox(place, place.space), [["order", i * 10]])); else push = true; return; }
      byId.get(id).forEach((sel, j) => out.push(rule(inBox(place, sel), [["order", i * 10 + j]])));
      // Without a spacer of its own, the first part shown after "|" keeps its distance.
      if (push && place.push && !isOff(id)) { const [sel] = byId.get(id); out.push(rule(`${place.box}${before.length ? `:not(:has(> :is(${before.join(", ")}):not([hidden])))` : ""} > ${sel}`, [["margin-left", "auto"]])); before.push(sel); }
      else if (place.push) out.push(rule(inBox(place, byId.get(id)[0]), [["margin-left", "0"]]));
    });
    return out;
  }
  function paneRules(place, list, elements, isOff) {
    const out = [], byId = new Map(place.items.map((item) => [item[0], item])), usual = !list;
    list = list || place.ids;
    const own = (id) => elements[id] || {}, changed = !usual || list.some((id) => own(id).width || own(id).share);
    if (!changed) return out;
    const shown = list.filter((id) => !isOff(id));
    // The cells of a row that wraps under itself have a column each. In the rest, their order is enough.
    const at = place.cols ? shown.map((id, i) => rule(inBox(place, byId.get(id)[1]), [["grid-column", i + 1]])) : list.map((id, i) => rule(inBox(place, byId.get(id)[1]), [["order", i + 1]]));
    if (!place.cols) out.push(...at);
    if (place.flex) {
      for (const id of shown) if (own(id).share) out.push(rule(`${place.box} > .col:is(${byId.get(id)[1]})`, [["flex", `${own(id).share / 100} 1 0`], ["max-width", "none"]]));
      return out;
    }
    const tracks = (small) => shown.map((id) => {
      const [, , size, less, weight] = byId.get(id), p = own(id);
      if (size === "fr") return `minmax(0, ${(p.share || weight || 100) / 100}fr)`;
      return p.width ? `min(${p.width}px, 60%)` : small && less ? less : size;
    }).join(" ");
    const grid = (small) => rule(place.grid || place.box, [["grid-template-columns", tracks(small)]]);
    out.push(place.wide ? `@media (min-width: ${place.wide}px) { ${[grid(false), ...(place.cols ? at : [])].join(" ")} }` : grid(false));
    if (place.items.some(([, , , less]) => less)) out.push(`@media (max-width: 1039px) { ${grid(true)} }`);
    return out;
  }
  function placeRules(design, isOff) {
    const out = [], { place, elements } = design;
    for (const def of Object.values(PLACES)) {
      const value = place[def.id];
      if (def.kind === "panes") { out.push(...paneRules(def, value && fullPlace(def, value), elements, isOff)); continue; }
      if (value === undefined) continue;
      if (def.kind === "order") out.push(...orderRules(def, fullPlace(def, value), isOff));
      if (def.kind === "stack") {
        const byId = new Map(def.items.map((item) => [item[0], item])), list = fullPlace(def, value);
        out.push(rule(def.box, [["grid-template-areas", list.map((id) => `"${byId.get(id)[1]}"`).join(" ")], ["grid-template-rows", list.map((id) => byId.get(id)[2]).join(" ")]]));
      }
    }
    return out;
  }
  // High contrast keeps VS Code's own colors: a design then gives its sizes, places and what is turned off.
  // "partOn" says whether a row of Settings is on, and "hide" is what the rows that are off hide, as selectors: said
  // again at this weight, so a part a design has moved or given lines stays out of sight all the same.
  function css(design, { hc = false, partOn = () => true, hide = [] } = {}) {
    if (isEmpty(design)) return "";
    const isOff = (id) => { const e = get(id); return !!e && (e.part ? !partOn(e.part) : !!design.elements[id]?.off); };
    const base = [], states = [], off = [];
    for (const [id, e] of RANKED) {
      const p = design.elements[id];
      if (p) {
        base.push(...baseRules(e, p, hc));
        if (p.off) off.push(rule(e.hide ? `:is(${e.sel})${e.hide}` : e.sel, [["display", "none"]]));
      }
      for (const state of e.states) if (design.elements[`${id}:${state}`]) states.push(...stateRules(e, state, design.elements[`${id}:${state}`], hc));
    }
    return [ALIASES, ...base, ...states, ...placeRules(design, isOff), ...off, ...hide.map((sel) => rule(sel, [["display", "none"]]))].filter(Boolean).join("\n");
  }

  return { FONT, FONT_LIMIT, COLORS, LIVE_COLORS, PROPS, SHADOW, STATES, STATE_PROPS, GROUPS, ELEMENTS, PLACES, ZONES, get, canState, stateSel, colorCss, shadowCss, clean, css, isEmpty, hidden, fullPlace, placeOf, move, same, copy };
})();
if (typeof module === "object" && module.exports) module.exports = BoardDesign;
