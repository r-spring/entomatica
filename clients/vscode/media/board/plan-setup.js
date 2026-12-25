// Entomatica board page, tabbed "Run a plan" setup UI (F116).
// Adapted from r-spring/entomatical (development/entomatica at 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee,
// GNU GPL version 3 by its LICENSE file): media/plan-setup.js, media/plan-graph.js,
// media/plan-presets.js, src/plan-setup.ts.
// Changed: UMD module; pure Kahn cycle detection, wave preview & SVG DAG layout; lazy active-tab &
// DAG rendering; focus-preserving keyboard tab nav; unsaved preset name preservation; zero innerHTML.
(function (root) {
  'use strict';
  const SVG_NS = 'http://www.w3.org/2000/svg';
  const TABS = [['variables', 'Variables'], ['steps', 'Steps'], ['dependencies', 'Dependencies'], ['presets', 'Presets']];
  const RUNTIME_FIELDS = ['account', 'model', 'effort', 'permission'];
  const STEP_ID_RE = /^[a-z0-9][a-z0-9-]{0,29}$/, CONTROL_RE = /[\x00-\x08\x0b\x0c\x0e-\x1f\x7f]/, NEWLINE_RE = /[\r\n]/;
  const VAR_CAP = 2000, MAX_EACH = 20, MAX_RUNNING_STEPS = 32, DEFAULT_RUNNING_STEPS = 4;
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
  const pickRuntime = (src) => {
    const out = {};
    if (isObj(src)) for (const k of RUNTIME_FIELDS) if (typeof src[k] === 'string' && src[k].trim()) out[k] = src[k].trim();
    return out;
  };

  function createDraft(plan) {
    const src = isObj(plan) ? plan : {}, v = src.v === 2 ? 2 : 1;
    const steps = (Array.isArray(src.steps) ? src.steps : []).map((s) => ({
      id: str(s?.id), title: str(s?.title), goal: str(s?.goal), source: str(s?.source),
      checks: strArr(s?.checks), resources: strArr(s?.resources), after: strArr(s?.after),
      each: str(s?.each), as: str(s?.as), may_open: Boolean(s?.may_open),
      delegation: s?.may_open ? Object.fromEntries(Object.keys(DEFAULT_DELEGATION).map((k) => [k, Number.isInteger(s?.delegation?.[k]) ? s.delegation[k] : DEFAULT_DELEGATION[k]])) : null,
      ...pickRuntime(s),
    }));
    const vars = {}, inputs = {};
    if (v === 1 && isObj(src.vars)) for (const [k, val] of Object.entries(src.vars)) if (typeof val === 'string') vars[k] = val;
    if (v === 2 && isObj(src.inputs)) for (const [k, def] of Object.entries(src.inputs)) {
      if (isObj(def)) inputs[k] = def.type === 'list' ? (Array.isArray(def.default) ? def.default.map(String) : []) : str(def.default);
    }
    return {
      v, rel: str(src.rel), name: str(src.name), about: str(src.about), review: src.review === 'model' ? 'model' : 'checks',
      defaults: pickRuntime(src), vars, inputs,
      max_running: Number.isInteger(src.max_running) && src.max_running >= 1 ? src.max_running : DEFAULT_RUNNING_STEPS,
      resources: isObj(src.resources) ? { ...src.resources } : {},
      order: steps.map((s) => s.id),
      dependencies: Object.fromEntries(steps.map((s) => [s.id, [...s.after]])),
      steps: Object.fromEntries(steps.map((s) => [s.id, pickRuntime(s)])),
      stepMeta: steps, approvedDigest: null,
    };
  }

  function effectiveCapacities(steps, baseResources) {
    const caps = {};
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
      return { ok: false, cycle, cycleSet: ids.filter((_, i) => indeg[i] > 0), order: orderIdx.map((i) => ids[i]), waves: [], levels };
    }
    const caps = effectiveCapacities(list, capacities), slots = Math.max(1, Number.isInteger(maxRunning) ? maxRunning : DEFAULT_RUNNING_STEPS);
    const finished = new Array(n).fill(false), waves = [];
    for (let left = n; left > 0;) {
      const used = {}, wave = [];
      let free = slots;
      for (const idx of orderIdx) {
        if (finished[idx] || !free || !after[idx].every((d) => finished[d])) continue;
        const need = {};
        for (const r of list[idx].resources || []) need[r] = (need[r] || 0) + 1;
        if (Object.entries(need).some(([r, c]) => (used[r] || 0) + c > (caps[r] || 1))) continue;
        for (const [r, c] of Object.entries(need)) used[r] = (used[r] || 0) + c;
        free--; wave.push(idx);
      }
      if (!wave.length) break;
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
    if (!isObj(plan)) return { ok: false, errors: ['The selected plan must be a JSON object.'], topoOrder: [], waves: [] };
    if (!isObj(draft)) return { ok: false, errors: ['Plan setup draft must be an object.'], topoOrder: [], waves: [] };
    const v = plan.v === 2 ? 2 : plan.v === 1 ? 1 : 0;
    if (!v) errors.push('Plan "v" must be 1 or 2.');
    if (draft.defaults !== undefined) { if (!isObj(draft.defaults)) errors.push('Defaults must be an object.'); else validateRuntime(draft.defaults, 'Defaults', 'field', errors); }
    if (draft.max_running !== undefined && (!Number.isInteger(draft.max_running) || draft.max_running < 1 || draft.max_running > MAX_RUNNING_STEPS)) errors.push(`max_running must be an integer from 1 to ${MAX_RUNNING_STEPS}.`);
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
        const n = s.delegation[k];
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
    const analysis = detectCyclesAndOrder(orderedSteps(plan, draft), deps, draft.resources || plan.resources, draft.max_running || plan.max_running);
    if (!analysis.ok) errors.push(`Steps wait for each other in a circle: ${analysis.cycle.join(' -> ')}.`);
    return { ok: !errors.length, errors, topoOrder: analysis.order, waves: analysis.waves };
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
    const cmp = (a, b, pfx) => { for (const k of RUNTIME_FIELDS) if ((a?.[k] || '') !== (b?.[k] || '')) changes.push(`${pfx}${k}: ${a?.[k] || 'inherit'} -> ${b?.[k] || 'inherit'}`); };
    cmp(draft.defaults, after.defaults, 'defaults.');
    for (const id of draft.order || []) cmp(draft.steps?.[id], after.steps?.[id], `steps.${id}.`);
    return changes;
  }
  function buildPlanRunMessage(plan, draft, options) {
    const opts = isObj(options) ? options : {}, check = validateDraft(plan, draft);
    if (!check.ok) return { ok: false, errors: check.errors };
    const v = plan.v === 2 ? 2 : 1, ordered = orderedSteps(plan, draft);
    return {
      ok: true,
      message: {
        type: 'planRun', file: draft.rel || plan.rel || '', v, digest: opts.digest || draft.approvedDigest || null, approved: Boolean(opts.approved),
        defaults: pickRuntime(draft.defaults), values: clone(v === 2 ? draft.inputs || {} : draft.vars || {}), max_running: draft.max_running,
        order: [...(draft.order || ordered.map((s) => s.id))], dependencies: clone(draft.dependencies || {}),
        steps: ordered.map((s) => ({ id: s.id, after: [...(draft.dependencies?.[s.id] || [])], ...pickRuntime(draft.steps?.[s.id]),
          ...(s.may_open ? { may_open: true, delegation: s.delegation ? clone(s.delegation) : { ...DEFAULT_DELEGATION } } : {}) })),
        topoOrder: check.topoOrder, waves: check.waves,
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
      'aria-label': layout.hasCycle ? `Plan dependency graph with cycle: ${layout.cycle.join(' -> ')}` : `Plan dependency graph with ${layout.nodes.length} steps` },
      s('defs', {}, marker('plan-dag-arrow', 'plan-dag-arrow'), marker('plan-dag-arrow-cycle', 'plan-dag-arrow is-cycle')),
      s('g', { class: 'plan-dag-edges' }, layout.edges.map((e) => s('path', { class: e.inCycle ? 'plan-dag-edge is-cycle' : 'plan-dag-edge', d: e.path, 'data-from': e.from, 'data-to': e.to, 'marker-end': e.inCycle ? 'url(#plan-dag-arrow-cycle)' : 'url(#plan-dag-arrow)' }))),
      s('g', { class: 'plan-dag-nodes' }, layout.nodes.map((n) => {
        const tags = [...(n.resources.length ? [n.resources.join(', ')] : []), ...(n.mayOpen ? ['may_open'] : []), ...(n.inCycle ? ['CYCLE'] : [])];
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
    let currentPlan = null, draft = null, originalDraft = null, hostState = {}, previewData = null, previewError = '';
    let presetList = [], history = [], activeTab = 'variables', presetNotice = '', presetNameDraft = '';
    let tabBtns = {}, panels = {}, summaryBox = null, dagSlot = null, integritySlot = null, rendered = {}, dagRendered = false;

    const runtimeChoices = () => ({
      account: (hostState.accounts || []).map((a) => (typeof a === 'string' ? a : a?.name)).filter(Boolean),
      model: hostState.models || [], effort: hostState.efforts || ['low', 'medium', 'high', 'max'], permission: hostState.permissions || ['ask', 'edits', 'auto', 'bypass'],
    });
    function runtimeGrid(targetObj, suffix) {
      const choices = runtimeChoices();
      return [['account', 'Account'], ['model', 'Model'], ['effort', 'Effort'], ['permission', 'Permission']].map(([k, base]) => {
        const label = suffix ? `${base} (${suffix})` : base, val = targetObj[k] || '', list = choices[k];
        if (Array.isArray(list) && list.length) {
          const items = [['', 'As the plan says'], ...list.map((c) => (Array.isArray(c) ? c : [c, c]))];
          if (val && !items.some(([v]) => v === val)) items.push([val, val]);
          const sel = h('select', { attr: { 'aria-label': label }, on: { change: () => updateField(() => { targetObj[k] = sel.value; }) } }, items.map(([v, t]) => h('option', { value: v, text: t })));
          sel.value = val; return fld(label, sel);
        }
        const inp = h('input', { type: 'text', value: val, placeholder: 'As the plan says', attr: { 'aria-label': label }, on: { input: () => updateField(() => { targetObj[k] = inp.value; }) } });
        return fld(label, inp);
      });
    }
    const updateField = (fn) => { fn(); draft.approvedDigest = null; previewData = null; previewError = ''; renderIntegrity(); renderSummary(); };
    function mutateDraft(fn, recordHistory, dirtyTabs = ['steps', 'dependencies', 'presets']) {
      if (recordHistory) history.push(clone(draft));
      fn();
      element.closest?.('dialog')?.setAttribute('closedby', 'closerequest');
      draft.approvedDigest = null; previewData = null; previewError = '';
      for (const t of dirtyTabs) rendered[t] = false;
      dagRendered = false; syncActiveTab(); renderSummary();
    }
    function renderIntegrity() {
      if (!integritySlot) return;
      if (draft?.v !== 2 || !Array.isArray(previewData?.inputs) || !previewData.inputs.length) { integritySlot.replaceChildren(); return; }
      integritySlot.replaceChildren(h('div', { cls: 'plan-setup-inputs-status' }, h('strong', { text: 'Input snapshot integrity' }),
        h('ul', {}, previewData.inputs.map((item) => {
          if (item.problem) return h('li', { cls: 'plan-setup-integrity-err', text: `${item.rel}: ${item.problem}` });
          const st = item.snapshot || 'pending approval';
          const cls = st === 'tampered' || st === 'copy-missing' ? 'plan-setup-integrity-err' : st === 'changed' || st === 'live-missing' ? 'plan-setup-integrity-warn' : 'plan-setup-integrity-ok';
          return h('li', { cls, text: `${item.rel} (${String(item.hash || '').slice(0, 12)}) [${st}]` });
        }))));
    }
    function fillVariablesTab() {
      const maxInp = h('input', { type: 'number', min: '1', max: String(MAX_RUNNING_STEPS), value: String(draft.max_running), attr: { 'aria-label': 'Max parallel steps' },
        on: { change: () => { const n = Number.parseInt(maxInp.value, 10); updateField(() => { draft.max_running = Number.isNaN(n) ? 0 : n; }); } } });
      const v1 = draft.v === 1, entries = Object.entries((v1 ? currentPlan.vars : currentPlan.inputs) || {});
      integritySlot = v1 ? null : h('div');
      const varKids = [h('h3', { text: v1 ? 'Variables' : 'Typed inputs (v2)' }),
        !entries.length ? h('p', { cls: 'plan-setup-note', text: v1 ? 'This plan defines no variables.' : 'This v2 plan defines no typed inputs.' })
          : entries.map(([k, def]) => {
            if (v1) {
              const inp = h('input', { type: 'text', value: draft.vars[k] ?? '', attr: { 'aria-label': `Variable ${k}`, 'data-var': k }, on: { input: () => updateField(() => { draft.vars[k] = inp.value; }) } });
              return fld(k, inp);
            }
            const label = `${k} (${def.type}${def.required ? ', required' : ''})`;
            if (def.type === 'list') {
              const ta = h('textarea', { value: Array.isArray(draft.inputs[k]) ? draft.inputs[k].join('\n') : '', placeholder: 'One item per line', attr: { 'aria-label': `Input ${k}`, 'data-input': k }, on: { input: () => updateField(() => { draft.inputs[k] = ta.value.split(/\r?\n/).map((x) => x.trim()).filter(Boolean); }) } });
              return fld(label, ta);
            }
            const inp = h('input', { type: 'text', value: str(draft.inputs[k]), attr: { 'aria-label': `Input ${k}`, 'data-input': k }, on: { input: () => updateField(() => { draft.inputs[k] = inp.value; }) } });
            return fld(label, inp);
          }), integritySlot];
      panels.variables.replaceChildren(
        h('section', { cls: 'plan-setup-section' }, h('h3', { text: 'Run defaults' }), h('div', { cls: 'plan-setup-grid' }, ...runtimeGrid(draft.defaults, ''), fld('Max parallel steps', maxInp))),
        h('section', { cls: 'plan-setup-section' }, varKids));
      renderIntegrity(); rendered.variables = true;
    }
    function fillStepsTab() {
      panels.steps.replaceChildren(h('section', { cls: 'plan-setup-section' }, h('h3', { text: 'Steps' }),
        h('ol', { cls: 'plan-setup-step-list' }, orderedSteps(currentPlan, draft).map((s) => {
          const ov = draft.steps[s.id] || (draft.steps[s.id] = {}), d = s.delegation || DEFAULT_DELEGATION;
          return h('li', { cls: 'plan-setup-step-card', data: { step: s.id } },
            h('div', { cls: 'plan-setup-step-head' }, h('strong', { text: `${s.id}: ${s.title}` }),
              h('div', { cls: 'plan-setup-step-badges' },
                (s.checks || []).map((c) => h('span', { cls: 'plan-setup-badge', text: `check:${c}` })),
                (s.resources || []).map((r) => h('span', { cls: 'plan-setup-badge is-lock', text: `lock:${r}` })),
                s.may_open ? h('span', { cls: 'plan-setup-badge is-open', text: `may_open (open ${d.open}, total ${d.total}, depth ${d.depth}, running ${d.running})` }) : null)),
            h('div', { cls: 'plan-setup-grid' }, runtimeGrid(ov, s.id)),
            s.goal ? h('details', {}, h('summary', { text: 'Goal' }), h('p', { text: s.goal })) : null);
        }))));
      rendered.steps = true;
    }
    function renderDagIntoSlot() {
      if (!dagSlot || !currentPlan || !draft) return;
      const layout = layoutDagSvg(orderedSteps(currentPlan, draft), draft.dependencies, { resources: draft.resources, maxRunning: draft.max_running });
      dagSlot.replaceChildren(
        h('div', { cls: 'plan-setup-dag-wrap' }, renderDagSvg(doc, layout)),
        layout.hasCycle ? h('p', { cls: 'plan-setup-error', attr: { role: 'alert' }, text: `Cycle detected: ${layout.cycle.join(' -> ')}` })
          : layout.waves.length ? h('div', { cls: 'plan-setup-waves' }, layout.waves.map((w, i) => h('span', { cls: 'plan-setup-badge', text: `Wave ${i + 1}: ${w.join(', ')}` }))) : null);
      dagRendered = true;
    }
    function fillDependenciesTab(includeDag) {
      const steps = orderedSteps(currentPlan, draft), allIds = steps.map((s) => s.id);
      dagSlot = h('div');
      const revert = (fn) => { fn(); draft.approvedDigest = null; previewData = null; rendered.steps = rendered.dependencies = dagRendered = false; syncActiveTab(); renderSummary(); };
      panels.dependencies.replaceChildren(h('section', { cls: 'plan-setup-section' }, h('h3', { text: 'Dependencies DAG' }), dagSlot,
        h('div', { cls: 'plan-setup-actions' },
          btn('Undo edit', () => { if (history.length) revert(() => { draft = history.pop(); }); }, { disabled: !history.length }),
          btn('Reset dependencies', () => revert(() => { history = []; draft.order = [...originalDraft.order]; draft.dependencies = clone(originalDraft.dependencies); }), { disabled: !history.length })),
        h('ol', { cls: 'plan-setup-step-list' }, steps.map((s, idx) => {
          const deps = draft.dependencies[s.id] || [], avail = allIds.filter((id) => id !== s.id && !deps.includes(id));
          const sel = h('select', { disabled: !avail.length, attr: { 'aria-label': `Add dependency for ${s.id}` } }, avail.length ? avail.map((id) => h('option', { value: id, text: id })) : [h('option', { value: '', text: 'No more steps' })]);
          const edit = (act) => () => mutateDraft(() => { draft = editDependency(draft, act); }, true);
          return h('li', { cls: 'plan-setup-step-card', data: { step: s.id } },
            h('div', { cls: 'plan-setup-step-head' }, h('strong', { text: `${s.id}: ${s.title}` }),
              h('div', { cls: 'plan-setup-step-badges' },
                btn('Up', edit({ type: 'move', id: s.id, direction: -1 }), { disabled: idx === 0, attr: { 'aria-label': `Move ${s.id} up` } }),
                btn('Down', edit({ type: 'move', id: s.id, direction: 1 }), { disabled: idx === steps.length - 1, attr: { 'aria-label': `Move ${s.id} down` } }))),
            h('ul', { cls: 'plan-setup-dep-chips' }, deps.map((depId) => h('li', { cls: 'plan-setup-dep-chip' }, h('span', { text: depId }),
              btn('x', edit({ type: 'removeDependency', id: s.id, dependency: depId }), { attr: { 'aria-label': `Remove ${depId} from ${s.id}` } })))),
            h('div', { cls: 'plan-setup-dep-controls' }, sel, btn('Add dependency', () => { if (sel.value) edit({ type: 'addDependency', id: s.id, dependency: sel.value })(); }, { disabled: !avail.length })));
        }))));
      rendered.dependencies = true; dagRendered = false;
      if (includeDag) renderDagIntoSlot();
    }
    function fillPresetsTab() {
      const sel = h('select', { disabled: !presetList.length, attr: { 'aria-label': 'Saved preset' } }, presetList.length ? presetList.map((p) => h('option', { value: p.id, text: p.name })) : [h('option', { value: '', text: 'No saved presets' })]);
      const nameInp = h('input', { type: 'text', maxLength: 100, value: presetNameDraft, placeholder: 'Name your preset', attr: { 'aria-label': 'Preset name' }, on: { input: () => { presetNameDraft = nameInp.value; } } });
      const notice = h('p', { cls: 'plan-setup-note', attr: { role: 'status' }, text: presetNotice });
      const picked = () => presetList.find((p) => p.id === sel.value);
      panels.presets.replaceChildren(h('section', { cls: 'plan-setup-section' },
        h('h3', { text: 'Personal presets' }),
        h('p', { cls: 'plan-setup-note', text: 'Save execution choices for reuse. Task text, variables, inputs, and credentials are never saved.' }),
        h('div', { cls: 'plan-presets-fields' }, fld('Saved preset', sel), fld('Preset name', nameInp)), notice,
        h('div', { cls: 'plan-presets-actions' },
          btn('Save preset', () => {
            const name = nameInp.value.trim();
            if (!name) { notice.textContent = presetNotice = 'Enter a preset name first.'; return; }
            presetNameDraft = name; notice.textContent = presetNotice = '';
            sendMsg({ type: 'planPresetSave', name, settings: capturePreset(draft) });
          }),
          btn('Apply preset', () => { const c = picked(); if (c) { presetNotice = `Applied preset "${c.name}".`; mutateDraft(() => { draft = applyPreset(draft, c.settings); }, true, ['variables', 'steps', 'dependencies', 'presets']); } }, { disabled: !presetList.length }),
          btn('Delete preset', () => { const c = picked(); if (c) sendMsg({ type: 'planPresetDelete', id: c.id, name: c.name }); }, { disabled: !presetList.length }))));
      rendered.presets = true;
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
    function renderSummary() {
      if (!summaryBox || !currentPlan || !draft) return;
      const check = validateDraft(currentPlan, draft);
      summaryBox.replaceChildren(
        h('p', { cls: `plan-setup-status ${check.ok ? 'is-ready' : 'is-error'}`, text: check.ok ? `Ready (${check.topoOrder.length} step${check.topoOrder.length === 1 ? '' : 's'}, ${check.waves.length} wave${check.waves.length === 1 ? '' : 's'})` : `${check.errors.length} issue${check.errors.length === 1 ? '' : 's'} to fix before running` }),
        !check.ok ? h('ul', { cls: 'plan-setup-error-list', attr: { role: 'alert' } }, check.errors.map((m) => h('li', { text: m }))) : null,
        previewError ? h('p', { cls: 'plan-setup-error', attr: { role: 'alert' }, text: previewError }) : null,
        previewData?.digest ? h('p', { cls: 'plan-setup-digest', text: `Approval digest: ${previewData.digest}` }) : null,
        h('div', { cls: 'plan-setup-actions' },
          btn('Preview plan', () => { const b = buildPlanRunMessage(currentPlan, draft, { approved: false }); if (b.ok) sendMsg({ type: 'planPreview', file: b.message.file, values: b.message.values }); }, { disabled: !check.ok }),
          btn('Run plan', () => { const b = buildPlanRunMessage(currentPlan, draft, { digest: previewData?.digest || draft.approvedDigest, approved: true }); if (b.ok) sendMsg(b.message); }, { cls: 'primary', disabled: !check.ok || Boolean(previewData && previewData.approvable === false) }),
          btn('Cancel', () => { close(); onCancel(); })));
    }
    function open(plan, state) {
      currentPlan = clone(plan); draft = createDraft(currentPlan); originalDraft = clone(draft);
      hostState = isObj(state) ? state : {}; previewData = null; previewError = ''; history = []; presetNotice = ''; presetNameDraft = ''; activeTab = 'variables';
      element.hidden = false; tabBtns = {}; panels = {}; rendered = {}; dagRendered = false; dagSlot = integritySlot = null;
      const header = h('header', { cls: 'plan-setup-header' },
        h('div', { cls: 'plan-setup-eyebrow', text: `Run a plan · v${draft.v}` }), h('h2', { text: draft.name || draft.rel || 'Untitled plan' }),
        draft.about ? h('p', { cls: 'plan-setup-description', text: draft.about }) : null,
        h('div', { cls: 'plan-setup-meta' }, h('span', { cls: 'plan-setup-badge', text: `review: ${draft.review}` }), h('span', { cls: 'plan-setup-badge', text: `${draft.order.length} step${draft.order.length === 1 ? '' : 's'}` }), draft.rel ? h('span', { cls: 'plan-setup-badge', text: draft.rel }) : null));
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
      summaryBox = h('section', { id: 'plan-setup-summary' });
      element.replaceChildren(header, tabsEl, ...TABS.map(([id]) => panels[id]), summaryBox);
      syncActiveTab();
      if (!rendered.dependencies) fillDependenciesTab(false);
      renderSummary();
    }
    function setPreview(preview, error) {
      previewData = isObj(preview) ? clone(preview) : null;
      previewError = typeof error === 'string' && error.trim() ? error.trim() : '';
      if (draft && previewData?.digest) draft.approvedDigest = previewData.digest;
      if (currentPlan && draft) { renderIntegrity(); renderSummary(); }
    }
    function setPresets(presets) {
      presetList = Array.isArray(presets) ? clone(presets.filter((p) => isObj(p) && p.id && p.name)) : [];
      if (currentPlan && draft) { rendered.presets = false; if (activeTab === 'presets') fillPresetsTab(); }
    }
    function close() {
      currentPlan = draft = originalDraft = previewData = summaryBox = dagSlot = integritySlot = null;
      previewError = presetNameDraft = ''; history = []; rendered = {}; dagRendered = false;
      element.hidden = true; element.replaceChildren();
    }
    return { element, open, setPreview, setPresets, selectTab, getDraft: () => (draft ? clone(draft) : null), close };
  }

  const api = { TABS, RUNTIME_FIELDS, DEFAULT_DELEGATION, createDraft, validateDraft, detectCyclesAndOrder, layoutDagSvg, editDependency, capturePreset, applyPreset, presetDiff, buildPlanRunMessage, renderDagSvg, createPlanSetup };
  if (typeof module === 'object' && module.exports) { module.exports = api; return; }
  root.BoardPlanSetup = api;
  if (typeof document !== 'undefined' && typeof el === 'function' && typeof openDialog === 'function' && typeof send === 'function') {
    let dlg;
    const ctrl = createPlanSetup({ doc: document, send: (m) => { if (isObj(m) && m.type) { const { type, ...rest } = m; send(type, rest); } }, onCancel: () => { if (dlg.open && typeof dlg.close === 'function') dlg.close(); } });
    if (typeof dialogBox === 'function') dlg = dialogBox('plan-setup-dialog', 'Run a plan', [ctrl.element], { onClose: () => ctrl.close() }).dlg;
    else {
      const shut = () => { ctrl.close(); if (dlg.open && typeof dlg.close === 'function') dlg.close(); };
      const x = typeof iconButton === 'function' ? iconButton('Close', 'x', shut) : typeof button === 'function' ? button('Close', shut, '', 'b-ghost') : hEl(document, 'button', { type: 'button', text: 'Close', on: { click: shut } });
      dlg = el('dialog', { className: 'vs ea-dialog plan-setup-dialog', ariaLabel: 'Run a plan' }, el('header', { className: 'row' }, el('h3', { textContent: 'Run a plan' }), el('span', { className: 'sp' }), x), ctrl.element);
      dlg.addEventListener('close', () => ctrl.close());
    }
    const resolveInput = (f) => isObj(f) && Array.isArray(f.steps) ? { plan: f } : isObj(f) && isObj(f.plan) ? { plan: f.file && !f.plan.rel ? { ...f.plan, rel: f.file } : f.plan, state: isObj(f.state) ? f.state : null, presets: Array.isArray(f.presets) ? f.presets : null } : {};
    Object.assign(root.BoardPlanSetup, {
      controller: ctrl, dialog: dlg, setPreview: (p, e) => ctrl.setPreview(p, e), setPresets: (p) => ctrl.setPresets(p),
      open(f, hostOpts) {
        const r = resolveInput(f);
        if (r.presets) ctrl.setPresets(r.presets);
        if (!r.plan) return;
        ctrl.open(r.plan, isObj(hostOpts) ? hostOpts : (r.state || (typeof state === 'object' && state ? { accounts: state.accounts || [] } : {})));
        openDialog(dlg);
      },
    });
  }
})(typeof globalThis !== 'undefined' ? globalThis : this);
