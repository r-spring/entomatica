'use strict';
// The list of the board's parts (media/board/parts.json) and the page that follows it: every part is
// used somewhere, every part the page asks for is in the list, and a value is kept only when it fits.
// New to this project. No browser, no command.
const { test } = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

const media = path.join(__dirname, '..', 'media');
const list = require('../media/board/parts.json');
const manifest = require('../media/board/manifest.js');
const read = (...name) => fs.readFileSync(path.join(...name), 'utf8');
const sources = [...manifest.scripts.filter((name) => name !== 'board/settings.js').map((name) => read(media, name)), read(__dirname, '..', 'extension.js')].join('\n');
const known = new Map(list.parts.map((part) => [part.id, part]));

test('npm test runs every test file there is', () => {
  const named = require('../package.json').scripts.test.split(' ');
  assert.deepEqual(fs.readdirSync(__dirname).filter((name) => name.endsWith('.test.js') && !named.includes('test/' + name)), []);
});

test('every part of the board is in a group once, and does something', () => {
  const groups = new Set(list.groups.map(([id]) => id));
  assert.equal(known.size, list.parts.length, 'an id is there twice');
  const idle = [];
  for (const part of list.parts) {
    assert.ok(groups.has(part.id.split('.')[0]) && part.name, part.id);
    if (part.always || part.css || part.theme || part.var || part.at) continue;
    if (sources.includes(`"${part.id}"`) || sources.includes(`'${part.id}'`)) continue;
    // Asked for by a name put together: orderText (card.js) and showParts (extension.js).
    if (/^new\.(after|checks)$|^vscode\.(addTask|openBoard|search)$/.test(part.id)) continue;
    idle.push(part.id);
  }
  assert.deepEqual(idle, []);
});

test('every part the page or the extension asks for is in the list', () => {
  const asked = new Set();
  for (const [, id] of sources.matchAll(/(?:partOn|partValue|asPart|ifPart|cardPart|savePart|this\.part)\(["']([a-z]+\.\w+)["']/g)) asked.add(id);
  for (const [, ids] of sources.matchAll(/\["([a-z]+\.\w+)", \w+(?:Box|Btn|eaPalette|eaBack|eaUndo|eaSearch|eaPrs)\]/g)) asked.add(ids);
  assert.ok(asked.size > 60, String(asked.size));
  assert.deepEqual([...asked].filter((id) => !known.has(id)), []);
});

// The page's half, with a page that only holds the list.
function page(look = {}, prefs = {}) {
  const sent = [];
  const context = vm.createContext({
    document: { getElementById: () => ({ textContent: JSON.stringify(list) }) },
    state: { look, prefs }, send: (type, extra) => sent.push({ type, ...extra }),
    boardPref: (key) => JSON.parse(context.state.prefs['ui.' + key]),
  });
  vm.runInContext(read(media, 'board', 'parts.js'), context);
  return { sent, run: (code) => vm.runInContext(code, context), get state() { return context.state; } };
}
const plain = (value) => JSON.parse(JSON.stringify(value));

test('a part is shown until it is switched off, and one at its default is not kept', () => {
  const p = page({ layout: 'lanes', parts: { 'card.age': 'sometimes', 'open.timeline': 'hidden', 'card.title': false } });
  assert.equal(p.run('partOn("card.age")'), true, 'a value that does not fit counts as none');
  assert.equal(p.run('partOn("open.timeline")'), false);
  assert.equal(p.run('partOn("card.title")'), true, 'one that is always shown');
  assert.equal(p.run('partOn("new.title")'), false, 'the one that starts off');
  assert.equal(p.run('partValue("layout.board")'), 'lanes');
  p.run('saveParts({ "card.age": false, "open.timeline": "shown", "layout.board": "table", "motion.all": false, "acct.warm": 101, "card.title": false })');
  assert.deepEqual(plain(p.state.look), { layout: 'table', motion: false, parts: { 'card.age': false, 'card.title': false } });
  assert.deepEqual(plain(p.sent[0].set), { 'card.age': false, 'layout.board': 'table', 'motion.all': false });
  assert.deepEqual(plain(p.sent[0].unset), ['open.timeline', 'acct.warm']);
  assert.equal(p.run('partRules()').length, 2, 'one rule for each part that is off: card.age, and the title box of New task');
});

test('what one board kept for its cards moves into the look once, and never over what is set there', () => {
  const p = page({ parts: { 'open.work': 'collapsed' } }, { 'ui.card-size': '"roomy"', 'ui.title-field': 'true', 'ui.card-parts': '{"prompts":"hidden","work":"hidden","checks":"loud"}', 'ui.order': '{}' });
  p.run('takeBoardParts()');
  assert.deepEqual(p.sent, [], 'not before the look has arrived');
  p.run('lookArrived = true; takeBoardParts(); takeBoardParts();');
  assert.deepEqual(plain(p.state.look.parts), { 'open.work': 'collapsed', 'card.size': 'roomy', 'new.title': true, 'open.turns': 'hidden', 'open.prompt': 'hidden' });
  assert.deepEqual(plain(p.state.prefs), { 'ui.order': '{}' });
  assert.deepEqual(p.sent.filter((m) => m.type === 'pref').map((m) => [m.key, m.clear]), [['ui.card-size', true], ['ui.title-field', true], ['ui.card-parts', true]]);
  assert.equal(p.sent.filter((m) => m.type === 'lookParts').length, 1);
});
