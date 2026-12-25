'use strict';
// New task and its drafts, Accounts, Refine draft, chat, Long Horizon and Pull Requests on the real page.
const assert = require('node:assert/strict');
const { pageTest } = require('./browser');

// What the editor would send, and the page drawn after it.
const say = (page, ...messages) => page.evaluate(async (list) => {
  for (const m of list) window.dispatchEvent(new MessageEvent('message', { data: m }));
  render();
}, messages);

pageTest('a sign-in whose usage has not been read yet leaves the board drawn', 'command=0.28.0&view=editor&compose=1', async (page) => {
  await page.evaluate(() => { providerBox.value = 'claude'; providerBox.dispatchEvent(new Event('change')); });
  await say(page, { type: 'usage', usage: [] });
  assert.equal(await page.evaluate(() => accountRoom.textContent), 'Usage unknown');
});

pageTest('a draft copied from the other view keeps the account it was written for', 'command=0.28.0&view=editor&compose=1', async (page) => {
  await say(page, { type: 'prefs', prefs: { 'ui.new-task': JSON.stringify({ provider: 'claude', account: '' }), 'ui.last.claude': JSON.stringify({ account: '', model: 'opus' }) } },
    { type: 'peerDraft', available: true, from: 'sidebar' });
  await page.evaluate(() => peerCopy.click());
  const requestId = await page.evaluate(() => window.harnessSent.findLast((m) => m.type === 'peerDraft' && m.action === 'request')?.requestId);
  assert.ok(requestId, 'the other view was asked for its draft');
  await say(page, { type: 'peerDraft', requestId, fields: { prompt: 'Fix the nav', provider: 'claude', model: 'opus', account: 'home', place: 'terminal' } });
  assert.deepEqual(await page.evaluate(() => [promptBox.value, accountBox.value]), ['Fix the nav', 'home']);
});

pageTest('Refine draft pressed twice asks once, and its answer is shown', 'command=0.28.0&view=editor&compose=1', async (page, { sent }) => {
  await page.evaluate(() => { promptBox.value = 'Rename the settings page'; refineButton.click(); refineButton.click(); });
  assert.equal((await sent('refine')).length, 1);
  await page.getByText('Proposed draft').first().waitFor();
});

pageTest('a name in the chat opens its card', 'command=0.28.0&view=editor', async (page) => {
  await say(page, { type: 'chat', messages: [{ id: 'm1', at: 1, from: '7', fromTitle: 'Rename the settings page', to: 'all', text: 'The router moved.' }] });
  await page.evaluate(() => { document.querySelector('.cb-btn').click(); document.querySelector('.cb-msg .cb-link').click(); });
  assert.equal(await page.evaluate(() => boardUi.sel), '7');
});
