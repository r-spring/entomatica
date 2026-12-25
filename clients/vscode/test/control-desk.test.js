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
    ],
  });
  assert.equal(custom.length, 2);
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

test('Control Desk: default shared layout in shell.js and extension.js', () => {
  const shell = fs.readFileSync(here('media/board/shell.js'), 'utf8');
  assert.match(shell, /const sharedLook = \(\) => activeLook\(state\.look\?\.layout\) \|\| "control";/);
  assert.match(shell, /const CLASSIC_LOOKS = \["control",/);

  const ext = fs.readFileSync(here('extension.js'), 'utf8');
  assert.match(ext, /const LAYOUTS = \[\s*\['control', 'Control Desk'/);
  assert.match(ext, /typeof this\.look\.layout === 'string' \? this\.look\.layout : 'control';/);
  assert.match(ext, /layouts\.some\(\(\[value\]\) => value === raw\) \? raw : 'control';/);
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
    state: {}, ea: { seen: new Map() }, LOOK_IMPLS: {}, currentLook: () => 'control',
    renderTasksById: new Map(tasks.map((t) => [t.id, t])), renderOwnSet: new Set(['2']),
    isRunning: (t) => t.state === 'running' || t.state === 'starting', eaRevision: () => 'r',
    openCard: (id) => did.push(['card', id]), send: (type, { id }) => did.push([type, id]),
    saveBoardUi() {}, announce() {}, render() {},
  });
  vm.runInContext([rule[0], clicks[0], byClick[0], activate[0]].join('\n'), ctx);
  const click = () => { did.length = 0; for (const t of tasks) ctx.activateCard(t.id); return did.map(([what, id]) => `${what} ${id}`); };

  assert.deepEqual(click(), ['show 1', 'show 2', 'show 3', 'card 4', 'card 5', 'card 6', 'card 7']);
  assert.deepEqual([...ctx.ea.seen.keys()], ['1', '2', '3'], 'a session brought up counts as looked at');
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
