// Deck · fixed addresses for live sessions. Locks are local to this view, never board pins.
// Adapted from r-spring/entomatical (development/entomatica at 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee,
// GNU GPL version 3 by its LICENSE file): media/board/workspaces/deck.js
// Changed: added signature short-circuiting on bar, shelf, and per-slot monitor head/body.
Entomatica.register({
  id: "deck", name: "Deck", description: "Monitor multiple sessions. Lock a slot, swap tasks or expand one.",
  mark: "M3 3h8v8H3zM14 3h7v5h-7zM3 14h8v7H3zM14 11h7v10h-7z",
  colors: { background: "#101414", surface: "#1b2121", ink: "#f6f8ee", muted: "#adbbb5", accent: "#dcfb68", button: "#0e1512", "needs-input": "#ff956d", review: "#bc9bff", running: "#54e8be", queued: "#8abaff", done: "#bec7cb", claude: "#ff9972", codex: "#64c6ff", grok: "#5aedb7", antigravity: "#ccafff", one: "#ff936e", two: "#67e6c0", three: "#bc9aff", four: "#b9d6ff" },
  defaults: { font: "mono", density: "compact", composer: "right" },
  options: { count: { label: "Monitor count", values: ["four", "two", "one"] }, content: { label: "Default content", values: ["summary", "full card"] } },
  key(ui, e) { const t = !e.repeat && /^[1-4]$/.test(e.key) ? ui.parts.slots[Number(e.key) - 1] : null; if (!t) return false; ui.parts.pick(t); return true; },
  mount(ui, root) {
    const shelf = ui.region("dk-shelf", "deck-shelf"), bar = ui.box("dk-bar"), wall = ui.box("dk-wall");
    root.append(ui.box("dk-grid", shelf, ui.box("dk-bench", bar, wall)));
    return { shelf, bar, wall, slots: [], panels: new Map() };
  },
  render(ui, v) {
    const { box, btn, h, icon, tool, item, paint, text, title, view, profile } = ui, tasks = ui.tasks;
    const map = new Map(tasks.map((t) => [t.id, t])), cap = { four: 4, two: 2, one: 1 }[profile.options.count], max = Math.min(tasks.length, cap);
    const locked = new Set(view.locked || []), toggled = new Set(view.toggled || []), filtered = ui.filter !== "all" || !!(ui.board.query || ui.filters());
    // Filtered, the wall is arranged for this filter alone: the kept slots stay for when it is cleared.
    const filterKey = filtered ? JSON.stringify([ui.filter, ui.board.query, ui.board.provider, ui.board.account, ui.board.stateFilter]) : "", own = filtered && v.filtered?.key === filterKey ? v.filtered : null;
    const savedSlots = own?.slots || view.slots || [], slots = Array.from({ length: max }, (_, i) => map.get(savedSlots[i]));
    const cands = [...new Set([ui.selected, ...profile.order.map((k) => tasks.find((t) => ui.phase(t) === k)), ...tasks])].filter((t) => t && !slots.includes(t));
    for (let i = 0; i < max; i++) if (!slots[i]) slots[i] = cands.shift();
    let index = Math.min((own || view).active || 0, max - 1);
    const free = () => (locked.has(slots[index]?.id) ? slots.findIndex((t) => !locked.has(t.id)) : index);
    if (v.last !== ui.selected.id) {
      const found = slots.indexOf(ui.selected);
      if (found >= 0) index = found;
      else if (ui.inspected === ui.selected.id && !savedSlots.includes(ui.selected.id) && free() >= 0) { index = free(); slots[index] = ui.selected; }
    }
    v.slots = slots; v.last = ui.selected.id;
    const assign = (target) => { const next = [...(view.slots || [])]; slots.forEach((t, i) => { const p = next.indexOf(t.id, max); if (p >= 0) next[p] = next[i]; next[i] = t.id; }); view.slots = next.filter(Boolean); view.active = target; };
    if (!filtered) assign(index);
    v.filtered = filtered ? { key: filterKey, slots: slots.map((t) => t.id), active: index } : null;
    const remember = () => ui.remember({ slots: view.slots || [], locked: [...locked], toggled: [...toggled] });
    const noSpace = () => { if (v.notice) v.notice.textContent = "All slots are pinned. Unpin one to replace it."; };
    const pick = (t) => {
      let target = slots.indexOf(t);
      if (target < 0) { target = free(); if (target < 0) return noSpace(); slots[target] = t; }
      if (!filtered) { assign(target); remember(); }
      v.last = null; ui.select(t); v.wall.querySelector(".dk-hot")?.scrollIntoView({ block: "nearest", inline: "nearest" });
    };
    v.pick = pick; ui.scope(tasks, slots[index], pick);
    const flip = (k, set, id) => { set.has(id) ? set.delete(id) : set.add(id); ui.set({ [k]: [...set] }); remember(); };
    const pin = (t, i) => {
      if (filtered && !locked.has(t.id) && !(view.slots || []).includes(t.id)) {
        const next = [...(view.slots || [])]; let at = locked.has(next[i]) ? 0 : i;
        while (at < cap && locked.has(next[at])) at++;
        if (at >= cap) return noSpace();
        next[Math.min(at, next.length)] = t.id; view.slots = next;
      }
      flip("locked", locked, t.id);
    };
    const solo = view.solo && max > 1, num = (i) => String(i + 1);
    if (v._barSig !== String(max)) {
      v._barSig = String(max); v.notice = h("span", { role: "status", className: "dk-message", textContent: "Click a session to put it in the selected slot." });
      paint(v.bar, text("", "Session deck", "h1"), v.notice, text("dk-keys", `1 – ${max}   /   Select slot`));
    }
    const shelfSig = `${index}|${slots.map((t) => t.id).join(",")}|${tasks.map((t) => `${ui.phase(t)}:${t._sig || `${t.id}:${t.status}:${t.title}`}`).join(";")}`;
    if (v._shelfSig !== shelfSig) {
      v._shelfSig = shelfSig;
      if (!v._shelfHead) { v._shelfCount = text("", tasks.length); v._shelfHead = box("dk-shelf-head", text("", "Sessions", "h2"), v._shelfCount); v.shelf.append(v._shelfHead); }
      setText(v._shelfCount, String(tasks.length));
      if (v._shelfHead.parentNode !== v.shelf) v.shelf.prepend(v._shelfHead);
      const slotById = new Map(slots.map((t, i) => [t.id, i]));
      reconcileKeyed(v.shelf, tasks, (t) => t.id,
        (t) => `${slotById.get(t.id) ?? -1}|${slotById.get(t.id) === index ? 1 : 0}|${ui.phase(t)}|${t._sig || `${t.status}:${t.title}`}`,
        (t) => {
          const i = slotById.get(t.id) ?? -1, chosen = i === index;
          const b = title(t, () => pick(t), "dk-pick", box("dk-menu-row", text("dk-num", i >= 0 ? num(i) : "+"), box("dk-label", text("", t.title, "strong"), box("dk-line", ui.status(t), text("", ui.providerName(t))))));
          b.setAttribute("aria-pressed", String(chosen));
          const entry = item(t, `dk-entry${chosen ? " dk-chosen" : ""}`, b); if (i >= 0) entry.dataset.slot = i; return entry;
        }, v._shelfHead);
    }
    v.wall.dataset.count = solo ? 1 : max;
    const nodes = [];
    for (const [i, t] of slots.entries()) {
      if (solo && i !== index) continue;
      let rec = v.panels.get(t.id);
      if (!rec) {
        const head = box("dk-head"), body = ui.region("dk-screen", `deck-${t.id}`), foot = box("dk-foot");
        v.panels.set(t.id, rec = { panel: ui.tint(h("section", { className: "dk-monitor", ariaLabel: t.title }, head, body, foot), t), head, body, foot, headSig: "", bodySig: "" });
      }
      const { panel, head, body, foot } = rec, full = (profile.options.content === "full card") !== toggled.has(t.id);
      panel.dataset.slot = i; panel.ariaLabel = t.title; panel.classList.toggle("dk-hot", index === i); ui.tint(panel, t);
      const hSig = `${i}|${index === i ? 1 : 0}|${locked.has(t.id) ? 1 : 0}|${full ? 1 : 0}|${max > 1 ? (solo ? 2 : 1) : 0}|${t.provider}`;
      if (rec.headSig !== hSig) {
        rec.headSig = hSig;
        const lock = tool(locked.has(t.id) ? "Unpin" : "Pin to deck", icon("pin"), () => pin(t, i), `lock:${t.id}`); lock.setAttribute("aria-pressed", String(locked.has(t.id)));
        const choose = btn(`Slot ${num(i)} · ${ui.providerName(t)}`, () => pick(t), "dk-address", null, `slot:${t.id}`); choose.setAttribute("aria-pressed", String(index === i));
        const modeBtn = btn(full ? "Summary" : "Expand here", () => flip("toggled", toggled, t.id), "dk-mode", icon("term"), `content:${t.id}`);
        modeBtn.title = full ? "Return this slot to a compact summary." : "Expand the full card inside this slot.";
        paint(head, choose, lock, modeBtn,
          max > 1 ? btn(solo ? "All sessions" : "Solo", () => { view.solo = !solo; view.active = i; v.last = null; ui.select(t); }, "dk-solo", null, `solo:${t.id}`) : null);
      }
      if (full && ui.model.open?.id !== t.id) { rec.bodySig = ""; ui.mountCard(body, t); foot.hidden = true; }
      else {
        const rw = runningWhyOf(t), bSig = `${t._sig || t.updatedAt}|${ui.question(t) ? 1 : 0}|${ui.phase(t)}|${rw ? `${rw.kind}:${rw.count || 0}` : ""}|${ui.modelName(t)}|${BoardAgents.has(t.id) ? 1 : 0}:${BoardAgents.runningCount(t.id)}`;
        if (rec.bodySig !== bSig) {
          rec.bodySig = bSig; const line = ui.brief(t);
          paint(body, box("dk-summary", box("dk-meta", ui.status(t), text("", ui.modelName(t)), ui.age(t.updatedAt, "short")),
            btn(t.title, () => ui.open(t), "dk-heading", null, `screen:${t.id}`),
            t.prompt && t.prompt !== t.title && t.prompt !== line ? box("dk-stream dk-input", text("dk-prompt", ">"), text("", t.prompt, "p")) : null,
            box("dk-stream", ui.symbol(t), text("", line || ui.line(t).text, "p")), BoardAgents.strip(t),
            ui.phase(t) === "review" && ui.evidence(t) ? text("dk-result", ui.evidence(t)) : null));
          paint(foot, ui.actions(t));
        }
        foot.hidden = false;
      }
      nodes.push(panel);
    }
    for (const [id, rec] of v.panels) if (!nodes.includes(rec.panel)) v.panels.delete(id);
    ui.place(v.wall, nodes);
  },
});
