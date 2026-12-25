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

test('createDraft, validateDraft (v1/v2, may_open ceilings, cycles) and buildPlanRunMessage', () => {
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

  // buildPlanRunMessage refuses invalid draft and emits structured planRun for valid draft.
  assert.equal(planSetup.buildPlanRunMessage(sampleV2Plan, cyclicDraft).ok, false);
  const built = planSetup.buildPlanRunMessage(sampleV2Plan, draft, { digest: 'abc123', approved: true });
  assert.equal(built.ok, true);
  assert.equal(built.message.type, 'planRun');
  assert.equal(built.message.file, 'shared/release.plan.json');
  assert.equal('plan' in built.message, false);
  assert.equal(built.message.digest, 'abc123');
  assert.equal(built.message.approved, true);
  assert.deepEqual(built.message.steps[1].delegation, { open: 4, total: 20, depth: 3, running: 2 });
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
  assert.ok(diff.some((line) => line.includes('defaults.model: inherit -> opus')));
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
  assert.deepEqual(tabs.map((t) => t.textContent), ['Variables', 'Steps', 'Dependencies', 'Presets']);

  // XSS string landed strictly in textContent (mock DOM would have thrown on innerHTML).
  const h2 = setup.element.find((n) => n.tagName === 'H2');
  assert.equal(h2.textContent, '<img src=x onerror=alert(1)>');

  // Switch to Dependencies tab and inspect safe SVG DAG.
  setup.selectTab('dependencies');
  const depPanel = setup.element.find((n) => n.id === 'plan-panel-dependencies');
  assert.equal(depPanel.hidden, false);
  const svg = depPanel.find((n) => n.tagName === 'SVG');
  assert.ok(svg);
  assert.equal(svg.namespaceURI, 'http://www.w3.org/2000/svg');
  assert.equal(svg.findAll((n) => n.getAttribute('data-step') != null).length, 3);

  // Preview emits the compact { type: 'planPreview', file, values } wire shape.
  const previewBtn = setup.element.find((n) => n.tagName === 'BUTTON' && n.textContent === 'Preview plan');
  previewBtn.dispatch('click');
  assert.deepEqual(sent.pop(), {
    type: 'planPreview',
    file: 'shared/release.plan.json',
    values: { target: 'engine', modules: ['plans', 'dag'] },
  });

  // Changing a runtime select preserves the exact control instance (keyboard focus) and updates summary.
  const modelSel = setup.element.find((n) => n.tagName === 'SELECT' && n.getAttribute('aria-label') === 'Model');
  modelSel.value = 'opus';
  modelSel.dispatch('change');
  assert.equal(setup.element.find((n) => n.tagName === 'SELECT' && n.getAttribute('aria-label') === 'Model'), modelSel);
  assert.equal(setup.getDraft().defaults.model, 'opus');

  // Preview error renders in role="alert".
  setup.setPreview(null, 'Missing required variable');
  assert.ok(setup.element.findAll((n) => n.getAttribute('role') === 'alert').some((n) => n.textContent === 'Missing required variable'));

  // Host supplies preview digest + snapshot integrity; user clicks Run plan.
  setup.setPreview({
    digest: 'deadbeef01234567',
    approvable: true,
    inputs: [{ rel: 'specs/brief.md', hash: 'aabbccddeeff0011', snapshot: 'intact' }],
  });
  const runBtn = setup.element.find((n) => n.tagName === 'BUTTON' && n.textContent === 'Run plan');
  assert.equal(runBtn.disabled, false);
  runBtn.dispatch('click');
  assert.equal(sent.length, 1);
  assert.equal(sent[0].type, 'planRun');
  assert.equal(sent[0].file, 'shared/release.plan.json');
  assert.equal(sent[0].digest, 'deadbeef01234567');
  assert.equal(sent[0].approved, true);

  // Presets save/delete emit { type, name, settings } and { type, id, name }.
  setup.setPresets([{ id: 'preset-1', name: 'Fast', settings: { defaults: { model: 'sonnet' }, steps: {} } }]);
  setup.selectTab('presets');
  const presetNameInp = setup.element.find((n) => n.getAttribute('aria-label') === 'Preset name');
  presetNameInp.value = 'My Preset';
  setup.element.find((n) => n.tagName === 'BUTTON' && n.textContent === 'Save preset').dispatch('click');
  assert.deepEqual(sent.pop(), {
    type: 'planPresetSave',
    name: 'My Preset',
    settings: { defaults: { model: 'opus', permission: 'edits' }, steps: {} },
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

  api.open({
    file: 'shared/release.plan.json',
    plan: sampleV2Plan,
    presets: [{ id: 'p1', name: 'Default', settings: { defaults: { effort: 'high' }, steps: {} } }],
  });
  assert.equal(openedDlg.open, true);
  assert.equal(sent.length, 0);

  // Moving a step is an edit made by a button: a click outside the dialog no longer closes it.
  api.controller.element.closest = (tag) => (tag === 'dialog' ? api.dialog : null);
  assert.equal(api.dialog.getAttribute('closedby'), null, 'left as openDialog set it until then');
  api.dialog.find((n) => n.tagName === 'BUTTON' && n.textContent === 'Down' && !n.disabled).dispatch('click');
  assert.equal(api.dialog.getAttribute('closedby'), 'closerequest');

  api.setPreview({ digest: 'feedface1234', approvable: true }, '');
  const runBtn = api.dialog.find((n) => n.tagName === 'BUTTON' && n.textContent === 'Run plan');
  runBtn.dispatch('click');
  assert.equal(sent.length, 1);
  assert.equal(sent[0].type, 'planRun');
  assert.equal(sent[0].file, 'shared/release.plan.json');
  assert.equal(sent[0].digest, 'feedface1234');

  // Preview error surfaces inside the mounted dialog.
  api.setPreview(null, 'Host preview failed');
  assert.ok(api.dialog.findAll((n) => n.getAttribute('role') === 'alert').some((n) => n.textContent === 'Host preview failed'));
});
