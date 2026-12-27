'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('fs');
const path = require('path');
const vm = require('node:vm');
const ControlDesk = require('../media/board/looks/control.js');

const here = (...p) => path.join(__dirname, '..', ...p);

test('Control Desk: source hygiene and manifest registration', () => {
  const js = fs.readFileSync(here('media/board/looks/control.js'), 'utf8');
  assert.doesNotMatch(js, /innerHTML|outerHTML/i, 'never injects raw HTML');
  const manifest = require('../media/board/manifest.js');
  assert.ok(manifest.styles.includes('board/looks/control.css'));
  assert.ok(manifest.scripts.includes('board/looks/control.js'));
});

test('Control Desk: effort levels (1-5) and permission posture mapping', () => {
  assert.deepEqual(
    ['low', 'medium', 'high', 'xhigh', 'max', '', 'unknown'].map(ControlDesk.effortLevel),
    [1, 2, 3, 4, 5, 0, 0],
  );
  assert.deepEqual(
    ['plan', 'ask', 'edits', 'auto', 'bypass', '', 'weird'].map(ControlDesk.permPosture),
    ['plan', 'ask', 'edits', 'auto', 'bypass', 'default', 'default'],
  );
});

test('Control Desk: run recipes default, sanitize, deduplicate, and strip Antigravity accounts', () => {
  const defaults = ControlDesk.resolveRecipes({});
  assert.equal(defaults.length, 5);
  assert.equal(defaults[0].id, 'scout');

  const custom = ControlDesk.resolveRecipes({
    recipes: [
      { id: 'r1', name: 'Deep Agy', provider: 'antigravity', model: 'gemini-4-neon', effort: 'xhigh', permission: 'bypass', place: 'panel', account: 'should-clear' },
      { id: 'r1', name: 'Duplicate id skipped', provider: 'claude' },
      { name: '   ', provider: 'claude' },
      { id: 'r2', name: 'Bad fields', provider: 'nope', effort: 'warp', permission: 'root', place: 'moon' },
      { id: 'r3', name: 'Ultra', provider: 'claude', ultracode: 'on' },
      { id: 'r4', name: 'Not Claude', provider: 'codex', ultracode: 'on', goalMode: true, swarmMode: true, agyOrchestrator: { planner: 'gemini-4-carbon' } },
      { id: 'r5', name: 'Orchestrator', provider: 'antigravity', goalMode: true, swarmMode: true, agyOrchestrator: { planner: 'gemini-4-carbon' } },
    ],
  });
  assert.equal(custom.length, 5);
  assert.deepEqual(custom.map((r) => r.ultracode), ['', '', 'on', '', ''], 'Ultracode is Claude’s alone');
  assert.deepEqual(custom.slice(2).map((r) => [r.goalMode, r.swarmMode, r.agyOrchestrator]), [[false, false, null], [true, false, null], [true, true, { planner: 'gemini-4-carbon' }]], 'Goal is for Codex and Antigravity, Swarm and the Orchestrator for Antigravity');
  assert.equal(custom[0].account, '', 'Antigravity recipes never carry an account');
  assert.equal(custom[0].effort, 'xhigh');
  assert.equal(custom[0].permission, 'bypass');
  assert.deepEqual([custom[1].provider, custom[1].effort, custom[1].permission, custom[1].place], ['', '', '', '']);
});

test('Control Desk: drag-to-dispatch clears stale model/effort on provider switch and clears account for Antigravity', () => {
  assert.deepEqual(
    ControlDesk.dispatchChanges({ id: '1', provider: 'claude', model: 'opus', effort: 'high' }, 'codex', 'work'),
    { provider: 'codex', model: '', effort: '', account: 'work' },
  );
  assert.deepEqual(
    ControlDesk.dispatchChanges({ id: '1', provider: 'claude', model: 'opus', effort: 'high' }, 'claude', 'work'),
    { provider: 'claude', account: 'work' },
  );
  assert.deepEqual(
    ControlDesk.dispatchChanges({ id: '1', provider: 'claude' }, 'antigravity', 'ignored'),
    { provider: 'antigravity', model: '', effort: '', account: '' },
  );
  assert.equal(ControlDesk.dispatchChanges({ id: '1' }, 'invalid', ''), null);
});

test('Control Desk: mission pods group parent + cross-provider descendants and decision bar filters urgent cards', () => {
  const tasks = [
    { id: '1', parentId: null, provider: 'claude', status: 'running', state: 'running', flag: '' },
    { id: '2', parentId: '1', provider: 'codex', status: 'needs-input', state: 'running', flag: '' },
    { id: '3', parentId: '2', provider: 'antigravity', status: 'done', state: 'done', flag: '' },
    { id: '4', parentId: null, provider: 'grok', status: 'failed', state: 'failed', flag: 'limited' },
    { id: '5', parentId: null, provider: 'claude', status: 'queued', state: 'queued', flag: '' },
  ];
  const pods = ControlDesk.buildPods(tasks);
  assert.equal(pods.length, 3);
  assert.equal(pods[0].root.id, '1');
  assert.deepEqual(pods[0].kids.map((k) => k.id), ['2', '3']);
  assert.deepEqual(pods[1].kids, []);

  const urgent = ControlDesk.decisionCards(tasks);
  assert.deepEqual(urgent.map((t) => t.id), ['2', '4']);
});

test('one layout for every board, the tab\'s own where one is set, and a view\'s own from before is kept', () => {
  const read = (name, code) => { const m = fs.readFileSync(here('media/board', name), 'utf8').match(code); assert.ok(m, String(code)); return m[0]; };
  const page = (view, look, saved) => {
    const ctx = vm.createContext({ document: { body: { dataset: { view } } }, state: { look }, LOOK_NAMES: ['control', 'lanes', 'orbit'], LOOK_IMPLS: { control: {}, lanes: {}, orbit: {} }, eaSaved: { look: saved } });
    vm.runInContext('const saveLook = (patch) => { state.look = JSON.parse(JSON.stringify({ ...state.look, ...patch })); };\n'
      + read('shell.js', /^const knownLook = [\s\S]*?^const currentLook = .+$/m) + '\n' + read('bar.js', /^let eaOwnLook = [\s\S]*?^\}/m)
      + '\nglobalThis.shown = () => currentLook(); globalThis.take = () => eaTakeOwnLook();', ctx);
    ctx.take();
    return [ctx.shown(), JSON.parse(JSON.stringify(ctx.state.look))];
  };
  assert.equal(page('sidebar', {})[0], 'control');
  assert.equal(page('sidebar', { layout: 'lanes', parts: { 'layout.tab': 'orbit' } })[0], 'lanes');
  assert.equal(page('editor', { layout: 'lanes', parts: { 'layout.tab': 'orbit' } })[0], 'orbit');
  // A side bar that kept Lanes for itself makes it the one layout, and the tab stays as it was.
  assert.deepEqual(page('sidebar', { layout: 'control' }, 'lanes'), ['lanes', { layout: 'lanes', parts: { 'layout.tab': 'control' } }]);
  assert.deepEqual(page('editor', { layout: 'control' }, 'lanes'), ['lanes', { layout: 'control', parts: { 'layout.tab': 'lanes' } }]);
  // Only the first view does so: once the tab has its layout, nothing old is written over it.
  assert.equal(page('sidebar', { layout: 'lanes', parts: { 'layout.tab': 'control' } }, 'orbit')[0], 'lanes');
});

test('a click on a card brings up its session, or opens the card when the setting says so or there is no session to show', () => {
  const card = fs.readFileSync(here('media/board/card.js'), 'utf8');
  const bar = fs.readFileSync(here('media/board/bar.js'), 'utf8');
  const rule = card.match(/^const showsSession = .+$/m);
  const byClick = bar.match(/^const openByClick = .+$/m);
  const clicks = bar.match(/^const clickShowsSession = .+$/m);
  const activate = bar.match(/^function activateCard\(id\) \{[\s\S]*?^\}/m);
  assert.ok(rule && clicks && byClick && activate, 'showsSession, openByClick and activateCard present');

  const tasks = [
    { id: '1', n: 1, state: 'running', place: 'held', held: true },
    { id: '2', n: 2, state: 'running', place: 'terminal' }, // its terminal is open in this window
    { id: '3', n: 3, state: 'running', place: 'panel', sessionId: 'abc' },
    { id: '4', n: 4, state: 'running', place: 'terminal' }, // in another window's terminal
    { id: '5', n: 5, state: 'starting', place: 'panel', ticket: true, sessionId: 'abc' },
    { id: '6', n: 6, state: 'queued', place: 'panel', sessionId: 'abc' },
    { id: '7', n: 7, state: 'done', place: 'held' },
  ];
  const did = [];
  const ctx = vm.createContext({
    state: {}, LOOK_IMPLS: {}, currentLook: () => 'control',
    renderTasksById: new Map(tasks.map((t) => [t.id, t])), renderOwnSet: new Set(['2']),
    isRunning: (t) => t.state === 'running' || t.state === 'starting',
    openCard: (id) => did.push(['card', id]), send: (type, { id }) => did.push([type, id]),
    announce() {},
  });
  vm.runInContext([rule[0], clicks[0], byClick[0], activate[0]].join('\n'), ctx);
  const click = () => { did.length = 0; for (const t of tasks) ctx.activateCard(t.id); return did.map(([what, id]) => `${what} ${id}`); };

  assert.deepEqual(click(), ['show 1', 'show 2', 'show 3', 'card 4', 'card 5', 'card 6', 'card 7']);
  ctx.state.cardClick = 'card';
  assert.deepEqual(click(), tasks.map((t) => `card ${t.id}`));

  const setting = require('../package.json').contributes.configuration.properties['entomatica.card.click'];
  assert.deepEqual([setting.enum, setting.default], [['session', 'card'], 'session']);
});

test('a redrawn card gets the focus back only while the board has the keyboard, not from the session it brought up', () => {
  const keeper = fs.readFileSync(here('media/board/shell.js'), 'utf8').match(/^function keepFocus\(fn\) \{[\s\S]*?^\}/m);
  const redraw = (hasFocus) => {
    const focused = [], body = {};
    const title = (name) => ({ isConnected: true, dataset: { focusKey: 'tt:1' }, focus: () => focused.push(name) });
    const old = title('the title before'), next = title('the title redrawn');
    const document = { body, activeElement: old, hasFocus: () => hasFocus };
    const ctx = vm.createContext({ document, firstShown: () => next, cssEsc: String });
    vm.runInContext(keeper[0], ctx);
    ctx.keepFocus(() => { old.isConnected = false; document.activeElement = body; });
    return focused;
  };
  assert.deepEqual([redraw(true), redraw(false)], [['the title redrawn'], []]);
});

test('the columns draw the order kept for each lane, what needs you first, and only what a filter left', () => {
  const card = (id, parentId = '') => ({ id, parentId });
  const model = { tasks: [card('1'), card('2'), card('3'), card('4')], byKey: { running: { cards: [card('3'), card('1')] }, 'needs-input': { cards: [card('2')] }, review: { cards: [] } } };
  assert.deepEqual(ControlDesk.inOrder(model).map((t) => t.id), ['2', '3', '1']);
  // A subtask whose parent a search hid is a card of its own.
  assert.deepEqual(ControlDesk.buildPods([card('5', '9')]).map((p) => [p.root.id, p.kids.length]), [['5', 0]]);
});

test('a quiet session has one mark with its time, whichever word the command used', () => {
  const src = fs.readFileSync(here('media/board/card.js'), 'utf8');
  const code = src.match(/^const QUIET_FLAGS = [\s\S]*?^\}/m);
  assert.ok(code, 'quietSince present');
  const ctx = vm.createContext({ isRunning: (t) => t.state === 'running', heldForWork: (t) => !!t.bg });
  vm.runInContext(code[0], ctx);
  const since = (more) => ctx.quietSince({ state: 'running', attention: 'working', updatedAt: 5, ...more });
  for (const flag of ['quiet', 'quiet_severe', 'unstarted']) assert.equal(since({ flag }), 5, flag);
  for (const flag of ['', 'repeating', 'limited']) assert.equal(since({ flag }), 0, flag);
  for (const more of [{ attention: 'asked' }, { ticket: true }, { bg: true }, { state: 'review' }]) assert.equal(since({ flag: 'quiet', ...more }), 0);
});

test('Control Desk: podKids shows active subtasks by default, all when expanded, and only needs-input when collapsed', () => {
  const src = fs.readFileSync(here('media/board/looks/control.js'), 'utf8');
  const code = src.match(/^\s*const podPick =[\s\S]*?^\s*\};$/m);
  assert.ok(code, 'podPick/podKids present');
  const ctx = vm.createContext({ boardUi: { subtasks: {} }, columnOf: (k) => k.status });
  vm.runInContext(code[0] + '\nglobalThis.podKids = podKids;', ctx);
  const kids = [{ id: '2', status: 'needs-input' }, { id: '3', status: 'running' }, { id: '4', status: 'done' }];
  assert.deepEqual(ctx.podKids('1', kids).map((k) => k.id), ['2', '3'], 'default hides done subtasks');
  ctx.boardUi.subtasks['1'] = 1;
  assert.deepEqual(ctx.podKids('1', kids).map((k) => k.id), ['2', '3', '4'], 'expanded shows all subtasks');
  ctx.boardUi.subtasks['1'] = 0;
  assert.deepEqual(ctx.podKids('1', kids).map((k) => k.id), ['2'], 'collapsed keeps only needs-input');
});
