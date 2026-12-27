'use strict';
// A saved theme that moves, sizes and hides parts of the board, on the board itself.
const assert = require('node:assert/strict');
const { pageTest } = require('./browser');

const wear = (page, layout, design, { properties = {}, parts } = {}) => page.evaluate(([l, d, props, set]) => {
  state = { ...state, look: { layout: l, palette: 'theme:t', themes: [{ id: 't', theme: { version: 1, name: 'T', properties: props } }], designs: { t: d }, ...(set ? { parts: set } : {}) } };
  render();
}, [layout, design, properties, parts]);

pageTest('Control Desk: the parts of a card, the columns, the bar and the blocks go where a theme puts them', 'command=0.31.2', async (page) => {
  await wear(page, 'control', {
    base: 'paper',
    elements: { 'card.title': { size: 19 }, 'agent.idle': { off: true } },
    place: {
      card: [['card.title', 'card.agent', '|', 'card.age'], ['card.status', 'card.id'], ['card.line']],
      columns: ['col.queued', 'col.active', 'col.review'], bar: ['bar.settings', 'bar.logo'], 'page.control': { top: ['recipes'], left: ['agents'], bottom: ['decisions'] },
    },
  });
  const seen = await page.evaluate(() => {
    const at = (sel, home = document) => home.querySelector(sel).getBoundingClientRect(), cd = document.querySelector('.cd-card');
    return {
      size: getComputedStyle(cd.querySelector('.tt')).fontSize, sameRow: Math.abs(at('.tt', cd).top - at('.age', cd).top) < 14, before: at('.tt', cd).left < at('.cd-agent', cd).left && at('.cd-agent', cd).left < at('.age', cd).left,
      columns: [...document.querySelectorAll('.cd-col')].sort((a, b) => a.getBoundingClientRect().left - b.getBoundingClientRect().left).map((c) => c.dataset.col),
      gear: at('[data-part~="bar.settings"]').left < at('.ea-bar .ws-emblem').left, left: at('.cd-fleet').right <= at('.cd-body').left, decisions: at('.cd-decisions').top >= at('.cd-body').bottom,
      idle: [...document.querySelectorAll('.cd-dock-idle')].some((n) => n.offsetWidth), board: getComputedStyle(boardRoot).backgroundColor, stop: !!document.querySelector('.cd-card [data-card-action="stop"]'),
    };
  });
  assert.deepEqual(seen, { size: '19px', sameRow: true, before: true, columns: ['queued', 'active', 'review'], gear: true, left: true, decisions: true, idle: false, board: 'rgb(242, 237, 226)', stop: true });
  // Without the theme, the board is as it was.
  await page.evaluate(() => { state = { ...state, look: { layout: 'control', palette: 'editor' } }; render(); });
  assert.deepEqual(await page.evaluate(() => [!!document.querySelector('.d-row, .d-side, .d-mid'), document.querySelector('.cd-card').firstElementChild.className, getComputedStyle(document.querySelector('.cd-dock-idle')).display]), [false, 'cd-meta', 'block']);
}, { width: 2000 });

pageTest('Settings goes before a theme: a part it hides stays hidden where the theme moved it, and the width it sets holds', 'command=0.31.2', async (page) => {
  const design = { elements: { 'card.said': { lines: 3 }, 'inbox.open': { share: 120 } }, place: { tile: [['card.title'], ['card.said', 'card.age']], inbox: ['inbox.list', 'inbox.rail', 'inbox.open'] } };
  const shown = (sel) => page.evaluate((s) => [...document.querySelectorAll(s)].some((n) => n.offsetWidth), sel);
  await wear(page, 'lanes', design, { properties: { 'part.card.age': 'on' } });
  assert.deepEqual([await shown('.tile:not(.s-needs) .said'), await shown('.tile .age')], [true, true]);
  await wear(page, 'lanes', design, { properties: { 'part.card.age': 'on' }, parts: { 'card.said': false, 'card.age': false } });
  assert.deepEqual([await shown('.tile:not(.s-needs) .said'), await shown('.tile .age')], [false, false]);
  await wear(page, 'inbox', design, { properties: { 'part.inbox.listWidth': 260 }, parts: { 'inbox.listWidth': 330 } });
  assert.deepEqual(await page.evaluate(() => [Math.round(document.querySelector('.ib-list').getBoundingClientRect().width), document.querySelector('.ib-list').getBoundingClientRect().left < document.querySelector('.ib-rail').getBoundingClientRect().left]), [330, true]);
});

pageTest('Starter, Operator, List rows and Table keep every action when a theme moves their parts', 'command=0.31.2', async (page) => {
  const actions = () => page.evaluate(() => [...boardRoot.querySelectorAll('[data-card-action], [data-focus-key^="more:"], [data-focus-key^="peek:"]')].map((b) => b.dataset.cardAction || b.dataset.focusKey).sort());
  const places = { starter: { starter: [['card.age', 'card.title'], ['card.agent', 'card.step'], ['card.more', 'card.peek', 'card.main', 'card.stop']] },
    operator: { operator: ['card.buttons', 'op.identity', 'op.state'] }, inbox: { row: [['card.line', 'card.title'], ['card.agent', 'card.peek']] }, table: { table: ['tcol.actions', 'tcol.status', 'tcol.task'] } };
  for (const [layout, place] of Object.entries(places)) {
    await page.evaluate((l) => { state = { ...state, look: { layout: l } }; render(); }, layout);
    const before = await actions();
    await wear(page, layout, { elements: {}, place });
    assert.deepEqual(await actions(), before, layout);
  }
  assert.deepEqual(await page.evaluate(() => [...document.querySelectorAll('.tb tr:first-child')].map((r) => r.cells[0].className)), ['c-act', 'c-act']);
});

pageTest('a theme file with a design comes back as it went, and one of a later version says so', 'command=0.31.2', async (page) => {
  const out = await page.evaluate(() => {
    const theme = { name: 'Mine', properties: { cornerRadius: 9, 'part.bar.logo': 'off' }, design: { base: 'spruce', elements: { 'card.title': { size: 20 } }, place: { bar: ['bar.settings', 'bar.logo'] } } };
    const file = BoardTheme.fileOf(theme), back = BoardTheme.readFile(JSON.stringify({ ...file, elements: { ...file.elements, later: { size: 1 } } }));
    let later = ''; try { BoardTheme.readFile(JSON.stringify({ version: 3, name: 'x', properties: {} })); } catch (e) { later = e.message; }
    const saved = BoardTheme.withTheme({ themes: [], designs: { old: {} } }, 'id', theme), gone = BoardTheme.withoutTheme(saved, 'id');
    return { version: file.version, size: back.design.elements['card.title'].size, first: back.design.place.bar[0], dropped: back.dropped, hidden: back.hidden, later, saved: Object.keys(saved.designs), gone: [gone.themes.length, Object.keys(gone.designs)] };
  });
  assert.match(out.later, /later version/); delete out.later;
  assert.deepEqual(out, { version: 2, size: 20, first: 'bar.settings', dropped: 1, hidden: ['Logo'], saved: ['old', 'id'], gone: [0, ['old']] });
});
