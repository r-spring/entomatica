// Entomatica board page, tabbed "Run a plan" setup UI (F116).
//
// Provides pure state, validation, preset, and SVG DAG layout helpers (exported via CommonJS
// `module.exports` for Node tests and `window.BoardPlanSetup` in the browser), plus a safe DOM
// tabbed setup view (`Setup`, `Steps`, `Order`, `Presets`) that never uses innerHTML. It sends the
// editor what the person chose, over what the plan says: the agent, account, model, effort and
// permission for every step or for one, the values, the order and what waits for what. The command
// checks all of it again (src/plans.rs, Setup). Nothing is queued before Run plan is pressed and
// confirmed, and nothing is started. Opened with no plan, it asks the editor for the list of them.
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
// `textContent` with zero `innerHTML`; a click outside closes the dialog until the plan is changed; the
// agent is one of the choices, what the plan says is shown in each menu and sent only when changed,
// and the preview lists the tasks. The board has its own number of slots, so there is none here.
(function (root) {
  'use strict';

  const SVG_NS = 'http://www.w3.org/2000/svg';
  const TABS = [
    ['variables', 'Setup'],
    ['steps', 'Steps'],
    ['dependencies', 'Order'],
    ['presets', 'Presets'],
  ];
  const RUNTIME_FIELDS = ['provider', 'account', 'model', 'effort', 'permission'];
  const FIELD_LABELS = { provider: 'Agent', account: 'Account', model: 'Model', effort: 'Effort', permission: 'Permissions' };
  const STEP_ID_RE = /^[a-z0-9][a-z0-9-]{0,29}$/;
  const CONTROL_RE = /[\x00-\x08\x0b\x0c\x0e-\x1f\x7f]/;
  const NEWLINE_RE = /[\r\n]/;

  const VAR_CAP = 2000;
  const MAX_EACH = 20;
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

  // An account chosen to be '' is this computer's own sign-in, so it counts as a choice.
  const chose = (src, k) => isObj(src) && typeof src[k] === 'string' && (src[k].trim() !== '' || k === 'account');

  function pickRuntime(src) {
    const out = {};
    for (const k of RUNTIME_FIELDS) if (chose(src, k)) out[k] = src[k].trim();
    return out;
  }

  /**
   * The settings one step's tasks start with, by the rule of `settle` in src/plans.rs: the person's
   * choice for the step, what the plan gives the step, the person's choice for every step, then what
   * the plan gives every step. An account, a model or an effort meant for another agent is passed over.
   */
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
      // Only what the person changes. What the plan says is shown beside it (settle).
      defaults: {},
      vars,
      inputs,
      order: steps.map((s) => s.id),
      dependencies,
      steps: Object.fromEntries(steps.map((s) => [s.id, {}])),
      stepMeta: steps,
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
    const analysis = detectCyclesAndOrder(ordered, deps, plan.resources, plan.max_running);
    if (!analysis.ok) {
      errors.push(`Steps wait for each other in a circle: ${analysis.cycle.join(' -> ')}.`);
    }

    return {
      ok: errors.length === 0,
      errors,
      // The steps that have no agent yet. The plan can be previewed without, and not run.
      noAgent: steps.filter((s) => isObj(s) && !settle(plan, draft, s).provider).map((s) => s.id),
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
          changes.push(`${prefix}${key}: ${prev || 'as the plan says'} -> ${curr || 'as the plan says'}`);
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
   * What the editor is sent for Preview plan (`planPreview`) and Run plan (`planRun`): the plan's
   * file, its hash when the window opened, the preview's digest, and the setup the command takes
   * (src/plans.rs, Setup). The order and what a step waits for are there only when changed.
   */
  function buildPlanMessage(type, plan, draft, options) {
    const opts = isObj(options) ? options : {};
    const check = validateDraft(plan, draft);
    if (!check.ok) return { ok: false, errors: check.errors };
    if (type === 'planRun' && check.noAgent.length) return { ok: false, errors: [noAgentText(plan, check.noAgent)] };
    const picked = capturePreset(draft);
    const given = (Array.isArray(plan.steps) ? plan.steps : []).map((s) => [s.id, Array.isArray(s.after) ? s.after : []]);
    const same = (a, b) => a.length === b.length && a.every((x, i) => x === b[i]);
    const order = Array.isArray(draft.order) && !same(draft.order, given.map(([id]) => id)) ? [...draft.order] : [];
    const after = {};
    for (const [id, was] of given) {
      const now = draft.dependencies?.[id];
      if (Array.isArray(now) && !same([...now].sort(), [...was].sort())) after[id] = [...now];
    }
    return {
      ok: true,
      message: {
        type,
        file: draft.rel || plan.rel || '',
        hash: opts.hash || null,
        ...(type === 'planRun' ? { digest: opts.digest || null } : {}),
        values: clone((plan.v === 2 ? draft.inputs : draft.vars) || {}),
        defaults: picked.defaults,
        steps: picked.steps,
        order,
        after,
      },
    };
  }
  function noAgentText(plan, ids) {
    return ids.length === (plan.steps || []).length ? 'Choose an agent.' : `Choose an agent for ${ids.join(', ')}.`;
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
        ? `The steps, which wait for each other in a circle: ${layout.cycle.join(' -> ')}`
        : `What each of the ${layout.nodes.length} steps waits for`,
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
      if (n.mayOpen) tags.push('may open tasks');
      if (n.inCycle) tags.push('waits in a circle');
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
    const plural = (n, word) => `${n} ${word}${n === 1 ? '' : 's'}`;

    const element = h('section', {
      className: 'plan-setup',
      hidden: true,
      tabIndex: -1,
      attr: { 'aria-label': 'Run a plan setup' },
    });

    let currentPlan = null;
    let draft = null;
    let originalDraft = null;
    let source = { file: '', hash: '' };
    let hostState = {};
    let previewData = null;
    let previewError = '';
    let previewing = ''; // '', 'asked', or 'stale' when something changed before the answer came
    let running = false;
    let presetList = [];
    let history = [];
    let activeTab = 'variables';
    let presetNotice = '';
    let settingRows = []; // each group of the five menus on screen, brought up to date in place
    const openSteps = new Set();

    // ---- The agent, account, model, effort and permission menus ----
    // `state.providers` lists the agents and `state.choices(agent, model)` what one offers, both as
    // [value, name] pairs; lists that hold for every agent can be given instead.
    const LISTS = { provider: 'providers', account: 'accounts', model: 'models', effort: 'efforts', permission: 'permissions' };
    let offered = new Map(); // what each agent and model offers, read once for one drawing
    function choicesOf(field, agent, model) {
      const key = `${agent}\n${model}`;
      if (!offered.has(key)) offered.set(key, { ...hostState, ...(typeof hostState.choices === 'function' ? hostState.choices(agent, model) : null) });
      const list = offered.get(key)[LISTS[field]];
      return (Array.isArray(list) ? list : []).map((c) => (Array.isArray(c) ? c : [c, c])).filter(([v]) => v !== '');
    }
    const nameOf = (field, value, agent, model) => choicesOf(field, agent, model).find(([v]) => v === value)?.[1]
      || (field === 'model' && typeof hostState.modelName === 'function' && hostState.modelName(agent, value)) || value;
    const NOTHING = { provider: 'Choose an agent', account: 'This computer’s sign-in', model: 'Its own default', effort: 'Its own default', permission: 'Its own default' };
    const OWN = '\u0001own'; // this computer's own sign-in, when the plan names another

    function settingsLine(s) {
      if (!s.provider) return 'No agent yet';
      return RUNTIME_FIELDS.filter((k) => s[k]).map((k) => (k === 'account' ? s[k] : nameOf(k, s[k], s.provider, s.model))).join(' · ');
    }

    // The five menus for every step (`step` null) or for one. An empty choice follows what is said
    // beside it: the plan, or for a step what is set for every step.
    function settingsRow(step) {
      const target = () => (step ? draft.steps[step.id] || (draft.steps[step.id] = {}) : draft.defaults);
      // What the settings are with none of these menus changed, but perhaps the agent.
      const without = (provider) => {
        const kept = provider ? { provider } : {};
        return step ? settle(currentPlan, draft, step, kept) : settle(currentPlan, { defaults: kept }, null, null);
      };
      const boxes = {}, drawn = {};
      const grid = h('div', { className: 'plan-setup-grid plan-setup-agent' });
      for (const field of RUNTIME_FIELDS) {
        const sel = h('select', { attr: { 'aria-label': step ? `${FIELD_LABELS[field]} (${step.id})` : FIELD_LABELS[field] } });
        sel.addEventListener('change', () => {
          updateField(() => {
            const picked = target();
            if (sel.value === '') delete picked[field];
            else picked[field] = sel.value === OWN ? '' : sel.value;
            // Another agent has accounts, models and efforts of its own.
            if (field === 'provider') for (const k of ['account', 'model', 'effort']) delete picked[k];
          });
        });
        boxes[field] = sel;
        grid.append(h('label', { className: 'plan-setup-field' }, h('span', { textContent: FIELD_LABELS[field] }), sel));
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
            boxes[field].replaceChildren(...items.map(([v, t]) => h('option', { value: v, textContent: t })));
            boxes[field].value = value;
            boxes[field].title = items.find(([v]) => v === value)[1];
          }
          boxes[field].disabled = field !== 'provider' && !now.provider;
        }
        if (summary) summary.textContent = settingsLine(now);
      }
      const row = { grid, summary, sync };
      settingRows.push(row);
      sync();
      return row;
    }
    function syncSettings() {
      offered = new Map();
      if (currentPlan && draft) for (const row of settingRows) row.sync();
    }

    function selectTab(tabId) {
      if (!TABS.some(([id]) => id === tabId)) return;
      activeTab = tabId;
      render();
    }

    function forgetPreview() {
      if (previewing) previewing = 'stale';
      previewError = '';
      previewData = null;
    }

    // A change typed or picked in a control, which keeps the focus.
    function updateField(fn) {
      fn();
      forgetPreview();
      syncSettings();
      renderPreview();
      renderSummary();
    }

    function mutateDraft(fn, recordHistory) {
      if (recordHistory) history.push(clone(draft));
      fn();
      // Changed by a button, not by typing: a click outside no longer closes it (core.js, openDialog).
      element.closest?.('dialog')?.setAttribute('closedby', 'closerequest');
      forgetPreview();
      render();
    }

    function renderVariablesTab() {
      const panel = h('div', {
        id: 'plan-panel-variables',
        className: 'plan-setup-panel',
        hidden: activeTab !== 'variables',
        attr: { role: 'tabpanel', 'aria-labelledby': 'plan-tab-variables' },
      });
      panel.append(h('section', { className: 'plan-setup-section' },
        h('h3', { textContent: 'For every step' }),
        settingsRow(null).grid,
        h('p', { className: 'plan-setup-note', textContent: 'What the plan gives a step of its own stays, unless you change that step in Steps.' }),
      ));

      const v2 = draft.v === 2;
      const entries = Object.entries((v2 ? currentPlan.inputs : currentPlan.vars) || {});
      const varSec = h('section', { className: 'plan-setup-section' }, h('h3', { textContent: 'Its values' }));
      for (const [k, def] of entries) {
        const list = v2 && def?.type === 'list';
        const kept = v2 ? draft.inputs : draft.vars;
        const box = h(list ? 'textarea' : 'input', {
          ...(list ? { placeholder: 'One item per line' } : { type: 'text' }),
          value: list ? (Array.isArray(kept[k]) ? kept[k].join('\n') : '') : (typeof kept[k] === 'string' ? kept[k] : ''),
          attr: { 'aria-label': k, 'data-value': k },
        });
        box.addEventListener('input', () => updateField(() => {
          kept[k] = list ? box.value.split(/\r?\n/).map((s) => s.trim()).filter(Boolean) : box.value;
        }));
        varSec.append(h('label', { className: 'plan-setup-field' }, h('span', { textContent: k + (v2 && def?.required ? ' (needed)' : '') }), box));
      }
      if (entries.length) panel.append(varSec);
      return panel;
    }

    function renderStepsTab() {
      const panel = h('div', {
        id: 'plan-panel-steps',
        className: 'plan-setup-panel',
        hidden: activeTab !== 'steps',
        attr: { role: 'tabpanel', 'aria-labelledby': 'plan-tab-steps' },
      });
      const list = h('ol', { className: 'plan-setup-step-list' });
      for (const s of orderedSteps(currentPlan, draft)) {
        const badges = h('div', { className: 'plan-setup-step-badges' });
        if (s.each) badges.append(h('span', { className: 'plan-setup-badge', textContent: `One task for each of ${s.each}` }));
        for (const c of s.checks || []) badges.append(h('span', { className: 'plan-setup-badge', textContent: `Check: ${c}` }));
        if (s.may_open) {
          const d = s.delegation || DEFAULT_DELEGATION;
          badges.append(h('span', {
            className: 'plan-setup-badge is-open',
            textContent: 'May open tasks',
            title: `${d.open} open at once, ${d.total} in all, ${plural(d.depth, 'level')} deep, ${d.running} running at once`,
          }));
        }
        const row = settingsRow(s);
        const settings = h('details', { open: openSteps.has(s.id) }, row.summary, row.grid);
        settings.addEventListener('toggle', () => { openSteps[settings.open ? 'add' : 'delete'](s.id); });
        list.append(h('li', { className: 'plan-setup-step-card', data: { step: s.id } },
          h('div', { className: 'plan-setup-step-head' }, h('strong', { textContent: `${s.id}: ${s.title}` }), badges),
          settings,
          s.goal ? h('details', {}, h('summary', { textContent: 'Goal' }), h('p', { className: 'plan-setup-text', textContent: s.goal })) : null,
        ));
      }
      panel.append(h('section', { className: 'plan-setup-section' }, list));
      return panel;
    }

    function renderDependenciesTab() {
      const panel = h('div', {
        id: 'plan-panel-dependencies',
        className: 'plan-setup-panel',
        hidden: activeTab !== 'dependencies',
        attr: { role: 'tabpanel', 'aria-labelledby': 'plan-tab-dependencies' },
      });
      const sec = h('section', { className: 'plan-setup-section' });
      // What waits for what, and nothing else: how many run at once is the board's own number.
      const steps = orderedSteps(currentPlan, draft).map(({ resources, ...s }) => s);
      const layout = layoutDagSvg(steps, draft.dependencies, { maxRunning: Math.max(1, steps.length) });
      sec.append(h('div', { className: 'plan-setup-dag-wrap' }, renderDagSvg(doc, layout)));

      const undoBtn = h('button', { type: 'button', textContent: 'Undo', disabled: !history.length });
      undoBtn.addEventListener('click', () => {
        if (!history.length) return;
        draft = history.pop();
        forgetPreview();
        render();
      });
      const resetBtn = h('button', { type: 'button', textContent: 'As the plan says', disabled: !history.length });
      resetBtn.addEventListener('click', () => mutateDraft(() => {
        history = [];
        draft.order = [...originalDraft.order];
        draft.dependencies = clone(originalDraft.dependencies);
      }));
      sec.append(h('div', { className: 'plan-setup-actions' }, undoBtn, resetBtn));

      const list = h('ol', { className: 'plan-setup-step-list' });
      const allIds = steps.map((s) => s.id);
      steps.forEach((s, index) => {
        const up = h('button', { type: 'button', textContent: 'Up', disabled: index === 0, attr: { 'aria-label': `Move ${s.id} up` } });
        up.addEventListener('click', () => mutateDraft(() => { draft = editDependency(draft, { type: 'move', id: s.id, direction: -1 }); }, true));
        const down = h('button', { type: 'button', textContent: 'Down', disabled: index === steps.length - 1, attr: { 'aria-label': `Move ${s.id} down` } });
        down.addEventListener('click', () => mutateDraft(() => { draft = editDependency(draft, { type: 'move', id: s.id, direction: 1 }); }, true));

        const deps = draft.dependencies[s.id] || [];
        const chips = h('ul', { className: 'plan-setup-dep-chips' });
        for (const depId of deps) {
          const rm = h('button', { type: 'button', textContent: '×', attr: { 'aria-label': `${s.id} no longer waits for ${depId}` } });
          rm.addEventListener('click', () => mutateDraft(() => { draft = editDependency(draft, { type: 'removeDependency', id: s.id, dependency: depId }); }, true));
          chips.append(h('li', { className: 'plan-setup-dep-chip' }, h('span', { textContent: `Waits for ${depId}` }), rm));
        }
        const available = allIds.filter((id) => id !== s.id && !deps.includes(id));
        const sel = h('select', { disabled: !available.length, attr: { 'aria-label': `Another step ${s.id} waits for` } },
          ...(available.length ? available.map((id) => h('option', { value: id, textContent: id })) : [h('option', { value: '', textContent: 'No more steps' })]));
        const addBtn = h('button', { type: 'button', textContent: 'Wait for it', disabled: !available.length });
        addBtn.addEventListener('click', () => {
          if (!sel.value) return;
          mutateDraft(() => { draft = editDependency(draft, { type: 'addDependency', id: s.id, dependency: sel.value }); }, true);
        });
        list.append(h('li', { className: 'plan-setup-step-card', data: { step: s.id } },
          h('div', { className: 'plan-setup-step-head' }, h('strong', { textContent: `${s.id}: ${s.title}` }), h('div', { className: 'plan-setup-step-badges' }, up, down)),
          deps.length ? chips : null,
          h('div', { className: 'plan-setup-dep-controls' }, sel, addBtn)));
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
        h('p', { className: 'plan-setup-note', textContent: 'Keep these agents, accounts, models, efforts and permissions for another run. The values are not kept.' }),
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
        presetNotice = `Applied preset "${chosen.name}".`;
        mutateDraft(() => { draft = applyPreset(draft, chosen.settings); }, true);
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

    // The tasks a run would add, as the command worked them out, and the files of a v2 plan it keeps.
    let previewBox = null;
    function renderPreview() {
      if (!previewBox) return;
      const specs = Array.isArray(previewData?.specs) ? previewData.specs : [];
      const order = Array.isArray(previewData?.order) ? previewData.order : specs.map((s) => s.key);
      const byKey = new Map(specs.map((s) => [s.key, s]));
      const tasks = order.map((key) => byKey.get(key)).filter(Boolean);
      const kids = [];
      if (tasks.length) {
        kids.push(h('h3', { textContent: `${plural(tasks.length, 'task')} it adds` }), h('ol', { className: 'plan-setup-tasks' }, ...tasks.map((s) => {
          const waits = (s.after || []).map((key) => byKey.get(key)?.title || key);
          return h('li', {}, h('details', {},
            h('summary', {}, h('strong', { textContent: s.title }), h('span', { className: 'plan-setup-note', textContent: ` ${settingsLine(s)}${waits.length ? ` · after ${waits.join(', ')}` : ''}` })),
            h('p', { className: 'plan-setup-text', textContent: s.prompt || '' })));
        })));
      }
      const files = Array.isArray(previewData?.inputs) ? previewData.inputs : [];
      if (files.length) {
        kids.push(h('ul', { className: 'plan-setup-inputs-status' }, ...files.map((f) => {
          const damaged = f.problem || f.snapshot === 'tampered' || f.snapshot === 'copy-missing';
          const changed = f.snapshot === 'changed' || f.snapshot === 'live-missing';
          return h('li', {
            className: damaged ? 'plan-setup-integrity-err' : changed ? 'plan-setup-integrity-warn' : 'plan-setup-integrity-ok',
            textContent: `${f.rel}: ${f.problem || (damaged ? 'the copy kept of it is damaged' : changed ? 'changed since it was approved; the copy kept then is used' : 'a copy is kept for its tasks')}`,
          });
        })));
      }
      previewBox.hidden = !kids.length;
      previewBox.replaceChildren(...kids);
    }

    // Made once for a drawing and brought up to date in place, so that its buttons keep the focus.
    let summaryBox = null, says = {};
    function makeSummary() {
      const previewBtn = h('button', { type: 'button', title: 'List the tasks it would add. Nothing is added yet.' });
      previewBtn.addEventListener('click', () => {
        const built = buildPlanMessage('planPreview', currentPlan, draft, { hash: source.hash });
        if (!built.ok) return;
        previewing = 'asked';
        sendMsg(built.message);
        renderSummary();
      });
      const runBtn = h('button', { type: 'button', className: 'primary', textContent: 'Run plan', title: 'Add its tasks to Queued, after you confirm. Nothing is started.' });
      runBtn.addEventListener('click', () => {
        const built = buildPlanMessage('planRun', currentPlan, draft, { hash: source.hash, digest: previewData?.digest });
        if (!built.ok || running) return;
        running = true;
        sendMsg(built.message);
        renderSummary();
      });
      const cancelBtn = h('button', { type: 'button', textContent: 'Cancel' });
      cancelBtn.addEventListener('click', () => {
        close();
        onCancel();
      });
      says = { previewBtn, runBtn, status: h('p', { attr: { role: 'status' } }), wrong: h('div') };
      return h('section', { id: 'plan-setup-summary' }, says.status, says.wrong, h('div', { className: 'plan-setup-actions' }, previewBtn, runBtn, cancelBtn));
    }
    function renderSummary() {
      if (!summaryBox || !currentPlan || !draft) return;
      const check = validateDraft(currentPlan, draft);
      const unread = (previewData?.inputs || []).some((f) => f.problem);
      const ready = check.ok && !check.noAgent.length;
      const { status, wrong, previewBtn, runBtn } = says;
      status.className = `plan-setup-status ${check.ok ? (ready ? 'is-ready' : '') : 'is-error'}`;
      status.textContent = running ? 'Adding its tasks…'
        : !check.ok ? `${plural(check.errors.length, 'thing')} to put right first`
        : !ready ? noAgentText(currentPlan, check.noAgent)
        : 'Ready. Its tasks go to Queued. Nothing is started.';
      wrong.replaceChildren(
        ...(check.ok ? [] : [h('ul', { className: 'plan-setup-error-list', attr: { role: 'alert' } }, ...check.errors.map((msg) => h('li', { textContent: msg })))]),
        ...(previewError ? [h('p', { className: 'plan-setup-error', attr: { role: 'alert' }, textContent: previewError })] : []),
      );
      previewBtn.textContent = previewing ? 'Reading…' : 'Preview plan';
      previewBtn.disabled = !check.ok || running || !!previewing;
      runBtn.disabled = !ready || unread || running;
    }

    function render() {
      if (!currentPlan || !draft) {
        element.replaceChildren();
        element.hidden = true;
        return;
      }
      element.hidden = false;

      const header = h('header', { className: 'plan-setup-header' },
        h('h2', { textContent: draft.name || draft.rel || 'Untitled plan' }),
        draft.about ? h('p', { className: 'plan-setup-description', textContent: draft.about }) : null,
        h('div', { className: 'plan-setup-meta' },
          h('span', { className: 'plan-setup-badge', textContent: plural(draft.order.length, 'step') }),
          draft.rel ? h('span', { className: 'plan-setup-badge', textContent: draft.rel }) : null),
      );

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
            doc.getElementById?.(`plan-tab-${TABS[nextIdx][0]}`)?.focus();
          }
        });
        tabBar.append(tab);
      });

      settingRows = [];
      offered = new Map();
      previewBox = h('section', { className: 'plan-setup-section plan-setup-preview', hidden: true });
      summaryBox = makeSummary();
      element.replaceChildren(
        header,
        tabBar,
        renderVariablesTab(),
        renderStepsTab(),
        renderDependenciesTab(),
        renderPresetsTab(),
        previewBox,
        summaryBox,
      );
      renderPreview();
      renderSummary();
    }

    /** `from`: { file, hash } of the plan as the editor read it. */
    function open(plan, state, from) {
      currentPlan = clone(plan);
      draft = createDraft(currentPlan);
      originalDraft = clone(draft);
      source = { file: from?.file || draft.rel, hash: from?.hash || '' };
      hostState = isObj(state) ? state : {};
      previewData = null;
      previewError = '';
      previewing = '';
      running = false;
      history = [];
      openSteps.clear();
      presetNotice = '';
      activeTab = 'variables';
      render();
    }

    function setPreview(preview, error) {
      const stale = previewing === 'stale';
      previewing = '';
      previewData = !stale && isObj(preview) ? clone(preview) : null;
      previewError = !stale && typeof error === 'string' && error.trim() ? error.trim() : '';
      if (currentPlan && draft) {
        renderPreview();
        renderSummary();
        if (!previewBox.hidden) previewBox.scrollIntoView?.({ block: 'center' });
      }
    }

    /** How a run ended: true when its tasks are queued, so there is nothing more to do here. */
    function setResult(result) {
      if (!currentPlan) return false;
      if (result?.ok) {
        if (result.file && result.file !== source.file) return false;
        close();
        return true;
      }
      running = false;
      renderSummary();
      return false;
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
      previewing = '';
      running = false;
      history = [];
      settingRows = [];
      element.hidden = true;
      element.replaceChildren();
    }

    return {
      element,
      open,
      setPreview,
      setResult,
      setPresets,
      selectTab,
      sync: syncSettings,
      getDraft: () => (draft ? clone(draft) : null),
      close,
    };
  }

  const api = {
    TABS,
    RUNTIME_FIELDS,
    DEFAULT_DELEGATION,
    createDraft,
    settle,
    validateDraft,
    detectCyclesAndOrder,
    layoutDagSvg,
    editDependency,
    capturePreset,
    applyPreset,
    presetDiff,
    buildPlanMessage,
    renderDagSvg,
    createPlanSetup,
  };

  // What the editor posts: { file, plan, presets, hash }. Nothing when there is no plan in it.
  function resolvePlanInput(message) {
    if (!isObj(message) || !isObj(message.plan)) return null;
    const file = typeof message.file === 'string' ? message.file : '';
    return {
      plan: { ...message.plan, rel: file },
      from: { file, hash: typeof message.hash === 'string' ? message.hash : '' },
      presets: Array.isArray(message.presets) ? message.presets : null,
    };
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
    // The agents and what each offers, from what the page has: the same lists as New task's menus.
    const pageChoices = () => ({
      providers: typeof AGENT_PROVIDERS === 'object' ? AGENT_PROVIDERS : [],
      modelName: (agent, model) => (typeof modelName === 'function' ? modelName({ provider: agent, model }) : model),
      choices: (agent, model) => {
        const listed = typeof listedModels === 'function' ? listedModels(agent)?.choices : null;
        const models = (listed?.length ? listed : (typeof FALLBACK_MODEL_CHOICES === 'object' && FALLBACK_MODEL_CHOICES[agent]) || [])
          .filter((c) => c && typeof c.value === 'string' && !c.hidden);
        const efforts = models.find((c) => c.value === model)?.efforts || (typeof agentRow === 'function' && agentRow(agent)?.efforts) || Object.keys(typeof EFFORT_NAMES === 'object' ? EFFORT_NAMES : {});
        return {
          accounts: typeof usageOn === 'function' && usageOn() ? signInChoices(agent) : (state?.accounts || []).filter((a) => a.provider === agent).map((a) => a.name),
          models: models.map((c) => [c.value, c.label || c.value]),
          efforts: efforts.map((e) => [e, typeof effortName === 'function' ? effortName(agent, e) : e]),
          permissions: typeof permissionItems === 'function' ? permissionItems(agent) : [],
        };
      },
    });
    const dlg = el('dialog', { className: 'vs ea-dialog plan-setup-dialog', ariaLabel: 'Run a plan' });
    // An agent whose models were never listed, or a day ago, is asked for them, as New task does.
    const wanted = new Set();
    const ctrl = createPlanSetup({
      doc: document,
      send: (msg) => {
        if (!isObj(msg) || !msg.type) return;
        const { type, ...rest } = msg;
        send(type, rest);
      },
      wantModels: (provider) => {
        if (wanted.has(provider)) return;
        wanted.add(provider);
        send('modelsWanted', { provider });
      },
      onCancel: () => { if (dlg.open && typeof dlg.close === 'function') dlg.close(); },
    });
    const shut = () => { ctrl.close(); if (dlg.open && typeof dlg.close === 'function') dlg.close(); };
    const closeBtn = typeof iconButton === 'function' ? iconButton('Close', 'x', shut) : makeEl(document, 'button', { type: 'button', textContent: 'Close', onclick: shut });
    dlg.append(
      el('header', { className: 'row' }, el('h3', { textContent: 'Run a plan' }), el('span', { className: 'sp' }), closeBtn),
      ctrl.element,
    );
    dlg.addEventListener('close', () => {
      if (typeof liveModelMenus === 'object') liveModelMenus.delete(ctrl);
      ctrl.close();
    });
    root.BoardPlanSetup.controller = ctrl;
    root.BoardPlanSetup.dialog = dlg;
    // With no plan: the editor lists the project's plans, and the one picked comes back here.
    root.BoardPlanSetup.open = (message) => {
      const resolved = resolvePlanInput(message);
      if (!resolved) return send('planPick', {});
      if (resolved.presets) ctrl.setPresets(resolved.presets);
      wanted.clear();
      ctrl.open(resolved.plan, pageChoices(), resolved.from);
      if (typeof liveModelMenus === 'object') liveModelMenus.add(ctrl);
      openDialog(dlg);
    };
    root.BoardPlanSetup.setPreview = (preview, error) => ctrl.setPreview(preview, error);
    root.BoardPlanSetup.setPresets = (presets) => ctrl.setPresets(presets);
    root.BoardPlanSetup.setResult = (result) => { if (ctrl.setResult(result)) shut(); };
  }
})(typeof globalThis !== 'undefined' ? globalThis : this);
