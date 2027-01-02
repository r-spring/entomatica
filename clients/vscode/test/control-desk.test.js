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

// Separate activity elsewhere in the family from a task's own state.
{
  const boardDir = here('media', 'board');
  const readBoard = (rel) => fs.readFileSync(path.join(boardDir, rel), 'utf8').replace(/\r\n/g, '\n');
  const extract = (src, start, endMarker = null) => {
    const at = src.indexOf(start);
    assert.ok(at >= 0, `missing snippet: ${start}`);
    const rest = src.slice(at);
    if (endMarker) {
      const end = rest.indexOf(endMarker);
      assert.ok(end >= 0, `unterminated snippet: ${start}`);
      return rest.slice(0, end + endMarker.length);
    }
    if (start.startsWith('function ')) {
      const end = rest.indexOf('\n}\n');
      assert.ok(end >= 0, `unterminated function: ${start}`);
      return rest.slice(0, end + 3);
    }
    const end = rest.indexOf('\n');
    return end >= 0 ? rest.slice(0, end + 1) : rest;
  };
  const plain = (v) => (v == null ? v : JSON.parse(JSON.stringify(v)));
  const task = (id, overrides = {}) => ({
    id: String(id), n: Number(id), title: `Task ${id}`, status: 'review', state: 'review', attention: 'idle',
    provider: 'antigravity', place: 'panel', parentId: '', runningVia: '', line: 'Last reply text', said: 'Last reply text',
    flag: '', ticket: false, held: false, updatedAt: 1000, statusAt: 1000, turnedAt: 1000, ...overrides,
  });
  const loadHelpers = () => {
    const coreSrc = readBoard('core.js'), uiSrc = readBoard('ui.js'), cardSrc = readBoard('card.js'), accountsSrc = readBoard('accounts.js');
    const ctx = vm.createContext({
      Map, Set, Array, Number, String, Boolean, Object, Math, JSON, Date, Intl, isFinite: Number.isFinite,
      renderRunningWhy: new Map(), renderLiveSet: new Set(), renderOwnSet: new Set(),
      state: { finishing: {}, pendingFinishes: {}, occupied: 0, limit: 4, trusted: true },
      finishing: () => true, closingNow: () => false, scheduledNow: () => false, waiting: () => false,
      panelName: () => 'Antigravity’s panel', waitsWords: () => 'Waiting on work',
      backgroundLine: (t) => ({ kind: 'live', text: 'Waiting on background work', title: t.line || '' }),
      isRunning: (t) => t.state === 'running' || t.state === 'starting',
      heldForWork: (t) => (t.state === 'running' || t.state === 'starting') && t.attention === 'background',
      el: (tag, props, ...kids) => ({ tag, props: props || {}, kids }),
      statusIcon: () => null, statusPill: () => null, agentTag: () => null, cardChips: () => [], taskTreeInfo: () => null,
      treeOrigin: () => null, openedUnderLine: () => null, sessionShort: () => '', providerLabel: () => 'Antigravity',
      modelName: () => '', ageSpan: (at, form) => ({ at, form }),
    });
    ctx.globalThis = ctx;
    vm.runInContext([
      extract(coreSrc, 'const LANE_OF_STATE ='), extract(coreSrc, 'const LANES ='),
      extract(uiSrc, 'const runningWhyOf ='), extract(uiSrc, 'const runningWhyWords =', '\n};'),
      extract(uiSrc, 'function computeRunningWhy('), extract(uiSrc, 'const columnOf ='),
      extract(uiSrc, 'const isEffectivelyRunning ='), extract(uiSrc, 'const turnEnded ='),
      extract(cardSrc, 'function statusLine('), extract(cardSrc, 'function quietSince('),
      extract(cardSrc, 'const QUIET_FLAGS ='), extract(cardSrc, 'function cardHeadEl('),
      extract(accountsSrc, 'const runWord =', '\n};'),
      'globalThis.runningWhyOf = runningWhyOf; globalThis.runningWhyWords = runningWhyWords; globalThis.columnOf = columnOf; globalThis.isEffectivelyRunning = isEffectivelyRunning; globalThis.turnEnded = turnEnded; globalThis.runWord = runWord;',
    ].join('\n'), ctx);
    const bfStart = cardSrc.indexOf('const backgroundFacts ='), bfEnd = cardSrc.indexOf('\n};\n', bfStart);
    vm.runInContext(cardSrc.slice(bfStart, bfEnd + 4) + '\nglobalThis.backgroundFacts = backgroundFacts;', ctx);
    return ctx;
  };

  test('the host and page keep replies in Review even on old commands that promote related work', () => {
    const { laneOf } = require('../host/helpers');
    const coreSrc = readBoard('core.js');
    const ctx = vm.createContext({ Map, Set, Array, Number, String, Boolean, Object, Math, JSON, Date, timelines: new Map(), adapted: new Map(), globalThis: {} });
    vm.runInContext(extract(coreSrc, 'const swarmSig =') + '\n' + coreSrc.slice(coreSrc.indexOf('const LANE_OF_STATE ='), coreSrc.indexOf('function takeBoard(')), ctx);
    const t = ctx.adaptTask({ id: 10, title: 'Coord', state: 'review', group: 'running', running_via: 'agents', provider: 'antigravity', place: 'panel', line: 'Waiting for workers', said: 'Initial plan done', updated: 50 });
    assert.deepEqual([laneOf(t._raw), t.status, t.runningVia, t.reply], ['review', 'review', 'agents', 'Initial plan done']);
    const idle = ctx.adaptTask({ id: 11, title: 'Idle Coord', state: 'running', attention: 'idle', group: 'running', running_via: 'subcards', provider: 'antigravity', place: 'panel', line: 'Paused', said: 'Handed off', updated: 60 });
    assert.deepEqual([laneOf(idle._raw), idle.status, idle.runningVia, idle.reply], ['review', 'review', 'subcards', 'Handed off']);
    const asked = ctx.adaptTask({ ...idle._raw, attention: 'asked' });
    assert.deepEqual([laneOf(asked._raw), asked.status, asked.reply], ['needs', 'needs-input', '']);
  });

  test('a working subtask adds context while its parent and sibling remain in Review', () => {
    const ctx = loadHelpers();
    const tasks = [
      task('1', { status: 'review', state: 'review', flag: 'quiet' }),
      task('2', { parentId: '1', status: 'running', state: 'running', attention: 'working' }),
      task('3', { parentId: '1', status: 'review', state: 'review' }),
      task('4', { parentId: '1', status: 'needs-input', state: 'running', attention: 'asked' }),
      task('5', { parentId: '1', status: 'queued', state: 'queued', attention: '' }),
      task('6', { status: 'done', state: 'done', attention: '' }),
      task('7', { parentId: '6', status: 'running', state: 'running', attention: 'working' }),
      task('8', { parentId: '6', status: 'review', state: 'review' }),
      task('9', { parentId: '10', status: 'review', state: 'review' }),
      task('10', { parentId: '9', status: 'review', state: 'review' }),
    ];
    const why = ctx.computeRunningWhy(tasks, null, () => 0);
    ctx.renderRunningWhy = why;
    assert.deepEqual(plain(why.get('1')), { kind: 'subcards', count: 1 });
    assert.equal(ctx.columnOf(tasks[0]), 'review');
    assert.equal(ctx.isEffectivelyRunning(tasks[0]), false);
    assert.equal(ctx.statusLine(tasks[0]).kind, 'plain');
    assert.equal(ctx.statusLine(tasks[0]).text, 'Turn ended · 1 subtask active');
    assert.equal(ctx.cardHeadEl(tasks[0]).kids[0].kids[1].form, 'review');
    assert.equal(ctx.quietSince(task('1', { state: 'running', attention: 'idle', flag: 'quiet' })), 0);
    assert.equal(ctx.runWord(task('1', { state: 'running', attention: 'idle' })), 'Turn ended · 1 subtask active');
    assert.equal(ctx.backgroundFacts(tasks[0])[1], '1 subtask active');
    assert.deepEqual(plain(why.get('3')), { kind: 'parent' });
    assert.equal(ctx.columnOf(tasks[2]), 'review');
    assert.equal(ctx.statusLine(tasks[2]).text, 'Turn ended · Related task active');
    assert.deepEqual([ctx.columnOf(tasks[3]), ctx.columnOf(tasks[4]), ctx.columnOf(tasks[5])], ['needs-input', 'queued', 'done']);
    assert.equal(why.has('8'), false);
    assert.equal(ctx.columnOf(tasks[7]), 'review');
    assert.deepEqual([why.has('9'), why.has('10')], [false, false]);
  });

  test('related activity scans a deep task chain a bounded number of times', () => {
    const ctx = loadHelpers();
    let reads = 0;
    const kids = new class extends Map {
      get(id) { reads++; return super.get(id); }
    }();
    const tasks = Array.from({ length: 5000 }, (_, i) => task(i + 1, { parentId: i ? String(i) : '' }));
    for (const t of tasks.slice(1)) kids.set(t.parentId, [t]);
    const why = ctx.computeRunningWhy(tasks, kids, (id) => id === '5000' ? 3 : 0);
    assert.deepEqual(plain(why.get('1')), { kind: 'subcards', count: 1 });
    assert.deepEqual(plain(why.get('5000')), { kind: 'agents', count: 3 });
    assert.ok(reads <= tasks.length * 3, `read the child index ${reads} times`);
    assert.equal(ctx.computeRunningWhy(tasks, kids).size, 0);
  });

  test('a cycle counts each worker once, including branches outside the cycle', () => {
    const ctx = loadHelpers();
    const tasks = [
      task(1, { parentId: '2' }), task(2, { parentId: '1' }),
      task(3, { parentId: '1', status: 'running', state: 'running', attention: 'working' }),
      task(4, { parentId: '2' }), task(5, { parentId: '5' }),
    ];
    const why = ctx.computeRunningWhy(tasks, null, (id) => id === '2' ? 2 : 0);
    assert.deepEqual(plain(why.get('1')), { kind: 'subcards', count: 2 });
    assert.deepEqual(plain(why.get('2')), { kind: 'agents', count: 2 });
    assert.deepEqual(plain(why.get('4')), { kind: 'parent' });
    assert.equal(why.has('5'), false);
  });

  test('agent activity is shown and cleared independently of an idle session’s Review status', () => {
    const ctx = loadHelpers();
    const coord = task('1', { status: 'review', state: 'running', attention: 'idle' });
    ctx.renderRunningWhy = ctx.computeRunningWhy([coord], null, (id) => (id === '1' ? 2 : 0));
    assert.equal(ctx.columnOf(coord), 'review');
    assert.deepEqual(plain(ctx.statusLine(coord)), { kind: 'plain', text: 'Turn ended · 2 subagents running', title: 'Last reply text · 2 subagents running' });
    assert.equal(ctx.runWord(coord), 'Turn ended · 2 subagents running');
    assert.equal(ctx.turnEnded(coord), true);
    ctx.renderRunningWhy = ctx.computeRunningWhy([coord], null, () => 0);
    assert.deepEqual([ctx.columnOf(coord), ctx.statusLine(coord).kind, ctx.runWord(coord), ctx.turnEnded(coord)], ['review', 'plain', 'Turn ended', true]);
  });

  test('Control Desk counts only the working member of a family with an idle root', () => {
    const controlSrc = readBoard('looks/control.js');
    const root = task('1', { status: 'review', state: 'review' }), kid = task('2', { parentId: '1', status: 'running', state: 'running', attention: 'working' });
    const helperCtx = loadHelpers(), why = helperCtx.computeRunningWhy([root, kid], null, () => 0);
    helperCtx.renderRunningWhy = why;
    const madeNode = (tag, props, ...kids) => ({ tag, props: props || {}, kids: kids.flat(Infinity).filter(Boolean) });
    const findByCls = (n, cls) => {
      if (!n || typeof n !== 'object') return null;
      if (String(n.props?.cls || '').split(/\s+/).includes(cls)) return n;
      for (const k of n.kids || []) { const hit = findByCls(k, cls); if (hit) return hit; }
      return null;
    };
    const ctx = vm.createContext({
      Map, Set, Array, Number, String, Boolean, Object, Math, JSON, Date,
      document: { createElement: () => ({}) }, registerLook: () => {}, boardUi: { sel: null, subtasks: {} },
      STATUS_INFO: { 'needs-input': { cls: 's-needs', word: 'Needs you' }, running: { cls: 's-running', word: 'Running' }, review: { cls: 's-review', word: 'Review' }, queued: { cls: 's-queued', word: 'Queued' }, done: { cls: 's-done', word: 'Done' } },
      columnOf: helperCtx.columnOf, isEffectivelyRunning: helperCtx.isEffectivelyRunning,
      runningWhyOf: (t) => why.get(t.id) || null, providerKey: (t) => t.provider || 'antigravity', providerLabel: () => 'Antigravity',
      modelName: () => '', effortName: (_p, e) => e, permissionAbout: () => '', permissionName: (_p, p) => p,
      noticeChips: () => [], modeMarks: () => [], asPart: (_k, n) => n, el: madeNode,
      icon: (name) => madeNode('svg', { cls: `ic-${name}` }), statusIcon: (st) => madeNode('span', { cls: `sti-${st}` }),
      ageSpan: () => madeNode('span', { cls: 'age' }), statusLine: (t) => helperCtx.statusLine(Object.assign({}, t)),
      cardActions: () => ({ main: [], stop: null }), eaCardButtons: () => [], eaPeekButton: () => null, leadButton: () => null,
      moreButton: () => null, stopInRow: () => false, saidRepeats: () => false, saidEl: () => null,
      BoardAgents: { strip: () => null, has: () => false, runningCount: () => 0 }, BoardTheme: { rows: (_k, n) => n },
      partOn: () => true, summarySig: (t) => `${t.id}:${t.status}`,
    });
    ctx.globalThis = ctx;
    vm.runInContext(controlSrc, ctx);
    ctx.permPosture = ctx.ControlDesk.permPosture;
    ctx.effortLevel = ctx.ControlDesk.effortLevel;
    const start = controlSrc.indexOf('  function cardOrPodEl('), end = controlSrc.indexOf('\n  const COL_DEFS =', start);
    vm.runInContext([
      extract(controlSrc, '  const podPick ='), extract(controlSrc, '  const podKids =', '\n  };'),
      extract(controlSrc, '  const sp ='), extract(controlSrc, '  const bt ='), extract(controlSrc, '  const dv ='), extract(controlSrc, '  const stCls ='),
      extract(controlSrc, '  function effortMeterEl(', '\n  }'), extract(controlSrc, '  function permBadgeEl(', '\n  }'),
      extract(controlSrc, '  const ultracodeEl ='), extract(controlSrc, '  const peekOf ='), extract(controlSrc, '  const actsRow ='), extract(controlSrc, '  const accountMark ='),
      controlSrc.slice(start, end), 'globalThis.cardOrPodEl = cardOrPodEl;',
    ].join('\n'), ctx);
    const pod = ctx.cardOrPodEl(root, [kid]);
    assert.match(pod.props.cls, /\bcd-pod\b.*\bs-review\b/);
    assert.equal(pod.props.data.status, 'review');
    assert.equal(findByCls(pod, 'cd-pod-track').props.title, '0 of 2 done · 1 running');
    assert.equal(findByCls(pod, 'cd-line').props.text, 'Turn ended · 1 subtask active');
  });
}
