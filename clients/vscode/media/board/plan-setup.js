// Entomatica board page, tabbed "Run a plan" setup UI (F116).
//
// Provides pure state, validation, preset, and SVG DAG layout helpers (exported via CommonJS
// `module.exports` for Node tests and `window.BoardPlanSetup` in the browser), plus a safe DOM
// tabbed setup view (`Variables`, `Steps`, `Dependencies`, `Presets`) that never uses innerHTML
// and emits a validated `planRun` launch spec to the host so the Rust engine re-validates before
// launching. Nothing auto-launches without explicit user action.
//
// Adapted from Robert's own Entomatical board (the reference snapshot in this repository, imported
// from r-spring/entomatical, revision 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee, GNU GPL version 3
// by its LICENSE file):
//   media/plan-setup.js  (tabbed setup view, runtime overrides, summary bar)
//   media/plan-graph.js  (step reordering and dependency add/remove/undo)
//   media/plan-presets.js (execution-only personal presets capture/apply/diff)
//   src/plan-setup.ts    (draft field validation rules)
// Changed: packaged as a single UMD module loadable in Node; added pure Kahn's cycle detection,
// wave preview, and deterministic SVG DAG coordinate layout (`layoutDagSvg` + `renderDagSvg`);
// aligned tabs to Variables / Steps / Dependencies / Presets, added bounded `may_open` /
// `delegation` validation, and kept all DOM creation strictly on `el()` / `createElementNS` /
// `textContent` with zero `innerHTML`; a click outside closes the dialog until the plan is changed.
(function (root) {
  'use strict';

  const SVG_NS = 'http://www.w3.org/2000/svg';
  const TABS = [
    ['variables', 'Variables'],
    ['steps', 'Steps'],
    ['dependencies', 'Dependencies'],
    ['presets', 'Presets'],
  ];
  const RUNTIME_FIELDS = ['account', 'model', 'effort', 'permission'];
  const STEP_ID_RE = /^[a-z0-9][a-z0-9-]{0,29}$/;
  const CONTROL_RE = /[\x00-\x08\x0b\x0c\x0e-\x1f\x7f]/;
  const NEWLINE_RE = /[\r\n]/;

  const VAR_CAP = 2000;
  const MAX_EACH = 20;
  const MAX_RUNNING_STEPS = 32;
  const DEFAULT_RUNNING_STEPS = 4;
  const MOST_OPEN = 32;
  const MOST_TOTAL = 1000;
  const MOST_DEPTH = 8;
  const MOST_RUNNING = 32;
  const DEFAULT_DELEGATION = Object.freeze({ open: 4, total: 100, depth: 4, running: 4 });

  const own = (obj, key) => Object.prototype.hasOwnProperty.call(obj, key);
  const isObj = (v) => Boolean(v) && typeof v === 'object' && !Array.isArray(v);
  const clone = (v) => (typeof structuredClone === 'function' ? structuredClone(v) : JSON.parse(JSON.stringify(v)));

  function validOneLine(v, cap) {
    return typeof v === 'string' && v.trim().length > 0 && v.length <= cap && !CONTROL_RE.test(v) && !NEWLINE_RE.test(v);
  }

  function validVarText(v) {
    return typeof v === 'string' && v.length <= VAR_CAP && !CONTROL_RE.test(v);
  }

  function pickRuntime(src) {
    const out = {};
    if (!isObj(src)) return out;
    for (const k of RUNTIME_FIELDS) {
      if (typeof src[k] === 'string' && src[k].trim()) out[k] = src[k].trim();
    }
    return out;
  }

  function createDraft(plan) {
    const src = isObj(plan) ? plan : {};
    const v = src.v === 2 ? 2 : 1;
    const rawSteps = Array.isArray(src.steps) ? src.steps : [];
    const steps = rawSteps.map((s) => ({
      id: typeof s?.id === 'string' ? s.id : '',
      title: typeof s?.title === 'string' ? s.title : '',
      goal: typeof s?.goal === 'string' ? s.goal : '',
      source: typeof s?.source === 'string' ? s.source : '',
      checks: Array.isArray(s?.checks) ? s.checks.filter((c) => typeof c === 'string') : [],
      resources: Array.isArray(s?.resources) ? s.resources.filter((r) => typeof r === 'string') : [],
      after: Array.isArray(s?.after) ? s.after.filter((a) => typeof a === 'string') : [],
      each: typeof s?.each === 'string' ? s.each : '',
      as: typeof s?.as === 'string' ? s.as : '',
      may_open: Boolean(s?.may_open),
      delegation: s?.may_open
        ? {
            open: Number.isInteger(s?.delegation?.open) ? s.delegation.open : DEFAULT_DELEGATION.open,
            total: Number.isInteger(s?.delegation?.total) ? s.delegation.total : DEFAULT_DELEGATION.total,
            depth: Number.isInteger(s?.delegation?.depth) ? s.delegation.depth : DEFAULT_DELEGATION.depth,
            running: Number.isInteger(s?.delegation?.running) ? s.delegation.running : DEFAULT_DELEGATION.running,
          }
        : null,
      ...pickRuntime(s),
    }));

    const vars = {};
    if (v === 1 && isObj(src.vars)) {
      for (const [k, val] of Object.entries(src.vars)) {
        if (typeof val === 'string') vars[k] = val;
      }
    }
    const inputs = {};
    if (v === 2 && isObj(src.inputs)) {
      for (const [k, def] of Object.entries(src.inputs)) {
        if (!isObj(def)) continue;
        if (def.type === 'list') {
          inputs[k] = Array.isArray(def.default) ? def.default.map(String) : [];
        } else {
          inputs[k] = typeof def.default === 'string' ? def.default : '';
        }
      }
    }
    const dependencies = {};
    for (const s of steps) dependencies[s.id] = [...s.after];

    return {
      v,
      rel: typeof src.rel === 'string' ? src.rel : '',
      name: typeof src.name === 'string' ? src.name : '',
      about: typeof src.about === 'string' ? src.about : '',
      review: src.review === 'model' ? 'model' : 'checks',
      defaults: pickRuntime(src),
      vars,
      inputs,
      max_running: Number.isInteger(src.max_running) && src.max_running >= 1 ? src.max_running : DEFAULT_RUNNING_STEPS,
      resources: isObj(src.resources) ? { ...src.resources } : {},
      order: steps.map((s) => s.id),
      dependencies,
      steps: Object.fromEntries(steps.map((s) => [s.id, pickRuntime(s)])),
      stepMeta: steps,
      approvedDigest: null,
    };
  }

  function effectiveCapacities(steps, baseResources) {
    const caps = {};
    if (isObj(baseResources)) {
      for (const [k, n] of Object.entries(baseResources)) {
        if (Number.isInteger(n) && n >= 1) caps[k] = n;
      }
    }
    for (const s of steps) {
      for (const r of s.resources || []) {
        if (!(r in caps)) caps[r] = 1;
      }
    }
    return caps;
  }

  /**
   * Kahn's algorithm topological order, cycle extraction, longest-path layers, and dry-run waves.
   * Ties are broken deterministically by the declared/ordered step index.
   */
  function detectCyclesAndOrder(steps, dependencies, capacities, maxRunning) {
    const list = Array.isArray(steps) ? steps : [];
    const n = list.length;
    const ids = list.map((s) => s.id);
    const indexOf = new Map();
    for (let i = 0; i < n; i++) indexOf.set(ids[i], i);

    const after = list.map((s, i) => {
      const raw = isObj(dependencies) && Array.isArray(dependencies[s.id]) ? dependencies[s.id] : (s.after || []);
      const seen = new Set();
      const deps = [];
      for (const d of raw) {
        const idx = indexOf.get(d);
        if (idx === undefined) continue;
        if (idx === i) {
          return { selfWait: s.id };
        }
        if (!seen.has(idx)) {
          seen.add(idx);
          deps.push(idx);
        }
      }
      return deps;
    });

    for (const entry of after) {
      if (entry && entry.selfWait) {
        return {
          ok: false,
          cycle: [entry.selfWait, entry.selfWait],
          cycleSet: [entry.selfWait],
          order: [],
          waves: [],
          levels: {},
        };
      }
    }

    const indeg = after.map((deps) => deps.length);
    const dependents = Array.from({ length: n }, () => []);
    for (let i = 0; i < n; i++) {
      for (const d of after[i]) dependents[d].push(i);
    }

    // Deterministic min-index queue matching Rust BinaryHeap<Reverse<usize>>.
    const queue = [];
    for (let i = 0; i < n; i++) if (indeg[i] === 0) queue.push(i);
    const orderIdx = [];
    const levelIdx = new Array(n).fill(0);

    while (queue.length > 0) {
      queue.sort((a, b) => a - b);
      const u = queue.shift();
      orderIdx.push(u);
      for (const v of dependents[u]) {
        if (levelIdx[u] + 1 > levelIdx[v]) levelIdx[v] = levelIdx[u] + 1;
        indeg[v] -= 1;
        if (indeg[v] === 0) queue.push(v);
      }
    }

    if (orderIdx.length < n) {
      const start = indeg.findIndex((d) => d > 0);
      const trail = [start];
      let at = start;
      let cycle = [];
      for (let guard = 0; guard <= n + 1; guard++) {
        const next = after[at].find((d) => indeg[d] > 0);
        at = next !== undefined ? next : start;
        const pos = trail.indexOf(at);
        if (pos >= 0) {
          cycle = trail.slice(pos).map((idx) => ids[idx]);
          cycle.push(ids[at]);
          cycle.reverse();
          break;
        }
        trail.push(at);
      }
      const cycleSet = ids.filter((_, idx) => indeg[idx] > 0);
      const levels = {};
      for (let i = 0; i < n; i++) levels[ids[i]] = levelIdx[i];
      return {
        ok: false,
        cycle,
        cycleSet,
        order: orderIdx.map((i) => ids[i]),
        waves: [],
        levels,
      };
    }

    const levels = {};
    for (let i = 0; i < n; i++) levels[ids[i]] = levelIdx[i];

    // Compute resource-aware dry-run waves mirroring src/dag.rs Dag::waves.
    const caps = effectiveCapacities(list, capacities);
    const slots = Math.max(1, Number.isInteger(maxRunning) ? maxRunning : DEFAULT_RUNNING_STEPS);
    const finished = new Array(n).fill(false);
    const waves = [];
    let left = n;
    while (left > 0) {
      const used = {};
      let free = slots;
      const wave = [];
      for (const idx of orderIdx) {
        if (finished[idx]) continue;
        if (!after[idx].every((d) => finished[d])) continue;
        if (free === 0) continue;
        const reqs = list[idx].resources || [];
        const needCounts = {};
        for (const r of reqs) needCounts[r] = (needCounts[r] || 0) + 1;
        let blocked = false;
        for (const [r, need] of Object.entries(needCounts)) {
          if ((used[r] || 0) + need > (caps[r] || 1)) {
            blocked = true;
            break;
          }
        }
        if (blocked) continue;
        for (const [r, need] of Object.entries(needCounts)) {
          used[r] = (used[r] || 0) + need;
        }
        free -= 1;
        wave.push(idx);
      }
      if (!wave.length) break;
      for (const idx of wave) finished[idx] = true;
      left -= wave.length;
      waves.push(wave.map((idx) => ids[idx]));
    }

    return {
      ok: true,
      cycle: [],
      cycleSet: [],
      order: orderIdx.map((i) => ids[i]),
      waves,
      levels,
    };
  }

  /**
   * Pure deterministic SVG layout for the Dependencies DAG graph.
   * Returns exact pixel coordinates and Bezier edge paths so both DOM rendering and Node tests
   * can verify layout without a browser.
   */
  function layoutDagSvg(steps, dependencies, options) {
    const opts = isObj(options) ? options : {};
    const nodeW = Number.isInteger(opts.nodeWidth) ? opts.nodeWidth : 158;
    const nodeH = Number.isInteger(opts.nodeHeight) ? opts.nodeHeight : 54;
    const colGap = Number.isInteger(opts.colGap) ? opts.colGap : 56;
    const rowGap = Number.isInteger(opts.rowGap) ? opts.rowGap : 18;
    const padX = Number.isInteger(opts.padX) ? opts.padX : 18;
    const padY = Number.isInteger(opts.padY) ? opts.padY : 18;

    const list = Array.isArray(steps) ? steps : [];
    const analysis = detectCyclesAndOrder(list, dependencies, opts.resources, opts.maxRunning);
    const cycleSet = new Set(analysis.cycleSet || []);
    const byId = new Map(list.map((s) => [s.id, s]));

    let maxPlacedCol = -1;
    const cols = new Map();
    for (const id of analysis.order) {
      const col = analysis.levels[id] || 0;
      if (col > maxPlacedCol) maxPlacedCol = col;
      if (!cols.has(col)) cols.set(col, []);
      cols.get(col).push(id);
    }
    if (!analysis.ok) {
      const cycleCol = maxPlacedCol + 1;
      for (const s of list) {
        if (!analysis.order.includes(s.id)) {
          if (!cols.has(cycleCol)) cols.set(cycleCol, []);
          cols.get(cycleCol).push(s.id);
        }
      }
    }

    const colKeys = [...cols.keys()].sort((a, b) => a - b);
    const maxRows = colKeys.reduce((m, c) => Math.max(m, cols.get(c).length), 1);
    const totalCols = Math.max(1, colKeys.length);
    const width = padX * 2 + totalCols * nodeW + Math.max(0, totalCols - 1) * colGap;
    const height = padY * 2 + maxRows * nodeH + Math.max(0, maxRows - 1) * rowGap;

    const nodes = [];
    const pos = new Map();
    colKeys.forEach((colKey, colIndex) => {
      const idsInCol = cols.get(colKey);
      const colHeight = idsInCol.length * nodeH + Math.max(0, idsInCol.length - 1) * rowGap;
      const offsetY = Math.round((height - colHeight) / 2);
      idsInCol.forEach((id, rowIndex) => {
        const s = byId.get(id) || { id, title: id };
        const x = padX + colIndex * (nodeW + colGap);
        const y = offsetY + rowIndex * (nodeH + rowGap);
        const node = {
          id,
          title: s.title || id,
          col: colIndex,
          row: rowIndex,
          x,
          y,
          width: nodeW,
          height: nodeH,
          resources: Array.isArray(s.resources) ? [...s.resources] : [],
          mayOpen: Boolean(s.may_open),
          inCycle: cycleSet.has(id),
        };
        nodes.push(node);
        pos.set(id, node);
      });
    });

    const edges = [];
    for (const s of list) {
      const deps = isObj(dependencies) && Array.isArray(dependencies[s.id]) ? dependencies[s.id] : (s.after || []);
      const to = pos.get(s.id);
      if (!to) continue;
      for (const depId of deps) {
        const from = pos.get(depId);
        if (!from) continue;
        const x1 = from.x + from.width;
        const y1 = from.y + Math.round(from.height / 2);
        const x2 = to.x;
        const y2 = to.y + Math.round(to.height / 2);
        const bend = Math.max(24, Math.round(Math.abs(x2 - x1) * 0.45));
        const path = x1 <= x2
          ? `M ${x1} ${y1} C ${x1 + bend} ${y1} ${x2 - bend} ${y2} ${x2} ${y2}`
          : `M ${x1} ${y1} C ${x1 + 32} ${y1 - 28} ${x2 - 32} ${y2 - 28} ${x2} ${y2}`;
        edges.push({
          from: depId,
          to: s.id,
          x1,
          y1,
          x2,
          y2,
          path,
          inCycle: cycleSet.has(depId) && cycleSet.has(s.id),
        });
      }
    }

    return {
      width,
      height,
      viewBox: `0 0 ${width} ${height}`,
      nodes,
      edges,
      hasCycle: !analysis.ok,
      cycle: analysis.cycle,
      order: analysis.order,
      waves: analysis.waves,
    };
  }

  function validateDelegation(d, where, errors) {
    if (!isObj(d)) {
      errors.push(`${where} delegation must be { open, total, depth, running }.`);
      return;
    }
    const checkInt = (key, high) => {
      const n = d[key];
      if (!Number.isInteger(n) || n < 1 || n > high) {
        errors.push(`${where} delegation.${key} must be an integer from 1 to ${high}.`);
        return null;
      }
      return n;
    };
    const open = checkInt('open', MOST_OPEN);
    const total = checkInt('total', MOST_TOTAL);
    const depth = checkInt('depth', MOST_DEPTH);
    const running = checkInt('running', MOST_RUNNING);
    if (open !== null && total !== null && running !== null && (running > open || open > total)) {
      errors.push(`${where} delegation needs running <= open <= total.`);
    }
  }

  function orderedSteps(plan, draft) {
    const rawSteps = Array.isArray(plan?.steps) ? plan.steps : (Array.isArray(draft?.stepMeta) ? draft.stepMeta : []);
    const byId = new Map(rawSteps.map((s) => [s.id, s]));
    if (Array.isArray(draft?.order) && draft.order.length === rawSteps.length && draft.order.every((id) => byId.has(id))) {
      return draft.order.map((id) => byId.get(id));
    }
    return rawSteps;
  }

  function validateDraft(plan, draft) {
    const errors = [];
    if (!isObj(plan)) return { ok: false, errors: ['The selected plan must be a JSON object.'], topoOrder: [], waves: [] };
    if (!isObj(draft)) return { ok: false, errors: ['Plan setup draft must be an object.'], topoOrder: [], waves: [] };
    const v = plan.v === 2 ? 2 : plan.v === 1 ? 1 : 0;
    if (!v) errors.push('Plan "v" must be 1 or 2.');

    if (draft.defaults !== undefined) {
      if (!isObj(draft.defaults)) errors.push('Defaults must be an object.');
      else {
        for (const [k, val] of Object.entries(draft.defaults)) {
          if (!RUNTIME_FIELDS.includes(k)) errors.push(`Defaults: unknown field "${k}".`);
          else if (val !== null && val !== '' && !validOneLine(val, 200)) errors.push(`Defaults.${k} must be one line up to 200 characters.`);
        }
      }
    }

    if (draft.max_running !== undefined && (!Number.isInteger(draft.max_running) || draft.max_running < 1 || draft.max_running > MAX_RUNNING_STEPS)) {
      errors.push(`max_running must be an integer from 1 to ${MAX_RUNNING_STEPS}.`);
    }

    if (v === 1) {
      const declared = isObj(plan.vars) ? plan.vars : {};
      if (isObj(draft.vars)) {
        for (const [k, val] of Object.entries(draft.vars)) {
          if (!own(declared, k)) errors.push(`The plan has no variable "${k}".`);
          else if (!validVarText(val)) errors.push(`Variable "${k}" must be text up to ${VAR_CAP} characters without control characters.`);
        }
      }
    } else if (v === 2) {
      const declared = isObj(plan.inputs) ? plan.inputs : {};
      const given = isObj(draft.inputs) ? draft.inputs : {};
      for (const k of Object.keys(given)) {
        if (!own(declared, k)) errors.push(`The plan has no input "${k}".`);
      }
      for (const [k, def] of Object.entries(declared)) {
        if (!isObj(def)) continue;
        const val = own(given, k) ? given[k] : (def.default !== undefined ? def.default : (def.type === 'list' ? [] : ''));
        if (def.type === 'text') {
          if (!validVarText(val)) errors.push(`Input "${k}" must be text up to ${VAR_CAP} characters without control characters.`);
          else if (def.required && !val.trim()) errors.push(`Required input "${k}" is empty.`);
        } else if (def.type === 'list') {
          if (!Array.isArray(val) || val.length > MAX_EACH || !val.every((x) => validVarText(x) && x.trim())) {
            errors.push(`Input "${k}" must be a list of up to ${MAX_EACH} nonblank items.`);
          } else if (def.required && val.length === 0) {
            errors.push(`Required input "${k}" must contain at least one item.`);
          }
        }
      }
    }

    const steps = Array.isArray(plan.steps) ? plan.steps : [];
    const ids = steps.map((s) => (isObj(s) ? s.id : ''));
    const idSet = new Set(ids);
    if (!steps.length || ids.some((id) => !STEP_ID_RE.test(id)) || idSet.size !== ids.length) {
      errors.push('Plan must contain unique, valid step ids.');
    }

    if (draft.order !== undefined) {
      if (!Array.isArray(draft.order) || draft.order.length !== ids.length || new Set(draft.order).size !== ids.length || !draft.order.every((id) => idSet.has(id))) {
        errors.push('Step order must list every step id exactly once.');
      }
    }

    if (draft.steps !== undefined) {
      if (!isObj(draft.steps)) errors.push('Step overrides must be an object keyed by step id.');
      else {
        for (const [id, ov] of Object.entries(draft.steps)) {
          if (!idSet.has(id)) {
            errors.push(`Step override names unknown step "${id}".`);
            continue;
          }
          if (!isObj(ov)) {
            errors.push(`Step "${id}" override must be an object.`);
            continue;
          }
          for (const [k, val] of Object.entries(ov)) {
            if (!RUNTIME_FIELDS.includes(k)) errors.push(`Step "${id}": unknown override "${k}".`);
            else if (val !== null && val !== '' && !validOneLine(val, 200)) errors.push(`Step "${id}".${k} must be one line up to 200 characters.`);
          }
        }
      }
    }

    for (const s of steps) {
      if (!isObj(s)) continue;
      const where = `Step "${s.id}"`;
      if (s.delegation !== undefined && s.delegation !== null && !s.may_open) {
        errors.push(`${where}: delegation requires may_open: true.`);
      } else if (s.may_open && s.delegation !== undefined && s.delegation !== null) {
        validateDelegation(s.delegation, where, errors);
      }
    }

    const deps = isObj(draft.dependencies) ? draft.dependencies : {};
    for (const [id, list] of Object.entries(deps)) {
      if (!idSet.has(id)) {
        errors.push(`Dependencies name unknown step "${id}".`);
        continue;
      }
      if (!Array.isArray(list) || new Set(list).size !== list.length) {
        errors.push(`Dependencies for step "${id}" must be a list of distinct step ids.`);
        continue;
      }
      for (const dep of list) {
        if (dep === id) errors.push(`Step "${id}" waits for itself.`);
        else if (!idSet.has(dep)) errors.push(`Step "${id}" waits for unknown step "${dep}".`);
      }
    }

    const ordered = orderedSteps(plan, draft);
    const analysis = detectCyclesAndOrder(ordered, deps, draft.resources || plan.resources, draft.max_running || plan.max_running);
    if (!analysis.ok) {
      errors.push(`Steps wait for each other in a circle: ${analysis.cycle.join(' -> ')}.`);
    }

    return {
      ok: errors.length === 0,
      errors,
      topoOrder: analysis.order,
      waves: analysis.waves,
    };
  }

  function editDependency(draft, action) {
    const next = clone(draft);
    const order = Array.isArray(next.order) ? next.order : [];
    const idx = order.indexOf(action.id);
    if (idx < 0) throw new Error(`Unknown step "${action.id}".`);
    if (action.type === 'move') {
      const to = idx + action.direction;
      if ((action.direction !== -1 && action.direction !== 1) || to < 0 || to >= order.length) return next;
      order.splice(to, 0, order.splice(idx, 1)[0]);
      next.order = order;
      return next;
    }
    const deps = Array.isArray(next.dependencies[action.id]) ? [...next.dependencies[action.id]] : [];
    if (action.type === 'addDependency') {
      if (typeof action.dependency !== 'string' || !order.includes(action.dependency) || action.dependency === action.id) {
        throw new Error('Choose another step as dependency.');
      }
      if (!deps.includes(action.dependency)) deps.push(action.dependency);
      next.dependencies[action.id] = deps;
      return next;
    }
    if (action.type === 'removeDependency') {
      next.dependencies[action.id] = deps.filter((d) => d !== action.dependency);
      return next;
    }
    if (action.type === 'toggleDependency') {
      if (typeof action.dependency !== 'string' || !order.includes(action.dependency) || action.dependency === action.id) {
        throw new Error('Choose another step as dependency.');
      }
      next.dependencies[action.id] = deps.includes(action.dependency)
        ? deps.filter((d) => d !== action.dependency)
        : [...deps, action.dependency];
      return next;
    }
    throw new Error(`Unknown dependency action "${action.type}".`);
  }

  /** Capture execution settings only — never task text, variables, inputs, or credentials. */
  function capturePreset(draft) {
    const defaults = pickRuntime(draft?.defaults);
    const steps = {};
    if (isObj(draft?.steps)) {
      for (const [id, ov] of Object.entries(draft.steps)) {
        const clean = pickRuntime(ov);
        if (Object.keys(clean).length) steps[id] = clean;
      }
    }
    return { defaults, steps };
  }

  function applyPreset(draft, presetSettings) {
    const next = clone(draft);
    const clean = capturePreset(presetSettings);
    next.defaults = { ...clean.defaults };
    next.steps = {};
    for (const id of next.order || []) {
      next.steps[id] = clean.steps[id] ? { ...clean.steps[id] } : {};
    }
    return next;
  }

  function presetDiff(draft, presetSettings) {
    const after = applyPreset(draft, presetSettings);
    const changes = [];
    const compare = (before, nextObj, prefix) => {
      for (const key of RUNTIME_FIELDS) {
        const prev = before?.[key] || '';
        const curr = nextObj?.[key] || '';
        if (prev !== curr) {
          changes.push(`${prefix}${key}: ${prev || 'inherit'} -> ${curr || 'inherit'}`);
        }
      }
    };
    compare(draft.defaults, after.defaults, 'defaults.');
    for (const id of draft.order || []) {
      compare(draft.steps?.[id], after.steps?.[id], `steps.${id}.`);
    }
    return changes;
  }

  /**
   * Builds the validated `planRun` launch message emitted to the extension host.
   * The Rust engine always re-validates the plan, approval digest, and snapshots before launching.
   */
  function buildPlanRunMessage(plan, draft, options) {
    const opts = isObj(options) ? options : {};
    const check = validateDraft(plan, draft);
    if (!check.ok) return { ok: false, errors: check.errors };
    const v = plan.v === 2 ? 2 : 1;
    const values = v === 2 ? clone(draft.inputs || {}) : clone(draft.vars || {});
    const ordered = orderedSteps(plan, draft);
    const stepSpecs = ordered.map((s) => {
      const ov = pickRuntime(draft.steps?.[s.id]);
      const spec = {
        id: s.id,
        after: [...(draft.dependencies?.[s.id] || [])],
        ...ov,
      };
      if (s.may_open) {
        spec.may_open = true;
        spec.delegation = s.delegation ? clone(s.delegation) : { ...DEFAULT_DELEGATION };
      }
      return spec;
    });
    return {
      ok: true,
      message: {
        type: 'planRun',
        file: draft.rel || plan.rel || '',
        v,
        digest: opts.digest || draft.approvedDigest || null,
        approved: Boolean(opts.approved),
        defaults: pickRuntime(draft.defaults),
        values,
        max_running: draft.max_running,
        order: [...(draft.order || ordered.map((s) => s.id))],
        dependencies: clone(draft.dependencies || {}),
        steps: stepSpecs,
        topoOrder: check.topoOrder,
        waves: check.waves,
      },
    };
  }

  // ----- Safe DOM helpers (zero innerHTML) -----

  function makeEl(doc, tag, props, ...kids) {
    const { data, attr, ...rest } = props || {};
    const node = Object.assign(doc.createElement(tag), rest);
    if (data) for (const [k, v] of Object.entries(data)) if (v != null) node.dataset[k] = String(v);
    if (attr) for (const [k, v] of Object.entries(attr)) if (v != null && v !== false) node.setAttribute(k, String(v));
    for (const kid of kids.flat(Infinity)) {
      if (kid != null && kid !== false) node.append(kid);
    }
    return node;
  }

  function makeSvg(doc, tag, attrs, text) {
    const node = doc.createElementNS(SVG_NS, tag);
    if (attrs) for (const [k, v] of Object.entries(attrs)) if (v != null && v !== false) node.setAttribute(k, String(v));
    if (text !== undefined) node.textContent = String(text);
    return node;
  }

  function truncate(s, max) {
    const text = String(s || '');
    return text.length > max ? `${text.slice(0, max - 1)}\u2026` : text;
  }

  /** Builds a safe SVG DOM element from a `layoutDagSvg` result. Zero innerHTML. */
  function renderDagSvg(doc, layout) {
    const svg = makeSvg(doc, 'svg', {
      class: 'plan-setup-dag-svg',
      width: layout.width,
      height: layout.height,
      viewBox: layout.viewBox,
      role: 'img',
      'aria-label': layout.hasCycle
        ? `Plan dependency graph with cycle: ${layout.cycle.join(' -> ')}`
        : `Plan dependency graph with ${layout.nodes.length} steps`,
    });

    const defs = makeSvg(doc, 'defs');
    const addMarker = (id, cls) => {
      const marker = makeSvg(doc, 'marker', {
        id,
        viewBox: '0 0 10 10',
        refX: '9',
        refY: '5',
        markerWidth: '6',
        markerHeight: '6',
        orient: 'auto-start-reverse',
      });
      marker.append(makeSvg(doc, 'path', { d: 'M 0 1 L 10 5 L 0 9 z', class: cls, fill: 'currentColor' }));
      defs.append(marker);
    };
    addMarker('plan-dag-arrow', 'plan-dag-arrow');
    addMarker('plan-dag-arrow-cycle', 'plan-dag-arrow is-cycle');
    svg.append(defs);

    const edgesGroup = makeSvg(doc, 'g', { class: 'plan-dag-edges' });
    for (const edge of layout.edges) {
      edgesGroup.append(
        makeSvg(doc, 'path', {
          class: edge.inCycle ? 'plan-dag-edge is-cycle' : 'plan-dag-edge',
          d: edge.path,
          'data-from': edge.from,
          'data-to': edge.to,
          'marker-end': edge.inCycle ? 'url(#plan-dag-arrow-cycle)' : 'url(#plan-dag-arrow)',
        }),
      );
    }
    svg.append(edgesGroup);

    const nodesGroup = makeSvg(doc, 'g', { class: 'plan-dag-nodes' });
    for (const n of layout.nodes) {
      const classes = ['plan-dag-node'];
      if (n.mayOpen) classes.push('is-open');
      if (n.inCycle) classes.push('is-cycle');
      const g = makeSvg(doc, 'g', {
        class: classes.join(' '),
        transform: `translate(${n.x}, ${n.y})`,
        'data-step': n.id,
      });
      g.append(makeSvg(doc, 'rect', { width: n.width, height: n.height, rx: 6, ry: 6 }));
      g.append(makeSvg(doc, 'text', { x: 10, y: 18, class: 'plan-dag-node-id' }, truncate(n.id, 18)));
      g.append(makeSvg(doc, 'text', { x: 10, y: 34, class: 'plan-dag-node-title' }, truncate(n.title, 22)));
      const tags = [];
      if (n.resources.length) tags.push(n.resources.join(', '));
      if (n.mayOpen) tags.push('may_open');
      if (n.inCycle) tags.push('CYCLE');
      if (tags.length) {
        g.append(makeSvg(doc, 'text', { x: 10, y: 48, class: 'plan-dag-node-tag' }, truncate(tags.join(' · '), 24)));
      }
      nodesGroup.append(g);
    }
    svg.append(nodesGroup);
    return svg;
  }

  // ----- Tabbed "Run a plan" Setup Controller -----

  function createPlanSetup(options) {
    const opts = isObj(options) ? options : {};
    const doc = opts.doc || (typeof document !== 'undefined' ? document : null);
    if (!doc) throw new Error('createPlanSetup requires a document.');
    const sendMsg = typeof opts.send === 'function' ? opts.send : () => {};
    const onCancel = typeof opts.onCancel === 'function' ? opts.onCancel : () => {};
    const h = (tag, props, ...kids) => makeEl(doc, tag, props, ...kids);

    const element = h('section', {
      className: 'plan-setup',
      hidden: true,
      tabIndex: -1,
      attr: { 'aria-label': 'Run a plan setup' },
    });

    let currentPlan = null;
    let draft = null;
    let originalDraft = null;
    let hostState = {};
    let previewData = null;
    let previewError = '';
    let presetList = [];
    let history = [];
    let activeTab = 'variables';
    let presetNotice = '';

    function accounts() {
      return (hostState.accounts || [])
        .map((a) => (typeof a === 'string' ? a : a?.name))
        .filter(Boolean);
    }

    function runtimeChoices() {
      return {
        acctChoices: accounts(),
        modelChoices: hostState.models || [],
        effortChoices: hostState.efforts || ['low', 'medium', 'high', 'max'],
        permChoices: hostState.permissions || ['ask', 'edits', 'auto', 'bypass'],
      };
    }

    function runtimeControl(label, value, choices, onChange) {
      const box = h('label', { className: 'plan-setup-field' }, h('span', { textContent: label }));
      if (Array.isArray(choices) && choices.length) {
        const sel = h('select', { attr: { 'aria-label': label } });
        sel.append(h('option', { value: '', textContent: 'Inherit / default' }));
        for (const item of choices) {
          const [v, t] = Array.isArray(item) ? item : [item, item];
          sel.append(h('option', { value: v, textContent: t }));
        }
        if (value && !choices.some((c) => (Array.isArray(c) ? c[0] : c) === value)) {
          sel.append(h('option', { value, textContent: value }));
        }
        sel.value = value || '';
        sel.addEventListener('change', () => onChange(sel.value));
        box.append(sel);
      } else {
        const inp = h('input', {
          type: 'text',
          value: value || '',
          placeholder: 'Inherit / default',
          attr: { 'aria-label': label },
        });
        inp.addEventListener('input', () => onChange(inp.value));
        box.append(inp);
      }
      return box;
    }

    function selectTab(tabId) {
      if (!TABS.some(([id]) => id === tabId)) return;
      activeTab = tabId;
      render();
    }

    function updateField(fn) {
      fn();
      draft.approvedDigest = null;
      previewData = null;
      previewError = '';
      renderSummary();
    }

    function mutateDraft(fn, recordHistory) {
      if (recordHistory) history.push(clone(draft));
      fn();
      // Changed by a button, not by typing: a click outside no longer closes it (core.js, openDialog).
      element.closest?.('dialog')?.setAttribute('closedby', 'closerequest');
      draft.approvedDigest = null;
      previewData = null;
      previewError = '';
      render();
    }

    function renderVariablesTab() {
      const panel = h('div', {
        id: 'plan-panel-variables',
        className: 'plan-setup-panel',
        hidden: activeTab !== 'variables',
        attr: { role: 'tabpanel', 'aria-labelledby': 'plan-tab-variables' },
      });

      const defSec = h('section', { className: 'plan-setup-section' }, h('h3', { textContent: 'Run defaults' }));
      const grid = h('div', { className: 'plan-setup-grid' });
      const { acctChoices, modelChoices, effortChoices, permChoices } = runtimeChoices();

      grid.append(
        runtimeControl('Account', draft.defaults.account, acctChoices, (v) => updateField(() => { draft.defaults.account = v; })),
        runtimeControl('Model', draft.defaults.model, modelChoices, (v) => updateField(() => { draft.defaults.model = v; })),
        runtimeControl('Effort', draft.defaults.effort, effortChoices, (v) => updateField(() => { draft.defaults.effort = v; })),
        runtimeControl('Permission', draft.defaults.permission, permChoices, (v) => updateField(() => { draft.defaults.permission = v; })),
      );
      const maxInp = h('input', {
        type: 'number',
        min: '1',
        max: String(MAX_RUNNING_STEPS),
        value: String(draft.max_running),
        attr: { 'aria-label': 'Max parallel steps' },
      });
      maxInp.addEventListener('change', () => {
        const parsed = Number.parseInt(maxInp.value, 10);
        updateField(() => { draft.max_running = Number.isNaN(parsed) ? 0 : parsed; });
      });
      grid.append(h('label', { className: 'plan-setup-field' }, h('span', { textContent: 'Max parallel steps' }), maxInp));
      defSec.append(grid);
      panel.append(defSec);

      const varSec = h('section', { className: 'plan-setup-section' });
      if (draft.v === 1) {
        varSec.append(h('h3', { textContent: 'Variables' }));
        const entries = Object.entries(currentPlan.vars || {});
        if (!entries.length) {
          varSec.append(h('p', { className: 'plan-setup-note', textContent: 'This plan defines no variables.' }));
        } else {
          for (const [k] of entries) {
            const inp = h('input', {
              type: 'text',
              value: draft.vars[k] ?? '',
              attr: { 'aria-label': `Variable ${k}`, 'data-var': k },
            });
            inp.addEventListener('input', () => {
              draft.vars[k] = inp.value;
              draft.approvedDigest = null;
              previewData = null;
              renderSummary();
            });
            varSec.append(h('label', { className: 'plan-setup-field' }, h('span', { textContent: k }), inp));
          }
        }
      } else {
        varSec.append(h('h3', { textContent: 'Typed inputs (v2)' }));
        const entries = Object.entries(currentPlan.inputs || {});
        if (!entries.length) {
          varSec.append(h('p', { className: 'plan-setup-note', textContent: 'This v2 plan defines no typed inputs.' }));
        } else {
          for (const [k, def] of entries) {
            const labelText = `${k} (${def.type}${def.required ? ', required' : ''})`;
            if (def.type === 'list') {
              const ta = h('textarea', {
                value: Array.isArray(draft.inputs[k]) ? draft.inputs[k].join('\n') : '',
                placeholder: 'One item per line',
                attr: { 'aria-label': `Input ${k}`, 'data-input': k },
              });
              ta.addEventListener('input', () => {
                draft.inputs[k] = ta.value.split(/\r?\n/).map((s) => s.trim()).filter(Boolean);
                draft.approvedDigest = null;
                previewData = null;
                renderSummary();
              });
              varSec.append(h('label', { className: 'plan-setup-field' }, h('span', { textContent: labelText }), ta));
            } else {
              const inp = h('input', {
                type: 'text',
                value: typeof draft.inputs[k] === 'string' ? draft.inputs[k] : '',
                attr: { 'aria-label': `Input ${k}`, 'data-input': k },
              });
              inp.addEventListener('input', () => {
                draft.inputs[k] = inp.value;
                draft.approvedDigest = null;
                previewData = null;
                renderSummary();
              });
              varSec.append(h('label', { className: 'plan-setup-field' }, h('span', { textContent: labelText }), inp));
            }
          }
        }
        if (previewData && Array.isArray(previewData.inputs) && previewData.inputs.length) {
          const box = h('div', { className: 'plan-setup-inputs-status' }, h('strong', { textContent: 'Input snapshot integrity' }));
          const ul = h('ul');
          for (const item of previewData.inputs) {
            const li = h('li');
            if (item.problem) {
              li.className = 'plan-setup-integrity-err';
              li.textContent = `${item.rel}: ${item.problem}`;
            } else {
              const status = item.snapshot || 'pending approval';
              li.className = status === 'tampered' || status === 'copy-missing'
                ? 'plan-setup-integrity-err'
                : status === 'changed' || status === 'live-missing'
                  ? 'plan-setup-integrity-warn'
                  : 'plan-setup-integrity-ok';
              li.textContent = `${item.rel} (${String(item.hash || '').slice(0, 12)}) [${status}]`;
            }
            ul.append(li);
          }
          box.append(ul);
          varSec.append(box);
        }
      }
      panel.append(varSec);
      return panel;
    }

    function renderStepsTab() {
      const panel = h('div', {
        id: 'plan-panel-steps',
        className: 'plan-setup-panel',
        hidden: activeTab !== 'steps',
        attr: { role: 'tabpanel', 'aria-labelledby': 'plan-tab-steps' },
      });
      const sec = h('section', { className: 'plan-setup-section' }, h('h3', { textContent: 'Steps' }));
      const list = h('ol', { className: 'plan-setup-step-list' });
      const steps = orderedSteps(currentPlan, draft);
      const { acctChoices, modelChoices, effortChoices, permChoices } = runtimeChoices();

      for (const s of steps) {
        const card = h('li', { className: 'plan-setup-step-card', data: { step: s.id } });
        const head = h('div', { className: 'plan-setup-step-head' }, h('strong', { textContent: `${s.id}: ${s.title}` }));
        const badges = h('div', { className: 'plan-setup-step-badges' });
        for (const c of s.checks || []) badges.append(h('span', { className: 'plan-setup-badge', textContent: `check:${c}` }));
        for (const r of s.resources || []) badges.append(h('span', { className: 'plan-setup-badge is-lock', textContent: `lock:${r}` }));
        if (s.may_open) {
          const d = s.delegation || DEFAULT_DELEGATION;
          badges.append(h('span', {
            className: 'plan-setup-badge is-open',
            textContent: `may_open (open ${d.open}, total ${d.total}, depth ${d.depth}, running ${d.running})`,
          }));
        }
        head.append(badges);
        card.append(head);

        const ov = draft.steps[s.id] || (draft.steps[s.id] = {});
        const grid = h('div', { className: 'plan-setup-grid' });
        grid.append(
          runtimeControl(`Account (${s.id})`, ov.account, acctChoices, (v) => updateField(() => { ov.account = v; })),
          runtimeControl(`Model (${s.id})`, ov.model, modelChoices, (v) => updateField(() => { ov.model = v; })),
          runtimeControl(`Effort (${s.id})`, ov.effort, effortChoices, (v) => updateField(() => { ov.effort = v; })),
          runtimeControl(`Permission (${s.id})`, ov.permission, permChoices, (v) => updateField(() => { ov.permission = v; })),
        );
        card.append(grid);
        if (s.goal) {
          const details = h('details', {}, h('summary', { textContent: 'Goal' }), h('p', { textContent: s.goal }));
          card.append(details);
        }
        list.append(card);
      }
      sec.append(list);
      panel.append(sec);
      return panel;
    }

    function renderDependenciesTab() {
      const panel = h('div', {
        id: 'plan-panel-dependencies',
        className: 'plan-setup-panel',
        hidden: activeTab !== 'dependencies',
        attr: { role: 'tabpanel', 'aria-labelledby': 'plan-tab-dependencies' },
      });
      const sec = h('section', { className: 'plan-setup-section' }, h('h3', { textContent: 'Dependencies DAG' }));
      const steps = orderedSteps(currentPlan, draft);
      const layout = layoutDagSvg(steps, draft.dependencies, {
        resources: draft.resources,
        maxRunning: draft.max_running,
      });

      const wrap = h('div', { className: 'plan-setup-dag-wrap' }, renderDagSvg(doc, layout));
      sec.append(wrap);

      if (layout.hasCycle) {
        sec.append(h('p', {
          className: 'plan-setup-error',
          attr: { role: 'alert' },
          textContent: `Cycle detected: ${layout.cycle.join(' -> ')}`,
        }));
      } else if (layout.waves.length) {
        const waveBox = h('div', { className: 'plan-setup-waves' });
        layout.waves.forEach((wave, i) => {
          waveBox.append(h('span', { className: 'plan-setup-badge', textContent: `Wave ${i + 1}: ${wave.join(', ')}` }));
        });
        sec.append(waveBox);
      }

      const controlsBar = h('div', { className: 'plan-setup-actions' });
      const undoBtn = h('button', { type: 'button', textContent: 'Undo edit', disabled: !history.length });
      undoBtn.addEventListener('click', () => {
        if (!history.length) return;
        draft = history.pop();
        draft.approvedDigest = null;
        previewData = null;
        render();
      });
      const resetBtn = h('button', { type: 'button', textContent: 'Reset dependencies', disabled: !history.length });
      resetBtn.addEventListener('click', () => {
        history = [];
        draft.order = [...originalDraft.order];
        draft.dependencies = clone(originalDraft.dependencies);
        draft.approvedDigest = null;
        previewData = null;
        render();
      });
      controlsBar.append(undoBtn, resetBtn);
      sec.append(controlsBar);

      const list = h('ol', { className: 'plan-setup-step-list' });
      const allIds = steps.map((s) => s.id);
      steps.forEach((s, index) => {
        const row = h('li', { className: 'plan-setup-step-card', data: { step: s.id } });
        const head = h('div', { className: 'plan-setup-step-head' }, h('strong', { textContent: `${s.id}: ${s.title}` }));
        const moveGroup = h('div', { className: 'plan-setup-step-badges' });
        const up = h('button', { type: 'button', textContent: 'Up', disabled: index === 0, attr: { 'aria-label': `Move ${s.id} up` } });
        up.addEventListener('click', () => mutateDraft(() => { draft = editDependency(draft, { type: 'move', id: s.id, direction: -1 }); }, true));
        const down = h('button', { type: 'button', textContent: 'Down', disabled: index === steps.length - 1, attr: { 'aria-label': `Move ${s.id} down` } });
        down.addEventListener('click', () => mutateDraft(() => { draft = editDependency(draft, { type: 'move', id: s.id, direction: 1 }); }, true));
        moveGroup.append(up, down);
        head.append(moveGroup);
        row.append(head);

        const deps = draft.dependencies[s.id] || [];
        const chips = h('ul', { className: 'plan-setup-dep-chips' });
        for (const depId of deps) {
          const rm = h('button', { type: 'button', textContent: 'x', attr: { 'aria-label': `Remove ${depId} from ${s.id}` } });
          rm.addEventListener('click', () => mutateDraft(() => { draft = editDependency(draft, { type: 'removeDependency', id: s.id, dependency: depId }); }, true));
          chips.append(h('li', { className: 'plan-setup-dep-chip' }, h('span', { textContent: depId }), rm));
        }
        row.append(chips);

        const available = allIds.filter((id) => id !== s.id && !deps.includes(id));
        const sel = h('select', { disabled: !available.length, attr: { 'aria-label': `Add dependency for ${s.id}` } });
        if (!available.length) {
          sel.append(h('option', { value: '', textContent: 'No more steps' }));
        } else {
          for (const id of available) sel.append(h('option', { value: id, textContent: id }));
        }
        const addBtn = h('button', { type: 'button', textContent: 'Add dependency', disabled: !available.length });
        addBtn.addEventListener('click', () => {
          if (!sel.value) return;
          mutateDraft(() => { draft = editDependency(draft, { type: 'addDependency', id: s.id, dependency: sel.value }); }, true);
        });
        row.append(h('div', { className: 'plan-setup-dep-controls' }, sel, addBtn));
        list.append(row);
      });
      sec.append(list);
      panel.append(sec);
      return panel;
    }

    function renderPresetsTab() {
      const panel = h('div', {
        id: 'plan-panel-presets',
        className: 'plan-setup-panel',
        hidden: activeTab !== 'presets',
        attr: { role: 'tabpanel', 'aria-labelledby': 'plan-tab-presets' },
      });
      const sec = h('section', { className: 'plan-setup-section' },
        h('h3', { textContent: 'Personal presets' }),
        h('p', { className: 'plan-setup-note', textContent: 'Save execution choices for reuse. Task text, variables, inputs, and credentials are never saved.' }),
      );
      const sel = h('select', { disabled: !presetList.length, attr: { 'aria-label': 'Saved preset' } });
      if (!presetList.length) sel.append(h('option', { value: '', textContent: 'No saved presets' }));
      for (const p of presetList) sel.append(h('option', { value: p.id, textContent: p.name }));
      const nameInp = h('input', { type: 'text', maxLength: 100, placeholder: 'Name your preset', attr: { 'aria-label': 'Preset name' } });

      const fieldsBox = h('div', { className: 'plan-presets-fields' },
        h('label', { className: 'plan-setup-field' }, h('span', { textContent: 'Saved preset' }), sel),
        h('label', { className: 'plan-setup-field' }, h('span', { textContent: 'Preset name' }), nameInp),
      );
      const notice = h('p', { className: 'plan-setup-note', attr: { role: 'status' }, textContent: presetNotice });
      const actions = h('div', { className: 'plan-presets-actions' });

      const saveBtn = h('button', { type: 'button', textContent: 'Save preset' });
      saveBtn.addEventListener('click', () => {
        const name = nameInp.value.trim();
        if (!name) {
          presetNotice = 'Enter a preset name first.';
          notice.textContent = presetNotice;
          return;
        }
        presetNotice = '';
        sendMsg({ type: 'planPresetSave', name, settings: capturePreset(draft) });
      });

      const applyBtn = h('button', { type: 'button', textContent: 'Apply preset', disabled: !presetList.length });
      applyBtn.addEventListener('click', () => {
        const chosen = presetList.find((p) => p.id === sel.value);
        if (!chosen) return;
        mutateDraft(() => { draft = applyPreset(draft, chosen.settings); }, true);
        presetNotice = `Applied preset "${chosen.name}".`;
        render();
      });

      const delBtn = h('button', { type: 'button', textContent: 'Delete preset', disabled: !presetList.length });
      delBtn.addEventListener('click', () => {
        const chosen = presetList.find((p) => p.id === sel.value);
        if (!chosen) return;
        sendMsg({ type: 'planPresetDelete', id: chosen.id, name: chosen.name });
      });

      actions.append(saveBtn, applyBtn, delBtn);
      sec.append(fieldsBox, notice, actions);
      panel.append(sec);
      return panel;
    }

    let summaryBox = null;
    function renderSummary() {
      if (!summaryBox || !currentPlan || !draft) return;
      const check = validateDraft(currentPlan, draft);
      const statusEl = h('p', {
        className: `plan-setup-status ${check.ok ? 'is-ready' : 'is-error'}`,
        textContent: check.ok
          ? `Ready (${check.topoOrder.length} step${check.topoOrder.length === 1 ? '' : 's'}, ${check.waves.length} wave${check.waves.length === 1 ? '' : 's'})`
          : `${check.errors.length} issue${check.errors.length === 1 ? '' : 's'} to fix before running`,
      });

      const kids = [statusEl];
      if (!check.ok) {
        const errList = h('ul', { className: 'plan-setup-error-list', attr: { role: 'alert' } });
        for (const msg of check.errors) errList.append(h('li', { textContent: msg }));
        kids.push(errList);
      }
      if (previewError) {
        kids.push(h('p', { className: 'plan-setup-error', attr: { role: 'alert' }, textContent: previewError }));
      }
      if (previewData?.digest) {
        kids.push(h('p', { className: 'plan-setup-digest', textContent: `Approval digest: ${previewData.digest}` }));
      }

      const actions = h('div', { className: 'plan-setup-actions' });
      const previewBtn = h('button', { type: 'button', textContent: 'Preview plan', disabled: !check.ok });
      previewBtn.addEventListener('click', () => {
        const built = buildPlanRunMessage(currentPlan, draft, { approved: false });
        if (!built.ok) return;
        sendMsg({
          type: 'planPreview',
          file: built.message.file,
          values: built.message.values,
        });
      });

      const runBtn = h('button', {
        type: 'button',
        className: 'primary',
        textContent: 'Run plan',
        disabled: !check.ok || Boolean(previewData && previewData.approvable === false),
      });
      runBtn.addEventListener('click', () => {
        const built = buildPlanRunMessage(currentPlan, draft, {
          digest: previewData?.digest || draft.approvedDigest,
          approved: true,
        });
        if (!built.ok) return;
        sendMsg(built.message);
      });

      const cancelBtn = h('button', { type: 'button', textContent: 'Cancel' });
      cancelBtn.addEventListener('click', () => {
        close();
        onCancel();
      });

      actions.append(previewBtn, runBtn, cancelBtn);
      kids.push(actions);
      summaryBox.replaceChildren(...kids);
    }

    function render() {
      if (!currentPlan || !draft) {
        element.replaceChildren();
        element.hidden = true;
        return;
      }
      element.hidden = false;

      const header = h('header', { className: 'plan-setup-header' },
        h('div', { className: 'plan-setup-eyebrow', textContent: `Run a plan · v${draft.v}` }),
        h('h2', { textContent: draft.name || draft.rel || 'Untitled plan' }),
        draft.about ? h('p', { className: 'plan-setup-description', textContent: draft.about }) : null,
      );
      const meta = h('div', { className: 'plan-setup-meta' },
        h('span', { className: 'plan-setup-badge', textContent: `review: ${draft.review}` }),
        h('span', { className: 'plan-setup-badge', textContent: `${draft.order.length} step${draft.order.length === 1 ? '' : 's'}` }),
        draft.rel ? h('span', { className: 'plan-setup-badge', textContent: draft.rel }) : null,
      );
      header.append(meta);

      const tabBar = h('div', { className: 'plan-setup-tabs', attr: { role: 'tablist', 'aria-label': 'Plan setup sections' } });
      TABS.forEach(([id, label], idx) => {
        const selected = id === activeTab;
        const tab = h('button', {
          type: 'button',
          id: `plan-tab-${id}`,
          textContent: label,
          tabIndex: selected ? 0 : -1,
          attr: { role: 'tab', 'aria-selected': String(selected), 'aria-controls': `plan-panel-${id}` },
        });
        tab.addEventListener('click', () => selectTab(id));
        tab.addEventListener('keydown', (ev) => {
          let nextIdx = -1;
          if (ev.key === 'ArrowRight') nextIdx = (idx + 1) % TABS.length;
          else if (ev.key === 'ArrowLeft') nextIdx = (idx + TABS.length - 1) % TABS.length;
          else if (ev.key === 'Home') nextIdx = 0;
          else if (ev.key === 'End') nextIdx = TABS.length - 1;
          if (nextIdx >= 0) {
            ev.preventDefault?.();
            selectTab(TABS[nextIdx][0]);
          }
        });
        tabBar.append(tab);
      });

      summaryBox = h('section', { id: 'plan-setup-summary' });
      element.replaceChildren(
        header,
        tabBar,
        renderVariablesTab(),
        renderStepsTab(),
        renderDependenciesTab(),
        renderPresetsTab(),
        summaryBox,
      );
      renderSummary();
    }

    function open(plan, state) {
      currentPlan = clone(plan);
      draft = createDraft(currentPlan);
      originalDraft = clone(draft);
      hostState = isObj(state) ? state : {};
      previewData = null;
      previewError = '';
      history = [];
      presetNotice = '';
      activeTab = 'variables';
      render();
    }

    function setPreview(preview, error) {
      previewData = isObj(preview) ? clone(preview) : null;
      previewError = typeof error === 'string' && error.trim() ? error.trim() : '';
      if (draft && previewData?.digest) draft.approvedDigest = previewData.digest;
      if (currentPlan && draft) render();
    }

    function setPresets(presets) {
      presetList = Array.isArray(presets) ? clone(presets.filter((p) => isObj(p) && p.id && p.name)) : [];
      if (currentPlan && draft) render();
    }

    function close() {
      currentPlan = null;
      draft = null;
      originalDraft = null;
      previewData = null;
      previewError = '';
      history = [];
      element.hidden = true;
      element.replaceChildren();
    }

    return {
      element,
      open,
      setPreview,
      setPresets,
      selectTab,
      getDraft: () => (draft ? clone(draft) : null),
      close,
    };
  }

  const api = {
    TABS,
    RUNTIME_FIELDS,
    DEFAULT_DELEGATION,
    createDraft,
    validateDraft,
    detectCyclesAndOrder,
    layoutDagSvg,
    editDependency,
    capturePreset,
    applyPreset,
    presetDiff,
    buildPlanRunMessage,
    renderDagSvg,
    createPlanSetup,
  };

  function resolvePlanInput(planFile) {
    if (isObj(planFile) && Array.isArray(planFile.steps)) {
      return { plan: planFile, state: null, presets: null };
    }
    if (isObj(planFile) && isObj(planFile.plan)) {
      const plan = planFile.file && !planFile.plan.rel ? { ...planFile.plan, rel: planFile.file } : planFile.plan;
      return {
        plan,
        state: isObj(planFile.state) ? planFile.state : null,
        presets: Array.isArray(planFile.presets) ? planFile.presets : null,
      };
    }
    return { plan: null, state: null, presets: null };
  }

  if (typeof module === 'object' && module.exports) {
    module.exports = api;
    return;
  }

  root.BoardPlanSetup = api;
  if (
    typeof document !== 'undefined'
    && typeof el === 'function'
    && typeof openDialog === 'function'
    && typeof send === 'function'
  ) {
    const dlg = el('dialog', { className: 'vs ea-dialog plan-setup-dialog', ariaLabel: 'Run a plan' });
    const ctrl = createPlanSetup({
      doc: document,
      send: (msg) => {
        if (!isObj(msg) || !msg.type) return;
        const { type, ...rest } = msg;
        send(type, rest);
      },
      onCancel: () => { if (dlg.open && typeof dlg.close === 'function') dlg.close(); },
    });
    const closeBtn = typeof iconButton === 'function'
      ? iconButton('Close', 'x', () => { ctrl.close(); if (dlg.open && typeof dlg.close === 'function') dlg.close(); })
      : (typeof button === 'function'
        ? button('Close', () => { ctrl.close(); if (dlg.open && typeof dlg.close === 'function') dlg.close(); }, '', 'b-ghost')
        : makeEl(document, 'button', { type: 'button', textContent: 'Close' }));
    if (typeof iconButton !== 'function' && typeof button !== 'function') {
      closeBtn.addEventListener('click', () => { ctrl.close(); if (dlg.open && typeof dlg.close === 'function') dlg.close(); });
    }
    dlg.append(
      el('header', { className: 'row' }, el('h3', { textContent: 'Run a plan' }), el('span', { className: 'sp' }), closeBtn),
      ctrl.element,
    );
    dlg.addEventListener('close', () => ctrl.close());
    root.BoardPlanSetup.controller = ctrl;
    root.BoardPlanSetup.dialog = dlg;
    root.BoardPlanSetup.open = (planFile, hostOpts) => {
      const resolved = resolvePlanInput(planFile);
      if (resolved.presets) ctrl.setPresets(resolved.presets);
      if (!resolved.plan) return;
      const boardState = isObj(hostOpts)
        ? hostOpts
        : (resolved.state || (typeof state === 'object' && state ? { accounts: state.accounts || [] } : {}));
      ctrl.open(resolved.plan, boardState);
      openDialog(dlg);
    };
    root.BoardPlanSetup.setPreview = (preview, error) => ctrl.setPreview(preview, error);
    root.BoardPlanSetup.setPresets = (presets) => ctrl.setPresets(presets);
  }
})(typeof globalThis !== 'undefined' ? globalThis : this);
