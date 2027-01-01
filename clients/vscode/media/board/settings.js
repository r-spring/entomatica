// Entomatica board page: unified Settings page (parts.js, parts.json, agent defaults, Finish/sync,
// agents' own panels, folder actions, and VS Code extension settings). New to this project (GPL-3.0-only).

const eaDialog = el("dialog", { cls: "vs ea-dialog settings", ariaLabel: "Settings" });
let settingsLive = [];
const syncSettings = () => { if (eaDialog.open) for (const sync of settingsLive) sync(); };

const PANEL_SWITCHES = [
  { id: "claude", name: "Claude’s panel", agent: "Claude", extension: "Claude Code", relay: "entomatica-claude", how: () => state.claudePanel, reach: "in this VS Code profile" },
  { id: "codex", name: "Codex’s panel", agent: "Codex", extension: "Codex", relay: "entomatica-codex", how: () => state.codexPanel, reach: "in every VS Code profile on this computer" },
  { id: "grok", name: "Grok’s panel", agent: "Grok", extension: "Grok", relay: "entomatica-grok", how: () => (commandAtLeast("0.22.0") ? state.grokPanel : ""), reach: "in every VS Code profile on this computer" },
];
const PANEL_NOTES = {
  missing: (p) => `The ${p.extension} extension is not installed in this VS Code profile.`,
  restart: (p) => `Connected, but ${p.agent} in this window has not started through ${p.relay} yet.`,
  broken: (p) => `${p.relay} is not where the setting says, so nothing opens in this panel.`,
  connected: (p) => `Tasks can open in it, ${p.reach}.`,
};
function panelControls() {
  return [el("h3", { text: "Agents’ own panels" }), ...PANEL_SWITCHES.map((p) => {
    const box = el("input", { type: "checkbox", data: { focusKey: `panel:${p.id}` }, on: { change: () => { const on = box.checked; box.checked = !on; send(p.id + (on ? "Connect" : "Disconnect")); } } });
    const note = el("span", { cls: "muted", role: "status" });
    const restart = button("Restart extensions…", () => send("restartExtensions"), "Restart every extension in this window. The editor says what that does and asks first. Terminals keep running.", "b-sec");
    const again = button("Connect again…", () => send(p.id + "Connect"), "Point the setting at the program where it is now. The editor asks first.", "b-sec");
    const row = el("div", { cls: "set-panel" }, el("label", { title: `Let tasks open in ${p.name} ${p.reach}. The editor names the one setting it changes, and asks first.` }, box, ` ${p.name}`), note, restart, again);
    const sync = () => {
      const how = p.how();
      row.hidden = !how; box.checked = how === "connected" || how === "restart" || how === "broken"; box.disabled = how === "missing";
      restart.hidden = how !== "restart"; again.hidden = how !== "broken";
      setText(note, PANEL_NOTES[how] ? PANEL_NOTES[how](p) : "Tasks cannot open in it.");
    };
    sync(); settingsLive.push(sync); return row;
  })];
}

// ---- Setting rows -------------------------------------------------------------------------------
function settingRow({ id, name, about, box, control = box, paint, changed, reset }) {
  const back = iconButton(`${name}: back to its default`, "refresh", () => reset());
  back.classList.add("set-back"); back.dataset.focusKey = `set-back:${id}`;
  box.id = `set-${id}`;
  const label = el("label", { htmlFor: box.id, text: name });
  const row = el("div", { cls: "set-row", title: about, data: { setting: id } }, ...(box.type === "checkbox" ? [box, label] : [label, control]), back);
  const sync = () => { paint(); back.disabled = !changed(); row.classList.toggle("set-own", !back.disabled); };
  sync(); settingsLive.push(sync); return row;
}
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
    const pair = colorPairInput({ id: `set-${p.id}`, label: p.name, placeholder: "Theme’s" });
    const show = typedBox(pair.input, (v) => partFits(p, v), "Use #RRGGBB or #RRGGBBAA.", save);
    pair.swatch.onchange = () => save(pair.swatch.value + String(partValue(p.id) || "").slice(7));
    swatches.push([p, pair.swatch]);
    return row(pair.input, () => show(partValue(p.id)), pair.el);
  }
  const box = choose(p.name, []); let sig = "";
  const items = () => (p.kind === "theme" ? BoardTheme.choices(state.look) : partChoices(p));
  box.onchange = () => save(box.value);
  return row(box, () => {
    const now = items(), key = JSON.stringify(now), value = partValue(p.id);
    if (key !== sig) { sig = key; fillSelect(box, now); }
    box.value = now.some(([v]) => v === value) ? value : partDefault(p);
  });
}
const settingsGrid = (rows) => el("div", { cls: "set-grid" }, rows);
function partGrid(parts) {
  const swatches = [], grid = settingsGrid(parts.map((p) => partRow(p, swatches)));
  if (swatches.length) {
    let lastStamp = "";
    const sync = () => {
      const stamp = `${BoardTheme.rev?.() ?? 0}|${BoardTheme.kind()}|${partsSig()}`;
      if (stamp === lastStamp) return;
      lastStamp = stamp;
      const drawn = BoardTheme.drawnColors(swatches.filter(([p]) => !partValue(p.id)).map(([p]) => partDrawn(p)));
      for (const [p, swatch] of swatches) if (document.activeElement !== swatch) swatch.value = (partValue(p.id) || drawn[partDrawn(p)] || "#000000").slice(0, 7);
    };
    sync(); settingsLive.push(sync);
  }
  return grid;
}

// ---- Groups -------------------------------------------------------------------------------------
const partGroup = (p) => p.id.slice(0, p.id.indexOf("."));
const partsIn = (group) => PART_LIST.parts.filter((p) => partGroup(p) === group);
const changedParts = (parts = PART_LIST.parts) => parts.filter((p) => partChanged(p.id));
const SETTINGS_OWN = { start: "What new tasks start on", finish: "Finish and sync", panels: "Agents’ own panels", addons: "Add-ons", measure: "Measurement", folder: "This folder", editor: "This extension in VS Code" };
const SETTINGS_OWN_TEXT = {
  start: "default agent provider model effort permission place opens in worktree account ultracode goal swarm new task",
  finish: "finish sync merge push pull delivery branch rebase conflict check review clean",
  panels: "claude codex grok panel extension relay restart connect disconnect",
  addons: "addons add-ons wyarden ento-zon battle royale update packages publisher install enable disable start stop panel access grants revoke delete data purge-data uninstall lifecycle status",
  measure: "measurement measure usage tokens calls readings gaps coverage providers transcripts start pause resume stop inspect fields export summary delete kept measurements retention private status",
  folder: "this folder slots limit capability profiles import entomatical turn off board command",
};
const settingsHeading = (name, parts) => {
  const back = button("Put these back", () => saveParts(Object.fromEntries(parts.map((p) => [p.id, undefined]))), "Set everything under this heading back to its default", "b-ghost");
  const sync = () => { back.hidden = !changedParts(parts).length; };
  sync(); settingsLive.push(sync);
  return el("div", { cls: "row set-head" }, el("h3", { text: name }), el("span", { cls: "sp" }), back);
};
const settingsClose = () => eaDialog.close(), thenClose = (fn) => () => { settingsClose(); fn(); };
const GROUP_MORE = {
  layout: () => [button("Appearance…", thenClose(() => BoardTheme.openEditor()), "Make, save, import and export whole themes.", "b-sec", "layout"),
    button("Open board in a tab", thenClose(() => send("openTab")), "Open a wide copy of this board in an editor tab beside your code.", "b-sec")],
  color: () => [button("Appearance…", thenClose(() => BoardTheme.openEditor()), "Make, save, import and export whole themes. A color set here goes before the theme’s.", "b-sec", "layout")],
  strip: () => [button(`${state.occupied} of ${state.limit} slots…`, thenClose(() => send("limit")), "Change the maximum number of tasks allowed to run at the same time.", "b-sec")],
  acct: () => [button("Usage meters…", thenClose(() => openMeters("")), "Choose which of each account’s usage meters are shown.", "b-sec")],
  card: () => {
    const back = button("Put every lane back in its own order", () => { saveLayout({ order: Object.fromEntries(BoardOrder.LANES.map((k) => [k, null])) }); back.disabled = true; },
      "Forget the order you set in every lane by dragging a card, or with Alt+Up and Alt+Down on it. Only the order shown changes.", "b-sec");
    back.disabled = !Object.keys(boardUi.order).length; return [back];
  },
};
function groupBlocks(group, name, parts = partsIn(group), whole = true) {
  const set = parts.filter((p) => !p.always), always = whole ? parts.filter((p) => p.always) : [], more = whole ? GROUP_MORE[group]?.() : null;
  return [settingsHeading(name, set), partGrid(set), more && el("div", { cls: "row" }, more),
    always.length && el("p", { cls: "muted", text: `Always shown: ${always.map((p) => p.name).join(", ")}.` }),
    group === "keys" && whole && el("p", { cls: "muted", text: "Shift + Left / Right changes lane in Lanes. Escape closes what is open. The menu key opens a card’s menu." })];
}
function folderControls() {
  return [el("h3", { text: state.folder ? `This folder · ${state.folder}` : "This folder" }),
    el("p", { cls: "muted", text: [state.command && `entomatica ${state.command}`, state.pushed ? "Live updates from the command" : "Reading the board every two seconds"].filter(Boolean).join(" · ") }),
    el("div", { cls: "row" },
      button(`${state.occupied} of ${state.limit} slots…`, thenClose(() => send("limit")), "Change the maximum number of tasks allowed to run at the same time.", "b-sec"),
      (typeof ensureProfileEditor === "function" || typeof openProfileEditor === "function") && button("Capability profiles…", thenClose(() => (typeof ensureProfileEditor === "function" ? ensureProfileEditor() : openProfileEditor())), "Create, check and apply the capability profiles tasks use. Nothing is applied until you choose to.", "b-sec"),
      state.entomaticalTasks > 0 && button(`Import from Entomatical (${state.entomaticalTasks})…`, thenClose(() => send("importEntomatical")), "Convert open and done Entomatical cards with their history into this board. Leaves .entomatical/ untouched.", "b-sec"),
      button("Turn off in this folder", thenClose(() => send("off")), "Stop showing and reading this folder’s board. Tasks and running sessions are left alone.", "b-ghost"))];
}

// ---- Add-ons ------------------------------------------------------------------------------------
const addonRequest = (action, extra) => send("addon", { action, ...extra });
const ADDON_RETENTIONS = [["", "Add-on default"], ["volatile", "Volatile"], ["7d", "7 days"], ["30d", "30 days"], ["90d", "90 days"], ["keep", "Keep"]];
function addonSectionRows(addonId) {
  const slots = Array.isArray(state.addonSlots)
    ? state.addonSlots.filter((s) => s && s.addonId === addonId && s.mount === "settings.section" && s.descriptor?.kind === "section" && Array.isArray(s.descriptor.rows))
    : [];
  if (!slots.length) return [];
  const out = [];
  for (const s of slots) {
    for (const r of s.descriptor.rows) {
      if (!r || typeof r.id !== "string" || typeof r.label !== "string") continue;
      const fire = (value) => addonRequest("slot-event", { id: s.addonId, slotId: s.slotId, event: r.id, payload: value === undefined ? {} : { value } });
      if (r.kind === "toggle") {
        const box = el("input", { type: "checkbox", checked: r.value === true, onchange: () => fire(box.checked) });
        out.push(el("label", { cls: "row" }, box, ` ${r.label}`));
      } else if (r.kind === "select" && Array.isArray(r.options)) {
        const sel = choose(r.label, r.options.map((o) => [o, o]), r.label);
        if (r.value !== undefined) sel.value = r.value;
        sel.onchange = () => fire(sel.value);
        out.push(el("label", { cls: "row" }, el("span", { text: r.label }), sel));
      } else if (r.kind === "number") {
        const box = el("input", { type: "number", ...(r.min !== undefined ? { min: r.min } : {}), ...(r.max !== undefined ? { max: r.max } : {}), value: r.value ?? "", onchange: () => { const n = Number(box.value); if (Number.isFinite(n)) fire(n); } });
        out.push(el("label", { cls: "row" }, el("span", { text: r.label }), box));
      } else if (r.kind === "action") {
        out.push(button(r.label, () => fire(), r.label, "b-sec"));
      }
    }
  }
  return out;
}
const addonPrefs = new Map(), addonMoreOpen = new Set();
function addonControls() {
  const listEl = el("div", {}), note = el("p", { cls: "muted" }), errEl = el("p", { role: "status", cls: "muted" }), checked = el("span", { role: "status", cls: "muted" });
  const file = button("Install from a file…", () => addonRequest("install", { file: true }), "Choose an add-on’s .zip or .tar.gz file on this computer. It stays off until you turn it on.", "b-sec");
  const install = button("Install from a folder…", () => addonRequest("install"), "Choose an unpacked add-on folder outside your projects. It stays off until you turn it on.", "b-sec");
  const link = button("Link folder…", () => addonRequest("link"), "For people who make add-ons: use a folder where it is, without copying it. It stays off until you turn it on.", "b-sec");
  const refresh = button("Refresh", () => addonRequest("list"), "Read installed add-ons and their status.", "b-sec");
  const check = button("Check for updates", () => addonRequest("check-updates"), "Ask GitHub for newer versions of the add-ons below that you installed.", "b-sec");
  // Seeing every board is a permission of its own, board.multi, which the box for all boards stands for.
  const asks = (a, key) => Array.isArray(a[key]) && a[key].includes("board.multi");
  const prefsFor = (a, extras) => {
    let p = addonPrefs.get(a.id);
    if (!p) {
      const granted = Array.isArray(a.granted) ? a.granted : [], first = granted.length ? granted : extras;
      p = {
        allBoards: a.board_scope === "all" || (asks(a, "requires") && !a.board_scope?.length),
        autoStart: a.enabled ? a.auto_start === true : true,
        retention: a.retention || "",
        optional: new Set((Array.isArray(a.optional) ? a.optional : []).filter((c) => c !== "board.multi" && first.includes(c))),
      };
      addonPrefs.set(a.id, p);
    }
    return p;
  };
  const sync = () => {
    const items = Array.isArray(state.addon?.list) ? state.addon.list
      : (state.addon?.status?.id ? [state.addon.status] : []);
    const shop = state.addonStore || {}, offers = Array.isArray(shop.offers) ? shop.offers : [], busy = shop.busy || {}, updates = shop.updates || {};
    file.disabled = install.disabled = link.disabled = !state.trusted;
    check.hidden = !items.some((a) => offers.some((o) => o.id === a.id));
    setText(checked, shop.note || "");
    setText(errEl, state.addon?.error || "");
    setText(note, !state.trusted
      ? "Trust this board before installing or turning on add-ons."
      : "An add-on stays off until you have seen what it may do and turned it on.");
    const working = (id) => el("span", { role: "status", cls: "muted", text: busy[id] });

    const offered = offers.filter((o) => !items.some((a) => a.id === o.id)).map((o) => {
      const get = button("Install", () => addonRequest("get", { id: o.id }), `Download ${o.name} from ${o.from}, check it, and ask you what it may do.`, "b-pri");
      get.disabled = !state.trusted || !!o.cannot || !!busy[o.id];
      get.ariaLabel = `Install ${o.name}`;
      return el("div", { cls: "addon-row" },
        el("div", { cls: "row" }, el("strong", { text: o.name }), el("span", { cls: "sp" }), busy[o.id] ? working(o.id) : null, get),
        el("p", { cls: "muted", text: `${o.about} ${o.cannot || o.needs}` }));
    });

    const cards = items.map((a) => {
      const offer = offers.find((o) => o.id === a.id);
      const running = a.running === true || ["running", "connecting", "active", "paused", "stale", "starting", "stopping"].includes(a.state);
      const stateLabel = !a.enabled && !running && a.state !== "faulted" ? "off" : a.state || (running ? "running" : "stopped");
      const stateCls = stateLabel === "faulted" ? "chip err" : running ? "chip ok" : "chip";
      const name = a.name || a.id;
      const topics = Array.isArray(a.granted) ? (a.granted.join(", ") || "None") : (a.topics || "None");
      const scopeText = a.board_scope === "all" ? "all boards" : (Array.isArray(a.board_scope) && a.board_scope.length ? `${a.board_scope.length} board${a.board_scope.length === 1 ? "" : "s"}` : "this board");
      const meta = [
        `${a.id}${a.mode ? ` · ${a.mode}` : ""}`,
        `May use · ${topics}`,
        `Scope · ${scopeText} · Starts by itself · ${a.auto_start ? "yes" : "no"}${a.retention ? ` · Keep · ${a.retention}` : ""}`,
        `Lag · ${a.lag ?? "unknown"} · Gaps · ${a.gaps ?? "unknown"}`,
        a.last_stop ? `Last stop · ${a.last_stop}` : "",
      ].filter(Boolean).join("\n");

      const p = prefsFor(a, offer?.extras || []);
      const onBox = el("input", {
        type: "checkbox", checked: a.enabled === true, disabled: !!busy[a.id] || (!a.enabled && !state.trusted), data: { focusKey: `addon:${a.id}` },
        onchange: () => {
          const on = onBox.checked; onBox.checked = !on;
          if (!on) return addonRequest("disable", { id: a.id });
          const caps = [...new Set([...(Array.isArray(a.requires) ? a.requires : []), ...p.optional, ...(p.allBoards && asks(a, "optional") ? ["board.multi"] : [])])];
          addonRequest("enable", {
            id: a.id,
            ...(caps.length ? { caps } : {}),
            allBoards: p.allBoards,
            autoStart: p.autoStart,
            ...(p.retention ? { retention: p.retention } : {}),
          });
        },
      });
      const headRow = el("div", { cls: "row" },
        el("label", { cls: "row", title: a.enabled ? "Turn this add-on off. Its files and data stay." : "See what this add-on may do, and turn it on." }, onBox, el("strong", { text: name })),
        a.version && el("span", { cls: "muted", text: a.version }),
        el("span", { cls: stateCls, text: stateLabel }),
        a.linked && el("span", { cls: "chip", text: "linked", title: "It runs from a folder on this computer." }),
        a.unsigned && el("span", { cls: "chip warn", text: "unsigned", title: "No publisher’s signature vouches for its files." }));

      const panelBtns = a.enabled && Array.isArray(a.panels)
        ? a.panels.map((panel) => {
            const label = a.panels.length === 1 ? "Open panel" : `Open ${panel.title || panel.id}`;
            const b = button(label, () => addonRequest("open-panel", { id: a.id, panelId: panel.id }), "Open this add-on’s view inside Entomatica.", "b-sec");
            b.disabled = !state.trusted;
            return b;
          })
        : [];
      let start = null, update = null;
      if (a.enabled && !running && a.mode !== "companion") {
        start = button("Start", () => addonRequest("start", { id: a.id }), "It is on, but it is not running. Start it.", "b-sec");
        start.disabled = !state.trusted || !!busy[a.id];
      }
      if (updates[a.id] && !a.linked) {
        update = button(`Update to ${updates[a.id]}`, () => addonRequest("get", { id: a.id }), "Download and install the newer version. It asks again only if the new version wants other permissions.", "b-pri");
        update.disabled = !state.trusted || !!busy[a.id];
      }

      const options = [];
      if (!a.enabled) {
        const allBox = el("input", { type: "checkbox", checked: p.allBoards, onchange: () => { p.allBoards = allBox.checked; } });
        const autoBox = el("input", { type: "checkbox", checked: p.autoStart, onchange: () => { p.autoStart = autoBox.checked; } });
        const retSel = choose("Retention", ADDON_RETENTIONS, "How long this add-on may retain local data.");
        retSel.value = p.retention;
        retSel.onchange = () => { p.retention = retSel.value; };
        const optChecks = (Array.isArray(a.optional) ? a.optional : []).filter((c) => c !== "board.multi").map((cap) => {
          const box = el("input", { type: "checkbox", checked: p.optional.has(cap), onchange: () => { if (box.checked) p.optional.add(cap); else p.optional.delete(cap); } });
          return el("label", { cls: "row" }, box, ` ${cap}`);
        });
        options.push(
          asks(a, "requires") || asks(a, "optional") ? el("label", { cls: "row", title: "Off: only this board. On: it may see every board you marked as yours (board.multi)." }, allBox, " Use on all trusted boards") : null,
          el("label", { cls: "row" }, autoBox, " Start by itself with Entomatica"),
          el("label", { cls: "row" }, el("span", { text: "Retention" }), retSel),
          ...(optChecks.length ? [el("p", { cls: "muted", text: "Optional permissions:" }), ...optChecks] : []));
      }
      const detail = el("p", { cls: "muted", text: meta });
      detail.style.whiteSpace = "pre-line";
      const more = el("details", { open: addonMoreOpen.has(a.id), ontoggle: () => { if (more.open) addonMoreOpen.add(a.id); else addonMoreOpen.delete(a.id); } },
        el("summary", { text: a.enabled ? "More" : "More and options" }), ...options, detail,
        el("div", { cls: "row" },
          a.web_url ? button("Open in browser", () => addonRequest("open-web", { id: a.id, url: a.web_url }), `Open ${a.web_url} in your browser (asks first).`, "b-sec") : null,
          running ? button("Stop", () => addonRequest("stop", { id: a.id }), "Stop it for now. It stays on, and may start again by itself.", "b-sec") : null,
          button("Revoke…", () => addonRequest("revoke", { id: a.id }), "Take back everything you allowed it, and stop it.", "b-sec"),
          button("Delete data…", () => addonRequest("purge-data", { id: a.id }), "Remove this add-on’s private data folder.", "b-sec"),
          button("Uninstall…", () => addonRequest("uninstall", { id: a.id }), "Remove this add-on. Its data stays unless you delete that first.", "b-sec")));
      const sectionRows = addonSectionRows(a.id);
      return el("div", { cls: "addon-row" }, headRow,
        a.description ? el("p", { cls: "muted", text: a.description }) : null,
        a.last_error ? el("p", { cls: "err", text: `Last error: ${a.last_error}` }) : null,
        ...(sectionRows.length ? [el("div", {}, ...sectionRows)] : []),
        el("div", { cls: "row" }, ...panelBtns, start, update, busy[a.id] ? working(a.id) : null),
        more);
    });
    replaceKids(listEl, [
      ...cards,
      offered.length ? el("h4", { text: "Get more" }) : null,
      ...offered,
      !cards.length && !offered.length ? el("p", { cls: "muted", text: "No add-ons installed yet." }) : null,
    ]);
  };
  sync(); settingsLive.push(sync);
  return [el("h3", { text: "Add-ons" }),
    el("div", { cls: "row" }, refresh, check, checked),
    errEl, note, listEl,
    el("details", { cls: "addon-row" }, el("summary", { text: "Install one of your own" }), el("div", { cls: "row" }, file, install, link))];
}

// ---- Measurement --------------------------------------------------------------------------------
const measureRequest = (action) => send("measure", { action });
const measureSize = (n) => (n == null ? "unknown size" : n < 1024 ? `${n} bytes` : n < 1048576 ? `${(n / 1024).toFixed(1)} KB` : `${(n / 1048576).toFixed(1)} MB`);
function measureControls() {
  const act = (name, action, tip) => button(name, () => measureRequest(action), tip, "b-sec");
  const status = el("p", { role: "status" }), detail = el("p", { cls: "muted" }), note = el("p", { cls: "muted" });
  const start = act("Start…", "start", "Choose providers, permissions and how long to keep measurements, then confirm in a visible terminal.");
  const pause = act("Pause", "pause", "Stop taking readings until you resume.");
  const resume = act("Resume", "resume", "Take readings again with the same providers and permissions.");
  const stop = act("Stop", "stop", "End measurement on this board. Kept measurements stay until they expire or you delete them.");
  const save = act("Export summary…", "export", "Save a private summary of this board’s kept measurements to a file you choose.");
  const remove = act("Delete kept measurements…", "delete", "Remove every kept measurement of this board. Copies you already exported stay.");
  const sync = () => {
    const s = state.measure?.status, known = (n) => n ?? "unknown";
    start.disabled = !state.trusted || !["off", "interrupted"].includes(s?.state);
    pause.disabled = s?.state !== "active"; resume.disabled = s?.state !== "paused";
    stop.disabled = !["active", "paused"].includes(s?.state);
    save.disabled = remove.disabled = !s || s.stored.days === 0;
    setText(status, s ? [s.state, ...s.providers.map((p) => PROVIDER_NAMES[p] || p)].join(" · ") : state.measure?.error || "Refresh to check measurement status.");
    setText(detail, s ? [
      s.state !== "off" && `Transcripts · ${s.transcripts ? "read" : "not read"} · Task starts · ${s.starts_counted ? "counted" : "not counted"} · Unreviewed versions · ${s.unreviewed ? "included" : "set aside"} · Keep for · ${s.keep_days === 0 ? "not kept" : s.keep_days == null ? "unknown" : `${s.keep_days} days`}`,
      `Tasks · ${known(s.tasks)} · Calls · ${known(s.calls)} · Readings · ${known(s.readings)} · Set aside · ${known(s.set_aside)} · Gaps · ${known(s.gaps)}`,
      s.stored.days === 0 ? "Kept · none" : `Kept · days ${known(s.stored.days)} · ${measureSize(s.stored.bytes)} · Oldest · ${s.stored.oldest || "unknown"}`,
      `Last stop · ${s.last_stop || "none"}`,
    ].filter(Boolean).join("\n") : "");
    setText(note, `${state.trusted ? "" : "Trust this board before starting measurement. "}Measurement is off by default and private to this computer. It calls no model. An add-on receives it only if you allowed that.`);
  };
  detail.style.whiteSpace = "pre-line";
  sync(); settingsLive.push(sync);
  return [el("h3", { text: "Measurement" }), status, detail,
    el("div", { cls: "row" }, act("Refresh", "status", "Read this board’s latest measurement status."), act("Inspect fields", "fields", "Open a description of every measured field, with a made-up sample.")),
    note, el("div", { cls: "row" }, start, pause, resume, stop), el("div", { cls: "row" }, save, remove)];
}

// ---- Extension settings in VS Code --------------------------------------------------------------
let editorSettings = null, editorShape = "";
function takeEditorSettings(list) {
  editorSettings = Array.isArray(list) ? list.filter((s) => s && typeof s.key === "string" && typeof s.name === "string") : [];
  const shape = JSON.stringify(editorSettings.map((s) => [s.key, s.type, s.choices]));
  if (shape === editorShape) { syncSettings(); return; }
  editorShape = shape;
  if (eaDialog.open && (settingsAt === "editor" || settingsWords().length)) paintSettings();
}
function editorRow(first) {
  const { key, name, type } = first, now = () => editorSettings.find((s) => s.key === key) || first, save = (value) => send("vscodeSetting", { key, value });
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
    const box = el("textarea", { rows: 3, spellcheck: false, onchange: () => save(box.value.split("\n").map((l) => l.trim()).filter(Boolean)) });
    const it = row(box, () => { if (document.activeElement !== box) box.value = (Array.isArray(now().value) ? now().value : []).join("\n"); });
    it.classList.add("set-wide"); return it;
  }
  const box = el("input", { type: "text", spellcheck: false, placeholder: "Not set" }), show = typedBox(box, () => true, "", save);
  return row(box, () => show(now().value));
}
function editorBlocks(list = editorSettings, whole = true) {
  return [el("h3", { text: SETTINGS_OWN.editor }), list ? settingsGrid(list.map(editorRow)) : el("p", { cls: "muted", text: "Asking VS Code…" }),
    whole && el("div", { cls: "row" }, button("Open in VS Code Settings", thenClose(() => send("openSettings", { about: "all" })), "The same settings, on VS Code’s own page.", "b-sec", "gear"))];
}

// ---- Page layout & navigation -------------------------------------------------------------------
let settingsAt = "layout";
const settingsFind = el("input", { type: "search", placeholder: "Search", title: "Search every setting", ariaLabel: "Search settings", data: { focusKey: "set-find" }, oninput: () => paintSettings() });
const settingsNav = el("nav", { cls: "set-nav", ariaLabel: "Groups of settings" });
const settingsPick = choose("Group of settings", []);
settingsPick.classList.add("set-pick"); settingsPick.onchange = () => goSettings(settingsPick.value);
const settingsBody = el("div", { cls: "set-body", attr: { tabindex: "-1" } });
const settingsWords = () => settingsFind.value.trim().toLowerCase().split(/\s+/).filter(Boolean);
const settingsGroups = () => [["changed", "What you changed"], PART_LIST.groups.find(([id]) => id === "layout"), ...Object.entries(SETTINGS_OWN), ...PART_LIST.groups.filter(([id]) => id !== "layout")].filter(Boolean);
const ownBlocks = (id) => (id === "start" ? agentDefaultControls() : id === "finish" ? [...deliveryControls(), ...finishControls()] : id === "panels" ? panelControls() : id === "addons" ? addonControls() : id === "measure" ? measureControls() : id === "folder" ? folderControls() : editorBlocks());
const groupsWith = (parts) => PART_LIST.groups.flatMap(([id, name]) => { const mine = parts.filter((p) => partGroup(p) === id); return mine.length ? groupBlocks(id, name, mine, false) : []; });
function settingsFound(words) {
  const has = (text) => { const low = text.toLowerCase(); return words.every((w) => low.includes(w)); }, names = Object.fromEntries(PART_LIST.groups);
  const out = groupsWith(PART_LIST.parts.filter((p) => !p.always && has(`${names[partGroup(p)]} ${p.name} ${p.tip || ""} ${p.id}`)));
  for (const id of Object.keys(SETTINGS_OWN)) {
    if (id === "editor") { const list = (editorSettings || []).filter((s) => has(`${SETTINGS_OWN.editor} ${s.name} ${s.about || ""} ${s.key}`)); if (list.length) out.push(...editorBlocks(list, false)); continue; }
    if (has(`${SETTINGS_OWN[id]} ${SETTINGS_OWN_TEXT[id] || ""}`)) out.push(el("div", {}, ownBlocks(id)));
  }
  return out.length ? out : [el("p", { cls: "muted", text: "No setting matches." })];
}
function goSettings(id) { settingsAt = id; settingsFind.value = ""; paintSettings(); settingsBody.scrollTop = 0; if (id === "addons") addonRequest("list"); if (id === "measure") measureRequest("status"); }
function paintSettings() {
  settingsLive = [];
  if (typeof defaultsFields !== "undefined") defaultsFields?.dispose();
  const words = settingsWords(), groups = settingsGroups();
  if (!groups.some(([id]) => id === settingsAt)) settingsAt = "layout";
  replaceKids(settingsBody, words.length ? settingsFound(words)
    : settingsAt === "changed" ? (changedParts().length ? groupsWith(changedParts()) : [el("p", { cls: "muted", text: "Every part of the board is as it came." })])
    : Object.hasOwn(SETTINGS_OWN, settingsAt) ? ownBlocks(settingsAt) : groupBlocks(settingsAt, groups.find(([id]) => id === settingsAt)[1]));
  const links = groups.map(([id, name]) => ({ id, name, b: el("button", { type: "button", onclick: () => goSettings(id), data: { focusKey: `set-go:${id}` } }, el("span", { text: name }), el("span", { cls: "count" })) }));
  if (settingsNav.childElementCount !== links.length) settingsNav.replaceChildren(...links.map((l) => l.b));
  const sync = () => {
    const changed = {};
    for (const p of changedParts()) changed[partGroup(p)] = (changed[partGroup(p)] || 0) + 1;
    const all = Object.values(changed).reduce((a, n) => a + n, 0), many = (id) => (id === "changed" ? all : changed[id] || 0);
    [...settingsNav.children].forEach((b, i) => {
      const { id } = links[i], n = many(id);
      setAttr(b, "aria-current", String(!words.length && id === settingsAt));
      setText(b.lastElementChild, n ? String(n) : ""); b.lastElementChild.title = n ? `${n} set by you` : "";
    });
    const items = links.map(({ id, name }) => [id, many(id) ? `${name} · ${many(id)} set` : name]), key = JSON.stringify(items);
    if (settingsPick.dataset.items !== key) { settingsPick.dataset.items = key; fillSelect(settingsPick, items); }
    settingsPick.value = settingsAt;
  };
  sync(); settingsLive.push(sync);
}
function openSettings(at = "") {
  if (at) { settingsAt = at; settingsFind.value = ""; }
  if (!eaDialog.childElementCount) {
    eaDialog.append(el("header", { cls: "row" }, el("h2", { text: "Settings" }), settingsFind, settingsPick, button("Close", settingsClose, "Everything is kept as you set it.", "b-sec")),
      el("div", { cls: "set-page" }, settingsNav, settingsBody));
  }
  send("vscodeSettings"); paintSettings(); openDialog(eaDialog, { live: true });
  if (settingsAt === "addons") addonRequest("list");
  if (settingsAt === "measure") measureRequest("status");
  settingsNav.querySelector('[aria-current="true"]')?.scrollIntoView({ block: "nearest" });
}
