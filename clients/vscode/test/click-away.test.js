'use strict';
// A click elsewhere on the board closes what is open in front of the cards (media/board/click-away.js).
// Also the page's own parts of it: what is open and where the keyboard goes then (shell.js), and when
// a dialog lets a click outside close it (core.js).
const { test } = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');
const { create, SLIP } = require('../media/board/click-away.js');

const source = (name) => fs.readFileSync(path.join(__dirname, '..', 'media', name), 'utf8');

// A page with these layers open, topmost first. `closed` names those a click has closed.
function page(...names) {
  const p = { closed: [], menu: false, focus: null, layers: [] };
  p.layer = (name, more = {}) => {
    const layer = { el: { contains: (node) => node?.in === name }, close: (how) => { p.closed.push(name); p.how = how; p.shut(layer); }, ...more };
    return layer;
  };
  p.shut = (layer) => { p.layers = p.layers.filter((x) => x !== layer); };
  p.layers = names.map((name) => p.layer(name));
  let after = null;
  const away = create({ layers: () => p.layers, menuOpen: () => p.menu, focused: () => p.focus, later: (fn) => { after = fn; } });
  // `on` is what was pressed, `does` what the click's own handlers do.
  p.click = ({ on = {}, does = () => {}, button = 0, detail = 1, slip = 0, press = true } = {}) => {
    const target = { closest: () => null, ...on };
    after = null;
    if (press) away.down({ button, target, clientX: 100, clientY: 100 });
    away.click({ detail, target, clientX: 100 + slip, clientY: 100 });
    does();
    after?.();
    return p.closed;
  };
  return p;
}

test('a click elsewhere closes the topmost layer only, after the click has done what it was for', () => {
  const p = page('new task', 'card');
  p.click({ does: () => assert.deepEqual(p.closed, [], 'nothing closes before the click is handled') });
  assert.deepEqual(p.closed, ['new task']);
  assert.deepEqual(p.how, { away: true });
  assert.deepEqual(p.click(), ['new task', 'card']);
  assert.deepEqual(p.click(), ['new task', 'card'], 'with nothing open there is nothing to close');
});

test('what is not a click elsewhere closes nothing', () => {
  const within = (wanted) => ({ closest: (selector) => (selector.split(', ').includes(wanted) ? {} : null) });
  for (const [what, how] of Object.entries({
    'a click inside it': { on: { in: 'card' } },
    'a click in a dialog': { on: within('dialog') },
    'New task from selection': { on: within('.sel-action') },
    'the right button': { button: 2 },
    'a drag, or text being selected': { slip: SLIP },
    'the second click of a double-click': { detail: 2 },
    'a button pressed from the keyboard': { press: false, detail: 0 },
  })) assert.deepEqual(page('card').click(how), [], what);
  const p = page('card');
  p.menu = true;
  assert.deepEqual(p.click({ does: () => { p.menu = false; } }), [], 'a click that closes a menu');
  assert.deepEqual(p.click({ slip: SLIP - 1 }), ['card'], 'a hand that is not quite still');
});

test('a layer the click changed, or that is busy, is left alone', () => {
  let p = page('card');
  p.layers[0].id = '7';
  assert.deepEqual(p.click({ does: () => { p.layers = [{ ...p.layers[0], id: '8' }]; } }), [], 'another card opened in its place');
  p = page('filters');
  assert.deepEqual(p.click({ does: () => p.shut(p.layers[0]) }), [], 'its own button closed it');
  p = page('new task');
  assert.deepEqual(p.click({ does: () => { p.focus = { in: 'new task' }; } }), [], 'a recipe filled it in');
  p = page('new task', 'card');
  p.layers[0].busy = true;
  assert.deepEqual(p.click(), [], 'dictating into it, and what is under it waits too');
  p = page('new task', 'filters');
  p.layers[0].el = null;
  assert.deepEqual(p.click(), ['filters'], 'a page of its own has nothing beside it to click');
});

// The page's own functions, run on a board that is nothing but what they touch.
function shell() {
  const src = source('board/shell.js');
  const parts = [/^function focusBack\([\s\S]*?^\}/m, /^function closeCard\([\s\S]*?^\}/m, /^function closeComposer\([\s\S]*?^\}/m,
    /^const openLayers = [\s\S]*?^\]\.filter\(Boolean\);/m, /^function closeTopLayer\([\s\S]*?^\}/m].map((part) => src.match(part)?.[0]);
  assert.ok(parts.every(Boolean), 'the parts of shell.js are there');
  const body = {}, focused = [];
  const node = (name) => ({ name, focus: (how) => { focused.push([name, how?.preventScroll ? 'without scrolling' : '']); ctx.document.activeElement = ctx.titles[name]; } });
  const popup = (name) => () => (ctx.open[name] ? { el: name, close: () => { ctx.open[name] = false; } } : null);
  const ctx = vm.createContext({
    boardUi: { sel: null, compose: false, accounts: false, accountsProvider: '', filtersOpen: false }, open: {}, titles: {},
    setUi: (patch) => Object.assign(ctx.boardUi, patch), toggleAccounts: (on) => { ctx.boardUi.accounts = on; },
    announce() {}, dropDictation() {}, composerOpener: null, dictating: null, isShown: () => true, cssEsc: String,
    firstShown: (selector) => ctx.titles[selector.includes('tt:') ? 'title' : 'new'],
    document: { body, activeElement: body }, LOOK_IMPLS: { control: { cardOverlay: () => true }, table: { cardOverlay: () => false } },
    look: 'control', currentLook: () => ctx.look, currentMode: () => 'wide',
    BoardTheme: { layer: popup('appearance') }, chatBoardPopup: popup('chat'), notifBoardPopup: popup('bell'),
    filterPop: 'filters', accountsPop: 'accounts', composerBox: { closest: () => 'new task' }, boardRoot: { querySelector: () => 'card' },
  });
  ctx.titles = { title: node('title'), new: node('new') };
  const page = vm.runInContext(`${parts.join('\n')}\n({ openLayers, closeTopLayer, closeCard, closeComposer });`, ctx, { filename: 'shell-layers.js' });
  return { ctx, page, focused, body };
}

test('the page lists what is open topmost first, and Escape closes the first of them', () => {
  const { ctx, page } = shell();
  assert.equal(page.closeTopLayer(), false);
  Object.assign(ctx.boardUi, { sel: '7', compose: true, accounts: true, filtersOpen: true });
  Object.assign(ctx.open, { appearance: true, chat: true, bell: true });
  const shown = () => Array.from(page.openLayers(), (layer) => layer.el);
  assert.deepEqual(shown(), ['appearance', 'chat', 'bell', 'filters', 'accounts', 'new task', 'card']);
  for (let left = shown(); left.length; left = left.slice(1)) {
    assert.deepEqual(shown(), left);
    assert.equal(page.closeTopLayer(), true);
  }
  assert.deepEqual(shown(), []);
  // A card that opens among the rows is in front of nothing.
  Object.assign(ctx, { look: 'table' });
  ctx.boardUi.sel = '7';
  assert.deepEqual(shown(), []);
});

test('only what you dictate into is busy', () => {
  const { ctx, page } = shell();
  Object.assign(ctx.boardUi, { sel: '7', compose: true });
  const busy = (target) => { ctx.dictating = target && { target }; return Array.from(page.openLayers()).filter((layer) => layer.busy).map((layer) => layer.el); };
  assert.deepEqual([busy(null), busy('prompt'), busy('type:7'), busy('type:8')], [[], ['new task'], ['card'], []]);
});

test('after a click elsewhere the keyboard stays where the click put it, and is never lost', () => {
  for (const [close, open, back] of [['closeCard', { sel: '7' }, 'title'], ['closeComposer', { compose: true }, 'new']]) {
    const { ctx, page, focused, body } = shell();
    const shut = (at, how) => { Object.assign(ctx.boardUi, open); ctx.document.activeElement = at; focused.length = 0; page[close](how); return focused.flat(); };
    const search = {};
    assert.deepEqual(shut(search, { away: true }), [], `${close}: the box that was clicked keeps it`);
    assert.deepEqual(shut(body, { away: true }), [back, 'without scrolling'], `${close}: a click on nothing gives it back`);
    assert.deepEqual(shut(search), [back, ''], `${close}: its own X takes it back`);
  }
});

test('a click outside a dialog closes it until it holds something unsaved', () => {
  const src = source('board/core.js');
  const parts = [src.match(/^function openDialog\([\s\S]*?^\}/m)?.[0], src.match(/^const holdDialog = .+$/m)?.[0]];
  assert.ok(parts.every(Boolean), 'openDialog and holdDialog are in core.js');
  const openDialog = vm.runInNewContext(`${parts.join('\n')}\nopenDialog;`, { document: { body: { append() {} } } });
  const dialog = () => ({ open: false, closedby: null, setAttribute(name, value) { this[name] = value; }, showModal() { this.open = true; } });

  const edit = dialog();
  openDialog(edit);
  assert.deepEqual([edit.open, edit.closedby], [true, 'any']);
  edit.oninput({ isTrusted: false });
  assert.equal(edit.closedby, 'any', 'filled in by the page');
  edit.onchange({ isTrusted: true });
  assert.equal(edit.closedby, 'closerequest', 'changed by the person');
  openDialog(edit);
  assert.equal(edit.closedby, 'closerequest', 'asked for again while it is open');
  edit.open = false;
  openDialog(edit);
  assert.equal(edit.closedby, 'any', 'opened anew');

  const controls = dialog();
  openDialog(controls, { live: true });
  assert.deepEqual([controls.closedby, controls.oninput], ['any', undefined], 'its choices apply at once');
});

test('the page loads the rule before board.js, which hears every click first', () => {
  const { scripts } = require('../media/board/manifest.js');
  assert.ok(scripts.includes('board/click-away.js') && scripts.indexOf('board/click-away.js') < scripts.indexOf('board.js'));
  const board = source('board.js');
  assert.match(board, /BoardClickAway\.create\(\{ layers: \(\) => \(partOn\("keys\.clickAway"\) \? openLayers\(\) : \[\]\), /);
  for (const [event, part] of [['pointerdown', 'down'], ['click', 'click']]) assert.ok(board.includes(`window.addEventListener("${event}", clickAway.${part}, true);`), event);
});
