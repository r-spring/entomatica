// Edition · personal reading list and daily brief layout.
// Adapted from r-spring/entomatical (development/entomatica at 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee,
// GNU GPL version 3 by its LICENSE file): media/board/workspaces/edition.js
// Changed: added render signature short-circuiting to skip redundant rebuilds on unchanged snapshots.
Entomatica.register({
  id: "edition", name: "Edition", description: "Read the day's work, answer questions and save a personal reading list.",
  mark: "M3 5h7l2 2 2-2h7v14h-7l-2 2-2-2H3zM12 7v13M6 9h3M6 12h3M15 9h3M15 12h3",
  colors: { background: "#f6f0df", surface: "#fffaf0", ink: "#20291f", muted: "#615e52", button: "#fffaf0", accent: "#b4321b", "needs-input": "#b4321b", running: "#176277", review: "#076347", queued: "#693a8f", done: "#525851", claude: "#9e421a", codex: "#136174", grok: "#07543c", antigravity: "#6a398f" },
  defaults: { font: "serif", textSize: 17, inspector: "left" },
  reveal(view, task) { if (view.reading && !view.saved?.includes(task.id)) view.reading = false; },
  options: { columns: { label: "Column order", values: ["story first", "headlines first"] }, headlines: { label: "Headline style", values: ["classic", "italic"] } },
  mount(ui, main) {
    const lead = ui.region("ed-article", "story"), index = ui.region("ed-index", "headlines"), date = ui.h("time", { className: "ed-date" }), stats = ui.box("ed-stats");
    const page = ui.box("ed-page", ui.box("ed-mast", date, ui.text("ed-paper", "The Daily Brief", "h1"), stats), ui.box("ed-body", lead, index));
    page.dataset.headline = ui.profile.options.headlines;
    if (ui.profile.options.columns === "headlines first") page.classList.add("ed-reversed");
    main.append(page);
    return { lead, index, date, stats };
  },
  render(ui, v) {
    const { box, btn, h, text, title, item, provider, status, view, paint } = ui, saved = new Set(view.saved || []);
    const reading = ui.tasks.filter((t) => saved.has(t.id)).sort((a, b) => view.saved.indexOf(a.id) - view.saved.indexOf(b.id));
    const stories = view.reading ? reading : ui.tasks, lead = stories.includes(ui.selected) ? ui.selected : stories[0], current = stories.indexOf(lead);
    const go = (t, focus = false) => { ui.select(t, focus); ui.scroll(ui.main); };
    ui.scope(stories, lead, go);
    const count = ui.model.counts, now = new Date();
    const sig = `${view.reading ? 1 : 0}|${[...saved].join(",")}|${lead?.id || ""}|${ui.board?.sel || ""}|${count["needs-input"]}|${count.review}|${now.toDateString()}|${stories.map((s) => s._sig || `${s.id}:${s.status}:${s.title}:${s.updatedAt}`).join(";")}`;
    if (v._sig === sig) return;
    v._sig = sig;

    const bookmark = ui.shape("M6 4h12v17l-6-5-6 5Z");
    paint(v.date, text("", now.toLocaleDateString(undefined, { weekday: "long" }), "strong"), text("", now.toLocaleDateString(undefined, { month: "long", day: "numeric", year: "numeric" })));
    paint(v.stats, text("", `${count["needs-input"]} awaiting input`, "strong"), text("", `${count.review} for review`));
    const all = btn("All stories", () => ui.set({ reading: false }), "", null, "ed-all"), savedTab = btn(`Reading list (${reading.length})`, () => ui.set({ reading: true }), "", bookmark, "ed-saved");
    all.setAttribute("aria-pressed", String(!view.reading)); savedTab.setAttribute("aria-pressed", String(!!view.reading));
    paint(v.index, box("ed-sections", all, savedTab), ...stories.map((t, i) => {
      const entry = title(t, () => go(t), "ed-link", box("ed-headline", text("ed-ordinal", String(i + 1).padStart(2, "0")),
        box("ed-storyline", box("ed-strap", status(t), saved.has(t.id) ? bookmark.cloneNode(true) : null, ui.age(t.updatedAt, "short")), text("ed-title", t.title, "strong"), text("ed-deck", ui.brief(t).slice(0, 144)))));
      entry.setAttribute("aria-pressed", String(t === lead)); return item(t, "ed-story", entry);
    }));
    if (!lead) { paint(v.lead, box("ed-none", text("", "No saved tasks", "h2"), btn("Show all stories", () => ui.set({ reading: false })))); return; }
    const t = lead, has = saved.has(t.id), step = (n) => go(stories[(current + n + stories.length) % stories.length]);
    const save = btn(has ? "Saved" : "Save for later", () => { has ? saved.delete(t.id) : saved.add(t.id); ui.set({ saved: [...saved] }); ui.remember({ saved: view.saved }); }, "ed-save", bookmark.cloneNode(true), "ed-save");
    save.setAttribute("aria-pressed", String(has)); if (has) save.ariaLabel = save.title = "Remove from reading list";
    const next = btn("Next story", () => step(1), "ed-next", ui.icon("right"), "ed-next"), prev = ui.tool("Previous story", ui.icon("left"), () => step(-1), "ed-prev");
    prev.disabled = next.disabled = stories.length < 2;
    const question = ui.question(t) && !ui.board.sel, ev = ui.evidence(t), par = ui.parent(t);
    const notes = [t.branch && box("ed-note", ui.icon("branch"), t.branch), ev && box("ed-note", ui.icon("file"), ev),
      t.obsidian?.note && box("ed-note", ui.icon("clip"), t.obsidian.note), t.asana?.name && box("ed-note", ui.icon("clip"), t.asana.name),
      par && btn(par.title, () => ui.open(par), "", ui.icon("left"))].filter(Boolean);
    paint(v.lead, ui.tint(h("article", { className: "ed-lead" },
      box("ed-kicker", status(t), text("ed-position", `${current + 1} / ${stories.length}`), save),
      text("ed-head", t.title, "h2"), box("ed-byline", provider(t), text("", ui.modelName(t)), ui.age(t.updatedAt, "short")),
      t.prompt && t.prompt !== t.title && t.prompt !== ui.brief(t) ? text("ed-request", t.prompt, "blockquote") : null,
      question ? ui.answer(t) : text("ed-prose", ui.brief(t), "p"), BoardAgents.strip(t), ui.actions(t, { primary: !question, more: true }),
      notes.length ? box("ed-notes", text("", "Source notes", "h3"), ...notes) : null, box("ed-footer", prev, next)), t));
    if (v.last !== t.id) { ui.scroll(v.lead); v.last = t.id; }
  },
});
