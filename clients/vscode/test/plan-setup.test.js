'use strict';
// Focused unit tests for F116 (clients/vscode/media/board/plan-setup.js).
// Zero VS Code windows, zero network calls; verifies pure state/validation/SVG-layout/preset
// helpers and safe DOM rendering (throws immediately if innerHTML/outerHTML/insertAdjacentHTML
// is ever touched).

const { test } = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');
const planSetup = require('../media/board/plan-setup.js');

// Minimal safe mock DOM that explicitly forbids innerHTML / outerHTML / insertAdjacentHTML.
function createMockDocument() {
  class MockNode {
    constructor(tag, ns = null) {
      this.tagName = String(tag).toUpperCase();
      this.namespaceURI = ns;
      this.attrs = new Map();
      this.dataset = {};
      this.children = [];
      this.listeners = new Map();
      this._textContent = '';
      this.className = '';
      this.hidden = false;
      this.disabled = false;
      this.value = '';
      this.id = '';
      this.type = '';
      this.tabIndex = 0;
    }
    set innerHTML(_v) { throw new Error('FORBIDDEN: innerHTML must never be used'); }
    set outerHTML(_v) { throw new Error('FORBIDDEN: outerHTML must never be used'); }
    insertAdjacentHTML() { throw new Error('FORBIDDEN: insertAdjacentHTML must never be used'); }
    get textContent() {
      if (this.children.length === 0) return this._textContent;
      return this._textContent + this.children.map((c) => c.textContent).join('');
    }
    set textContent(v) {
      this.children = [];
      this._textContent = String(v ?? '');
    }
    setAttribute(k, v) {
      this.attrs.set(k, String(v));
      if (k === 'id') this.id = String(v);
      if (k === 'class') this.className = String(v);
    }
    getAttribute(k) {
      if (k === 'id' && this.id) return this.id;
      if (k === 'class' && this.className) return this.className;
      return this.attrs.has(k) ? this.attrs.get(k) : null;
    }
    append(...items) {
      for (const item of items) {
        if (item == null || item === false) continue;
        this.children.push(typeof item === 'string' ? Object.assign(new MockNode('#text'), { _textContent: item }) : item);
      }
    }
    replaceChildren(...items) {
      this.children = [];
      this._textContent = '';
      this.append(...items);
    }
    addEventListener(type, fn) {
      if (!this.listeners.has(type)) this.listeners.set(type, []);
      this.listeners.get(type).push(fn);
    }
    dispatch(type, event = {}) {
      for (const fn of this.listeners.get(type) || []) fn(event);
    }
    findAll(pred) {
      const out = [];
      const walk = (n) => {
        if (pred(n)) out.push(n);
        for (const c of n.children) walk(c);
      };
      walk(this);
      return out;
    }
    find(pred) {
      return this.findAll(pred)[0] || null;
    }
  }
  return {
    createElement: (tag) => new MockNode(tag, null),
    createElementNS: (ns, tag) => new MockNode(tag, ns),
  };
}

const sampleV2Plan = {
  v: 2,
  rel: 'shared/release.plan.json',
  name: 'Release Wave 3',
  about: 'Build and verify wave 3 modules',
  review: 'checks',
  reusable: true,
  provider: 'claude',
  permission: 'edits',
  max_running: 2,
  resources: { gpu: 1, build: 2 },
  inputs: {
    target: { type: 'text', required: true, default: 'engine' },
    modules: { type: 'list', required: true, default: ['plans', 'dag'] },
  },
  steps: [
    { id: 'prep', title: 'Prepare', goal: 'Prep repo', checks: ['lint'], resources: ['build'] },
    {
      id: 'coord',
      title: 'Coordinate',
      goal: 'Fan out sub-tasks',
      after: ['prep'],
      checks: ['unit'],
      resources: ['gpu'],
      may_open: true,
      delegation: { open: 4, total: 20, depth: 3, running: 2 },
    },
    { id: 'verify', title: 'Verify', goal: 'Run full check', after: ['coord'], checks: ['unit'], resources: ['build'] },
  ],
};

test('createDraft, validateDraft (v1/v2, may_open ceilings, cycles) and buildPlanMessage', () => {
  const draft = planSetup.createDraft(sampleV2Plan);
  const res = planSetup.validateDraft(sampleV2Plan, draft);
  assert.equal(res.ok, true);
  assert.deepEqual(res.topoOrder, ['prep', 'coord', 'verify']);
  assert.deepEqual(res.waves, [['prep'], ['coord'], ['verify']]);

  // Missing required v2 input fails validation.
  const missingInput = planSetup.createDraft(sampleV2Plan);
  missingInput.inputs.target = '   ';
  const badInput = planSetup.validateDraft(sampleV2Plan, missingInput);
  assert.equal(badInput.ok, false);
  assert.ok(badInput.errors.some((e) => e.includes('Required input "target"')));

  // may_open depth > 8 refused.
  const deepPlan = JSON.parse(JSON.stringify(sampleV2Plan));
  deepPlan.steps[1].delegation.depth = 9;
  const badDepth = planSetup.validateDraft(deepPlan, planSetup.createDraft(deepPlan));
  assert.equal(badDepth.ok, false);
  assert.ok(badDepth.errors.some((e) => e.includes('delegation.depth')));

  // Adding a cycle via editDependency fails validation clearly.
  const cyclicDraft = planSetup.editDependency(draft, { type: 'addDependency', id: 'prep', dependency: 'verify' });
  const cycRes = planSetup.validateDraft(sampleV2Plan, cyclicDraft);
  assert.equal(cycRes.ok, false);
  assert.ok(cycRes.errors.some((e) => e.includes('in a circle')));

  // A draft that cannot run is refused. Of one that can, only what the person changed is sent.
  assert.equal(planSetup.buildPlanMessage('planRun', sampleV2Plan, cyclicDraft).ok, false);
  const changed = planSetup.editDependency(draft, { type: 'move', id: 'verify', direction: -1 });
  changed.defaults = { provider: 'codex', account: '', effort: 'high' };
  changed.steps.coord = { model: 'opus' };
  changed.dependencies.verify = ['prep'];
  const built = planSetup.buildPlanMessage('planRun', sampleV2Plan, changed, { hash: 'h1', digest: 'abc123' });
  assert.deepEqual(built.message, {
    type: 'planRun', file: 'shared/release.plan.json', hash: 'h1', digest: 'abc123',
    values: { target: 'engine', modules: ['plans', 'dag'] },
    defaults: { provider: 'codex', account: '', effort: 'high' },
    steps: { coord: { model: 'opus' } },
    order: ['prep', 'verify', 'coord'],
    after: { verify: ['prep'] },
  });
});

test('a step runs on what was chosen for it, then the plan’s own word, then the choice for every step', () => {
  const plan = { v: 1, name: 'P', provider: 'claude', model: 'opus', steps: [{ id: 'a', model: 'haiku' }, { id: 'b', provider: 'codex', model: 'sol' }, { id: 'c' }] };
  const draft = { defaults: { account: 'work', effort: 'high' }, steps: { a: { effort: 'low' } } };
  const at = (i) => planSetup.settle(plan, draft, plan.steps[i]);
  assert.deepEqual(at(0), { provider: 'claude', account: 'work', model: 'haiku', effort: 'low', permission: '' });
  // Nothing meant for Claude goes to Codex.
  assert.deepEqual(at(1), { provider: 'codex', account: '', model: 'sol', effort: '', permission: '' });
  assert.deepEqual(at(2), { provider: 'claude', account: 'work', model: 'opus', effort: 'high', permission: '' });
});

test('layoutDagSvg computes layered coordinates, resource waves, and graceful cycle layout', () => {
  const steps = [
    { id: 'a', title: 'Step A', resources: ['gpu'] },
    { id: 'b', title: 'Step B', resources: ['gpu'] },
    { id: 'c', title: 'Step C', after: ['a', 'b'], may_open: true },
  ];
  const deps = { a: [], b: [], c: ['a', 'b'] };
  const layout = planSetup.layoutDagSvg(steps, deps, { resources: { gpu: 1 }, maxRunning: 3 });

  assert.equal(layout.hasCycle, false);
  assert.deepEqual(layout.order, ['a', 'b', 'c']);
  // Exclusive gpu lock splits a and b into separate waves even though they share DAG column 0.
  assert.deepEqual(layout.waves, [['a'], ['b'], ['c']]);
  assert.equal(layout.nodes.length, 3);
  assert.equal(layout.edges.length, 2);
  const nodeA = layout.nodes.find((n) => n.id === 'a');
  const nodeC = layout.nodes.find((n) => n.id === 'c');
  assert.equal(nodeA.col, 0);
  assert.equal(nodeC.col, 1);
  assert.ok(nodeC.x > nodeA.x + nodeA.width);
  assert.equal(nodeC.mayOpen, true);
  assert.ok(layout.edges.every((e) => e.path.startsWith('M ') && !e.inCycle));

  // Cycle layout stays finite and flags cycle nodes + edges.
  const cycLayout = planSetup.layoutDagSvg(steps, { a: ['c'], b: [], c: ['a'] });
  assert.equal(cycLayout.hasCycle, true);
  assert.equal(cycLayout.nodes.length, 3);
  assert.equal(cycLayout.nodes.find((n) => n.id === 'a').inCycle, true);
  assert.equal(cycLayout.nodes.find((n) => n.id === 'b').inCycle, false);
  assert.ok(cycLayout.edges.some((e) => e.inCycle));
});

test('capturePreset and applyPreset keep execution settings only (never vars/inputs/credentials)', () => {
  const draft = planSetup.createDraft(sampleV2Plan);
  draft.defaults = { account: 'alice', model: 'opus', effort: 'high', permission: 'edits' };
  draft.steps.coord = { model: 'sonnet' };
  draft.inputs.target = 'SECRET_VALUE';

  const preset = planSetup.capturePreset(draft);
  assert.deepEqual(preset, {
    defaults: { account: 'alice', model: 'opus', effort: 'high', permission: 'edits' },
    steps: { coord: { model: 'sonnet' } },
  });
  assert.equal(JSON.stringify(preset).includes('SECRET_VALUE'), false);

  const fresh = planSetup.createDraft(sampleV2Plan);
  fresh.inputs.target = 'keep-me';
  const diff = planSetup.presetDiff(fresh, preset);
  assert.ok(diff.some((line) => line.includes('defaults.model: as the plan says -> opus')));
  const applied = planSetup.applyPreset(fresh, preset);
  assert.equal(applied.defaults.model, 'opus');
  assert.equal(applied.steps.coord.model, 'sonnet');
  assert.equal(applied.inputs.target, 'keep-me');
});

test('createPlanSetup renders 4 safe-DOM tabs, SVG DAG, resists XSS, and emits planRun only on click', () => {
  const doc = createMockDocument();
  const sent = [];
  let cancelled = false;
  const setup = planSetup.createPlanSetup({
    doc,
    send: (msg) => sent.push(msg),
    onCancel: () => { cancelled = true; },
  });

  const xssPlan = JSON.parse(JSON.stringify(sampleV2Plan));
  xssPlan.name = '<img src=x onerror=alert(1)>';
  setup.open(xssPlan, { accounts: ['alice'], models: ['opus', 'sonnet'] });

  // Never auto-emits planRun on open!
  assert.equal(sent.length, 0);

  // All 4 tabs present with proper ARIA roles.
  const tabs = setup.element.findAll((n) => n.getAttribute('role') === 'tab');
  assert.deepEqual(tabs.map((t) => t.textContent), ['Setup', 'Steps', 'Order', 'Presets']);

  // XSS string landed strictly in textContent (mock DOM would have thrown on innerHTML).
  const h2 = setup.element.find((n) => n.tagName === 'H2');
  assert.equal(h2.textContent, '<img src=x onerror=alert(1)>');

  // Switch to the Order tab and inspect safe SVG DAG.
  setup.selectTab('dependencies');
  const depPanel = setup.element.find((n) => n.id === 'plan-panel-dependencies');
  assert.equal(depPanel.hidden, false);
  const svg = depPanel.find((n) => n.tagName === 'SVG');
  assert.ok(svg);
  assert.equal(svg.namespaceURI, 'http://www.w3.org/2000/svg');
  assert.equal(svg.findAll((n) => n.getAttribute('data-step') != null).length, 3);

  // Preview sends the plan's file, its values, and nothing the person did not choose.
  const button = (text) => setup.element.find((n) => n.tagName === 'BUTTON' && n.textContent === text);
  button('Preview plan').dispatch('click');
  assert.deepEqual(sent.pop(), {
    type: 'planPreview',
    file: 'shared/release.plan.json',
    hash: null,
    values: { target: 'engine', modules: ['plans', 'dag'] },
    defaults: {}, steps: {}, order: [], after: {},
  });
  setup.setPreview(null, '');

  // Changing a runtime select preserves the exact control instance (keyboard focus) and updates summary.
  const modelSel = setup.element.find((n) => n.tagName === 'SELECT' && n.getAttribute('aria-label') === 'Model');
  modelSel.value = 'opus';
  modelSel.dispatch('change');
  assert.equal(setup.element.find((n) => n.tagName === 'SELECT' && n.getAttribute('aria-label') === 'Model'), modelSel);
  assert.equal(setup.getDraft().defaults.model, 'opus');

  // A preview asked for before a change is not one of what is on screen, so it is passed over.
  button('Preview plan').dispatch('click');
  assert.equal(sent.pop().defaults.model, 'opus');
  modelSel.value = 'sonnet';
  modelSel.dispatch('change');
  setup.setPreview({ digest: 'ofopus', specs: [], inputs: [] });
  modelSel.value = 'opus';
  modelSel.dispatch('change');

  // Preview error renders in role="alert".
  setup.setPreview(null, 'Missing required variable');
  assert.ok(setup.element.findAll((n) => n.getAttribute('role') === 'alert').some((n) => n.textContent === 'Missing required variable'));

  // The preview lists the tasks, in the order they are added, with what each runs on. Then Run plan.
  setup.setPreview({
    digest: 'deadbeef01234567',
    order: ['prep', 'verify'],
    specs: [
      { key: 'verify', title: 'Verify', prompt: 'Check it', provider: 'claude', model: 'opus', after: ['prep'] },
      { key: 'prep', title: 'Prepare', prompt: 'Prep repo', provider: 'claude', account: 'alice', after: [] },
    ],
    inputs: [{ rel: 'specs/brief.md', hash: 'aabbccddeeff0011', snapshot: 'intact' }],
  });
  const listed = setup.element.find((n) => n.className === 'plan-setup-tasks').findAll((n) => n.tagName === 'SUMMARY');
  assert.deepEqual(listed.map((n) => n.textContent), ['Prepare claude · alice', 'Verify claude · opus · after Prepare']);
  const runBtn = button('Run plan');
  assert.equal(runBtn.disabled, false);
  runBtn.dispatch('click');
  runBtn.dispatch('click');
  assert.equal(sent.length, 1, 'one click, one run');
  assert.equal(sent[0].type, 'planRun');
  assert.equal(sent[0].file, 'shared/release.plan.json');
  assert.equal(sent[0].digest, 'deadbeef01234567');
  // A run that was refused or not confirmed leaves the window as it was.
  setup.setResult({ ok: false });
  assert.equal(runBtn.disabled, false);

  // Presets save/delete emit { type, name, settings } and { type, id, name }.
  setup.setPresets([{ id: 'preset-1', name: 'Fast', settings: { defaults: { model: 'sonnet' }, steps: {} } }]);
  setup.selectTab('presets');
  const presetNameInp = setup.element.find((n) => n.getAttribute('aria-label') === 'Preset name');
  presetNameInp.value = 'My Preset';
  setup.element.find((n) => n.tagName === 'BUTTON' && n.textContent === 'Save preset').dispatch('click');
  assert.deepEqual(sent.pop(), {
    type: 'planPresetSave',
    name: 'My Preset',
    settings: { defaults: { model: 'opus' }, steps: {} },
  });
  const presetSel = setup.element.find((n) => n.getAttribute('aria-label') === 'Saved preset');
  presetSel.value = 'preset-1';
  setup.element.find((n) => n.tagName === 'BUTTON' && n.textContent === 'Delete preset').dispatch('click');
  assert.deepEqual(sent.pop(), { type: 'planPresetDelete', id: 'preset-1', name: 'Fast' });

  // Cancel closes and invokes callback.
  const cancelBtn = setup.element.find((n) => n.tagName === 'BUTTON' && n.textContent === 'Cancel');
  cancelBtn.dispatch('click');
  assert.equal(cancelled, true);
  assert.equal(setup.element.hidden, true);
});

test('browser branch mounts BoardPlanSetup.open/setPreview/setPresets inside a dialog', () => {
  const src = fs.readFileSync(path.join(__dirname, '..', 'media', 'board', 'plan-setup.js'), 'utf8');
  const doc = createMockDocument();
  const sent = [];
  let openedDlg = null;
  const el = (tag, props = {}, ...kids) => {
    const { data, attr, ...rest } = props || {};
    const node = Object.assign(doc.createElement(tag), rest);
    if (data) Object.assign(node.dataset, data);
    if (attr) for (const [k, v] of Object.entries(attr)) if (v != null && v !== false) node.setAttribute(k, v);
    for (const kid of kids.flat(Infinity)) if (kid != null && kid !== false) node.append(kid);
    return node;
  };
  const sandbox = {
    document: doc,
    el,
    openDialog: (dlg) => { dlg.open = true; openedDlg = dlg; },
    send: (type, rest) => sent.push({ type, ...rest }),
    state: { accounts: [{ name: 'alice' }] },
  };
  sandbox.globalThis = sandbox;
  vm.runInNewContext(src, sandbox, { filename: 'plan-setup.js' });

  const api = sandbox.BoardPlanSetup;
  assert.equal(typeof api.open, 'function');
  assert.equal(typeof api.setPreview, 'function');
  assert.equal(typeof api.setPresets, 'function');

  // With no plan, the editor is asked to list them, and no window opens.
  api.open();
  assert.deepEqual(sent.splice(0), [{ type: 'planPick' }]);
  assert.equal(openedDlg, null);

  api.open({
    file: 'shared/release.plan.json',
    hash: 'h1',
    plan: sampleV2Plan,
    presets: [{ id: 'p1', name: 'Default', settings: { defaults: { effort: 'high' }, steps: {} } }],
  });
  assert.equal(openedDlg.open, true);
  // The models of the agent the plan names are asked for, as New task does. Nothing else is.
  assert.deepEqual(sent.splice(0), [{ type: 'modelsWanted', provider: 'claude' }]);

  // Moving a step is an edit made by a button: a click outside the dialog no longer closes it.
  api.controller.element.closest = (tag) => (tag === 'dialog' ? api.dialog : null);
  assert.equal(api.dialog.getAttribute('closedby'), null, 'left as openDialog set it until then');
  api.dialog.find((n) => n.getAttribute('role') === 'tab' && n.textContent === 'Order').dispatch('click');
  api.dialog.find((n) => n.tagName === 'BUTTON' && n.textContent === 'Down' && !n.disabled).dispatch('click');
  assert.equal(api.dialog.getAttribute('closedby'), 'closerequest');

  api.setPreview({ digest: 'feedface1234', approvable: true }, '');
  const runBtn = api.dialog.find((n) => n.tagName === 'BUTTON' && n.textContent === 'Run plan');
  runBtn.dispatch('click');
  assert.equal(sent.length, 1);
  assert.equal(sent[0].type, 'planRun');
  assert.equal(sent[0].file, 'shared/release.plan.json');
  assert.equal(sent[0].digest, 'feedface1234');
  assert.equal(sent[0].hash, 'h1');

  // Preview error surfaces inside the mounted dialog.
  api.setPreview(null, 'Host preview failed');
  assert.ok(api.dialog.findAll((n) => n.getAttribute('role') === 'alert').some((n) => n.textContent === 'Host preview failed'));

  // Its tasks are queued: there is nothing more to do in the window, so it closes.
  let closed = false;
  api.dialog.close = () => { closed = true; };
  api.setResult({ ok: true, file: 'shared/release.plan.json' });
  assert.equal(closed, true);
});

test('Run plan waits until every step has an agent, and says which have none', () => {
  const doc = createMockDocument(), sent = [];
  const setup = planSetup.createPlanSetup({ doc, send: (msg) => sent.push(msg) });
  setup.open({ v: 1, name: 'P', steps: [{ id: 'a', title: 'A' }, { id: 'b', title: 'B', provider: 'codex' }] }, { providers: [['claude', 'Claude'], ['codex', 'Codex']] });
  const run = setup.element.find((n) => n.tagName === 'BUTTON' && n.textContent === 'Run plan');
  const status = setup.element.find((n) => n.getAttribute('role') === 'status' && n.textContent.startsWith('Choose'));
  assert.equal(status.textContent, 'Choose an agent for a.');
  assert.equal(run.disabled, true);
  setup.element.find((n) => n.getAttribute('role') === 'tab' && n.textContent === 'Steps').dispatch('click');
  const agent = setup.element.find((n) => n.tagName === 'SELECT' && n.getAttribute('aria-label') === 'Agent (a)');
  agent.value = 'claude';
  agent.dispatch('change');
  assert.equal(run.disabled, false);
  run.dispatch('click');
  assert.deepEqual(sent[0].steps, { a: { provider: 'claude' } });
});

test('a circle names only its own steps, a resource may have any name, and delegation may be given in part', () => {
  const step = (id, after = [], resources = []) => ({ id, title: id, after, resources });
  const circle = planSetup.detectCyclesAndOrder([step('a', ['b']), step('b', ['a']), step('c', ['b'])]);
  assert.deepEqual([circle.ok, circle.cycleSet], [false, ['a', 'b']]);
  const shared = planSetup.detectCyclesAndOrder([step('a', [], ['constructor']), step('b', [], ['constructor'])]);
  assert.deepEqual(shared.waves, [['a'], ['b']], 'one at a time, as one of it is all there is');
  const over = planSetup.detectCyclesAndOrder([step('a', [], ['gpu', 'gpu'])], {}, { gpu: 1 });
  assert.equal(over.ok, false);

  const plan = { v: 1, name: 'P', provider: 'claude', steps: [{ id: 'a', title: 'A', may_open: true, delegation: { depth: 2 } }] };
  assert.deepEqual(planSetup.validateDraft(plan, planSetup.createDraft(plan)).errors, []);
  const setup = planSetup.createPlanSetup({ doc: createMockDocument() });
  setup.open(plan);
  setup.selectTab('steps');
  assert.equal(setup.element.find((n) => n.tagName === 'SPAN' && n.textContent === 'May open tasks').title, '4 open at once, 100 in all, 2 levels deep, 4 running at once');
});

test('Undo puts back only the order, a preset stays picked, and an answer for another plan is passed over', () => {
  const sent = [], setup = planSetup.createPlanSetup({ doc: createMockDocument(), send: (msg) => sent.push(msg) });
  setup.open(sampleV2Plan);
  const button = (text) => setup.element.find((n) => n.tagName === 'BUTTON' && n.textContent === text && !n.disabled);
  const labelled = (name) => setup.element.find((n) => n.getAttribute('aria-label') === name);
  setup.selectTab('dependencies');
  button('Down').dispatch('click');
  assert.deepEqual(setup.getDraft().order, ['coord', 'prep', 'verify']);
  setup.selectTab('variables');
  labelled('target').value = 'board';
  labelled('target').dispatch('input');
  setup.selectTab('dependencies');
  button('Undo').dispatch('click');
  assert.deepEqual(setup.getDraft().order, ['prep', 'coord', 'verify']);
  assert.equal(setup.getDraft().inputs.target, 'board');

  setup.setPresets([{ id: 'one', name: 'One', settings: {} }, { id: 'two', name: 'Two', settings: { defaults: { effort: 'high' } } }]);
  setup.selectTab('presets');
  labelled('Saved preset').value = 'two';
  button('Apply preset').dispatch('click');
  assert.equal(setup.getDraft().defaults.effort, 'high');
  button('Delete preset').dispatch('click');
  assert.deepEqual(sent.pop(), { type: 'planPresetDelete', id: 'two', name: 'Two' });

  setup.setPreview(null, 'not this plan', 'shared/other.plan.json');
  assert.equal(setup.element.find((n) => n.textContent === 'not this plan'), null);
  button('Run plan').dispatch('click');
  setup.setResult({ ok: false, cancelled: true, file: sampleV2Plan.rel });
  assert.equal(button('Run plan').disabled, false);
  assert.equal(setup.element.find((n) => n.textContent === 'Could not run plan.'), null, 'No is not a failure');
});
