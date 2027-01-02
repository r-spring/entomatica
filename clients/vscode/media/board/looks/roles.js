// Starter and Operator share board commands, drafts and full task details.
// Only the summaries and navigation are different. GPL-3.0-only.
(() => {
  const order = ["needs-input", "review", "running", "queued", "done"];
  const labels = { "needs-input": "Needs your help", review: "Ready to review", running: "In progress", queued: "Waiting to start", done: "Completed" };
  const box = (cls, ...kids) => el("div", { cls }, kids);
  const text = (cls, value, title = value) => el("span", { cls, text: value, title });
  const location = (t) => t.place === "panel" ? "Panel" : placeWords(t);
  function nextStep(m) {
    const { t, line, status } = m;
    if (t.flag === "limited") return "The agent reached its usage limit. Open Details to see how to continue.";
    if (line.kind === "err" || t.ticket || t.state === "interrupted" || closingNow(t) || state.finishing?.[t.id] || state.pendingFinishes?.[t.id]) return line.text;
    if (eaQuestion(t)) return eaQuestion(t);
    if (status === "queued") {
      if (waiting(t) || scheduledNow(t)) return line.text;
      return freeSlot() ? "Start when you’re ready." : "All slots are busy. Check again when a task stops.";
    }
    if (status === "review") return t.said || t.reply || "Open the task to read the result and check the changes.";
    if (status === "done") return "";
    return line.text;
  }

  function starterTask(t) {
    const m = summaryOf(t), step = nextStep(m);
    const view = button(m.status === "review" ? "Review result" : "Details", (e) => { e.stopPropagation(); eaPeek(t); }, "Read this task and its history on the board.", m.status === "review" ? "b-pri" : "b-sec");
    view.dataset.focusKey = "peek:" + t.id;
    const primary = m.main.filter((b) => ["start", "show", "schedule", "cancelPendingFinish"].includes(b.dataset.cardAction));
    for (const action of primary) {
      if (action.dataset.cardAction === "show") action.textContent = (eaQuestion(t) ? "Reply in " : "Open ") + location(t);
    }
    const menu = m.more;
    menu.onclick = (e) => {
      e.stopPropagation();
      const live = renderTasksById.get(t.id);
      if (!live) return;
      const actions = cardActions(live, true);
      openMenu(menu, [...actions.main.filter((b) => !primary.some((shown) => shown.dataset.cardAction === b.dataset.cardAction)), ...actions.all, ...cardMenuEnd()]);
    };
    const alerts = m.chips.filter((chip) => {
      if (t.flag === "limited" && chip.dataset.part === "card.limit") return false;
      return chip.matches(".warn, .err") || chip.dataset.part === "card.messages";
    });
    const meta = [t.provider && asPart("card.agent", text("muted", providerLabel(t))),
      !primary.some((b) => b.dataset.cardAction === "show") && asPart("card.place", text("muted", location(t))),
      t.isolated && asPart("card.worktree", text("muted", "Separate worktree"))].filter(Boolean);
    return BoardTheme.rows("starter", summaryRoot("article", "st-task", m,
      box("st-heading", summaryTitle(m), asPart("card.age", ageSpan(m.age, "short"))),
      step && step !== t.title && el("p", { cls: "st-step " + m.line.kind, text: step, title: step }),
      box("st-meta", meta, alerts),
      box("role-actions", view, primary, m.stop, menu), BoardAgents.strip(t)));
  }

  function operatorTask(t, tree) {
    const m = summaryOf(t, { allChips: true }), status = STATUS_INFO[m.status].word;
    const agent = t.provider && providerLabel(t), who = [modelName(t), t.account].filter(Boolean).join(" · ");
    const question = eaQuestion(t), line = question.split("\n").find((row) => row.trim().endsWith("?")) || question || m.line.text;
    const details = button("Details", (e) => { e.stopPropagation(); eaPeek(t); }, "Inspect task (P)", "b-ghost");
    details.dataset.focusKey = "peek:" + t.id;
    const notes = m.chips.filter((chip) => {
      const part = chip.dataset.part;
      if (["card.number", "card.place"].includes(part) || (part === "card.waitsFor" && line.includes(numbered(waitsFor(t))))) return false;
      if (part === "card.messages" && line.includes("message")) return false;
      if (part === "card.openedBy" && tree?.parentId && String(t.openedBy) === tree.parentId) return false;
      return chip.textContent !== line;
    });
    for (const chip of notes) {
      const symbol = { "card.worktree": "branch", "card.bypass": "shield", "card.waitsFor": "clock" }[chip.dataset.part];
      if (symbol) chip.prepend(icon(symbol));
    }
    const family = tree?.parentId ? "↳ #" + tree.parentId : "";
    const marks = partKept(PARTS.get("card.chipsMost")) != null ? capChips(notes, partValue("card.chipsMost")) : notes;
    const effort = t.effort && effortName(t.provider, t.effort);
    const showLine = line && ![t.title, "Not started", "Working", "Finished", "Turn ended"].includes(line);
    return summaryRoot("article", "op-row", m,
      el("div", { cls: "op-state", title: status }, statusIcon(m.status), text("op-state-word", status)),
      box("op-identity", asPart("card.number", text("op-id", "#" + t.id)), summaryTitle(m)),
      box("op-agent", agent && asPart("card.agent", text("op-provider", agent)), who && asPart("card.agent", text("op-model", who)), effort && asPart("card.effort", text("op-effort", effort)), t.ultracode === "on" && text("op-effort", "Ultracode")),
      box("op-facts", asPart("card.place", text("op-place", location(t)))),
      asPart("card.age", ageSpan(m.age, "short")),
      box("role-actions", details, m.main, m.stop, m.more),
      (showLine || marks.length || family) && box("op-context", family && text("op-family", family, tree.parentTitle), marks, showLine && text("op-line " + m.line.kind, line, question || m.line.title)), BoardAgents.strip(t));
  }

  let guideDone = savedDrafts.starterGuideDone === true;
  function finishGuide() {
    if (guideDone || boardPreview) return;
    guideDone = true;
    vscode.setState({ ...(vscode.getState?.() || {}), starterGuideDone: true });
  }
  function starterGuide(newTask) {
    const sample = "Explain what this project does and which file I should read first. Please don’t edit files or run commands.";
    const canFill = () => !promptBox.value && BoardDrafts.isDraftEmpty(composerDraft()) && !promptGate.busy && dictating?.target !== "prompt";
    const example = el("blockquote", { text: sample });
    const edit = button("Edit example", () => {
      const wantsExample = !example.hidden;
      openComposer();
      if (!wantsExample || !canFill()) return;
      withComposer(() => { promptBox.value = sample; }, "Example added to your draft. Nothing has started.");
      rememberDraft();
    }, "", "b-sec");
    const dismiss = button("Hide guide", () => { finishGuide(); render(); newTask.focus(); }, "Keep using New task without this guide.", "b-ghost");
    const title = el("h3");
    const section = el("section", { cls: "st-guide st-first", ariaLabel: "Your first task" },
      title, el("p", { text: "A task is one request for an agent. Start with a question about the project." }),
      example, box("st-first-actions", edit, dismiss),
      box("st-help",
        el("p", {}, "Before you start, ", el("strong", { text: "check the agent’s permissions" }), ". It can work in this folder or in a separate copy called a worktree."),
        el("p", {}, "When the agent replies, choose ", el("strong", { text: "Review result" }), " on its card to read the answer and inspect any changes.")));
    return () => {
      const empty = canFill();
      setText(title, state.folder ? "Explore " + state.folder : "Try your first task");
      example.hidden = !empty;
      setText(edit, empty ? "Edit example" : "Continue draft");
      edit.title = empty ? "Open this question in New task. Nothing starts." : "Open New task with your saved draft.";
      return section;
    };
  }

  function starterForm() {
    const options = button("More options", () => {
      const open = composerBox.classList.toggle("st-options");
      options.setAttribute("aria-expanded", String(open));
      setText(options, open ? "Fewer options" : "More options");
    }, "Templates, saved prompts and refinement tools.", "b-ghost");
    options.setAttribute("aria-expanded", "false");
    const guide = box("st-form-head", options);
    const fields = taskForm.querySelector(":scope > .cmp-grid");
    const labels = ["Agent", "Model", "Effort", "Permissions", "Opens in"];
    if (fields) Array.from(fields.children).forEach((field, i) => { field.dataset.stLabel = labels[i]; });
    taskForm.before(guide);
    return guide;
  }

  function mount(root, mode, simple) {
    const { drawer, modal } = mountLookLayers(mode, { composer: "modal", label: "Task details" });
    const chips = box("role-filters"), list = box("role-list");
    const guide = simple && box("st-guide", el("h2", { text: "Your tasks" }));
    const newTask = newTaskBtn();
    const tools = box("role-tools", searchBox, simple ? button("Accounts", () => toggleAccounts(true), "Manage your agents and accounts.", "b-sec") : chips, newTask);
    const main = el("div", { cls: "scroll role-main", data: { scroll: "main" } }, guide, tools, simple ? null : usageStrip, noticeBox, list);
    root.append(main, drawer.el, modal.shade, modal.box);
    return { list, newTask, chips, drawer, modal, formGuide: simple && starterForm(), sections: new Map() };
  }
  function update(model, mode, slots, simple) {
    const { list, chips, drawer, modal, sections } = slots;
    const filter = model.byKey[boardUi.filter] ? boardUi.filter : "all";
    if (!simple) syncFilterChips(chips, model, filter, (key) => setUi({ filter: key }));
    const groups = order.map((key) => model.byKey[key]).filter((g) => g.cards.length && (simple || filter === "all" || filter === g.key));
    const nodes = [];
    if (simple && model.tasks.length) finishGuide();
    if (simple && model.empty && !guideDone && !boardPreview && partOn("starter.guide")) {
      slots.firstTask ||= starterGuide(slots.newTask);
      nodes.push(slots.firstTask());
    } else if (!groups.length) {
      nodes.push(model.empty ? el("p", { cls: "role-empty", text: simple ? "Your first task will appear here." : "No tasks yet." }) : el("p", { cls: "none", text: "No cards match." }));
    }
    // A filtered-out section can otherwise retain every detached card and listener.
    for (const key of sections.keys()) if (!groups.some((g) => g.key === key)) sections.delete(key);
    for (const g of groups) {
      const completed = simple && g.key === "done";
      let rec = sections.get(g.key);
      if (!rec) {
        const rows = box("role-rows"), count = countBadge(0);
        const heading = el(completed ? "summary" : "h3", { cls: "st-group" }, statusIcon(g.key), labels[g.key], count);
        const section = simple ? el(completed ? "details" : "section", { cls: "st-section " + STATUS_INFO[g.key].cls }, heading, rows) : rows;
        sections.set(g.key, rec = { rows, section, count });
        if (completed) section.addEventListener("toggle", () => {
          if (!section.isConnected || rec.expanded === section.open) return;
          rec.expanded = slots.completedOpen = section.open;
          queueRender();
        });
      }
      // Reveal search hits and direct opens without leaving the whole archive expanded.
      if (completed) {
        const reveal = boardUi.query || (model.open?.status === "done" && model.open.id);
        if (rec.reveal !== reveal) {
          rec.reveal = reveal;
          rec.section.open = rec.expanded = !!(reveal || slots.completedOpen);
        }
      }
      setText(rec.count, String(g.all.length));
      const visible = completed && !rec.section.open ? [] : g.cards;
      reconcileKeyed(rec.rows, visible, (t) => t.id, (t) => {
        if (simple) return summarySig(t);
        const tr = model.treeIndex.get(t.id);
        return summarySig(t) + (tr ? `|${treeSig({ depth: 0, guides: [], ...tr })}` : "");
      },
        (t) => simple ? starterTask(t) : operatorTask(t, model.treeIndex.get(t.id)));
      nodes.push(rec.section);
    }
    syncChildren(list, nodes);
    memoCard(drawer.body, model.open, {}, null, "closed");
    showLayer(drawer.el, !!model.open);
    if (model.open) placeDrawer(drawer.el);
    showLayer(modal.shade, boardUi.compose); showLayer(modal.box, boardUi.compose);
    if (slots.id !== model.open?.id) resetScroll(drawer.body);
    slots.id = model.open?.id;
  }
  for (const id of ["starter", "operator"]) {
    const simple = id === "starter";
    registerLook(id, {
      mount: (root, mode) => mount(root, mode, simple),
      update: (model, mode, slots) => update(model, mode, slots, simple),
      unmount(slots) { slots.formGuide?.remove?.(); composerBox.classList.remove("st-options"); },
      search: () => true, cardOverlay: () => true, toggleOpen: false,
    });
  }
})();
