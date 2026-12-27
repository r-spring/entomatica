'use strict';
// What the editor asks of the page (New Task, Search, a card to open), which it asks once.
const assert = require('node:assert/strict');
const { pageTest } = require('./browser');

const say = (page, ...messages) => page.evaluate((list) => { for (const m of list) window.postMessage(m, '*'); }, messages);
const boardLine = (page) => page.evaluate(() => ({ type: 'board', trusted: true, board: { limit: state.limit, occupied: state.occupied, tasks: state.tasks.map((t) => rawOf(t)) } }));

pageTest('New Task asked for while the board is still being read opens the form once it is here', 'command=0.28.0&view=editor', async (page) => {
  const board = await boardLine(page);
  await say(page, { type: 'state', state: { mode: 'loading' } }, { type: 'do', what: 'compose' }, { type: 'state', state: { mode: 'board' } }, board);
  await page.waitForFunction(() => state.mode === 'board' && state.tasks.length && boardUi.compose, null, { polling: 50 });
  assert.equal(await page.evaluate(() => document.activeElement === promptBox), true);
});

pageTest('a card asked for while the board is still being read opens once it is here', 'command=0.28.0&view=editor', async (page) => {
  const board = await boardLine(page);
  await say(page, { type: 'state', state: { mode: 'loading' } }, { type: 'do', what: 'open', value: 7 }, { type: 'state', state: { mode: 'board' } }, board);
  await page.waitForFunction(() => boardUi.sel === '7' && document.querySelector('.card[data-task="7"]'), null, { polling: 50 });
});

pageTest('what was asked for while loading is forgotten when there turns out to be no board', 'command=0.28.0&view=editor', async (page) => {
  const board = await boardLine(page);
  await say(page, { type: 'state', state: { mode: 'loading' } }, { type: 'do', what: 'compose' }, { type: 'state', state: { mode: 'off' } });
  await page.getByText('Entomatica is off in this folder').waitFor();
  await say(page, { type: 'state', state: { mode: 'board' } }, board);
  await page.locator('#board button.tt').first().waitFor();
  assert.equal(await page.evaluate(() => boardUi.compose), false);
});
