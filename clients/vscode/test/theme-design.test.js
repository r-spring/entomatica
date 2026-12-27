'use strict';
// The design of a theme as data: what is kept of one that is read, how a part moves, and the style sheet it becomes.
const assert = require('node:assert/strict');
const { test } = require('node:test');
const BoardDesign = require('../media/board/design.js');
const parts = new Map(require('../media/board/parts.json').parts.map((p) => [p.id, p]));

test('every part of a design names a row of Settings that is there, and every place names parts that are', () => {
  for (const e of BoardDesign.ELEMENTS.values()) {
    if (e.part) assert.ok(parts.has(e.part) && !parts.get(e.part).always && !parts.get(e.part).person, `${e.id}: ${e.part}`);
    if (e.part) assert.ok(!e.keep && !e.can.has('off'), `${e.id} says whether it is shown in one place only`);
    for (const row of Object.values(e.links || {})) assert.equal(parts.get(row)?.kind, 'number', `${e.id}: ${row}`);
  }
  for (const place of Object.values(BoardDesign.PLACES)) for (const id of place.ids) assert.ok(id === '|' || BoardDesign.get(id), `${place.id}: ${id}`);
});

test('a design keeps what it knows, and counts what it leaves out', () => {
  const { design, dropped } = BoardDesign.clean({
    base: 'paper',
    elements: { 'card.title': { size: 18, text: '@accent', lines: 2 }, 'card:needs': { fill: '#402000', size: 20 }, 'card.stop': { off: true }, 'newtask': { fill: 'url(x)' }, nothing: { size: 12 } },
    place: { bar: ['bar.settings', 'bar.logo'], tile: 'no', other: [] },
  });
  assert.deepEqual(design.elements, { 'card.title': { size: 18, text: '@accent' }, 'card:needs': { fill: '#402000' } });
  assert.equal(design.base, 'paper');
  assert.equal(design.place.bar[0], 'bar.settings');
  assert.equal(new Set(design.place.bar).size, BoardDesign.PLACES.bar.ids.length, 'every part of the bar is still in it');
  // Lines of a title are Settings', a state sets no size, Stop cannot be turned off, and only colors are colors.
  assert.equal(dropped, 7);
});

test('a part of a card moves beside another, to a row of its own and to the far side', () => {
  const at = (rows, id) => rows.findIndex((row) => row.includes(id));
  const beside = BoardDesign.move('card', undefined, 'card.age', { beside: 'card.agent', side: 'after' });
  assert.deepEqual(beside[0].slice(0, 2), ['card.agent', 'card.age']);
  const own = BoardDesign.move('card', beside, 'card.age', { beside: 'card.line', side: 'below' });
  assert.deepEqual(own[at(own, 'card.age')], ['card.age']);
  assert.equal(at(own, 'card.age'), at(own, 'card.line') + 1);
  const far = BoardDesign.move('card', own, 'card.age', { far: 'end', in: 'card.agent' });
  assert.deepEqual(far[0].slice(-2), ['|', 'card.age']);
  const zones = BoardDesign.move('page.control', undefined, 'agents', { zone: 'left', at: 0 });
  assert.deepEqual([zones.left, zones.top], [['agents'], ['recipes', 'decisions']]);
});

test('what Settings hides stays hidden, whatever a design gives it', () => {
  const design = { elements: { 'card.said': { lines: 3 } }, place: {} };
  assert.doesNotMatch(BoardDesign.css(design), /display: none/);
  const css = BoardDesign.css(design, { partOn: (id) => id !== 'card.said', hide: ['.said'] });
  assert.ok(css.indexOf(':where(.said)') > css.indexOf('-webkit-line-clamp: 3'), 'the rule that hides it comes last');
  assert.match(css, /:where\(\.said\):not\(\[hidden\], #_ #_\) \{ display: none !important; \}/);
});

test('high contrast takes sizes and places, and no colors', () => {
  const css = BoardDesign.css({ elements: { 'card.title': { size: 18, text: '#ff0000' }, card: { fill: '#00ff00', shadow: { x: 0, y: 2, blur: 8, spread: 0, color: '#000000' } } }, place: {} }, { hc: true });
  assert.match(css, /font-size: 18px/);
  assert.doesNotMatch(css, /#ff0000|#00ff00|box-shadow/);
});
