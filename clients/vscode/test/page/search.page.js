'use strict';
// Search cards: what it says it looks in is what it looks in.
const assert = require('node:assert/strict');
const { pageTest } = require('./browser');

const search = async (page, text) => {
  await page.locator('#board-search').fill(text);
  // The search box draws on the next frame.
  await page.waitForFunction((want) => boardUi.query === want && searchInputRaf === undefined, text, { polling: 50 });
  return page.evaluate(() => [...new Set([...document.querySelectorAll('#board button.tt')].filter((n) => n.getClientRects().length).map((n) => n.closest('[data-id]').dataset.id))]);
};

pageTest('search finds a card by its title, by the text of its prompt and by its number', 'command=0.28.0&view=editor&layout=inbox', async (page) => {
  assert.deepEqual(await search(page, 'linux build'), ['5']);
  assert.deepEqual(await search(page, 'report what fails'), ['5']);
  assert.deepEqual(await search(page, '#5'), ['5']);
});

pageTest('search finds a card by the name of its model once the list of models has come', 'command=0.28.0&view=editor&layout=inbox', async (page) => {
  assert.deepEqual(await search(page, 'zeppelin'), []);
  await page.evaluate(() => {
    const providers = JSON.parse(JSON.stringify(state.models));
    providers.claude.choices.find((c) => c.value === 'fable').label = 'Zeppelin 5';
    window.postMessage({ type: 'models', providers }, '*');
  });
  await page.getByText('Zeppelin 5').first().waitFor();
  assert.equal(await page.locator('#board button.tt', { hasText: 'Review the navigation changes' }).first().isVisible(), true);
});
