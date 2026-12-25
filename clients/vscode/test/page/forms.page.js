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

pageTest('a card shows its pull request once it was read, and offers both reviews', 'command=0.29.1&view=editor&open=7', async (page, { sent }) => {
  const box = page.locator('.pr-card-box');
  assert.equal(await box.count(), 0);
  const pr = { number: 12, host: 'github', title: 'Rename the settings page', url: 'https://github.com/x/y/pull/12', state: 'OPEN', headRefName: 'entomatica/7', baseRefName: 'main', checksState: 'FAILURE', checksSummary: '1 of 3 failed' };
  await say(page, { type: 'prStatus', taskId: 7, pr, at: Date.now(), error: '' });
  await box.getByText('PR #12: Rename the settings page').waitFor();
  await page.locator('.chip', { hasText: 'PR #12 · Open' }).first().waitFor();
  // Only a click reads it again. What was read stays when that fails, with why.
  assert.equal((await sent('prStatus')).length, 0);
  await box.getByRole('button', { name: 'Refresh PR' }).click();
  assert.deepEqual(await sent('prStatus'), [{ type: 'prStatus', id: 7 }]);
  await say(page, { type: 'prStatus', taskId: 7, pr: null, error: 'gh is not signed in' });
  await box.getByText('It could not be read: gh is not signed in').waitFor();
  assert.equal(await box.getByText('PR #12: Rename the settings page').count(), 1);

  await page.locator('.card.d[data-task="7"] [aria-label^="More"]').first().click();
  await page.getByRole('menuitem', { name: 'Since my last review' }).click();
  assert.deepEqual((await sent('reviewOpen'))[0], { type: 'reviewOpen', id: 7, title: 'Rename the settings page' });
});
