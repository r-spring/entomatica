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

pageTest('Ultracode is a toggle for Claude on a model that has it, goes with the task and stays for the next one', 'command=0.29.2&view=editor&compose=1', async (page, { sent }) => {
  const shown = () => page.evaluate(() => (ultracodeBox.hidden ? '' : ultracodeBox.textContent));
  const choose = (box, value) => page.evaluate(([name, v]) => {
    const menu = name === 'agent' ? providerBox : modelPicker.pick;
    menu.value = v; menu.dispatchEvent(new Event('change'));
  }, [box, value]);
  await choose('agent', 'claude');
  await choose('model', 'opus');
  assert.equal(await shown(), 'Ultracode off');
  await page.getByRole('button', { name: 'Ultracode off' }).click();
  assert.equal(await shown(), 'Ultracode on');
  assert.match(await page.evaluate(() => eaRun.textContent), / · Ultracode · /);
  // A model that does not have it, and back.
  await choose('model', 'sonnet');
  assert.equal(await shown(), '');
  await choose('model', 'opus');
  assert.equal(await shown(), 'Ultracode on');
  await page.evaluate(() => { promptBox.value = 'Rename the page'; submitTask(false); });
  assert.equal((await sent('add'))[0].ultracode, 'on');
  // Claude's next task starts on it. No other agent has it.
  await page.evaluate(() => openComposer());
  assert.equal(await shown(), 'Ultracode on');
  await choose('agent', 'codex');
  assert.equal(await shown(), '');
  await page.evaluate(() => { promptBox.value = 'Check the build'; submitTask(false); });
  assert.equal((await sent('add'))[1].ultracode, '');
  // Edit has what the task was given, and sends only a change.
  await page.evaluate(() => openTaskEditor(renderTasksById.get('7')));
  const menu = page.locator('.task-editor select[aria-label="Ultracode"]');
  assert.equal(await menu.inputValue(), 'on');
  await menu.selectOption('off');
  await page.locator('.task-editor').getByRole('button', { name: 'Save' }).click();
  assert.deepEqual((await sent('edit')).map((m) => m.changes), [{ ultracode: 'off' }]);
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
