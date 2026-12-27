// Orbit · polar layout showing parent/subtask links and inspector.
// Adapted from r-spring/entomatical (development/entomatica at 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee,
// GNU GPL version 3 by its LICENSE file): media/board/workspaces/orbit.js
// Changed: added render signature short-circuiting to skip rebuilding SVG paths/nodes when unchanged.
Entomatica.register({
  id: "orbit", name: "Orbit", description: "Inspect a task and follow its parent or subtasks.",
  mark: "M19 8a8 8 0 1 1-3-3 M22 5a3 3 0 1 1-6 0 3 3 0 0 1 6 0 M15 12a3 3 0 1 1-6 0 3 3 0 0 1 6 0",
  colors: { background: "#0b0e20", surface: "#141830", ink: "#f4f6ff", muted: "#aab4d1", button: "#0c1022", accent: "#a7a2ff", "needs-input": "#ffb852", review: "#4ae5b6", running: "#55ceff", queued: "#c49cff", done: "#a1adb9", claude: "#ff9e74", codex: "#73caff", grok: "#62e7bb", antigravity: "#dfa2ff" },
  options: { labels: { label: "Satellite labels", values: ["provider", "status", "model"] }, stars: { label: "Star field", values: ["on", "off"] }, size: { label: "Orbit size", values: ["eight", "six", "four"] } },
  mount(ui, root) {
    const { svg, box, region } = ui;
    const sky = svg("svg", { class: "orb-sky", viewBox: "0 0 1000 760", preserveAspectRatio: "none", "aria-hidden": true });
    if (ui.profile.options.stars === "on") for (let i = 1; i <= 247; i++) sky.append(svg("circle", { cx: (i * 1061.3343) % 998, cy: (i * i * 243.231) % 760, r: i % 11 === 0 ? 1.55 : .83, fill: "currentColor", opacity: (i % 5 + 1) * .108 }));
    const grid = svg("svg", { class: "orb-grid", viewBox: "0 0 1000 760", preserveAspectRatio: "none", "aria-hidden": true },
      [104, 169, 260, 327, 430].map((r) => svg("ellipse", { cx: 500, cy: 380, rx: r * 1.27, ry: r, "vector-effect": "non-scaling-stroke", class: r === 260 ? "orb-path" : r === 169 ? "orb-guide" : "orb-ring" })));
    const links = svg("svg", { class: "orb-links", viewBox: "0 0 1000 760", preserveAspectRatio: "none", "aria-hidden": true });
    const toolbar = box("orb-toolbar"), nodes = box("orb-nodes"), center = box("orb-center"), pages = box("orb-pages");
    const field = box("orb-field", grid, links, center, nodes), list = region("orb-list", "orbit-list"), aside = region("orb-inspector", "orbit-info");
    root.append(box("orb-work", box("orb-map", sky, toolbar, field, list, pages), aside));
    return { nodes, center, toolbar, pages, field, list, links, aside };
  },
  render(ui, v) {
    const { box, btn, icon, text, tool, item, title, status, provider, phase, tint, profile, view, svg, paint, selected: t } = ui;
    const family = ui.tasks.find((a) => a.id === view.family), ids = new Set(family ? [family.id] : []);
    if (family) {
      const byP = new Map(); for (const a of ui.tasks) { const l = byP.get(a.parentId) || []; l.push(a.id); byP.set(a.parentId, l); }
      for (const id of ids) for (const c of byP.get(id) || []) ids.add(c);
    }
    const inFamily = family && ids.has(t.id), tasks = inFamily ? ui.tasks.filter((a) => ids.has(a.id)) : ui.tasks;
    ui.scope(tasks, t);
    const list = !!view.list, count = Math.min(ui.narrow ? 4 : 8, { four: 4, six: 6, eight: 8 }[profile.options.size]);
    const ordinal = tasks.indexOf(t), page = Math.floor(ordinal / count), shown = tasks.slice(page * count, (page + 1) * count), total = Math.ceil(tasks.length / count);
    const parent = ui.parent(t), children = ui.children(t), related = [parent, ...children].filter(Boolean);
    const sig = `${t.id}|${inFamily ? view.family : ""}|${list ? 1 : 0}|${count}|${ordinal}|${ui.narrow ? 1 : 0}|${profile.options.labels}|${ui.board?.sel || ""}|${related.map((a) => a._sig || a.id).join(",")}|${tasks.map((a) => a._sig || `${a.id}:${a.status}:${a.title}:${a.parentId}:${a.updatedAt}`).join(";")}`;
    if (v._sig === sig) return;
    v._sig = sig;

    const toggle = (lbl, val, g) => { const b = btn(lbl, () => ui.set({ list: val }), "orb-toggle", icon(g), `orbit:${lbl}`); b.setAttribute("aria-pressed", String(val === list)); return b; };
    paint(v.toolbar, box("orb-caption", text("", "Task map", "h1"), inFamily ? btn("Show all", () => ui.set({ family: null }), "", icon("left")) : null), box("orb-switch", toggle("Map", false, "goal"), toggle("List", true, "sort")));
    v.list.hidden = !list; v.field.hidden = list; v.pages.hidden = list;
    if (list) reconcileKeyed(v.list, tasks, (a) => a.id,
      (a) => `${a === t ? 1 : 0}|${a._sig || `${a.status}:${a.title}:${a.updatedAt}`}`,
      (a) => item(a, `orb-row${a === t ? " selected" : ""}`, status(a), title(a, () => ui.select(a)), provider(a), ui.age(a.updatedAt, "short")));
    else {
      const pos = new Map(), curves = [];
      paint(v.nodes, ...shown.map((a, i) => {
        const ang = i * Math.PI * 2 / shown.length - Math.PI / 2, x = 500 + Math.cos(ang) * 330, y = 380 + Math.sin(ang) * 260;
        pos.set(a.id, { x, y });
        const name = profile.options.labels === "provider" ? ui.providerName(a) : profile.options.labels === "model" ? ui.modelName(a) || ui.providerName(a) : ui.names[phase(a)];
        const b = title(a, () => ui.select(a), "orb-pick", box("orb-target", box("orb-planet", ui.symbol(a)), box("orb-label", text("orb-title", a.title), text("orb-sub", name))));
        b.setAttribute("aria-pressed", String(t === a));
        const node = item(a, `orb-node${t === a ? " selected" : ""}`, b); node.style.left = `${x / 10}%`; node.style.top = `${y / 7.6}%`; return node;
      }));
      for (const a of shown) {
        const f = pos.get(a.parentId), to = pos.get(a.id); if (!f) continue;
        const mx = (f.x + to.x) / 2, my = (f.y + to.y) / 2, bend = Math.hypot(mx - 500, my - 380) < 109 ? -.65 : .32;
        const cx = mx + (mx - 500) * bend - (to.y - f.y) * (bend < 0 ? .46 : 0), cy = my + (my - 380) * bend + (to.x - f.x) * (bend < 0 ? .46 : 0);
        curves.push(svg("path", { d: `M${f.x} ${f.y} Q${cx} ${cy} ${to.x} ${to.y}`, class: `orb-link${a.id === t.id || a.parentId === t.id ? " on" : ""}`, "vector-effect": "non-scaling-stroke" }));
      }
      paint(v.links, ...curves);
      let off = 0;
      paint(v.center, svg("svg", { viewBox: "0 0 130 130", "aria-hidden": "true" }, profile.order.map((k) => {
        const part = tasks.filter((a) => phase(a) === k).length * 100 / tasks.length; if (!part) return null;
        const c = svg("circle", { cx: 65, cy: 65, r: 56, pathLength: 100, fill: "none", stroke: `var(--w-${k})`, "stroke-width": 4, "stroke-dasharray": `${Math.max(.12, part - .95)} 100`, "stroke-dashoffset": -off, transform: "rotate(-90 65 65)" });
        off += part; return c;
      })), box("orb-total", text("", tasks.length, "strong"), text("", tasks.length === 1 ? "task" : "tasks")));
      const move = (s) => ui.select(tasks[(ordinal + s + tasks.length) % tasks.length]), jump = (s) => ui.select(tasks[((page + s + total) % total) * count]);
      paint(v.pages, curves.length ? box("orb-key", text("orb-sample", ""), "Parent and subtask") : null,
        total > 1 ? box("orb-page", tool("Previous page", icon("left"), () => jump(-1)), text("", `${page + 1} / ${total}`), tool("Next page", icon("right"), () => jump(1))) : null,
        tasks.length > 1 ? box("orb-page", tool("Previous task", icon("cl"), () => move(-1), "orb-prev"), text("", `${ordinal + 1} of ${tasks.length}`), tool("Next task", icon("right"), () => move(1), "orb-next")) : null);
    }
    const choose = (a) => (ui.tasks.includes(a) ? ui.select(a) : ui.open(a));
    paint(v.aside, ui.info(t), related.length ? box("orb-related",
      box("orb-related-title", text("", "Connected tasks", "h3"), tasks.length < ui.tasks.length || !ui.tasks.includes(parent || t) ? null : btn("Show family", () => ui.set({ family: (parent || t).id }), "", icon("branch"))),
      ...related.map((a) => tint(btn("", () => choose(a), "orb-relative", box("orb-kin", ui.symbol(a), box("", text("", a === parent ? "Parent task" : "Subtask"), text("", a.title, "strong")), icon("right")), `relative:${a.id}`), a))) : null);
    if (v.lastId !== t.id) { ui.scroll(v.aside); v.lastId = t.id; }
  },
});
