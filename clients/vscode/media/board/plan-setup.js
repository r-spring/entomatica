// Entomatica board page, tabbed "Run a plan" setup UI (F116: Setup, Steps, Order, Presets).
// Adapted from r-spring/entomatical (development/entomatica at 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee,
// GNU GPL version 3 by its LICENSE file): media/plan-setup.js, media/plan-graph.js,
// media/plan-presets.js, src/plan-setup.ts.
// Changed: UMD module; pure Kahn cycle detection, wave preview & SVG DAG layout; per-agent/step
// settings resolution (settle) sending only overrides via buildPlanMessage; task preview list;
// lazy SVG DAG & presets rendering; focus-preserving keyboard tab nav; preset draft preservation;
// safe DOM-only rendering.
(function (root) {
  'use strict';
  const SVG_NS = 'http://www.w3.org/2000/svg';
  const TABS = [['variables', 'Setup'], ['steps', 'Steps'], ['dependencies', 'Order'], ['presets', 'Presets']];
  const RUNTIME_FIELDS = ['provider', 'account', 'model', 'effort', 'permission'];
  const FIELD_LABELS = { provider: 'Agent', account: 'Account', model: 'Model', effort: 'Effort', permission: 'Permissions' };
  const LISTS = { provider: 'providers', account: 'accounts', model: 'models', effort: 'efforts', permission: 'permissions' };
  const NOTHING = { provider: 'Choose an agent', account: 'This computer’s sign-in', model: 'Its own default', effort: 'Its own default', permission: 'Its own default' };
  const OWN = '\u0001own';
  const STEP_ID_RE = /^[a-z0-9][a-z0-9-]{0,29}$/, CONTROL_RE = /[\x00-\x08\x0b\x0c\x0e-\x1f\x7f]/, NEWLINE_RE = /[\r\n]/;
  const VAR_CAP = 2000, MAX_EACH = 20, DEFAULT_RUNNING_STEPS = 4;
  const DELEGATION_MAX = { open: 32, total: 1000, depth: 8, running: 32 };
  const DEFAULT_DELEGATION = Object.freeze({ open: 4, total: 100, depth: 4, running: 4 });
  const own = (o, k) => Object.prototype.hasOwnProperty.call(o, k);
  const isObj = (v) => Boolean(v) && typeof v === 'object' && !Array.isArray(v);
  const clone = (v) => (typeof structuredClone === 'function' ? structuredClone(v) : JSON.parse(JSON.stringify(v)));
  const str = (v) => (typeof v === 'string' ? v : '');
  const strArr = (v) => (Array.isArray(v) ? v.filter((x) => typeof x === 'string') : []);
  const validOneLine = (v, cap) => typeof v === 'string' && v.trim().length > 0 && v.length <= cap && !CONTROL_RE.test(v) && !NEWLINE_RE.test(v);
  const validVarText = (v) => typeof v === 'string' && v.length <= VAR_CAP && !CONTROL_RE.test(v);
  const truncate = (s, max) => { const t = String(s || ''); return t.length > max ? `${t.slice(0, max - 1)}\u2026` : t; };
  const plural = (n, word) => `${n} ${word}${n === 1 ? '' : 's'}`;
  // An account chosen to be '' is this computer's own sign-in, so it counts as a choice.
  const chose = (src, k) => isObj(src) && typeof src[k] === 'string' && (src[k].trim() !== '' || k === 'account');
  const pickRuntime = (src) => {
    const out = {};
    for (const k of RUNTIME_FIELDS) if (chose(src, k)) out[k] = src[k].trim();
    return out;
  };

  function settle(plan, draft, step, chosen = draft?.steps?.[step?.id]) {
    const general = draft?.defaults;
    const agent = (s) => (chose(s, 'provider') ? s.provider : '');
    const provider = agent(chosen) || agent(step) || agent(general) || agent(plan);
    const places = [
      [provider, chosen],
      [agent(step) || agent(plan) || agent(general), step],
      [agent(general) || agent(plan), general],
      [agent(plan) || agent(general), plan],
    ];
    const out = { provider };
    for (const k of RUNTIME_FIELDS.slice(1)) {
      const found = places.find(([owner, s]) => chose(s, k) && (k === 'permission' || !owner || owner === provider));
      out[k] = found ? found[1][k].trim() : '';
    }
    return out;
  }

  function createDraft(plan) {
    const src = isObj(plan) ? plan : {}, v = src.v === 2 ? 2 : 1;
    const steps = (Array.isArray(src.steps) ? src.steps : []).map((s) => ({
      id: str(s?.id), title: str(s?.title), goal: str(s?.goal), source: str(s?.source),
      checks: strArr(s?.checks), resources: strArr(s?.resources), after: strArr(s?.after),
      each: str(s?.each), as: str(s?.as), may_open: Boolean(s?.may_open),
      delegation: s?.may_open ? Object.fromEntries(Object.keys(DEFAULT_DELEGATION).map((k) => [k, Number.isInteger(s?.delegation?.[k]) ? s.delegation[k] : DEFAULT_DELEGATION[k]])) : null,
    }));
    const vars = {}, inputs = {};
    if (v === 1 && isObj(src.vars)) for (const [k, val] of Object.entries(src.vars)) if (typeof val === 'string') vars[k] = val;
    if (v === 2 && isObj(src.inputs)) for (const [k, def] of Object.entries(src.inputs)) {
      if (isObj(def)) inputs[k] = def.type === 'list' ? (Array.isArray(def.default) ? def.default.map(String) : []) : str(def.default);
    }
    return {
      v, rel: str(src.rel), name: str(src.name), about: str(src.about), review: src.review === 'model' ? 'model' : 'checks',
      defaults: {}, vars, inputs,
      order: steps.map((s) => s.id),
      dependencies: Object.fromEntries(steps.map((s) => [s.id, [...s.after]])),
      steps: Object.fromEntries(steps.map((s) => [s.id, {}])),
      stepMeta: steps,
    };
  }

  function effectiveCapacities(steps, baseResources) {
    const caps = Object.create(null);
    if (isObj(baseResources)) for (const [k, n] of Object.entries(baseResources)) if (Number.isInteger(n) && n >= 1) caps[k] = n;
    for (const s of steps) for (const r of s.resources || []) if (!(r in caps)) caps[r] = 1;
    return caps;
  }

  function detectCyclesAndOrder(steps, dependencies, capacities, maxRunning) {
    const list = Array.isArray(steps) ? steps : [], n = list.length;
    const ids = list.map((s) => s.id), indexOf = new Map(ids.map((id, i) => [id, i])), after = [];
    for (let i = 0; i < n; i++) {
      const s = list[i], raw = isObj(dependencies) && Array.isArray(dependencies[s.id]) ? dependencies[s.id] : (s.after || []);
      const seen = new Set(), deps = [];
      for (const d of raw) {
        const idx = indexOf.get(d);
        if (idx === undefined) continue;
        if (idx === i) return { ok: false, cycle: [s.id, s.id], cycleSet: [s.id], order: [], waves: [], levels: {} };
        if (!seen.has(idx)) { seen.add(idx); deps.push(idx); }
      }
      after.push(deps);
    }
    const indeg = after.map((d) => d.length), dependents = Array.from({ length: n }, () => []);
    for (let i = 0; i < n; i++) for (const d of after[i]) dependents[d].push(i);
    const queue = [], orderIdx = [], levelIdx = new Array(n).fill(0);
    for (let i = 0; i < n; i++) if (indeg[i] === 0) queue.push(i);
    while (queue.length) {
      queue.sort((a, b) => a - b);
      const u = queue.shift();
      orderIdx.push(u);
      for (const v of dependents[u]) {
        if (levelIdx[u] + 1 > levelIdx[v]) levelIdx[v] = levelIdx[u] + 1;
        if (--indeg[v] === 0) queue.push(v);
      }
    }
    const levels = Object.fromEntries(ids.map((id, i) => [id, levelIdx[i]]));
    if (orderIdx.length < n) {
      const start = indeg.findIndex((d) => d > 0), trail = [start];
      let at = start, cycle = [];
      for (let guard = 0; guard <= n + 1; guard++) {
        const next = after[at].find((d) => indeg[d] > 0);
        at = next !== undefined ? next : start;
        const pos = trail.indexOf(at);
        if (pos >= 0) { cycle = [...trail.slice(pos).map((i) => ids[i]), ids[at]].reverse(); break; }
        trail.push(at);
      }
      // A step that only waits for a circle is left over too, but is not in it.
      const inCircle = (i) => {
        const seen = new Set(), ahead = [...after[i]];
        while (ahead.length) {
          const at = ahead.pop();
          if (at === i) return true;
          if (indeg[at] > 0 && !seen.has(at)) { seen.add(at); ahead.push(...after[at]); }
        }
        return false;
      };
      return { ok: false, cycle, cycleSet: ids.filter((_, i) => indeg[i] > 0 && inCircle(i)), order: orderIdx.map((i) => ids[i]), waves: [], levels };
    }
    const caps = effectiveCapacities(list, capacities), slots = Math.max(1, Number.isInteger(maxRunning) ? maxRunning : DEFAULT_RUNNING_STEPS);
    const finished = new Array(n).fill(false), waves = [];
    for (let left = n; left > 0;) {
      const used = Object.create(null), wave = [];
      let free = slots;
      for (const idx of orderIdx) {
        if (finished[idx] || !free || !after[idx].every((d) => finished[d])) continue;
        const need = Object.create(null);
        for (const r of list[idx].resources || []) need[r] = (need[r] || 0) + 1;
        if (Object.entries(need).some(([r, c]) => (used[r] || 0) + c > (caps[r] || 1))) continue;
        for (const [r, c] of Object.entries(need)) used[r] = (used[r] || 0) + c;
        free--; wave.push(idx);
      }
      if (!wave.length) {
        const stuck = orderIdx.filter((idx) => !finished[idx]).map((idx) => ids[idx]);
        return { ok: false, cycle: [], cycleSet: [], order: orderIdx.map((i) => ids[i]), waves, levels, error: `Resource demand exceeds capacity for step${stuck.length === 1 ? '' : 's'}: ${stuck.join(', ')}.` };
      }
      for (const idx of wave) finished[idx] = true;
      left -= wave.length;
      waves.push(wave.map((i) => ids[i]));
    }
    return { ok: true, cycle: [], cycleSet: [], order: orderIdx.map((i) => ids[i]), waves, levels };
  }

  function layoutDagSvg(steps, dependencies, options) {
    const o = isObj(options) ? options : {}, dim = (k, d) => (Number.isInteger(o[k]) ? o[k] : d);
    const nodeW = dim('nodeWidth', 158), nodeH = dim('nodeHeight', 54), colGap = dim('colGap', 56), rowGap = dim('rowGap', 18), padX = dim('padX', 18), padY = dim('padY', 18);
    const list = Array.isArray(steps) ? steps : [], analysis = detectCyclesAndOrder(list, dependencies, o.resources, o.maxRunning);
    const cycleSet = new Set(analysis.cycleSet || []), byId = new Map(list.map((s) => [s.id, s])), cols = new Map();
    let maxCol = -1;
    const put = (col, id) => { if (!cols.has(col)) cols.set(col, []); cols.get(col).push(id); };
    for (const id of analysis.order) { const c = analysis.levels[id] || 0; if (c > maxCol) maxCol = c; put(c, id); }
    if (!analysis.ok) for (const s of list) if (!analysis.order.includes(s.id)) put(maxCol + 1, s.id);
    const colKeys = [...cols.keys()].sort((a, b) => a - b);
    const maxRows = colKeys.reduce((m, c) => Math.max(m, cols.get(c).length), 1), totalCols = Math.max(1, colKeys.length);
    const width = padX * 2 + totalCols * nodeW + Math.max(0, totalCols - 1) * colGap;
    const height = padY * 2 + maxRows * nodeH + Math.max(0, maxRows - 1) * rowGap;
    const nodes = [], pos = new Map();
    colKeys.forEach((colKey, colIndex) => {
      const idsInCol = cols.get(colKey);
      const offsetY = Math.round((height - (idsInCol.length * nodeH + Math.max(0, idsInCol.length - 1) * rowGap)) / 2);
      idsInCol.forEach((id, rowIndex) => {
        const s = byId.get(id) || { id, title: id };
        const node = { id, title: s.title || id, col: colIndex, row: rowIndex, x: padX + colIndex * (nodeW + colGap), y: offsetY + rowIndex * (nodeH + rowGap),
          width: nodeW, height: nodeH, resources: Array.isArray(s.resources) ? [...s.resources] : [], mayOpen: Boolean(s.may_open), inCycle: cycleSet.has(id) };
        nodes.push(node); pos.set(id, node);
      });
    });
    const edges = [];
    for (const s of list) {
      const to = pos.get(s.id), deps = isObj(dependencies) && Array.isArray(dependencies[s.id]) ? dependencies[s.id] : (s.after || []);
      if (!to) continue;
      for (const depId of deps) {
        const from = pos.get(depId);
        if (!from) continue;
        const x1 = from.x + from.width, y1 = from.y + Math.round(from.height / 2), x2 = to.x, y2 = to.y + Math.round(to.height / 2);
        const bend = Math.max(24, Math.round(Math.abs(x2 - x1) * 0.45));
        const path = x1 <= x2 ? `M ${x1} ${y1} C ${x1 + bend} ${y1} ${x2 - bend} ${y2} ${x2} ${y2}` : `M ${x1} ${y1} C ${x1 + 32} ${y1 - 28} ${x2 - 32} ${y2 - 28} ${x2} ${y2}`;
        edges.push({ from: depId, to: s.id, x1, y1, x2, y2, path, inCycle: cycleSet.has(depId) && cycleSet.has(s.id) });
      }
    }
    return { width, height, viewBox: `0 0 ${width} ${height}`, nodes, edges, hasCycle: !analysis.ok, cycle: analysis.cycle, order: analysis.order, waves: analysis.waves };
  }

  function orderedSteps(plan, draft) {
    const raw = Array.isArray(plan?.steps) ? plan.steps : (Array.isArray(draft?.stepMeta) ? draft.stepMeta : []);
    const byId = new Map(raw.map((s) => [s.id, s]));
    return Array.isArray(draft?.order) && draft.order.length === raw.length && draft.order.every((id) => byId.has(id)) ? draft.order.map((id) => byId.get(id)) : raw;
  }

  function validateRuntime(obj, prefix, unknownWord, errors) {
    for (const [k, val] of Object.entries(obj)) {
      if (!RUNTIME_FIELDS.includes(k)) errors.push(`${prefix}: unknown ${unknownWord} "${k}".`);
      else if (val !== null && val !== '' && !validOneLine(val, 200)) errors.push(`${prefix}.${k} must be one line up to 200 characters.`);
    }
  }

  function validateDraft(plan, draft) {
    const errors = [];
    if (!isObj(plan)) return { ok: false, errors: ['The selected plan must be a JSON object.'], noAgent: [], topoOrder: [], waves: [] };
    if (!isObj(draft)) return { ok: false, errors: ['Plan setup draft must be an object.'], noAgent: [], topoOrder: [], waves: [] };
    const v = plan.v === 2 ? 2 : plan.v === 1 ? 1 : 0;
    if (!v) errors.push('Plan "v" must be 1 or 2.');
    if (draft.defaults !== undefined) { if (!isObj(draft.defaults)) errors.push('Defaults must be an object.'); else validateRuntime(draft.defaults, 'Defaults', 'field', errors); }
    if (v === 1) {
      const declared = isObj(plan.vars) ? plan.vars : {};
      if (isObj(draft.vars)) for (const [k, val] of Object.entries(draft.vars)) {
        if (!own(declared, k)) errors.push(`The plan has no variable "${k}".`);
        else if (!validVarText(val)) errors.push(`Variable "${k}" must be text up to ${VAR_CAP} characters without control characters.`);
      }
    } else if (v === 2) {
      const declared = isObj(plan.inputs) ? plan.inputs : {}, given = isObj(draft.inputs) ? draft.inputs : {};
      for (const k of Object.keys(given)) if (!own(declared, k)) errors.push(`The plan has no input "${k}".`);
      for (const [k, def] of Object.entries(declared)) {
        if (!isObj(def)) continue;
        const val = own(given, k) ? given[k] : (def.default !== undefined ? def.default : (def.type === 'list' ? [] : ''));
        if (def.type === 'text') {
          if (!validVarText(val)) errors.push(`Input "${k}" must be text up to ${VAR_CAP} characters without control characters.`);
          else if (def.required && !val.trim()) errors.push(`Required input "${k}" is empty.`);
        } else if (def.type === 'list') {
          if (!Array.isArray(val) || val.length > MAX_EACH || !val.every((x) => validVarText(x) && x.trim())) errors.push(`Input "${k}" must be a list of up to ${MAX_EACH} nonblank items.`);
          else if (def.required && !val.length) errors.push(`Required input "${k}" must contain at least one item.`);
        }
      }
    }
    const steps = Array.isArray(plan.steps) ? plan.steps : [], ids = steps.map((s) => (isObj(s) ? s.id : '')), idSet = new Set(ids);
    if (!steps.length || ids.some((id) => !STEP_ID_RE.test(id)) || idSet.size !== ids.length) errors.push('Plan must contain unique, valid step ids.');
    if (draft.order !== undefined && (!Array.isArray(draft.order) || draft.order.length !== ids.length || new Set(draft.order).size !== ids.length || !draft.order.every((id) => idSet.has(id)))) errors.push('Step order must list every step id exactly once.');
    if (draft.steps !== undefined) {
      if (!isObj(draft.steps)) errors.push('Step overrides must be an object keyed by step id.');
      else for (const [id, ov] of Object.entries(draft.steps)) {
        if (!idSet.has(id)) errors.push(`Step override names unknown step "${id}".`);
        else if (!isObj(ov)) errors.push(`Step "${id}" override must be an object.`);
        else validateRuntime(ov, `Step "${id}"`, 'override', errors);
      }
    }
    for (const s of steps) {
      if (!isObj(s) || s.delegation == null) continue;
      const where = `Step "${s.id}"`;
      if (!s.may_open) { errors.push(`${where}: delegation requires may_open: true.`); continue; }
      if (!isObj(s.delegation)) { errors.push(`${where} delegation must be { open, total, depth, running }.`); continue; }
      const vals = {};
      for (const [k, hi] of Object.entries(DELEGATION_MAX)) {
        const n = own(s.delegation, k) ? s.delegation[k] : DEFAULT_DELEGATION[k];
        if (!Number.isInteger(n) || n < 1 || n > hi) errors.push(`${where} delegation.${k} must be an integer from 1 to ${hi}.`);
        else vals[k] = n;
      }
      if (vals.open != null && vals.total != null && vals.running != null && (vals.running > vals.open || vals.open > vals.total)) errors.push(`${where} delegation needs running <= open <= total.`);
    }
    const deps = isObj(draft.dependencies) ? draft.dependencies : {};
    for (const [id, list] of Object.entries(deps)) {
      if (!idSet.has(id)) { errors.push(`Dependencies name unknown step "${id}".`); continue; }
      if (!Array.isArray(list) || new Set(list).size !== list.length) { errors.push(`Dependencies for step "${id}" must be a list of distinct step ids.`); continue; }
      for (const dep of list) {
        if (dep === id) errors.push(`Step "${id}" waits for itself.`);
        else if (!idSet.has(dep)) errors.push(`Step "${id}" waits for unknown step "${dep}".`);
      }
    }
    const analysis = detectCyclesAndOrder(orderedSteps(plan, draft), deps, plan.resources, plan.max_running);
    if (!analysis.ok) errors.push(analysis.error || `Steps wait for each other in a circle: ${analysis.cycle.join(' -> ')}.`);
    return {
      ok: !errors.length, errors,
      noAgent: steps.filter((s) => isObj(s) && !settle(plan, draft, s).provider).map((s) => s.id),
      topoOrder: analysis.order, waves: analysis.waves,
    };
  }

  function editDependency(draft, action) {
    const next = clone(draft), order = Array.isArray(next.order) ? next.order : [], idx = order.indexOf(action.id);
    if (idx < 0) throw new Error(`Unknown step "${action.id}".`);
    if (action.type === 'move') {
      const to = idx + action.direction;
      if ((action.direction === -1 || action.direction === 1) && to >= 0 && to < order.length) { order.splice(to, 0, order.splice(idx, 1)[0]); next.order = order; }
      return next;
    }
    const deps = Array.isArray(next.dependencies[action.id]) ? [...next.dependencies[action.id]] : [];
    const check = () => { if (typeof action.dependency !== 'string' || !order.includes(action.dependency) || action.dependency === action.id) throw new Error('Choose another step as dependency.'); };
    if (action.type === 'addDependency') { check(); if (!deps.includes(action.dependency)) deps.push(action.dependency); next.dependencies[action.id] = deps; return next; }
    if (action.type === 'removeDependency') { next.dependencies[action.id] = deps.filter((d) => d !== action.dependency); return next; }
    if (action.type === 'toggleDependency') { check(); next.dependencies[action.id] = deps.includes(action.dependency) ? deps.filter((d) => d !== action.dependency) : [...deps, action.dependency]; return next; }
    throw new Error(`Unknown dependency action "${action.type}".`);
  }

  function capturePreset(draft) {
    const steps = {};
    if (isObj(draft?.steps)) for (const [id, ov] of Object.entries(draft.steps)) { const c = pickRuntime(ov); if (Object.keys(c).length) steps[id] = c; }
    return { defaults: pickRuntime(draft?.defaults), steps };
  }
  function applyPreset(draft, presetSettings) {
    const next = clone(draft), clean = capturePreset(presetSettings);
    next.defaults = { ...clean.defaults };
    next.steps = Object.fromEntries((next.order || []).map((id) => [id, clean.steps[id] ? { ...clean.steps[id] } : {}]));
    return next;
  }
  function presetDiff(draft, presetSettings) {
    const after = applyPreset(draft, presetSettings), changes = [];
    const cmp = (a, b, pfx) => { for (const k of RUNTIME_FIELDS) if ((a?.[k] || '') !== (b?.[k] || '')) changes.push(`${pfx}${k}: ${a?.[k] || 'as the plan says'} -> ${b?.[k] || 'as the plan says'}`); };
    cmp(draft.defaults, after.defaults, 'defaults.');
    for (const id of draft.order || []) cmp(draft.steps?.[id], after.steps?.[id], `steps.${id}.`);
    return changes;
  }
  const noAgentText = (plan, ids) => (ids.length === (plan.steps || []).length ? 'Choose an agent.' : `Choose an agent for ${ids.join(', ')}.`);
  function buildPlanMessage(type, plan, draft, options) {
    const opts = isObj(options) ? options : {}, check = validateDraft(plan, draft);
    if (!check.ok) return { ok: false, errors: check.errors };
    if (type === 'planRun' && check.noAgent.length) return { ok: false, errors: [noAgentText(plan, check.noAgent)] };
    const picked = capturePreset(draft), same = (a, b) => a.length === b.length && a.every((x, i) => x === b[i]);
    const given = (Array.isArray(plan.steps) ? plan.steps : []).map((s) => [s.id, Array.isArray(s.after) ? s.after : []]);
    const order = Array.isArray(draft.order) && !same(draft.order, given.map(([id]) => id)) ? [...draft.order] : [];
    const after = {};
    for (const [id, was] of given) {
      const now = draft.dependencies?.[id];
      if (Array.isArray(now) && !same([...now].sort(), [...was].sort())) after[id] = [...now];
    }
    return {
      ok: true,
      message: {
        type, file: draft.rel || plan.rel || '', hash: opts.hash || null,
        ...(type === 'planRun' ? { digest: opts.digest || null } : {}),
        values: clone((plan.v === 2 ? draft.inputs : draft.vars) || {}),
        defaults: picked.defaults, steps: picked.steps, order, after,
      },
    };
  }

  // ---- Safe DOM/SVG helpers (EntomaticaCore when present, local fallback for Node UMD) ----
  const hEl = (doc, tag, props, ...kids) => {
    if (root.EntomaticaCore?.el) return root.EntomaticaCore.el(tag, { doc, ...props }, ...kids);
    const { data, attr, cls, text, on, ...rest } = props || {};
    if (cls != null) rest.className = cls;
    if (text != null) rest.textContent = text;
    const n = Object.assign(doc.createElement(tag), rest);
    if (data) for (const [k, v] of Object.entries(data)) if (v != null) n.dataset[k] = String(v);
    if (attr) for (const [k, v] of Object.entries(attr)) if (v != null && v !== false) n.setAttribute(k, String(v));
    if (on) for (const [ev, fn] of Object.entries(on)) if (fn) n.addEventListener(ev, fn);
    for (const k of kids.flat(Infinity)) if (k != null && k !== false) n.append(k);
    return n;
  };
  const hSvg = (doc, tag, attrs, ...kids) => {
    if (root.EntomaticaCore?.svgEl) return root.EntomaticaCore.svgEl(tag, { doc, ...attrs }, ...kids);
    const { text, ...rest } = attrs || {};
    const n = doc.createElementNS(SVG_NS, tag);
    for (const [k, v] of Object.entries(rest)) if (v != null && v !== false) n.setAttribute(k, String(v));
    if (text != null) n.textContent = String(text);
    for (const k of kids.flat(Infinity)) if (k != null && k !== false) n.append(k);
    return n;
  };

  function renderDagSvg(doc, layout) {
    const s = (tag, attrs, ...kids) => hSvg(doc, tag, attrs, ...kids);
    const marker = (id, cls) => s('marker', { id, viewBox: '0 0 10 10', refX: '9', refY: '5', markerWidth: '6', markerHeight: '6', orient: 'auto-start-reverse' }, s('path', { d: 'M 0 1 L 10 5 L 0 9 z', class: cls, fill: 'currentColor' }));
    return s('svg', { class: 'plan-setup-dag-svg', width: layout.width, height: layout.height, viewBox: layout.viewBox, role: 'img',
      'aria-label': layout.hasCycle ? `The steps, which wait for each other in a circle: ${layout.cycle.join(' -> ')}` : `What each of the ${layout.nodes.length} steps waits for` },
      s('defs', {}, marker('plan-dag-arrow', 'plan-dag-arrow'), marker('plan-dag-arrow-cycle', 'plan-dag-arrow is-cycle')),
      s('g', { class: 'plan-dag-edges' }, layout.edges.map((e) => s('path', { class: e.inCycle ? 'plan-dag-edge is-cycle' : 'plan-dag-edge', d: e.path, 'data-from': e.from, 'data-to': e.to, 'marker-end': e.inCycle ? 'url(#plan-dag-arrow-cycle)' : 'url(#plan-dag-arrow)' }))),
      s('g', { class: 'plan-dag-nodes' }, layout.nodes.map((n) => {
        const tags = [...(n.mayOpen ? ['may open tasks'] : []), ...(n.inCycle ? ['waits in a circle'] : [])];
        return s('g', { class: ['plan-dag-node', n.mayOpen && 'is-open', n.inCycle && 'is-cycle'].filter(Boolean).join(' '), transform: `translate(${n.x}, ${n.y})`, 'data-step': n.id },
          s('rect', { width: n.width, height: n.height, rx: 6, ry: 6 }),
          s('text', { x: 10, y: 18, class: 'plan-dag-node-id', text: truncate(n.id, 18) }),
          s('text', { x: 10, y: 34, class: 'plan-dag-node-title', text: truncate(n.title, 22) }),
          tags.length ? s('text', { x: 10, y: 48, class: 'plan-dag-node-tag', text: truncate(tags.join(' · '), 24) }) : null);
      })));
  }

  function createPlanSetup(options) {
    const opts = isObj(options) ? options : {}, doc = opts.doc || (typeof document !== 'undefined' ? document : null);
    if (!doc) throw new Error('createPlanSetup requires a document.');
    const sendMsg = typeof opts.send === 'function' ? opts.send : () => {}, onCancel = typeof opts.onCancel === 'function' ? opts.onCancel : () => {};
    const h = (tag, props, ...kids) => hEl(doc, tag, props, ...kids);
    const btn = (text, onClick, extra = {}) => h('button', { type: 'button', text, ...extra, on: { click: onClick } });
    const fld = (label, ctrl) => h('label', { cls: 'plan-setup-field' }, h('span', { text: label }), ctrl);

    const element = h('section', { cls: 'plan-setup', hidden: true, tabIndex: -1, attr: { 'aria-label': 'Run a plan setup' } });
    let currentPlan = null, draft = null, originalDraft = null, source = { file: '', hash: '' }, hostState = {};
    let previewData = null, previewError = '', runError = '', previewing = '', running = false;
    let presetList = [], history = [], activeTab = 'variables', presetNotice = '', presetNameDraft = '', presetPicked = '';
    let tabBtns = {}, panels = {}, previewBox = null, summaryBox = null, says = {}, dagSlot = null;
    let defaultRow = null, stepRows = [], offered = new Map(), rendered = {}, dagRendered = false;
    const openSteps = new Set();

    function choicesOf(field, agent, model) {
      const key = `${agent}\n${model}`;
      if (!offered.has(key)) offered.set(key, { ...hostState, ...(typeof hostState.choices === 'function' ? hostState.choices(agent, model) : null) });
      const list = offered.get(key)[LISTS[field]];
      return (Array.isArray(list) ? list : []).map((c) => (Array.isArray(c) ? c : [c, c])).filter(([v]) => v !== '');
    }
    const nameOf = (field, val, agent, model) => choicesOf(field, agent, model).find(([v]) => v === val)?.[1]
      || (field === 'model' && typeof hostState.modelName === 'function' && hostState.modelName(agent, val)) || val;
    const settingsLine = (s) => (!s.provider ? 'No agent yet' : RUNTIME_FIELDS.filter((k) => s[k]).map((k) => (k === 'account' ? s[k] : nameOf(k, s[k], s.provider, s.model))).join(' · '));

    function settingsRow(step) {
      const target = () => (step ? draft.steps[step.id] || (draft.steps[step.id] = {}) : draft.defaults);
      const without = (provider) => {
        const kept = provider ? { provider } : {};
        return step ? settle(currentPlan, draft, step, kept) : settle(currentPlan, { defaults: kept }, null, null);
      };
      const boxes = {}, drawn = {}, grid = h('div', { cls: 'plan-setup-grid plan-setup-agent' });
      for (const field of RUNTIME_FIELDS) {
        const sel = h('select', { attr: { 'aria-label': step ? `${FIELD_LABELS[field]} (${step.id})` : FIELD_LABELS[field] }, on: { change: () => updateField(() => {
          const picked = target();
          if (sel.value === '') delete picked[field];
          else picked[field] = sel.value === OWN ? '' : sel.value;
          if (field === 'provider') for (const k of ['account', 'model', 'effort']) delete picked[k];
        }) } });
        boxes[field] = sel;
        grid.append(fld(FIELD_LABELS[field], sel));
      }
      const summary = step ? h('summary') : null;
      function sync() {
        const picked = target(), from = { ...without(picked.provider), provider: without('').provider };
        const now = step ? settle(currentPlan, draft, step) : { ...from, ...picked, provider: picked.provider || from.provider };
        if (now.provider && typeof opts.wantModels === 'function') opts.wantModels(now.provider);
        for (const field of RUNTIME_FIELDS) {
          const said = from[field] ? `${step ? 'As set' : 'As the plan says'}: ${nameOf(field, from[field], now.provider, from.model)}` : NOTHING[field];
          const items = [['', said]];
          if (field === 'account' && from.account) items.push([OWN, NOTHING.account]);
          if (field === 'provider' || now.provider) items.push(...choicesOf(field, now.provider, now.model));
          const value = !chose(picked, field) ? '' : picked[field] || (from.account ? OWN : '');
          if (value && !items.some(([v]) => v === value)) items.push([value, nameOf(field, value, now.provider, now.model)]);
          const key = JSON.stringify([items, value]);
          if (drawn[field] !== key) {
            drawn[field] = key;
            boxes[field].replaceChildren(...items.map(([v, t]) => h('option', { value: v, text: t })));
            boxes[field].value = value;
            boxes[field].title = items.find(([v]) => v === value)[1];
          }
          boxes[field].disabled = field !== 'provider' && !now.provider;
        }
        if (summary) summary.textContent = settingsLine(now);
      }
      sync();
      return { grid, summary, sync };
    }
    function syncSettings() {
      offered = new Map();
      if (!currentPlan || !draft) return;
      defaultRow?.sync();
      for (const r of stepRows) r.sync();
    }
    const forgetPreview = () => { if (previewing) previewing = 'stale'; previewError = ''; runError = ''; previewData = null; };
    const updateField = (fn, syncRuntime = true) => { fn(); forgetPreview(); if (syncRuntime) syncSettings(); renderPreview(); renderSummary(); };

    function fillVariablesTab() {
      offered = new Map();
      defaultRow = settingsRow(null);
      const v2 = draft.v === 2, entries = Object.entries((v2 ? currentPlan.inputs : currentPlan.vars) || {}), kept = v2 ? draft.inputs : draft.vars;
      const kids = [h('section', { cls: 'plan-setup-section' }, h('h3', { text: 'For every step' }), defaultRow.grid,
        h('p', { cls: 'plan-setup-note', text: 'What the plan gives a step of its own stays, unless you change that step in Steps.' }))];
      if (entries.length) {
        kids.push(h('section', { cls: 'plan-setup-section' }, h('h3', { text: 'Its values' }), entries.map(([k, def]) => {
          const list = v2 && def?.type === 'list';
          const box = h(list ? 'textarea' : 'input', {
            ...(list ? { placeholder: 'One item per line' } : { type: 'text' }),
            value: list ? (Array.isArray(kept[k]) ? kept[k].join('\n') : '') : str(kept[k]),
            attr: { 'aria-label': k, 'data-value': k },
            on: { input: () => updateField(() => { (v2 ? draft.inputs : draft.vars)[k] = list ? box.value.split(/\r?\n/).map((s) => s.trim()).filter(Boolean) : box.value; }, false) },
          });
          return fld(k + (v2 && def?.required ? ' (needed)' : ''), box);
        })));
      }
      panels.variables.replaceChildren(...kids);
      rendered.variables = true;
    }
    function fillStepsTab() {
      offered = new Map(); stepRows = [];
      panels.steps.replaceChildren(h('section', { cls: 'plan-setup-section' }, h('ol', { cls: 'plan-setup-step-list' }, orderedSteps(currentPlan, draft).map((s) => {
        const d = { ...DEFAULT_DELEGATION, ...s.delegation }, row = settingsRow(s);
        stepRows.push(row);
        const settings = h('details', { open: openSteps.has(s.id), on: { toggle: () => { openSteps[settings.open ? 'add' : 'delete'](s.id); } } }, row.summary, row.grid);
        return h('li', { cls: 'plan-setup-step-card', data: { step: s.id } },
          h('div', { cls: 'plan-setup-step-head' }, h('strong', { text: `${s.id}: ${s.title}` }),
            h('div', { cls: 'plan-setup-step-badges' },
              s.each ? h('span', { cls: 'plan-setup-badge', text: `One task for each of ${s.each}` }) : null,
              (s.checks || []).map((c) => h('span', { cls: 'plan-setup-badge', text: `Check: ${c}` })),
              s.may_open ? h('span', { cls: 'plan-setup-badge is-open', text: 'May open tasks', title: `${d.open} open at once, ${d.total} in all, ${plural(d.depth, 'level')} deep, ${d.running} running at once` }) : null)),
          settings,
          s.goal ? h('details', {}, h('summary', { text: 'Goal' }), h('p', { cls: 'plan-setup-text', text: s.goal })) : null);
      }))));
      rendered.steps = true;
    }
    function renderDagIntoSlot() {
      if (!dagSlot || !currentPlan || !draft) return;
      const steps = orderedSteps(currentPlan, draft).map(({ resources, ...s }) => s);
      const layout = layoutDagSvg(steps, draft.dependencies, { maxRunning: Math.max(1, steps.length) });
      dagSlot.replaceChildren(h('div', { cls: 'plan-setup-dag-wrap' }, renderDagSvg(doc, layout)));
      dagRendered = true;
    }
    function fillDependenciesTab(includeDag) {
      const steps = orderedSteps(currentPlan, draft), allIds = steps.map((s) => s.id);
      dagSlot = h('div');
      panels.dependencies.replaceChildren(h('section', { cls: 'plan-setup-section' }, dagSlot,
        h('div', { cls: 'plan-setup-actions' },
          btn('Undo', () => { if (history.length) { Object.assign(draft, history.pop()); forgetPreview(); rebuildAfterDraft(['steps', 'dependencies']); } }, { disabled: !history.length }),
          btn('As the plan says', () => mutateDraft(() => { history = []; draft.order = [...originalDraft.order]; draft.dependencies = clone(originalDraft.dependencies); }, false, ['steps', 'dependencies']), { disabled: !history.length })),
        h('ol', { cls: 'plan-setup-step-list' }, steps.map((s, idx) => {
          const deps = draft.dependencies[s.id] || [], avail = allIds.filter((id) => id !== s.id && !deps.includes(id));
          const sel = h('select', { disabled: !avail.length, attr: { 'aria-label': `Another step ${s.id} waits for` } }, avail.length ? avail.map((id) => h('option', { value: id, text: id })) : [h('option', { value: '', text: 'No more steps' })]);
          const edit = (act) => () => mutateDraft(() => { draft = editDependency(draft, act); }, true, ['steps', 'dependencies']);
          return h('li', { cls: 'plan-setup-step-card', data: { step: s.id } },
            h('div', { cls: 'plan-setup-step-head' }, h('strong', { text: `${s.id}: ${s.title}` }),
              h('div', { cls: 'plan-setup-step-badges' },
                btn('Up', edit({ type: 'move', id: s.id, direction: -1 }), { disabled: idx === 0, attr: { 'aria-label': `Move ${s.id} up` } }),
                btn('Down', edit({ type: 'move', id: s.id, direction: 1 }), { disabled: idx === steps.length - 1, attr: { 'aria-label': `Move ${s.id} down` } }))),
            deps.length ? h('ul', { cls: 'plan-setup-dep-chips' }, deps.map((depId) => h('li', { cls: 'plan-setup-dep-chip' }, h('span', { text: `Waits for ${depId}` }),
              btn('×', edit({ type: 'removeDependency', id: s.id, dependency: depId }), { attr: { 'aria-label': `${s.id} no longer waits for ${depId}` } })))) : null,
            h('div', { cls: 'plan-setup-dep-controls' }, sel, btn('Wait for it', () => { if (sel.value) edit({ type: 'addDependency', id: s.id, dependency: sel.value })(); }, { disabled: !avail.length })));
        }))));
      rendered.dependencies = true; dagRendered = false;
      if (includeDag) renderDagIntoSlot();
    }
    function fillPresetsTab() {
      const sel = h('select', { disabled: !presetList.length, attr: { 'aria-label': 'Saved preset' }, on: { change: () => { presetPicked = sel.value; } } }, presetList.length ? presetList.map((p) => h('option', { value: p.id, text: p.name })) : [h('option', { value: '', text: 'No saved presets' })]);
      if (presetList.length) sel.value = presetPicked = presetList.some((p) => p.id === presetPicked) ? presetPicked : presetList[0].id;
      const nameInp = h('input', { type: 'text', maxLength: 100, value: presetNameDraft, placeholder: 'Name your preset', attr: { 'aria-label': 'Preset name' }, on: { input: () => { presetNameDraft = nameInp.value; } } });
      const notice = h('p', { cls: 'plan-setup-note', attr: { role: 'status' }, text: presetNotice });
      const picked = () => presetList.find((p) => p.id === sel.value);
      panels.presets.replaceChildren(h('section', { cls: 'plan-setup-section' },
        h('p', { cls: 'plan-setup-note', text: 'Keep these agents, accounts, models, efforts and permissions for another run. The values are not kept.' }),
        h('div', { cls: 'plan-presets-fields' }, fld('Saved preset', sel), fld('Preset name', nameInp)), notice,
        h('div', { cls: 'plan-presets-actions' },
          btn('Save preset', () => {
            const name = nameInp.value.trim();
            if (!name) { notice.textContent = presetNotice = 'Enter a preset name first.'; return; }
            presetNameDraft = presetPicked = name; notice.textContent = presetNotice = '';
            sendMsg({ type: 'planPresetSave', name, settings: capturePreset(draft) });
          }),
          btn('Apply preset', () => { const c = picked(); if (c) { presetPicked = c.id; presetNotice = `Applied preset "${c.name}".`; mutateDraft(() => { draft = applyPreset(draft, c.settings); }, false, ['variables', 'steps', 'presets']); } }, { disabled: !presetList.length }),
          btn('Delete preset', () => { const c = picked(); if (c) sendMsg({ type: 'planPresetDelete', id: c.id, name: c.name }); }, { disabled: !presetList.length }))));
      rendered.presets = true;
    }
    function rebuildAfterDraft(dirtyTabs) {
      for (const t of dirtyTabs) rendered[t] = false;
      dagRendered = false;
      if (activeTab === 'variables' && !rendered.variables) fillVariablesTab();
      else if (activeTab === 'steps' && !rendered.steps) fillStepsTab();
      else if (activeTab === 'dependencies' && !rendered.dependencies) fillDependenciesTab(true);
      else if (activeTab === 'presets' && !rendered.presets) fillPresetsTab();
      renderPreview(); renderSummary();
    }
    // Undo is beside the order of the steps, so that is all it puts back.
    function mutateDraft(fn, recordHistory, dirtyTabs = ['steps', 'dependencies', 'presets']) {
      if (recordHistory) history.push(clone({ order: draft.order, dependencies: draft.dependencies }));
      fn();
      element.closest?.('dialog')?.setAttribute('closedby', 'closerequest');
      forgetPreview();
      rebuildAfterDraft(dirtyTabs);
    }
    function syncActiveTab() {
      if (!currentPlan || !draft) return;
      for (const [id] of TABS) {
        const on = id === activeTab;
        if (tabBtns[id]) { tabBtns[id].setAttribute('aria-selected', String(on)); tabBtns[id].tabIndex = on ? 0 : -1; }
        if (panels[id]) panels[id].hidden = !on;
      }
      if (activeTab === 'variables' && !rendered.variables) fillVariablesTab();
      else if (activeTab === 'steps' && !rendered.steps) fillStepsTab();
      else if (activeTab === 'dependencies') { if (!rendered.dependencies) fillDependenciesTab(true); else if (!dagRendered) renderDagIntoSlot(); }
      else if (activeTab === 'presets' && !rendered.presets) fillPresetsTab();
    }
    function selectTab(tabId, focusTab = false) {
      if (!TABS.some(([id]) => id === tabId)) return;
      activeTab = tabId; syncActiveTab();
      if (focusTab) tabBtns[tabId]?.focus?.();
    }
    function renderPreview() {
      if (!previewBox) return;
      const specs = Array.isArray(previewData?.specs) ? previewData.specs : [];
      const order = Array.isArray(previewData?.order) ? previewData.order : specs.map((s) => s.key);
      const byKey = new Map(specs.map((s) => [s.key, s])), tasks = order.map((k) => byKey.get(k)).filter(Boolean), kids = [];
      if (tasks.length) {
        kids.push(h('h3', { text: `${plural(tasks.length, 'task')} it adds` }), h('ol', { cls: 'plan-setup-tasks' }, tasks.map((s) => {
          const waits = (s.after || []).map((k) => byKey.get(k)?.title || k);
          return h('li', {}, h('details', {},
            h('summary', {}, h('strong', { text: s.title }), h('span', { cls: 'plan-setup-note', text: ` ${settingsLine(s)}${waits.length ? ` · after ${waits.join(', ')}` : ''}` })),
            h('p', { cls: 'plan-setup-text', text: s.prompt || '' })));
        })));
      }
      const files = Array.isArray(previewData?.inputs) ? previewData.inputs : [];
      if (files.length) {
        kids.push(h('ul', { cls: 'plan-setup-inputs-status' }, files.map((f) => {
          const damaged = f.problem || f.snapshot === 'tampered' || f.snapshot === 'copy-missing';
          const changed = f.snapshot === 'changed' || f.snapshot === 'live-missing';
          return h('li', { cls: damaged ? 'plan-setup-integrity-err' : changed ? 'plan-setup-integrity-warn' : 'plan-setup-integrity-ok',
            text: `${f.rel}: ${f.problem || (damaged ? 'the copy kept of it is damaged' : changed ? 'changed since it was approved; the copy kept then is used' : 'a copy is kept for its tasks')}` });
        })));
      }
      previewBox.hidden = !kids.length;
      previewBox.replaceChildren(...kids);
    }
    function makeSummary() {
      const previewBtn = btn('Preview plan', () => {
        const b = buildPlanMessage('planPreview', currentPlan, draft, { hash: source.hash });
        if (!b.ok) return;
        previewing = 'asked'; sendMsg(b.message); renderSummary();
      }, { title: 'List the tasks it would add. Nothing is added yet.' });
      const runBtn = btn('Run plan', () => {
        const b = buildPlanMessage('planRun', currentPlan, draft, { hash: source.hash, digest: previewData?.digest });
        if (!b.ok || running) return;
        running = true; runError = ''; sendMsg(b.message); renderSummary();
      }, { cls: 'primary', title: 'Add its tasks to Queued, after you confirm. Nothing is started.' });
      const cancelBtn = btn('Cancel', () => { close(); onCancel(); });
      says = { previewBtn, runBtn, status: h('p', { attr: { role: 'status' } }), wrong: h('div') };
      return h('section', { id: 'plan-setup-summary' }, says.status, says.wrong, h('div', { cls: 'plan-setup-actions' }, previewBtn, runBtn, cancelBtn));
    }
    function renderSummary() {
      if (!summaryBox || !currentPlan || !draft) return;
      const check = validateDraft(currentPlan, draft), unread = (previewData?.inputs || []).some((f) => f.problem), ready = check.ok && !check.noAgent.length;
      const { status, wrong, previewBtn, runBtn } = says;
      status.className = `plan-setup-status ${check.ok && !runError ? (ready ? 'is-ready' : '') : 'is-error'}`;
      status.textContent = running ? 'Adding its tasks…' : !check.ok ? `${plural(check.errors.length, 'thing')} to put right first` : runError ? 'Could not run plan.' : !ready ? noAgentText(currentPlan, check.noAgent) : unread ? 'A file it needs cannot be read, so it cannot run.' : 'Ready. Its tasks go to Queued. Nothing is started.';
      wrong.replaceChildren(
        ...(check.ok ? [] : [h('ul', { cls: 'plan-setup-error-list', attr: { role: 'alert' } }, check.errors.map((m) => h('li', { text: m })))]),
        ...(runError ? [h('p', { cls: 'plan-setup-error', attr: { role: 'alert' }, text: runError })] : []),
        ...(previewError ? [h('p', { cls: 'plan-setup-error', attr: { role: 'alert' }, text: previewError })] : []),
      );
      previewBtn.textContent = previewing ? 'Reading…' : 'Preview plan';
      previewBtn.disabled = !check.ok || running || !!previewing;
      runBtn.disabled = !ready || unread || running;
    }
    function open(plan, state, from) {
      currentPlan = clone(plan); draft = createDraft(currentPlan); originalDraft = clone(draft);
      source = { file: from?.file || draft.rel, hash: from?.hash || '' };
      hostState = isObj(state) ? state : {}; previewData = null; previewError = ''; runError = ''; previewing = ''; running = false;
      history = []; openSteps.clear(); presetNotice = ''; presetNameDraft = ''; presetPicked = ''; activeTab = 'variables';
      element.hidden = false; tabBtns = {}; panels = {}; defaultRow = null; stepRows = []; rendered = {}; dagRendered = false; dagSlot = null;
      const header = h('header', { cls: 'plan-setup-header' },
        h('h2', { text: draft.name || draft.rel || 'Untitled plan' }),
        draft.about ? h('p', { cls: 'plan-setup-description', text: draft.about }) : null,
        h('div', { cls: 'plan-setup-meta' }, h('span', { cls: 'plan-setup-badge', text: plural(draft.order.length, 'step') }), draft.rel ? h('span', { cls: 'plan-setup-badge', text: draft.rel }) : null));
      const tabsEl = h('div', { cls: 'plan-setup-tabs', attr: { role: 'tablist', 'aria-label': 'Plan setup sections' } },
        TABS.map(([id, label], idx) => (tabBtns[id] = h('button', {
          type: 'button', id: `plan-tab-${id}`, text: label, tabIndex: id === activeTab ? 0 : -1,
          attr: { role: 'tab', 'aria-selected': String(id === activeTab), 'aria-controls': `plan-panel-${id}` },
          on: { click: () => selectTab(id, false), keydown: (ev) => {
            const next = ev.key === 'ArrowRight' ? (idx + 1) % TABS.length : ev.key === 'ArrowLeft' ? (idx + TABS.length - 1) % TABS.length : ev.key === 'Home' ? 0 : ev.key === 'End' ? TABS.length - 1 : -1;
            if (next >= 0) { ev.preventDefault?.(); selectTab(TABS[next][0], true); }
          } },
        }))));
      for (const [id] of TABS) panels[id] = h('div', { id: `plan-panel-${id}`, cls: 'plan-setup-panel', hidden: id !== activeTab, attr: { role: 'tabpanel', 'aria-labelledby': `plan-tab-${id}` } });
      previewBox = h('section', { cls: 'plan-setup-section plan-setup-preview', hidden: true });
      summaryBox = makeSummary();
      element.replaceChildren(header, tabsEl, ...TABS.map(([id]) => panels[id]), previewBox, summaryBox);
      fillVariablesTab();
      renderPreview(); renderSummary();
    }
    function setPreview(preview, error, file) {
      if (file && file !== source.file) return;
      const stale = previewing === 'stale';
      previewing = '';
      previewData = !stale && isObj(preview) ? clone(preview) : null;
      previewError = !stale && typeof error === 'string' && error.trim() ? error.trim() : '';
      if (currentPlan && draft) { renderPreview(); renderSummary(); if (!previewBox.hidden) previewBox.scrollIntoView?.({ block: 'center' }); }
    }
    function setResult(result) {
      if (!currentPlan || (result?.file && result.file !== source.file)) return false;
      if (result?.ok) { close(); return true; }
      running = false;
      runError = result?.cancelled ? '' : typeof result?.error === 'string' && result.error.trim() ? result.error.trim() : 'Could not run plan.';
      renderSummary(); return false;
    }
    function setPresets(presets) {
      presetList = Array.isArray(presets) ? clone(presets.filter((p) => isObj(p) && p.id && p.name)) : [];
      if (currentPlan && draft) { rendered.presets = false; if (activeTab === 'presets') fillPresetsTab(); }
    }
    function close() {
      currentPlan = draft = originalDraft = previewData = previewBox = summaryBox = dagSlot = defaultRow = null;
      previewError = runError = previewing = presetNameDraft = ''; running = false; history = []; stepRows = []; rendered = {}; dagRendered = false;
      element.hidden = true; element.replaceChildren();
    }
    return { element, open, setPreview, setResult, setPresets, selectTab, sync: syncSettings, getDraft: () => (draft ? clone(draft) : null), close };
  }

  const api = { TABS, RUNTIME_FIELDS, DEFAULT_DELEGATION, createDraft, settle, validateDraft, detectCyclesAndOrder, layoutDagSvg, editDependency, capturePreset, applyPreset, presetDiff, buildPlanMessage, renderDagSvg, createPlanSetup };
  const resolvePlanInput = (m) => {
    if (!isObj(m) || !isObj(m.plan)) return null;
    const file = str(m.file);
    return { plan: { ...m.plan, rel: file }, from: { file, hash: str(m.hash) }, presets: Array.isArray(m.presets) ? m.presets : null };
  };
  if (typeof module === 'object' && module.exports) { module.exports = api; return; }
  root.BoardPlanSetup = api;
  if (typeof document !== 'undefined' && typeof el === 'function' && typeof openDialog === 'function' && typeof send === 'function') {
    const pageChoices = () => ({
      providers: typeof AGENT_PROVIDERS === 'object' ? AGENT_PROVIDERS : [],
      modelName: (agent, model) => (typeof modelName === 'function' ? modelName({ provider: agent, model }) : model),
      choices: (agent, model) => {
        const listed = typeof listedModels === 'function' ? listedModels(agent)?.choices : null;
        const models = (listed?.length ? listed : (typeof FALLBACK_MODEL_CHOICES === 'object' && FALLBACK_MODEL_CHOICES[agent]) || []).filter((c) => c && typeof c.value === 'string' && !c.hidden);
        const efforts = models.find((c) => c.value === model)?.efforts || (typeof agentRow === 'function' && agentRow(agent)?.efforts) || Object.keys(typeof EFFORT_NAMES === 'object' ? EFFORT_NAMES : {});
        return {
          accounts: typeof usageOn === 'function' && usageOn() ? signInChoices(agent) : (state?.accounts || []).filter((a) => a.provider === agent).map((a) => a.name),
          models: models.map((c) => [c.value, c.label || c.value]),
          efforts: efforts.map((e) => [e, typeof effortName === 'function' ? effortName(agent, e) : e]),
          permissions: typeof permissionItems === 'function' ? permissionItems(agent) : [],
        };
      },
    });
    let dlg;
    const wanted = new Set();
    const ctrl = createPlanSetup({
      doc: document,
      send: (m) => { if (isObj(m) && m.type) { const { type, ...rest } = m; send(type, rest); } },
      wantModels: (provider) => { if (!wanted.has(provider)) { wanted.add(provider); send('modelsWanted', { provider }); } },
      onCancel: () => { if (dlg.open && typeof dlg.close === 'function') dlg.close(); },
    });
    const shut = () => { ctrl.close(); if (dlg.open && typeof dlg.close === 'function') dlg.close(); };
    if (typeof dialogBox === 'function') dlg = dialogBox('plan-setup-dialog', 'Run a plan', [ctrl.element], { onClose: () => { if (typeof liveModelMenus === 'object') liveModelMenus.delete(ctrl); ctrl.close(); } }).dlg;
    else {
      const closeBtn = typeof iconButton === 'function' ? iconButton('Close', 'x', shut) : hEl(document, 'button', { type: 'button', text: 'Close', on: { click: shut } });
      dlg = el('dialog', { className: 'vs ea-dialog plan-setup-dialog', ariaLabel: 'Run a plan' }, el('header', { className: 'row' }, el('h3', { textContent: 'Run a plan' }), el('span', { className: 'sp' }), closeBtn), ctrl.element);
      dlg.addEventListener('close', () => { if (typeof liveModelMenus === 'object') liveModelMenus.delete(ctrl); ctrl.close(); });
    }
    Object.assign(root.BoardPlanSetup, {
      controller: ctrl, dialog: dlg,
      open(message) {
        const r = resolvePlanInput(message);
        if (!r) return send('planPick', {});
        if (r.presets) ctrl.setPresets(r.presets);
        wanted.clear();
        ctrl.open(r.plan, pageChoices(), r.from);
        if (typeof liveModelMenus === 'object') liveModelMenus.add(ctrl);
        openDialog(dlg);
      },
      setPreview: (p, e, file) => ctrl.setPreview(p, e, file),
      setPresets: (p) => ctrl.setPresets(p),
      setResult: (r) => { if (ctrl.setResult(r)) shut(); },
    });
  }
})(typeof globalThis !== 'undefined' ? globalThis : this);
