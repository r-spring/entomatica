'use strict';
// Focused checks for grok-panel.js and media/board/goal-badge.js. Fakes only: no VS Code, no Grok.
const test = require('node:test');
const assert = require('node:assert');
const path = require('path');
const { EventEmitter } = require('events');

const badge = require('../media/board/goal-badge.js');
const grok = require('../grok-panel.js');

test('goalInfo, labels and percent', () => {
  assert.strictEqual(badge.goalLabel('stalled'), 'Goal blocked');
  assert.strictEqual(badge.goalLabel('usageLimited'), 'Goal limited');
  assert.strictEqual(badge.goalLabel('weird'), 'Goal unavailable');
  assert.strictEqual(badge.budgetPercent(150, 100), 100);
  assert.strictEqual(badge.budgetPercent(5, 0), null);
  assert.strictEqual(badge.elapsedText(NaN), '');
  const g = badge.goalInfo({ status: 'active', objective: 'Ship it', tokensUsed: 1500, tokenBudget: 3000, timeUsedSeconds: 125 });
  assert.strictEqual(g.info, 'Goal active \u00B7 2m \u00B7 1,500 / 3,000 tokens');
  assert.strictEqual(g.title, g.info + '\nShip it');
  assert.strictEqual(g.percent, 50);
  assert.strictEqual(g.control, 'pauseGoal');
  assert.strictEqual(badge.goalInfo({ status: 'paused' }).control, 'resumeGoal');
  assert.strictEqual(badge.goalInfo({ status: 'active', tokensUsed: 3000, tokenBudget: 3000 }).exceeded, true);
  assert.strictEqual(badge.parseGoalFact(JSON.stringify({ status: 'active', objective: 'Go' })).status, 'active');
  assert.strictEqual(badge.parseGoalFact('null'), null);
  assert.strictEqual(badge.goalInfo(null), null);
});

function fakeDoc() {
  const make = (tag) => {
    const el = {
      tagName: tag, children: [], attrs: {}, listeners: {}, className: '', title: '', textContent: '',
      setAttribute(k, v) { this.attrs[k] = String(v); },
      appendChild(c) { this.children.push(c); return c; },
      addEventListener(t, fn) { this.listeners[t] = fn; },
    };
    Object.defineProperty(el, 'innerHTML', { set() { throw new Error('innerHTML used'); } });
    return el;
  };
  return { createElement: make };
}

test('renderGoalBadge uses textContent and adds a button only with controls', () => {
  const doc = fakeDoc();
  const goal = { status: 'active', objective: '<b>x</b>', tokensUsed: 10, tokenBudget: 20, timeUsedSeconds: 5 };
  const plain = badge.renderGoalBadge(goal, { doc });
  assert.strictEqual(plain.attrs['data-phase'], 'active');
  assert.ok(plain.children.some((c) => c.tagName === 'meter' && c.attrs['aria-label']));
  assert.ok(!plain.children.some((c) => c.tagName === 'button'));
  assert.ok(plain.children.some((c) => c.textContent.startsWith('Goal active')));
  const actions = [];
  const withControls = badge.renderGoalBadge(goal, { doc, controls: true, onAction: (a) => actions.push(a) });
  const button = withControls.children.find((c) => c.tagName === 'button');
  button.listeners.click({ stopPropagation() {} });
  assert.deepStrictEqual(actions, ['pauseGoal']);
  assert.strictEqual(badge.renderGoalBadge(null, { doc }), null);
});

test('connectPlan names the setting, previous and new value, with exactly two writes', () => {
  const beforeFile = path.join('/home/u/.entomatica', grok.GROK_BEFORE);
  const plan = grok.connectPlan({ current: '/usr/bin/grok', relay: '/opt/ento/entomatica-grok', beforeFile, kept: { value: '/usr/bin/grok' } });
  const detail = plan.detail.join('\n');
  assert.ok(detail.includes('grok.cliPath'));
  assert.ok(detail.includes('/usr/bin/grok'));
  assert.ok(detail.includes('/opt/ento/entomatica-grok'));
  assert.strictEqual(plan.writes.length, 2);
  assert.deepStrictEqual(JSON.parse(plan.writes[0].content), { value: '/usr/bin/grok' });
  assert.strictEqual(plan.writes[1].value, '/opt/ento/entomatica-grok');
  assert.ok(grok.connectPlan({ current: '', relay: '/r/entomatica-grok', beforeFile, kept: { value: '' } }).detail.join('\n').includes('nothing'));
  const off = grok.disconnectPlan({ current: '/opt/ento/entomatica-grok', beforeFile, kept: { value: '/usr/bin/grok' } });
  assert.deepStrictEqual(off.writes.map((w) => w.op), ['setting', 'delete']);
});

test('Grok automatic refresh leaves PATH names and settings from a different host alone', () => {
  for (const windows of [false, true]) {
    const own = windows ? 'C:\\tools\\entomatica-grok.exe' : '/tools/entomatica-grok';
    const foreign = windows ? '/tools/entomatica-grok' : 'C:\\tools\\entomatica-grok.exe';
    const state = (setting, announced = false) => grok.grokPanelState({ setting, announced, extensionInstalled: true, windows });
    assert.equal(grok.canRefreshGrokRelay(own, windows), true);
    assert.equal(grok.canRefreshGrokRelay(foreign, windows), false);
    assert.equal(grok.canRefreshGrokRelay('entomatica-grok', windows), false);
    assert.equal(state(own), 'restart');
    assert.equal(state(foreign), 'off');
    assert.equal(state(foreign, true), 'connected');
    assert.equal(state('entomatica-grok'), 'restart');
    assert.equal(state('entomatica-grok', true), 'connected');
    assert.equal(state('my-grok'), 'off');
  }
});

test('Grok Connect and Disconnect preserve another window’s change during confirmation', async () => {
  for (const connect of [true, false]) {
    let value = connect ? 'grok' : 'entomatica-grok';
    const writes = [], errors = [];
    const vscode = {
      ConfigurationTarget: { Global: 1 }, extensions: { getExtension: () => ({}) },
      workspace: { getConfiguration: () => ({ inspect: () => ({ globalValue: value }), update: async (...a) => writes.push(a) }) },
      window: {
        showWarningMessage: async (_question, _options, yes) => { value = 'custom-program'; return yes; },
        showErrorMessage: (m) => errors.push(m),
      },
    };
    const fs = {
      existsSync: () => true, readFileSync: () => '{"value":"previous"}',
      writeFileSync: (...a) => writes.push(a), mkdirSync: (...a) => writes.push(a), rmSync: (...a) => writes.push(a),
    };
    const home = path.resolve('fixture');
    const action = connect ? grok.connectGrokPanel : grok.disconnectGrokPanel;
    assert.equal(await action({ vscode, fs, home, cli: path.join(home, 'bin', 'entomatica'), windows: process.platform === 'win32' }), false);
    assert.deepStrictEqual(writes, []);
    assert.match(errors[0], /grok.cliPath changed/);
  }
});

test('connectGrokPanel without a yes writes nothing', async () => {
  const writes = [];
  let asked = 0;
  const vscode = {
    ConfigurationTarget: { Global: 1 },
    extensions: { getExtension: () => ({}) },
    workspace: { getConfiguration: () => ({ inspect: () => ({ globalValue: '/usr/bin/grok' }), update: async (...a) => writes.push(a) }) },
    window: {
      showWarningMessage: async (q, opts) => { asked++; assert.strictEqual(opts.modal, true); return undefined; },
      showErrorMessage: () => {}, showInformationMessage: () => {},
    },
  };
  const fs = {
    existsSync: () => true,
    readFileSync: () => { throw new Error('none'); },
    writeFileSync: (...a) => writes.push(a), mkdirSync: (...a) => writes.push(a), rmSync: (...a) => writes.push(a),
  };
  const home = path.resolve('/tmp/ento-home');
  const ok = await grok.connectGrokPanel({ vscode, fs, home, cli: path.join(home, 'bin', 'entomatica'), windows: process.platform === 'win32', log: () => {} });
  assert.strictEqual(ok, false);
  assert.strictEqual(asked, 1);
  assert.strictEqual(writes.length, 0);
});

test('message builders and relayCommand', async () => {
  assert.deepStrictEqual(grok.promptMessage(3, 'abc-1', 'hi', 'brief'), {
    id: 'ento-3', method: 'session/prompt', params: { sessionId: 'abc-1', prompt: [{ type: 'text', text: 'brief\n\nhi' }] }, quote: 'hi',
  });
  assert.deepStrictEqual(grok.cancelMessage('abc'), { method: 'session/cancel', params: { sessionId: 'abc' } });
  assert.deepStrictEqual(grok.resumeMessage('abc'), { op: 'resume', sessionId: 'abc' });
  assert.deepStrictEqual(grok.resumeMessage('abc', '/w'), { op: 'resume', sessionId: 'abc', cwd: '/w' });
  assert.throws(() => grok.cancelMessage('../x'));
  assert.throws(() => grok.cancelMessage('pending'));
  assert.deepStrictEqual(grok.ownerArgs('/r', 7, 42), ['--project', '/r', 'panel', '7', '--window', '42']);

  let written = '';
  let address = '';
  const net = {
    connect(a) {
      address = a;
      const s = new EventEmitter();
      s.setEncoding = () => {};
      s.destroy = () => {};
      s.write = (t) => {
        written += t;
        s.emit('data', '{"relay":{"ready":true,"sessions":[]}}\n{"sent":{"id":"ento-3","method":"session/prompt"}}\n');
      };
      setImmediate(() => s.emit('connect'));
      return s;
    },
  };
  const answer = await grok.relayCommand(net, { name: 'ento-grok-1', token: 'tok' }, { method: 'session/cancel' }, { platform: 'win32' });
  assert.strictEqual(address, '\\\\.\\pipe\\ento-grok-1');
  assert.strictEqual(written.split('\n')[0], 'tok');
  assert.deepStrictEqual(answer.sent, { id: 'ento-3', method: 'session/prompt' });
});

test('readAnnouncement and relayCommand require non-empty name/token and cap response size', async () => {
  const valid = { window: 42, relay: 99, name: 'ento-grok-1', token: 'secret-tok' };
  const fakeFs = (obj) => ({ readFileSync: () => JSON.stringify(obj) });
  const home = path.resolve('/tmp/ento-home');

  assert.deepStrictEqual(grok.readAnnouncement(home, 42, fakeFs(valid)), valid);
  for (const bad of [
    { window: 42, relay: 99 },
    { window: 42, relay: 99, name: '', token: 'tok' },
    { window: 42, relay: 99, name: '   ', token: 'tok' },
    { window: 42, relay: 99, name: 'ento-grok-1', token: '' },
    { window: 42, relay: 99, name: 'ento-grok-1', token: '   ' },
  ]) {
    assert.strictEqual(grok.readAnnouncement(home, 42, fakeFs(bad)), null);
    await assert.rejects(() => grok.relayCommand({ connect: () => { throw new Error('connected'); } }, bad, { op: 'resume' }), /has not announced itself/);
  }

  let destroyed = false;
  const overflowNet = {
    connect() {
      const s = new EventEmitter();
      s.setEncoding = () => {};
      s.destroy = () => { destroyed = true; };
      s.write = () => {
        s.emit('data', 'x'.repeat(grok.MAX_RELAY_REST + 1));
        s.emit('data', '{"sent":{"id":"ento-1"}}\n');
      };
      setImmediate(() => s.emit('connect'));
      return s;
    },
  };
  await assert.rejects(() => grok.relayCommand(overflowNet, valid, { method: 'session/cancel' }, { platform: 'win32' }), /16 MiB/);
  assert.strictEqual(destroyed, true);
});
