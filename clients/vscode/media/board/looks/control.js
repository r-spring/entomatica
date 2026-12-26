// Control Desk theme (looks/control.js): an agent control desk layout for managing multiple tasks
// across multiple providers, accounts, models, effort levels, and permission modes.
//
// Five core elements wired directly to Entomatica's real engine:
//   1. One-click Run Recipes (saved provider + model + effort + permission + ultracode, goal and swarm + place + account pills)
//   2. Visual Effort Signal Meter (1-5 bars) & Permission Posture (dashed=plan, solid=ask/edits/auto, hazard corner=bypass)
//   3. Drag-to-Dispatch Fleet Strip (live headroom bars, clickable running-task dots, drag queued cards onto provider docks)
//   4. Pinned Decision Bar (surfaces needs-input / limited / interrupted cards with exact question + inline actions)
//   5. Mission Pods (groups parent + cross-provider subtasks into one collapsible pod with segmented progress)
(function (root) {
  const EFFORT_LEVELS = { none: 0, minimal: 1, low: 1, medium: 2, high: 3, xhigh: 4, max: 5, ultra: 5, persistent: 5 };
  const VALID_PROVIDERS = new Set(["claude", "codex", "grok", "antigravity", ""]);
  const VALID_PERMS = new Set(["ask", "edits", "auto", "plan", "bypass", ""]);
  const VALID_PLACES = new Set(["terminal", "held", "panel", ""]);

  const DEFAULT_RECIPES = [
    { id: "scout", name: "Scout", provider: "claude", model: "sonnet", effort: "low", permission: "plan", place: "held", account: "" },
    { id: "build", name: "Build", provider: "claude", model: "opus", effort: "high", permission: "edits", place: "held", account: "" },
    { id: "heavy", name: "Heavy", provider: "antigravity", model: "gemini-4-neon", effort: "xhigh", permission: "bypass", place: "panel", account: "" },
    { id: "fast", name: "Fast", provider: "codex", model: "gpt-6.2-sol", effort: "medium", permission: "auto", place: "panel", account: "" },
    { id: "grok", name: "Grok", provider: "grok", model: "", effort: "high", permission: "edits", place: "held", account: "" },
  ];

  function effortLevel(effort) {
    const key = typeof effort === "string" ? effort.trim().toLowerCase() : "";
    return EFFORT_LEVELS[key] || 0;
  }

  function permPosture(permission) {
    const p = typeof permission === "string" ? permission.trim().toLowerCase() : "";
    return VALID_PERMS.has(p) && p ? p : "default";
  }

  function sanitizeRecipe(raw) {
    if (!raw || typeof raw !== "object" || Array.isArray(raw)) return null;
    const name = typeof raw.name === "string" ? raw.name.trim().slice(0, 32) : "";
    if (!name) return null;
    const provider = typeof raw.provider === "string" && VALID_PROVIDERS.has(raw.provider.trim()) ? raw.provider.trim() : "";
    const model = typeof raw.model === "string" ? raw.model.trim().slice(0, 80) : "";
    const effortRaw = typeof raw.effort === "string" ? raw.effort.trim().toLowerCase() : "";
    const effort = Object.hasOwn(EFFORT_LEVELS, effortRaw) ? effortRaw : "";
    const permRaw = typeof raw.permission === "string" ? raw.permission.trim().toLowerCase() : "";
    const permission = VALID_PERMS.has(permRaw) ? permRaw : "";
    const ultracode = provider === "claude" && (raw.ultracode === "on" || raw.ultracode === "off") ? raw.ultracode : "";
    const placeRaw = typeof raw.place === "string" ? raw.place.trim().toLowerCase() : "";
    const place = VALID_PLACES.has(placeRaw) ? placeRaw : "";
    const account = provider === "antigravity" ? "" : (typeof raw.account === "string" ? raw.account.trim().slice(0, 80) : "");
    const id = typeof raw.id === "string" && raw.id.trim() ? raw.id.trim().slice(0, 40) : name.toLowerCase().replace(/[^a-z0-9]+/g, "-") || "recipe";
    const goalMode = raw.goalMode === true && (provider === "codex" || provider === "antigravity"), swarmMode = raw.swarmMode === true && provider === "antigravity";
    const agyOrchestrator = provider === "antigravity" && raw.agyOrchestrator && typeof raw.agyOrchestrator === "object" ? raw.agyOrchestrator : null;
    return { id, name, provider, model, effort, permission, ultracode, goalMode, swarmMode, agyOrchestrator, place, account };
  }

  function resolveRecipes(look) {
    if (!look || !Array.isArray(look.recipes)) return DEFAULT_RECIPES.map((r) => ({ ...r }));
    const seen = new Set(), out = [];
    for (const raw of look.recipes) {
      const r = sanitizeRecipe(raw);
      if (!r || seen.has(r.id)) continue;
      seen.add(r.id);
      out.push(r);
    }
    return out;
  }

  function dispatchChanges(task, targetProvider, bestAccount = "") {
    if (!task || !VALID_PROVIDERS.has(targetProvider) || !targetProvider) return null;
    const switched = (task.provider || "") !== targetProvider;
    const account = targetProvider === "antigravity" ? "" : (typeof bestAccount === "string" ? bestAccount : "");
    return switched
      ? { provider: targetProvider, model: "", effort: "", account }
      : { provider: targetProvider, account };
  }

  // Group parent tasks with all their descendants into Mission Pods, keeping standalone tasks separate.
  function buildPods(tasks) {
    const list = Array.isArray(tasks) ? tasks : [];
    const byId = new Map(list.map((t) => [t.id, t]));
    const childrenOf = new Map();
    for (const t of list) {
      const pid = t.parentId && byId.has(t.parentId) && t.parentId !== t.id ? t.parentId : null;
      if (pid) {
        if (!childrenOf.has(pid)) childrenOf.set(pid, []);
        childrenOf.get(pid).push(t);
      }
    }
    // Find root ancestor inside `list` for each task.
    const rootOf = (t) => {
      const seen = new Set([t.id]);
      let cur = t;
      while (cur.parentId && byId.has(cur.parentId) && !seen.has(cur.parentId)) {
        seen.add(cur.parentId);
        cur = byId.get(cur.parentId);
      }
      return cur;
    };
    const grouped = new Map();
    for (const t of list) {
      const r = rootOf(t);
      if (!grouped.has(r.id)) grouped.set(r.id, { root: r, kids: [] });
      if (t.id !== r.id) grouped.get(r.id).kids.push(t);
    }
    return [...grouped.values()];
  }

  function decisionCards(tasks) {
    const out = [];
    for (const t of Array.isArray(tasks) ? tasks : []) {
      if (t.status === "needs-input" || t.flag === "limited" || t.state === "interrupted") out.push(t);
    }
    return out;
  }

  // The tasks as the columns draw them: in the board's own order for each lane, which is the one you
  // set by dragging, and with what a search or a filter leaves. What waits for you comes first.
  const COLUMN_LANES = ["needs-input", "running", "review", "queued", "done"];
  const inOrder = (model) => COLUMN_LANES.flatMap((key) => model.byKey[key]?.cards || []);

  const ControlDesk = {
    EFFORT_LEVELS, DEFAULT_RECIPES, inOrder,
    effortLevel, permPosture, sanitizeRecipe, resolveRecipes, dispatchChanges, buildPods, decisionCards,
  };
  if (typeof module === "object" && module.exports) module.exports = ControlDesk;
  root.ControlDesk = ControlDesk;

  if (typeof registerLook !== "function" || typeof document === "undefined") return;

  // ---- Browser UI -------------------------------------------------------------------------------
  const collapsedPods = new Set();
  // The docks of the last fleet strip, and what dropping a queued card on one does. The gesture is the
  // board's own (arrange.js), so the same press reorders a card in its list or hands it to an agent.
  const dockable = (tile) => tile.classList.contains("cd-card") && renderTasksById.get(tile.dataset.id)?.state === "queued";
  function dockTargets(tile) {
    if (!dockable(tile) || !partOn("control.dockDrop")) return null;
    const docks = [...boardRoot.querySelectorAll(".cd-dock")], id = tile.dataset.id;
    for (const d of docks) d.classList.add("drag-target");
    const over = (x, y) => {
      const hit = document.elementFromPoint(x, y)?.closest?.(".cd-dock") || null;
      for (const d of docks) d.classList.toggle("drag-over", d === hit);
      return hit;
    };
    return {
      over,
      end: (done, x, y) => {
        const hit = done ? over(x, y) : null;
        for (const d of docks) d.classList.remove("drag-target", "drag-over");
        if (hit) assignTo(id, hit.dataset.provider);
        return !!hit;
      },
    };
  }
  function assignTo(id, key) {
    const task = renderTasksById.get(id);
    if (!task || task.state !== "queued") return;
    const changes = dispatchChanges(task, key, typeof bestFreeAccount === "function" ? bestFreeAccount(key) : "");
    if (!changes) return;
    send("edit", { id: task.n, changes });
    announce(`Assigned #${task.n} ${task.title} to ${PROVIDER_NAMES[key] || key}`);
  }
  root.dockable = dockable; root.dockTargets = dockTargets;

  function effortMeterEl(effort, provider) {
    const lvl = effortLevel(effort);
    const label = effort
      ? `Reasoning effort: ${effortName(provider, effort)}${lvl ? ` (${lvl}/5)` : ""}. Higher effort spends more thinking time and usage.`
      : "Reasoning effort: provider default.";
    const wrap = el("span", { className: "cd-effort", title: label, ariaLabel: label, data: { provider: provider || "none" } });
    for (let i = 1; i <= 5; i++) wrap.append(el("i", { className: i <= lvl ? "on" : "" }));
    return wrap;
  }

  // The agent's own name for the permission, with what it does as the tooltip.
  function permBadgeEl(permission, provider) {
    const p = permPosture(permission);
    if (p === "default") return null;
    const about = permissionAbout(provider, p);
    if (about) return el("span", { className: `cd-perm ${p}`, title: `${permissionName(provider, p)}: ${about}` }, p === "bypass" ? icon("shield") : null, permissionName(provider, p));
    if (p === "bypass") return el("span", { className: "cd-perm bypass", title: "Bypass permissions: runs tools and edits files without asking for approval." }, icon("shield"), "Bypass");
    if (p === "plan") return el("span", { className: "cd-perm plan", title: "Plan only: reads files and proposes a plan without modifying code." }, "Plan");
    const words = { ask: "Ask", edits: "Edits", auto: "Auto" };
    const tips = {
      ask: "Ask before acting: prompts for your approval before editing files or running commands.",
      edits: "Accept edits: automatically approves file edits, asks before running shell commands.",
      auto: "Auto: lets the agent approve routine edits and commands on its own.",
    };
    return el("span", { className: `cd-perm ${p}`, title: tips[p] || `Permission: ${words[p] || p}` }, words[p] || p);
  }

  const ultracodeEl = (t) => (t.ultracode === "on" ? asPart("card.ultracode", el("span", { textContent: "Ultracode", title: "Its Claude sessions start with Ultracode on: many agents in parallel, which uses far more of the account’s limits." })) : null);

  function recipeMeta(r) {
    const prov = r.provider ? (PROVIDER_NAMES[r.provider] || r.provider) : "Terminal";
    const parts = [prov.toLowerCase() === r.name.toLowerCase() ? "" : prov, r.model, r.effort && effortName(r.provider, r.effort), r.ultracode === "on" && "Ultracode", r.goalMode && "Goal", r.swarmMode && "Swarm", r.permission === "plan" || r.permission === "bypass" ? permissionName(r.provider, r.permission) : ""].filter(Boolean);
    return parts.join(" · ");
  }

  function recipePillEl(r, { editable = false, onDelete } = {}) {
    const key = r.provider && PROVIDER_NAMES[r.provider] ? r.provider : "none";
    const perm = permPosture(r.permission);
    const pill = el("button", {
      type: "button", className: "cd-recipe",
      data: { provider: key, perm, recipe: r.id },
      title: `Pre-fill New task with the ${r.name} preset (${[recipeMeta(r), agyOrchSummary(r.agyOrchestrator)].filter(Boolean).join(" · ")}). Nothing starts until you click Add task.`,
      onclick: () => { if (typeof applyRecipeToComposer === "function") applyRecipeToComposer(r); },
    },
      el("span", { className: "cd-dot" }),
      el("span", { className: "cd-recipe-name", textContent: r.name }),
      effortMeterEl(r.effort, key),
      perm === "bypass" ? icon("shield") : null,
      el("span", { className: "cd-recipe-meta", textContent: recipeMeta(r) }),
    );
    if (editable && onDelete) {
      const del = el("span", {
        className: "cd-recipe-del", role: "button", tabIndex: 0, title: `Remove ${r.name}`, ariaLabel: `Remove ${r.name}`,
        onclick: (e) => { e.stopPropagation(); onDelete(r.id); },
        onkeydown: (e) => { if (e.key === "Enter" || e.key === " ") { e.preventDefault(); e.stopPropagation(); onDelete(r.id); } },
      }, icon("x"));
      pill.append(del);
    }
    return pill;
  }

  function saveRecipesList(next) { saveLook({ recipes: next }); }

  function renderComposerRecipes() {
    if (typeof recipeBarSlot === "undefined" || !recipeBarSlot) return;
    const on = currentLook() === "control";
    recipeBarSlot.hidden = !on;
    if (!on) return;
    const recipes = resolveRecipes(state.look);
    const remove = (id) => saveRecipesList(recipes.filter((r) => r.id !== id));
    const saveBox = el("span", { className: "cmp-recipe-save" });
    const nameIn = el("input", { type: "text", placeholder: "Recipe name", ariaLabel: "New recipe name", maxLength: 32, hidden: true });
    const saveBtn = button("+ Save recipe", () => {
      if (nameIn.hidden) {
        nameIn.hidden = false;
        nameIn.value = "";
        nameIn.focus();
        setText(saveBtn, "Save");
        return;
      }
      const name = nameIn.value.trim();
      if (!name || typeof currentComposerRecipe !== "function") { nameIn.hidden = true; setText(saveBtn, "+ Save recipe"); return; }
      const base = currentComposerRecipe();
      const made = sanitizeRecipe({ ...base, name, id: `${name.toLowerCase().replace(/[^a-z0-9]+/g, "-")}-${Date.now().toString(36).slice(-4)}` });
      if (made) saveRecipesList([...recipes, made]);
      nameIn.hidden = true;
      setText(saveBtn, "+ Save recipe");
    }, "Save the current Agent, Model, Effort, Goal, Swarm, Ultracode, Permission, Place and Account as a one-click Run Recipe", "b-ghost");
    nameIn.addEventListener("keydown", (e) => {
      if (e.key === "Enter") { e.preventDefault(); saveBtn.click(); }
      else if (e.key === "Escape") { e.preventDefault(); nameIn.hidden = true; setText(saveBtn, "+ Save recipe"); }
    });
    saveBox.append(nameIn, saveBtn);
    const resetBtn = Array.isArray(state.look?.recipes)
      ? button("Reset", () => saveLook({ recipes: undefined }), "Restore the five default Run Recipes", "b-ghost")
      : null;
    recipeBarSlot.replaceChildren(
      el("span", { className: "cmp-recipes-label", textContent: "Recipes:" }),
      ...recipes.map((r) => recipePillEl(r, { editable: true, onDelete: remove })),
      saveBox, ...(resetBtn ? [resetBtn] : []),
    );
  }

  function renderFleetStrip(slots, model) {
    const reading = usageOn(), now = Date.now(), tasks = state.tasks || [];
    const active = (key) => tasks.filter((t) => providerKey(t) === key && renderLiveSet.has(t.id));
    const docks = AGENT_PROVIDERS.map(([key, name]) => {
      const entry = reading ? stripEntry(key, now) : null;
      const live = active(key);
      const open = boardUi.accounts && boardUi.accountsProvider === key;
      const capped = !!entry?.count && entry.capped;
      const topPct = entry?.bars?.length ? Math.max(...entry.bars.map((b) => b.pct)) : null;
      const leftPct = topPct !== null ? Math.max(0, 100 - topPct) : null;
      const roomText = capped ? "Capped" : leftPct !== null ? `${leftPct}% left` : `${live.length} live`;

      const head = el("button", {
        type: "button", className: "cd-dock-head",
        title: entry ? `${entry.tip} Click for ${name} accounts.` : `Click for ${name} accounts.`,
        onclick: () => toggleAccounts(undefined, key),
      }, el("span", { className: "cd-dot" }), el("span", { className: "cd-dock-name", textContent: name }),
        el("span", { className: "cd-dock-room", textContent: roomText }));

      const fill = el("i");
      fill.style.width = `${capped ? 100 : topPct !== null ? topPct : 0}%`;
      const barCls = capped ? "lv-hot" : topPct !== null ? usageLevel(topPct) : "";
      const meter = el("span", { className: `cd-meter ${barCls}` }, fill);

      const liveRow = el("div", { className: "cd-dock-live" },
        ...(live.length ? live.map((t) => {
          const st = columnOf(t), info = STATUS_INFO[st] || STATUS_INFO.running;
          return el("button", {
            type: "button", className: `cd-live-dot ${info.cls}`,
            title: `#${t.n} ${t.title} (${modelName(t) || name}) — click to open`,
            onclick: (e) => { e.stopPropagation(); openCard(t.id); },
          }, el("i"), `#${t.n}`);
        }) : [el("span", { className: "cd-dock-idle", textContent: "Idle" })]));

      const dropHint = el("span", { className: "cd-drop-hint", textContent: `Drop to assign to ${name}` });

      const dock = el("div", {
        className: `cd-dock${open ? " selected" : ""}${capped ? " capped" : ""}`,
        data: { provider: key },
      }, head, meter, liveRow, dropHint);

      return dock;
    });

    const slotsBtn = el("button", {
      type: "button", className: "b b-sec",
      title: `${state.occupied} of ${state.limit} tasks are running right now. Click to change how many tasks may run at once.`,
      onclick: () => send("limit"),
    }, `${state.occupied}/${state.limit} slots`);
    const acctBtn = el("button", {
      type: "button", className: "b b-sec", data: { accountsToggle: "1" },
      title: "Show all logged-in provider accounts, remaining usage limits, and tasks running on each.", onclick: () => toggleAccounts(!boardUi.accounts, ""),
    }, "Accounts");
    const newBtn = el("button", {
      type: "button", className: "task-btn", data: { focusKey: "new" },
      title: "Open the New task form to create and start (or queue) a task (shortcut: N).",
      onclick: () => openComposer(),
    }, icon("plus"), "Task");
    asPart("strip.slots", slotsBtn); asPart("strip.accounts", acctBtn);
    slots.fleet.replaceChildren(...docks, el("div", { className: "cd-fleet-ctl" }, newBtn, slotsBtn, acctBtn));
  }

  function renderRecipesRow(slots) {
    const recipes = resolveRecipes(state.look);
    slots.recipes.replaceChildren(
      el("span", { className: "cd-recipes-label", textContent: "Run recipes" }),
      ...recipes.map((r) => recipePillEl(r)),
    );
  }

  function renderDecisions(slots, model) {
    const urgent = decisionCards(model.tasks);
    slots.decisions.hidden = !urgent.length;
    if (!urgent.length) { slots.decisions.replaceChildren(); return; }
    const shown = urgent.slice(0, partValue("control.decisionsMost") || 3);
    const extra = urgent.length - shown.length;
    const rows = shown.map((t) => {
      const key = providerKey(t), line = statusLine(t);
      const q = t.said || (isRunning(t) && t.attention === "asked" ? (t.line || "Waiting for your answer") : t.flag === "limited" && t.line ? t.line : line.text) || "Needs your attention";
      const acts = cardActions(t, false);
      const quick = [...acts.main];
      quick.push(button("Inspect", (e) => { e.stopPropagation(); openCard(t.id); }, "Open this card to read its prompt, reply, git changes, and actions.", "b-ghost"));
      quick.push(moreButton(t));
      return el("div", { className: "cd-dec-row", data: { id: t.id, provider: key } },
        el("div", { className: "cd-dec-main" },
          el("div", { className: "cd-dec-top" },
            statusIcon(columnOf(t)),
            el("span", { className: "cd-id", textContent: `#${t.n}` }),
            el("button", { type: "button", className: "tt", textContent: t.title, title: `#${t.n}: ${t.title}`, data: { open: "1", id: t.id } }),
            el("span", { className: "cd-dot" }),
            effortMeterEl(t.effort, key),
            permBadgeEl(t.permission, t.provider)),
          el("p", { className: "cd-dec-q", textContent: q, title: q })),
        el("div", { className: "cd-dec-acts" }, ...quick));
    });
    slots.decisions.replaceChildren(
      el("div", { className: "cd-decisions-head" }, icon("alert"),
        el("span", { textContent: `${urgent.length} ${urgent.length === 1 ? "card needs" : "cards need"} your decision` }),
        extra > 0 ? el("span", { className: "muted", textContent: `(+${extra} more below)` }) : null),
      ...rows);
  }

  // Peek opens the card on the board, where a click elsewhere on it brings up its session (bar.js).
  const peekOf = (t, main, stop = null) => ({ t, id: t.id, status: columnOf(t), title: t.title, main, stop });
  const actsRow = (t, main, stop) => el("div", { className: "cd-acts" }, ...eaCardButtons(peekOf(t, main, stop)),
    el("span", { className: "cd-acts-end" }, moreButton(t), stopInRow(t) ? null : stop));

  const accountMark = (t) => (t.account ? asPart("card.account", el("span", { textContent: t.account })) : null);

  function controlCardEl(t) {
    const st = columnOf(t), info = STATUS_INFO[st] || STATUS_INFO.queued, key = providerKey(t);
    const perm = permPosture(t.permission), line = statusLine(t);
    const { main, stop } = cardActions(t, false);
    return el("article", {
      className: `cd-card ${info.cls}${boardUi.sel === t.id ? " on" : ""}`,
      data: { id: t.id, status: st, provider: key, perm, queued: t.state === "queued" ? "1" : "" },
    },
      el("div", { className: "cd-head" },
        statusIcon(st),
        el("span", { className: "cd-id", textContent: `#${t.n}` }),
        el("button", { type: "button", className: "tt", textContent: t.title, title: t.title, data: { open: "1", id: t.id, focusKey: `tt:${t.id}` } }),
        ageSpan(t.updatedAt, "short")),
      el("div", { className: "cd-meta" },
        el("span", { className: "cd-agent" }, el("span", { className: "cd-dot" }), providerLabel(t), modelName(t) ? ` · ${modelName(t)}` : ""),
        effortMeterEl(t.effort, key), ultracodeEl(t), ...modeMarks(t, (textContent, title) => el("span", { textContent, title })),
        permBadgeEl(t.permission, t.provider),
        accountMark(t),
        t.isolated ? asPart("card.worktree", el("span", { textContent: "Worktree", title: "Works in its own isolated Git branch and worktree folder, separate from your main workspace." })) : null,
        ...noticeChips(t)),
      line.text && !saidRepeats(t, line) ? el("p", { className: `cd-line ${line.kind || ""}`, textContent: line.text, title: line.title || line.text }) : null, saidEl(t),
      BoardAgents.strip(t),
      actsRow(t, main, stop));

  }

  function missionPodEl(pod) {
    const t = pod.root, kids = pod.kids;
    const st = columnOf(t), info = STATUS_INFO[st] || STATUS_INFO.running, key = providerKey(t);
    const perm = permPosture(t.permission), line = statusLine(t);
    const { main, stop } = cardActions(t, false);
    const all = [t, ...kids], doneN = all.filter((x) => columnOf(x) === "done").length;
    const liveN = all.filter((x) => renderLiveSet.has(x.id)).length;
    const collapsed = collapsedPods.has(t.id);

    const track = el("div", { className: "cd-pod-track", title: `${doneN} of ${all.length} done · ${liveN} running` },
      ...all.map((x) => {
        const seg = el("span", { className: `cd-pod-seg ${(STATUS_INFO[columnOf(x)] || STATUS_INFO.queued).cls}`, data: { provider: providerKey(x) } });
        seg.style.flex = "1 1 0";
        return seg;
      }));
    const toggleBtn = el("button", {
      type: "button", className: "cd-pod-toggle",
      title: collapsed ? "Expand the subtasks grouped inside this mission pod." : "Collapse the subtasks inside this mission pod.",
      ariaExpanded: String(!collapsed),
      onclick: () => { if (collapsed) collapsedPods.delete(t.id); else collapsedPods.add(t.id); render(); },
    }, icon(collapsed ? "right" : "down"), `${kids.length} ${kids.length === 1 ? "subtask" : "subtasks"} · ${doneN}/${all.length}`);

    const kidsBox = collapsed ? null : el("div", { className: "cd-pod-kids" },
      ...kids.map((k) => {
        const kst = columnOf(k), kkey = providerKey(k), kperm = permPosture(k.permission);
        const kacts = cardActions(k, false);
        return [el("div", { className: `cd-kid ${(STATUS_INFO[kst] || STATUS_INFO.queued).cls}${boardUi.sel === k.id ? " on" : ""}`, data: { id: k.id, provider: kkey, perm: kperm } },
          el("button", { type: "button", className: "cd-kid-btn", title: `Subtask #${k.n}: ${k.title}`, data: { open: "1", id: k.id, focusKey: `tt:${k.id}` } },
            statusIcon(kst),
            el("span", { className: "cd-dot" }),
            effortMeterEl(k.effort, kkey),
            el("span", { className: "cd-id", textContent: `#${k.n}` }),
            el("span", { className: "cd-kid-title", textContent: k.title, title: k.title }),
            el("span", { className: "cd-kid-meta", textContent: modelName(k) || providerLabel(k) })),
          ...noticeChips(k),
          kperm === "bypass" ? el("span", { className: "cd-perm bypass", title: "Bypass permissions: skips all approval prompts." }, icon("shield")) : null,
          eaPeekButton(peekOf(k, kacts.main), true), leadButton(kacts.main), moreButton(k)), BoardAgents.strip(k)];
      }));

    return el("article", {
      className: `cd-pod ${info.cls}${boardUi.sel === t.id ? " on" : ""}`,
      data: { id: t.id, status: st, provider: key, perm },
    },
      el("div", { className: "cd-head" },
        statusIcon(st),
        el("span", { className: "cd-id", textContent: `#${t.n}` }),
        el("button", { type: "button", className: "tt", textContent: t.title, title: t.title, data: { open: "1", id: t.id, focusKey: `tt:${t.id}` } }),
        ageSpan(t.updatedAt, "short")),
      el("div", { className: "cd-meta" },
        el("span", { className: "cd-agent" }, el("span", { className: "cd-dot" }), providerLabel(t), modelName(t) ? ` · ${modelName(t)}` : ""),
        effortMeterEl(t.effort, key), ultracodeEl(t), ...modeMarks(t, (textContent, title) => el("span", { textContent, title })),
        permBadgeEl(t.permission, t.provider),
        accountMark(t),
        ...noticeChips(t)),
      line.text && !saidRepeats(t, line) ? el("p", { className: `cd-line ${line.kind || ""}`, textContent: line.text, title: line.title || line.text }) : null, saidEl(t),
      BoardAgents.strip(t),
      el("div", { className: "cd-pod-bar" }, track, toggleBtn),
      actsRow(t, main, stop),
      kidsBox);
  }

  function podColumn(pod) {
    const cols = [pod.root, ...pod.kids].map((x) => columnOf(x));
    if (cols.includes("needs-input") || cols.includes("running")) return "active";
    if (cols.includes("review")) return "review";
    if (cols.includes("queued")) return "queued";
    return "done";
  }

  function renderBody(slots, model) {
    if (!model.tasks.length) {
      slots.body.replaceChildren(emptyState());
      return;
    }
    if (model.none) { slots.body.replaceChildren(el("p", { className: "none", textContent: "No cards match." })); return; }
    const pods = partOn("control.pods") ? buildPods(inOrder(model)) : inOrder(model).map((root) => ({ root, kids: [] }));
    const buckets = { active: [], review: [], queued: [], done: [] };
    for (const p of pods) buckets[podColumn(p)].push(p);

    const makeCol = (title, iconKey, items, emptyText) => {
      const list = items.length
        ? items.map((p) => (p.kids.length ? missionPodEl(p) : controlCardEl(p.root)))
        : [el("p", { className: "cd-empty", textContent: emptyText })];
      return el("section", { className: "cd-col", ariaLabel: title },
        el("h2", { className: "cd-col-h" }, statusIcon(iconKey), el("span", { textContent: title }), countBadge(items.length)),
        el("div", { className: "cd-col-list" }, ...list));
    };

    const grid = el("div", { className: "cd-grid" },
      makeCol("Running & Needs You", "running", buckets.active, "No active agents. Pick a Run Recipe above or start a queued card."),
      makeCol("Review", "review", buckets.review, "Nothing waiting for review."),
      makeCol("Queued", "queued", buckets.queued, partOn("control.docks") && partOn("control.dockDrop") ? "Queue empty. Drag any queued card onto a provider dock above to route it." : "Queue empty."));

    const parts = [grid];
    if (buckets.done.length) {
      const open = !!boardUi.doneOpen;
      const doneBtn = el("button", {
        type: "button", className: "cd-done-head", ariaExpanded: String(open),
        title: open ? "Hide completed tasks." : "Expand to view completed tasks.",
        onclick: () => setUi({ doneOpen: !boardUi.doneOpen }),
      }, icon(open ? "down" : "right"), statusIcon("done"), el("span", { textContent: "Done" }), countBadge(buckets.done.length));
      parts.push(doneBtn);
      if (open) parts.push(el("div", { className: "cd-done-list" }, ...buckets.done.map((p) => (p.kids.length ? missionPodEl(p) : controlCardEl(p.root)))));
    }
    slots.body.replaceChildren(...parts);
  }

  registerLook("control", {
    mount(root, mode) {
      const wide = mode === "wide";
      const fleet = el("div", { className: "cd-fleet", role: "region", ariaLabel: "Providers and dispatch" });
      const recipes = el("div", { className: "cd-recipes", role: "region", ariaLabel: "Run recipes" });
      const top = el("div", { className: "cd-top" }, fleet, recipes);
      const decisions = el("section", { className: "cd-decisions", ariaLabel: "Decisions waiting on you", hidden: true });
      const body = el("div", { className: "cd-body" });
      const main = el("div", { className: "scroll cd-main", data: { scroll: "main" } }, top, decisions, noticeBox, body);
      const drawer = layerDrawer("Card", "drawer", !wide, () => closeCard());
      const composer = layerPopover("New task", "cmp");
      composer.classList.add("cmp-pop"); composer.removeAttribute("data-scroll");
      composer.append(el("div", { className: "pop-body", data: { scroll: "cmp" } }, composerBox));
      root.append(main, drawer.el, composer);
      return { fleet, recipes, decisions, body, drawer, composer };
    },
    update(model, mode, slots) {
      renderFleetStrip(slots, model);
      renderRecipesRow(slots);
      renderDecisions(slots, model);
      renderBody(slots, model);
      renderComposerRecipes();
      memoCard(slots.drawer.body, model.open, {}, null, "closed");
      if (mode === "wide") sizeDrawer(slots.drawer.el);
      showLayer(slots.drawer.el, !!model.open);
      showLayer(slots.composer, boardUi.compose);
      sizeComposer(slots.composer);
    },
    unmount() {
      if (typeof recipeBarSlot !== "undefined" && recipeBarSlot) recipeBarSlot.hidden = true;
    },
    search: () => true, searchOnRequest: true, cardOverlay: () => true, toggleOpen: false,
  });
})(typeof globalThis !== "undefined" ? globalThis : this);
