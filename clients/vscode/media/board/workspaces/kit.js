// Entomatica workspace author API. Registered themes are trusted extension source; recipes are pure data.
// Adapted from r-spring/entomatical (development/entomatica at 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee,
// GNU GPL version 3 by its LICENSE file): media/board/workspaces/kit.js
// Changed: delegates DOM/SVG/dialog helpers to core.js/ui.js (el, svgEl, dialogBox); drops dead archive shims.
const Entomatica = (() => {
  const host = globalThis.Entomatica;
  const { themes, profiles, views, listsSeen } = host._state;
  const order = ["needs-input", "review", "running", "queued", "done"];
  const names = { all: "All tasks", ...Object.fromEntries(order.map((k) => [k, STATUS_INFO[k].word])) };
  let active;
  const getInspected = () => host._state.inspected;
  const setInspected = (v) => { host._state.inspected = v; };

  // What the shared look holds, and no more: one that was reset is back at its defaults.
  const loadProfiles = (recs) => { profiles.clear(); for (const [id, r] of Object.entries(recs || {})) if (themes.has(id)) try { profiles.set(id, WorkspaceEditor.validate(themes.get(id), structuredClone(r))); } catch { /* ignore */ } };
  // A kept list is taken when this page has none, and again whenever another board changed it.
  const seeList = host.seeList;
  const loadLists = (saved) => {
    for (const [id, lists] of Object.entries(saved || {})) if (themes.has(id) && lists) {
      const v = views.get(id) || {}; views.set(id, v);
      for (const [k, ids] of Object.entries(lists)) if (Array.isArray(ids) && ids.every((x) => typeof x === "string") && (seeList(id, k, ids) || !Object.hasOwn(v, k))) v[k] = [...new Set(ids)];
    }
  };
  const nameOf = (id) => (themes.has(id) ? profiles.get(id)?.name || themes.get(id).name : "");
  const preferences = () => ({ profiles: Object.fromEntries(profiles), views: Object.fromEntries(views), inspected: getInspected() });

  const svg = svgEl;
  const shape = (d) => svgEl("svg", { class: "ws-icon", viewBox: "0 0 24 24", "aria-hidden": "true" }, svgEl("path", { d }));
  const logo = host.logo;
  const box = (cls, ...kids) => el("div", { cls }, kids);
  const text = (cls, value, tag = "span") => el(tag, { cls, text: value ?? "" });
  const btn = (label, onclick, cls = "", glyph, key) => el("button", { type: "button", cls: `ws-btn ${cls}`, onclick, data: key ? { focusKey: key } : undefined }, glyph, label ? el("span", { text: label }) : null);
  const tool = (label, glyph, onclick, key) => el("button", { type: "button", cls: "ws-btn ws-tool", ariaLabel: label, title: label, onclick, data: key ? { focusKey: key } : undefined }, glyph);
  const region = (cls, key, ...kids) => el("div", { cls: `${cls} ws-scroll`, data: { scroll: `ws-${key}` } }, kids);
  const tint = (n, t) => { n.dataset.phase = columnOf(t); n.dataset.agent = providerKey(t); return n; };
  const status = (t) => tint(el("span", { cls: "ws-state" }, statusIcon(columnOf(t)), names[columnOf(t)]), t);
  const provider = (t) => tint(el("span", { cls: "ws-agent" }, el("span", { cls: "ws-dot" }), providerLabel(t)), t);
  const title = (t, onclick, cls = "", label = t.title, key = "tt") => el("button", { type: "button", cls: `ws-btn tt ws-title ${cls}`, title: t.title, ariaLabel: `${t.title} · ${names[columnOf(t)]}`, onclick, data: { focusKey: `${key}:${t.id}` } }, label);
  const item = (t, cls, ...kids) => tint(el("div", { cls, data: { id: t.id, status: columnOf(t), provider: providerKey(t) }, on: { click: (e) => e.stopPropagation() } }, kids), t);

  const brief = (t) => { const l = statusLine(t); return l.kind === "err" || t.waiting || t.interrupted || t.profileBlocked ? l.title || l.text : eaQuestion(t) || ((turnEnded(t) || t.status === "done") && t.reply) || t.doing?.text || t.queueWait || l.text || t.prompt || ""; };
  function actions(ui, t, { primary = true, open = true, stop = true, more = false } = {}) {
    const a = ui.controls(t, false), bs = primary ? [...a.main] : [];
    if (open) bs.push(btn("Open task", () => ui.open(t), "ws-open", icon("right"), `inspect:${t.id}`));
    if (stop && a.stop) bs.push(a.stop); if (more) bs.push(moreButton(t));
    return item(t, "ws-actions", bs);
  }
  function taskInfo(ui, t, { question = true, prompt = false, facts = true } = {}) {
    const ev = ui.evidence(t), ans = question && ui.question(t) && !boardUi.sel;
    return tint(box("ws-info", box("ws-overline", status(t), ageSpan(t.updatedAt, "short")), text("ws-heading", t.title, "h2"),
      box("ws-by", provider(t), text("ws-model", ui.modelName(t)), noticeChips(t)),
      prompt && t.prompt && t.prompt !== t.title ? text("ws-copy ws-request", t.prompt, "p") : null,
      ans ? ui.answer(t) : text("ws-copy", brief(t), "p"), BoardAgents.strip(t),
      facts && ev && columnOf(t) === "review" ? text("ws-fact", ev, "p") : null, actions(ui, t, { primary: !ans, more: true })), t);
  }

  const capture = () => (active ? { id: active.def.id, inspected: getInspected(), filter: order.includes(active.view.filter) ? active.view.filter : "all" } : undefined);
  const restore = (p) => { if (p && active?.def.id === p.id) { setInspected(p.inspected); active.view.filter = p.filter; } };
  function updateProfile(id, p) {
    const def = themes.get(id), recipe = structuredClone(p ? WorkspaceEditor.validate(def, p) : WorkspaceEditor.base(def));
    profiles.set(id, recipe); saveLook({ workspaces: { ...(state.look?.workspaces || {}), [id]: recipe } });
    if (currentLook() === id) { LOOK_IMPLS[id].unmount(mounted?.slots); mounted = null; render(); }
    saveBoardUi();
  }
  function tools(ui) {
    const run = (fn) => () => { d.close(); fn(); };
    const entries = [["Settings", "gear", () => ensureSettings()], ["Accounts", "goal", () => toggleAccounts(true)]];
    if (!isShown(ui.widgets.customize)) entries.unshift(["Customize", "layout", ui.customize]);
    if (!partOn("bar.theme")) entries.push(["Appearance", "layout", () => BoardTheme.openEditor()]);
    const d = dialogBox("ws-dialog ws-tools", "Workspace controls", [
      box("ws-tool-list", entries.map(([l, ic, fn, t]) => Object.assign(btn(l, run(fn), "", icon(ic)), t ? { title: t } : {}))),
      text("ws-kicker", "Keyboard shortcuts", "h3"),
      text("ws-shortcuts", `${Object.entries(ui.profile.keys).map(([a, k]) => `${k}  ${a}`).join("      ")}      J / K  move      P  peek`, "p"),
    ], { onClose: () => d.dlg.remove() });
    d.open();
  }

  function createUI(def, root, mode) {
    const profile = WorkspaceEditor.resolve(def, profiles.get(def.id)), controller = new AbortController(), view = views.get(def.id) || {};
    views.set(def.id, view);
    const ui = {
      root, def, mode, profile, view, signal: controller.signal, controller,
      h: el, box, text, btn, tool, icon, shape, svg, region, item, title, tint, status, provider, names, logo,
      tools: () => tools(ui), filters: () => activeExtraFilterCount(), model: null, tasks: [], selected: null, rows: [], filter: "all",
      get host() { return state; }, get board() { return boardUi; }, get inspected() { return getInspected(); }, get narrow() { return mode === "narrow"; },
      redraw: () => render(), save: saveBoardUi, announce, place: syncChildren, isLive: (t) => renderLiveSet.has(t.id),
      set(patch) { Object.assign(view, patch); saveBoardUi(); render(); }, remember(lists) { for (const [k, ids] of Object.entries(lists)) seeList(def.id, k, ids); saveBoardPref(`ws.${def.id}`, lists); },
      select(t, focus = false) { if (!t) return; setInspected(t.id); saveBoardUi(); render(); if (focus) firstShown(`[data-focus-key="tt:${cssEsc(t.id)}"]`)?.focus(); },
      scope(list, selected, choose = ui.select) { ui.sequence = list; ui.selected = selected; ui.choose = choose; },
      step(delta, list = ui.sequence) { if (list.length) ui.choose(list[(list.findIndex((t) => t.id === ui.selected?.id) + delta + list.length) % list.length], true); },
      filterBy(k) { ui.set({ filter: view.filter === k ? "all" : k }); }, clear: eaClear, open: (t) => eaPeek(t), session: (t) => openCard(t.id, { focus: true }), create: openComposer, close: closeCard,
      phase: columnOf, symbol: (t) => icon(STATUS_INFO[columnOf(t)].icon), agent: providerKey, providerName: providerLabel, modelName: agentModel,
      summary: summaryOf, age: ageSpan, time: clock, line: statusLine, question: eaQuestion, evidence: eaEvidence, answer: planFirstView, compact: summaryRow, full: memoCard, controls: cardActions,
      actions: (t, o) => actions(ui, t, o), info: (t, o) => taskInfo(ui, t, o), brief, parent: (t) => renderTasksById.get(t.parentId), children: (t) => { const kids = renderKidsByParent.get(t.id); return !kids?.length ? [] : ui.rowSet ? kids.filter((c) => ui.rowSet.has(c.id)) : kids; },
      dialog: openDialog, customize: () => WorkspaceEditor.open(ui),
      paint(node, ...kids) { scrollDirty = true; node.replaceChildren(...kids.flat(Infinity).filter((x) => x != null && x !== false)); },
      scroll(node, top = 0) { queueMicrotask(() => { if (node.isConnected) node.scrollTop = node._scrollTop = top; }); },
      mountCard(node, t, opts = {}) { memoCard(node, t, opts, null, "empty"); },
    };
    return Object.assign(ui, def.components?.(ui));
  }

  function build(ui) {
    const { profile: p, def: d, root } = ui;
    for (const [k, v] of Object.entries(p.colors)) root.style.setProperty(`--w-${k}`, v !== d.colors[k] ? v : `var(--theme-w-${k}, ${v})`);
    root.style.setProperty("--w-size", `${p.textSize}px`); root.style.setProperty("--w-space", p.density === "compact" ? "0.74" : p.density === "roomy" ? "1.24" : "1");
    Object.assign(root.dataset, { workspace: d.id, inspector: p.inspector, composer: p.composer, type: p.font, nav: p.navigation });
    const back = Object.assign(tool("Back", icon("left"), eaReturn, "ws-back"), { title: "Return to the previous card or view." });
    const undo = Object.assign(btn("Undo clear", () => eaUndo.click(), "ws-undo", icon("refresh"), "ws-undo"), { title: "Restore the search query and filters you just cleared." });
    asPart("bar.back", back); asPart("bar.undo", undo);
    const create = newTaskBtn(); create.prepend(icon("plus")); create.classList.add("ws-create");
    const counts = box("ws-counts"), widgets = {
      brand: box("ws-brand", logo(), el("strong", { text: "Entomatica" })), search: searchBox, create, counts,
      customize: Object.assign(btn("Customize", ui.customize, "ws-custom", icon("layout"), "ws-customize"), { ariaLabel: "Customize", title: "Customize colors, density, sort order, and panels for this workspace layout." }),
      tools: Object.assign(tool("Tools", icon("more"), ui.tools, "ws-tools"), { title: "Open workspace tools: Customize, Settings, Accounts, and keyboard shortcuts." }),
      history: box("ws-history", back, undo), utilities: box("ws-utilities", usageStrip), activity: box("ws-notices", noticeBox),
    };
    Object.assign(widgets, d.widgets?.(ui, widgets));
    const main = region("ws-main", "canvas"), blank = box("ws-blank"), stage = box("ws-stage", main, blank);
    const header = el("header", { cls: "ws-header" }, widgets.brand, widgets.history, p.toolbar.map((k) => widgets[k]));
    const footer = el("footer", { cls: "ws-footer" }, widgets.counts, widgets.utilities), frame = box("ws-frame", header, widgets.activity, stage, footer);
    const drawer = layerDrawer("Task details", "ws-detail", ui.narrow, closeCard), composer = layerModal("New task", "ws-composer");
    composer.box.append(el("div", { cls: "pop-body", data: { scroll: "ws-compose" } }, composerBox));
    const slots = { header, footer, main, blank, frame, stage, drawer, composer, widgets, back, undo, counts: widgets.counts };
    Object.assign(ui, { slots, widgets, main, detail: drawer.body, composer: composerBox });
    root.append(frame, drawer.el, composer.shade, composer.box);
    d.arrange?.(ui, slots); d.compose?.(ui, composerBox); ui.parts = d.mount?.(ui, main) || {};
    return ui;
  }

  function draw(ui, model) {
    const { def: d, slots: s, profile: p, view } = ui;
    ui.model = model; ui.rows = p.order.flatMap((k) => model.byKey[k].cards); ui.rowSet = new Set(ui.rows.map((r) => r.id));
    ui.filter = order.includes(view.filter) ? view.filter : "all";
    ui.tasks = ui.rows.filter((t) => ui.filter === "all" || columnOf(t) === ui.filter);
    if (p.sort === "recent") ui.tasks.sort((a, b) => (parseTs(b.updatedAt) || sinceMs(b)) - (parseTs(a.updatedAt) || sinceMs(a)));
    if (p.sort === "title") ui.tasks.sort((a, b) => a.title.localeCompare(b.title));
    if (d.order) ui.tasks = d.order(ui, ui.tasks);
    ui.scope(ui.tasks, ui.tasks.find((t) => t.id === getInspected()) || ui.tasks[0] || null);
    const sig = JSON.stringify([model.counts, ui.filter, boardUi.query, activeExtraFilterCount()]);
    if (s.countSig !== sig) {
      s.countSig = sig;
      const clr = boardUi.query || activeExtraFilterCount() ? Object.assign(btn("Clear filters", () => ui.clear(), "", icon("x")), { title: "Clear search text and all active filters." }) : null;
      s.counts.replaceChildren(...(clr ? [clr] : []), ...["all", ...p.order].map((k) => el("button", {
        type: "button", cls: "ws-btn ws-filter", data: { focusKey: `ws-filter:${k}`, phase: k }, attr: { "aria-pressed": String(ui.filter === k) },
        title: k === "all" ? STATUS_TIPS.all : `Filter this workspace to ${names[k]} cards. ${STATUS_TIPS[k] || ""}`.trim(), onclick: () => ui.filterBy(k),
      }, k === "all" ? null : statusIcon(k), el("span", { text: names[k] }), text("ws-count", model.counts[k]))));
    }
    s.back.hidden = !ea.history.length; s.undo.hidden = !ea.undo; s.main.hidden = !ui.tasks.length; s.blank.hidden = !!ui.tasks.length;
    if (!ui.tasks.length) {
      const empty = model.empty && !model.setup, msg = !snapshotReady ? state.error || "Loading board…" : model.setup ? "" : empty ? "Your first task" : "No matching tasks";
      const els = [text("", msg, "h2"), empty ? emptyState() : snapshotReady && !model.setup ? btn("Clear filters", ui.clear, "", icon("filter")) : null].filter(Boolean);
      s.blank.replaceChildren(...(d.empty?.(ui, els) || els));
    } else d.render(ui, ui.parts);
    if (s.open !== model.open?.id) { s.open = model.open?.id; ui.scroll(s.drawer.body); }
    if (d.detail) d.detail(s.drawer.body, model.open, ui); else ui.mountCard(s.drawer.body, model.open);
    showLayer(s.drawer.el, !!model.open && !boardUi.compose); showLayer(s.composer.box, boardUi.compose); showLayer(s.composer.shade, boardUi.compose);
    d.afterRender?.(ui);
  }

  function unmount(ui) {
    if (!ui || ui.signal.aborted) return;
    ui.controller.abort(); ui.def.unmount?.(ui);
    for (const k of [...Object.keys(ui.profile.colors), "size", "space"]) ui.root.style.removeProperty(`--w-${k}`);
    for (const k of ["workspace", "inspector", "composer", "type", "nav"]) delete ui.root.dataset[k];
    if (active === ui) active = null;
  }
  function key(e) {
    if (!active || e.defaultPrevented || e.shiftKey || e.isComposing || e.target.closest?.(".card,dialog,[role=dialog],.xterm,[role=menu],input,textarea,select,[contenteditable]")) return false;
    if (active.def.key?.(active, e)) return true;
    const cmd = Object.keys(active.profile.keys).find((k) => active.profile.keys[k] === e.key);
    if (!cmd || (e.repeat && cmd !== "next" && cmd !== "previous")) return false;
    ({ next: () => active.step(1), previous: () => active.step(-1), open: () => active.selected && active.open(active.selected), create: active.create, search: openSearch, customize: active.customize })[cmd]?.();
    return true;
  }
  function register(def) {
    if (!/^[a-z][a-z0-9-]*$/.test(def.id) || typeof def.render !== "function") throw Error("Invalid or duplicate workspace");
    if (!LOOK_NAMES.includes(def.id)) LOOK_NAMES.push(def.id);
    if (themes.has(def.id)) throw Error("Invalid or duplicate workspace");
    themes.set(def.id, def);
    if (Object.hasOwn(host._state.rawProfiles, def.id)) try { profiles.set(def.id, WorkspaceEditor.validate(def, structuredClone(host._state.rawProfiles[def.id]))); } catch { /* ignore */ }
    if (Object.hasOwn(host._state.rawLists, def.id)) loadLists({ [def.id]: host._state.rawLists[def.id] });
    registerLook(def.id, { workspace: def, mount: (root, mode) => (active = build(createUI(def, root, mode))), update: (model, _m, ui) => draw(ui, model), key, unmount, search: () => true, cardOverlay: () => true, toggleOpen: false });
  }
  return Object.assign(host, { register, themes, preferences, nameOf, capture, restore, loadProfiles, loadLists, updateProfile, box, text, btn, tool, shape, svg, logo, _wsKitReady: true });
})();
