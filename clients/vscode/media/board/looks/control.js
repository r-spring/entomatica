// Control Desk theme (looks/control.js): Run Recipes, Effort Meter, Fleet Strip, Decision Bar, Mission Pods.
(function (root) {
  const EFFORT_LEVELS = { none: 0, minimal: 1, low: 1, medium: 2, high: 3, xhigh: 4, max: 5, ultra: 5, persistent: 5 };
  const VALID_PROVIDERS = new Set(["claude", "codex", "grok", "antigravity", ""]);
  const VALID_PERMS = new Set(["ask", "edits", "auto", "plan", "bypass", ""]);
  const VALID_PLACES = new Set(["terminal", "held", "panel", ""]);
  const DEFAULT_RECIPES = [
    ["scout", "Scout", "claude", "sonnet", "low", "plan", "held"],
    ["build", "Build", "claude", "opus", "high", "edits", "held"],
    ["heavy", "Heavy", "antigravity", "gemini-4-neon", "xhigh", "bypass", "panel"],
    ["fast", "Fast", "codex", "gpt-6.2-sol", "medium", "auto", "panel"],
    ["grok", "Grok", "grok", "", "high", "edits", "held"],
  ].map(([id, name, provider, model, effort, permission, place]) => ({ id, name, provider, model, effort, permission, place, account: "" }));
  const PERM_FALLBACK = {
    bypass: ["Bypass", "Bypass permissions: runs tools and edits files without asking for approval."],
    plan: ["Plan", "Plan only: reads files and proposes a plan without modifying code."],
    ask: ["Ask", "Ask before acting: prompts for your approval before editing files or running commands."],
    edits: ["Edits", "Accept edits: automatically approves file edits, asks before running shell commands."],
    auto: ["Auto", "Auto: lets the agent approve routine edits and commands on its own."],
  };

  const str = (v, max) => (typeof v === "string" ? v.trim().slice(0, max) : "");
  const pick = (v, set) => { const s = str(v, 32).toLowerCase(); return set.has(s) ? s : ""; };
  const effortLevel = (e) => EFFORT_LEVELS[str(e, 32).toLowerCase()] || 0;
  const permPosture = (p) => pick(p, VALID_PERMS) || "default";

  function sanitizeRecipe(raw) {
    if (!raw || typeof raw !== "object" || Array.isArray(raw)) return null;
    const name = str(raw.name, 32);
    if (!name) return null;
    const pRaw = str(raw.provider, 32), provider = VALID_PROVIDERS.has(pRaw) ? pRaw : "";
    const eRaw = str(raw.effort, 32).toLowerCase(), effort = Object.hasOwn(EFFORT_LEVELS, eRaw) ? eRaw : "";
    const ultracode = provider === "claude" && (raw.ultracode === "on" || raw.ultracode === "off") ? raw.ultracode : "";
    const goalMode = raw.goalMode === true && (provider === "codex" || provider === "antigravity"), swarmMode = raw.swarmMode === true && provider === "antigravity";
    const agyOrchestrator = provider === "antigravity" && raw.agyOrchestrator && typeof raw.agyOrchestrator === "object" ? raw.agyOrchestrator : null;
    const id = str(raw.id, 40) || name.toLowerCase().replace(/[^a-z0-9]+/g, "-") || "recipe";
    return { id, name, provider, model: str(raw.model, 80), effort, permission: pick(raw.permission, VALID_PERMS), ultracode, goalMode, swarmMode, agyOrchestrator, place: pick(raw.place, VALID_PLACES), account: provider === "antigravity" ? "" : str(raw.account, 80) };
  }
  function resolveRecipes(look) {
    if (!look || !Array.isArray(look.recipes)) return DEFAULT_RECIPES.map((r) => ({ ...r }));
    const seen = new Set(), out = [];
    for (const raw of look.recipes) { const r = sanitizeRecipe(raw); if (r && !seen.has(r.id)) { seen.add(r.id); out.push(r); } }
    return out;
  }
  function dispatchChanges(task, targetProvider, bestAccount = "") {
    if (!task || !targetProvider || !VALID_PROVIDERS.has(targetProvider)) return null;
    const account = targetProvider === "antigravity" ? "" : (typeof bestAccount === "string" ? bestAccount : "");
    return (task.provider || "") !== targetProvider ? { provider: targetProvider, model: "", effort: "", account } : { provider: targetProvider, account };
  }
  function buildPods(tasks) {
    const list = Array.isArray(tasks) ? tasks : [], byId = new Map(list.map((t) => [t.id, t])), grouped = new Map();
    for (const t of list) {
      const seen = new Set([t.id]);
      let r = t;
      while (r.parentId && byId.has(r.parentId) && !seen.has(r.parentId)) { seen.add(r.parentId); r = byId.get(r.parentId); }
      if (!grouped.has(r.id)) grouped.set(r.id, { root: r, kids: [] });
      if (t.id !== r.id) grouped.get(r.id).kids.push(t);
    }
    return [...grouped.values()];
  }
  const decisionCards = (tasks) => (Array.isArray(tasks) ? tasks : []).filter((t) => t.status === "needs-input" || t.flag === "limited" || t.state === "interrupted");
  const COLUMN_LANES = ["needs-input", "running", "review", "queued", "done"];
  const inOrder = (model) => COLUMN_LANES.flatMap((key) => model.byKey[key]?.all || model.byKey[key]?.cards || []);

  const ControlDesk = { EFFORT_LEVELS, DEFAULT_RECIPES, inOrder, effortLevel, permPosture, sanitizeRecipe, resolveRecipes, dispatchChanges, buildPods, decisionCards };
  if (typeof module === "object" && module.exports) module.exports = ControlDesk;
  root.ControlDesk = ControlDesk;
  if (typeof registerLook !== "function" || typeof document === "undefined") return;

  // ---- Browser UI -------------------------------------------------------------------------------
  // Closed subtasks leave the card, but not one that needs the user; default hides done subtasks until expanded.
  const podPick = (id) => boardUi.subtasks[id];
  const podKids = (id, kids) => {
    const pick = podPick(id);
    if (pick === 0) return kids.filter((k) => columnOf(k) === "needs-input");
    if (pick === 1) return kids;
    return kids.filter((k) => columnOf(k) !== "done");
  };
  const sp = (cls, text, ...kids) => el("span", { cls, text }, kids);
  const bt = (cls, props, ...kids) => el("button", { type: "button", cls, ...props }, kids);
  const dv = (cls, props, ...kids) => el("div", { cls, ...props }, kids);
  const stCls = (st, fb = "queued") => (STATUS_INFO[st] || STATUS_INFO[fb]).cls;

  const dockable = (tile) => tile.classList.contains("cd-card") && renderTasksById.get(tile.dataset.id)?.state === "queued";
  function dockTargets(tile) {
    if (!dockable(tile) || !partOn("control.dockDrop")) return null;
    const docks = [...boardRoot.querySelectorAll(".cd-dock")], id = tile.dataset.id;
    docks.forEach((d) => d.classList.add("drag-target"));
    const over = (x, y) => { const hit = document.elementFromPoint(x, y)?.closest?.(".cd-dock") || null; docks.forEach((d) => d.classList.toggle("drag-over", d === hit)); return hit; };
    return {
      over,
      end: (done, x, y) => {
        const hit = done ? over(x, y) : null;
        docks.forEach((d) => d.classList.remove("drag-target", "drag-over"));
        const task = hit && renderTasksById.get(id), key = hit?.dataset.provider;
        const changes = task?.state === "queued" ? dispatchChanges(task, key, typeof bestFreeAccount === "function" ? bestFreeAccount(key) : "") : null;
        if (changes) { send("edit", { id: task.n, changes }); announce(`Assigned #${task.n} ${task.title} to ${PROVIDER_NAMES[key] || key}`); }
        return !!hit;
      },
    };
  }
  root.dockable = dockable; root.dockTargets = dockTargets;

  function effortMeterEl(effort, provider) {
    const lvl = effortLevel(effort);
    const label = effort ? `Reasoning effort: ${effortName(provider, effort)}${lvl ? ` (${lvl}/5)` : ""}. Higher effort spends more thinking time and usage.` : "Reasoning effort: provider default.";
    return el("span", { cls: "cd-effort", title: label, ariaLabel: label, data: { provider: provider || "none" } }, Array.from({ length: 5 }, (_, i) => el("i", { cls: i < lvl ? "on" : "" })));
  }
  function permBadgeEl(permission, provider) {
    const p = permPosture(permission);
    if (p === "default") return null;
    const about = permissionAbout(provider, p), [word, tip] = PERM_FALLBACK[p] || [p, `Permission: ${p}`];
    return el("span", { cls: `cd-perm ${p}`, title: about ? `${permissionName(provider, p)}: ${about}` : tip }, p === "bypass" ? icon("shield") : null, about ? permissionName(provider, p) : word);
  }
  const ultracodeEl = (t) => (t.ultracode === "on" ? asPart("card.ultracode", el("span", { text: "Ultracode", title: "Its Claude sessions start with Ultracode on: many agents in parallel, which uses far more of the account’s limits." })) : null);
  const recipeMeta = (r) => {
    const prov = r.provider ? (PROVIDER_NAMES[r.provider] || r.provider) : "Terminal";
    return [prov.toLowerCase() === r.name.toLowerCase() ? "" : prov, r.model, r.effort && effortName(r.provider, r.effort),
      r.ultracode === "on" && "Ultracode", r.goalMode && "Goal", r.swarmMode && "Swarm",
      r.permission === "plan" || r.permission === "bypass" ? permissionName(r.provider, r.permission) : ""].filter(Boolean).join(" · ");
  };

  const INLINE_BTN = { display: "inline-flex", alignItems: "center", gap: "5px", padding: "0", border: "0", background: "none", color: "inherit", font: "inherit", cursor: "pointer" };
  function recipePillEl(r, { editable = false, onDelete } = {}) {
    const key = r.provider && PROVIDER_NAMES[r.provider] ? r.provider : "none", perm = permPosture(r.permission);
    const tip = `Pre-fill New task with the ${r.name} preset (${[recipeMeta(r), typeof agyOrchSummary === "function" && agyOrchSummary(r.agyOrchestrator)].filter(Boolean).join(" · ")}). Nothing starts until you click Add task.`;
    const apply = () => { if (typeof applyRecipeToComposer === "function") applyRecipeToComposer(r); };
    const body = [sp("cd-dot"), sp("cd-recipe-name", r.name), effortMeterEl(r.effort, key), perm === "bypass" ? icon("shield") : null, sp("cd-recipe-meta", recipeMeta(r))];
    if (!editable || !onDelete) return bt("cd-recipe", { data: { provider: key, perm, recipe: r.id }, title: tip, onclick: apply }, body);
    return el("span", { cls: "cd-recipe", data: { provider: key, perm, recipe: r.id }, onclick: (e) => { if (!e.target?.closest?.("button")) apply(); } },
      bt("", { style: INLINE_BTN, title: tip, onclick: apply }, body),
      bt("cd-recipe-del", { title: `Remove ${r.name}`, ariaLabel: `Remove ${r.name}`, onclick: (e) => { e.stopPropagation(); onDelete(r.id); } }, icon("x")));
  }

  function renderComposerRecipes() {
    if (typeof recipeBarSlot === "undefined" || !recipeBarSlot) return;
    const on = currentLook() === "control";
    recipeBarSlot.hidden = !on;
    if (!on) return;
    let st = recipeBarSlot._cd;
    if (!st) {
      const pills = el("span", { style: { display: "contents" } });
      const nameIn = el("input", { type: "text", placeholder: "Recipe name", ariaLabel: "New recipe name", maxLength: 32, hidden: true });
      const closeSave = () => { nameIn.hidden = true; setText(saveBtn, "+ Save recipe"); };
      const saveBtn = button("+ Save recipe", () => {
        if (nameIn.hidden) { nameIn.hidden = false; nameIn.value = ""; nameIn.focus(); setText(saveBtn, "Save"); return; }
        const name = nameIn.value.trim();
        if (name && typeof currentComposerRecipe === "function") {
          const made = sanitizeRecipe({ ...currentComposerRecipe(), name, id: `${name.toLowerCase().replace(/[^a-z0-9]+/g, "-")}-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 5)}` });
          if (made) saveLook({ recipes: [...resolveRecipes(state.look), made] });
        }
        closeSave();
      }, "Save the current Agent, Model, Effort, Goal, Swarm, Ultracode, Permission, Place and Account as a one-click Run Recipe", "b-ghost");
      nameIn.addEventListener("keydown", (e) => { if (e.key === "Enter") { e.preventDefault(); saveBtn.click(); } else if (e.key === "Escape") { e.preventDefault(); closeSave(); } });
      const resetBtn = button("Reset", () => saveLook({ recipes: undefined }), "Restore the five default Run Recipes", "b-ghost");
      recipeBarSlot.replaceChildren(el("summary", { text: "Recipes" }),
        dv("cmp-recipe-list", null, pills, sp("cmp-recipe-save", null, nameIn, saveBtn), resetBtn));
      st = recipeBarSlot._cd = { pills, nameIn, resetBtn, sig: "", lookRef: null, modelsRev: -1 };
    }
    if (st.lookRef === state.look && st.modelsRev === modelsRev) return;
    st.lookRef = state.look; st.modelsRev = modelsRev;
    const recipes = resolveRecipes(state.look), custom = Array.isArray(state.look?.recipes), sig = JSON.stringify([recipes, custom, modelsRev]);
    if (st.sig === sig) return;
    st.sig = sig; st.resetBtn.hidden = !custom;
    st.pills.replaceChildren(...recipes.map((r) => recipePillEl(r, { editable: true, onDelete: (id) => saveLook({ recipes: resolveRecipes(state.look).filter((x) => x.id !== id) }) })));
  }

  function renderFleetStrip(slots) {
    const reading = usageOn(), now = Date.now(), minBucket = reading ? Math.floor(now / 60_000) : 0;
    const agRunRev = typeof BoardAgents === "object" ? BoardAgents.runningRev || 0 : 0;
    const deps = [reading, state.tasks, state.live, agRunRev, state.occupied, state.limit, state.usage, state.limits, state.look, modelsRev, boardUi.accounts, boardUi.accountsProvider, minBucket];
    if (sameRefs(deps, slots.fleetDeps)) return;
    slots.fleetDeps = deps;
    const liveByProv = Object.create(null);
    for (const t of state.tasks || []) {
      if (isEffectivelyRunning(t)) { const pk = providerKey(t); (liveByProv[pk] || (liveByProv[pk] = [])).push(t); }
    }
    const rows = AGENT_PROVIDERS.map(([key, name]) => {
      const entry = reading ? stripEntry(key, now) : null, live = liveByProv[key] || [];
      const capped = !!entry?.count && entry.capped, topPct = entry?.bars?.length ? Math.max(...entry.bars.map((b) => b.pct)) : null;
      return { key, name, entry, live, capped, topPct, open: boardUi.accounts && boardUi.accountsProvider === key };
    });
    const sig = JSON.stringify([state.occupied, state.limit, modelsRev, rows.map((r) => [r.capped, r.topPct, r.open, r.entry?.tip || "", r.live.map((t) => [t.id, t.n, t.title, columnOf(t), modelName(t)])])]);
    if (slots.fleetSig === sig) return;
    slots.fleetSig = sig;
    slots.fleet.replaceChildren(
      ...rows.map(({ key, name, entry, live, capped, topPct, open }) => dv(`cd-dock${open ? " selected" : ""}${capped ? " capped" : ""}`, { data: { provider: key } },
        bt("cd-dock-head", { title: entry ? `${entry.tip} Click for ${name} accounts.` : `Click for ${name} accounts.`, onclick: () => toggleAccounts(undefined, key) },
          sp("cd-dot"), sp("cd-dock-name", name), sp("cd-dock-room", capped ? "Capped" : topPct !== null ? `${Math.max(0, 100 - topPct)}% left` : `${live.length} live`)),
        sp(`cd-meter ${capped ? "lv-hot" : topPct !== null ? usageLevel(topPct) : ""}`, null, el("i", { style: { width: `${capped ? 100 : topPct ?? 0}%` } })),
        dv("cd-dock-live", null, live.length ? live.map((t) => bt(`cd-live-dot ${stCls(columnOf(t), "running")}`, {
          title: `#${t.n} ${t.title} (${modelName(t) || name}) — click to open`, onclick: (e) => { e.stopPropagation(); openCard(t.id); },
        }, el("i"), `#${t.n}`)) : sp("cd-dock-idle", "Idle")),
        sp("cd-drop-hint", `Drop to assign to ${name}`))),
      dv("cd-fleet-ctl", null,
        bt("task-btn", { data: { focusKey: "new" }, title: "Open the New task form to create and start (or queue) a task (shortcut: N).", onclick: () => openComposer() }, icon("plus"), "Task"),
        asPart("strip.slots", bt("b b-sec", { title: `${state.occupied} of ${state.limit} tasks are running right now. Click to change how many tasks may run at once.`, onclick: () => send("limit") }, `${state.occupied}/${state.limit} slots`)),
        asPart("strip.accounts", bt("b b-sec", { data: { accountsToggle: "1" }, title: "Show all logged-in provider accounts, remaining usage limits, and tasks running on each.", onclick: () => toggleAccounts(!boardUi.accounts, "") }, "Accounts"))));
  }

  function renderDecisions(slots, model) {
    const urgent = decisionCards(inOrder(model)), shown = urgent.slice(0, partValue("control.decisionsMost") || 3), sig = urgent.length ? `${urgent.length}|${shown.map((t) => summarySig(t)).join(";")}` : "";
    const decidedIds = partOn("control.decisions") ? new Set(shown.map((t) => t.id)) : new Set();
    slots.decisions.hidden = !urgent.length;
    if (slots.decSig === sig) return decidedIds;
    slots.decSig = sig;
    if (!urgent.length) { slots.decisions.replaceChildren(); return decidedIds; }
    const extra = urgent.length - shown.length;
    slots.decisions.replaceChildren(
      dv("cd-decisions-head", null, icon("alert"), sp("", `${urgent.length} ${urgent.length === 1 ? "card needs" : "cards need"} your decision`), extra > 0 ? sp("muted", `(+${extra} more below)`) : null),
      ...shown.map((t) => {
        // The decision replaces the task's usual card. Keep its provider and Stop within reach here too.
        const key = providerKey(t), line = statusLine(t), { main, stop } = cardActions(t, false);
        const q = t.said || (isRunning(t) && t.attention === "asked" ? (t.line || "Waiting for your answer") : t.flag === "limited" && t.line ? t.line : line.text) || "Needs your attention";
        return dv("cd-dec-row", { data: { id: t.id, provider: key } },
          dv("cd-dec-main", null,
            dv("cd-dec-top", null, statusIcon(columnOf(t)), sp("cd-id", `#${t.n}`), bt("tt", { text: t.title, title: `#${t.n}: ${t.title}`, data: { open: "1", id: t.id, focusKey: `dec:${t.id}` } }),
              sp("cd-agent", null, sp("cd-dot"), providerLabel(t)), effortMeterEl(t.effort, key), permBadgeEl(t.permission, t.provider), ageSpan(t.statusAt || t.updatedAt, "short")),
            el("p", { cls: "cd-dec-q", text: q, title: q })),
          dv("cd-dec-acts", null, main, button("Details", (e) => { e.stopPropagation(); openCard(t.id); }, "Open this card to read its prompt, reply, git changes, and actions.", "b-ghost"), moreButton(t), stop));
      }));
    return decidedIds;
  }

  const peekOf = (t, main, stop = null) => ({ t, id: t.id, status: columnOf(t), title: t.title, main, stop });
  const actsRow = (t, main, stop) => dv("cd-acts", null, eaCardButtons(peekOf(t, main, stop)), sp("cd-acts-end", null, moreButton(t), stopInRow(t) ? null : stop));
  const accountMark = (t) => (t.account ? asPart("card.account", sp("", t.account)) : null);
  function cardOrPodEl(t, kids = []) {
    const isPod = kids.length > 0, st = columnOf(t), key = providerKey(t), perm = permPosture(t.permission);
    const line = statusLine(t), { main, stop } = cardActions(t, false), drawn = podKids(t.id, kids);
    const all = isPod ? [t, ...kids] : null, doneN = all ? all.filter((x) => columnOf(x) === "done").length : 0;
    const podBar = isPod ? dv("cd-pod-bar", null,
      dv("cd-pod-track", { title: `${doneN} of ${all.length} done · ${all.filter((x) => isEffectivelyRunning(x)).length} running` },
        all.map((x) => el("span", { cls: `cd-pod-seg ${stCls(columnOf(x))}`, data: { provider: providerKey(x) }, style: { flex: "1 1 0" } })))) : null;
    const kidsBox = drawn.length ? dv("cd-pod-kids", null, drawn.map((k) => {
      const kst = columnOf(k), kkey = providerKey(k), kperm = permPosture(k.permission), kacts = cardActions(k, false);
      return [dv(`cd-kid ${stCls(kst)}${boardUi.sel === k.id ? " on" : ""}`, { data: { id: k.id, provider: kkey, perm: kperm } },
        bt("tt cd-kid-btn", { title: `Subtask #${k.n}: ${k.title}`, data: { open: "1", id: k.id, focusKey: `tt:${k.id}` } },
          statusIcon(kst), sp("cd-dot"), effortMeterEl(k.effort, kkey), sp("cd-id", `#${k.n}`), sp("cd-kid-title", k.title), sp("cd-kid-meta", modelName(k) || providerLabel(k))),
        noticeChips(k), kperm === "bypass" ? el("span", { cls: "cd-perm bypass", title: "Bypass permissions: skips all approval prompts." }, icon("shield")) : null,
        eaPeekButton(peekOf(k, kacts.main), true), leadButton(kacts.main), moreButton(k)), BoardAgents.strip(k, "card")];
    })) : null;
    return BoardTheme.rows("card", el("article", { cls: `${isPod ? "cd-pod" : "cd-card"} ${stCls(st, isPod ? "running" : "queued")}${boardUi.sel === t.id ? " on" : ""}`, data: { id: t.id, status: st, provider: key, perm, ...(!isPod ? { queued: t.state === "queued" ? "1" : "" } : {}) } },
      dv("cd-meta", null, sp("cd-agent", null, sp("cd-dot"), providerLabel(t), modelName(t) ? ` · ${modelName(t)}` : ""),
        effortMeterEl(t.effort, key), ultracodeEl(t), modeMarks(t, (text, title) => el("span", { text, title })), permBadgeEl(t.permission, t.provider),
        accountMark(t), !isPod && t.isolated ? asPart("card.worktree", el("span", { text: "Worktree", title: "Works in its own isolated Git branch and worktree folder, separate from your main workspace." })) : null, noticeChips(t)),
      dv("cd-head", null, statusIcon(st), sp("cd-id", `#${t.n}`), bt("tt", { text: t.title, title: t.title, data: { open: "1", id: t.id, focusKey: `tt:${t.id}` } }), ageSpan(t.updatedAt, "short")),
      line.text && !saidRepeats(t, line) ? el("p", { cls: `cd-line ${line.kind || ""}`, text: line.text, title: line.title || line.text }) : null,
      saidEl(t), podBar, BoardAgents.strip(t, partOn("control.pods") ? "card" : "lane"), actsRow(t, main, stop), kidsBox));
  }

  const COL_DEFS = [
    ["active", "Running & Needs You", "running", "No active agents. Pick a Run Recipe above or start a queued card."],
    ["review", "Review", "review", "Nothing waiting for review."],
    ["queued", "Queued", "queued", "Queue empty. Drag any queued card onto a provider dock above to route it."],
  ];
  const podColumn = (pod) => { const c = [pod.root, ...pod.kids].map(columnOf); return c.includes("needs-input") || c.includes("running") ? "active" : c.includes("review") ? "review" : c.includes("queued") ? "queued" : "done"; };
  const podRwSig = (t) => { const w = runningWhyOf(t); return w ? `${w.kind}:${w.count || 0}` : ""; };
  const podSig = (p) => `${summarySig(p.root)}|${podRwSig(p.root)}|${p.kids.length ? (podPick(p.root.id) ?? "a") : "s"}|${isEffectivelyRunning(p.root) ? 1 : 0}|${BoardAgents.runningCount(p.root.id)}|${BoardAgents.has(p.root.id) ? 1 : 0}|${p.kids.map((k) => `${k.id}:${summarySig(k)}:${podRwSig(k)}:${isEffectivelyRunning(k) ? 1 : 0}:${BoardAgents.runningCount(k.id)}:${BoardAgents.has(k.id) ? 1 : 0}`).join(",")}`;

  function renderBody(slots, model, decidedIds = null) {
    let b = slots.bodyState;
    if (!b) {
      const cols = {}, grid = dv("cd-grid", null, COL_DEFS.map(([key, title, iconKey, emptyText]) => {
        const badge = countBadge(0), list = dv("cd-col-list"), emptyEl = el("p", { cls: "cd-empty", text: emptyText });
        cols[key] = { badge, list, emptyEl };
        return el("section", { cls: "cd-col", ariaLabel: title, data: { col: key } }, el("h2", { cls: "cd-col-h" }, statusIcon(iconKey), sp("", title), badge), list);
      }));
      const doneChev = icon("right"), doneBadge = countBadge(0);
      const doneBtn = bt("cd-done-head", { ariaExpanded: "false", title: "Expand to view completed tasks.", onclick: () => setUi({ doneOpen: !boardUi.doneOpen }) }, doneChev, statusIcon("done"), sp("", "Done"), doneBadge);
      b = slots.bodyState = { grid, cols, doneBtn, doneBadge, doneChev, doneOpen: false, doneList: dv("cd-done-list"), emptyEl: null, noneEl: null };
    }
    if (!model.tasks.length) { syncChildren(slots.body, [b.emptyEl || (b.emptyEl = emptyState())]); return; }
    if (model.none) { syncChildren(slots.body, [b.noneEl || (b.noneEl = el("p", { cls: "none", text: "No cards match." }))]); return; }
    const pods = partOn("control.pods") ? buildPods(inOrder(model)) : inOrder(model).map((root) => ({ root, kids: [] }));
    const buckets = { active: [], review: [], queued: [], done: [] };
    for (const p of pods) {
      // Blocked tasks already surfaced in Decisions stay once at top instead of repeating below.
      if (decidedIds?.size && decidedIds.has(p.root.id) && p.kids.every((k) => decidedIds.has(k.id))) continue;
      buckets[podColumn(p)].push(p);
    }
    setText(b.cols.queued.emptyEl, partOn("control.docks") && partOn("control.dockDrop") ? "Queue empty. Drag any queued card onto a provider dock above to route it." : "Queue empty.");
    for (const [key] of COL_DEFS) {
      const col = b.cols[key], items = buckets[key];
      setText(col.badge, String(items.length));
      if (!items.length) { if (col.emptyEl.parentNode !== col.list) col.list.append(col.emptyEl); } else if (col.emptyEl.parentNode === col.list) col.emptyEl.remove();
      reconcileKeyed(col.list, items, (p) => p.root.id, podSig, (p) => cardOrPodEl(p.root, p.kids), null, items.length ? null : col.emptyEl);
    }
    const parts = [b.grid];
    if (buckets.done.length) {
      const open = !!boardUi.doneOpen;
      setText(b.doneBadge, String(buckets.done.length)); b.doneBtn.title = open ? "Hide completed tasks." : "Expand to view completed tasks.";
      syncDoneToggle(b, open, "doneBtn", "doneOpen", "doneChev"); parts.push(b.doneBtn);
      if (open) { reconcileKeyed(b.doneList, buckets.done, (p) => p.root.id, podSig, (p) => cardOrPodEl(p.root, p.kids)); parts.push(b.doneList); }
    }
    syncChildren(slots.body, parts);
  }

  registerLook("control", {
    mount(root, mode) {
      const fleet = dv("cd-fleet", { role: "region", ariaLabel: "Providers and dispatch" }), recipes = dv("cd-recipes", { role: "region", ariaLabel: "Run recipes" });
      const decisions = el("section", { cls: "cd-decisions", ariaLabel: "Decisions waiting on you", hidden: true }), body = dv("cd-body");
      const { drawer, composer } = mountLookLayers(mode);
      root.append(dv("scroll cd-main", { data: { scroll: "main" } }, dv("cd-top", null, fleet, recipes), decisions, noticeBox, body), drawer.el, composer);
      return { fleet, recipes, decisions, body, drawer, composer };
    },
    update(model, mode, slots) {
      renderFleetStrip(slots);
      if (slots.recipesLook !== state.look || slots.recipesModelsRev !== modelsRev) {
        slots.recipesLook = state.look; slots.recipesModelsRev = modelsRev;
        const recs = resolveRecipes(state.look), rSig = JSON.stringify([recs, modelsRev]);
        if (slots.recipesSig !== rSig) { slots.recipesSig = rSig; slots.recipes.replaceChildren(sp("cd-recipes-label", "Run recipes"), ...recs.map((r) => recipePillEl(r))); }
      }
      const decidedIds = renderDecisions(slots, model); renderBody(slots, model, decidedIds); renderComposerRecipes();
      syncLookLayers(slots, model);
    },
    paintUsage(slots) { renderFleetStrip(slots); },
    unmount() { if (typeof recipeBarSlot !== "undefined" && recipeBarSlot) recipeBarSlot.hidden = true; },
    search: () => true, searchOnRequest: true, cardOverlay: () => true, toggleOpen: false,
  });
})(typeof globalThis !== "undefined" ? globalThis : this);
