'use strict';
const assert = require('node:assert/strict');
const { pageTest } = require('./browser');

for (const layout of ['control', 'lanes', 'inbox', 'focus', 'table', 'orbit', 'tracks', 'edition', 'deck']) {
  pageTest(`the ${layout} layout draws the board's tasks and opens one without an error`, `command=0.28.0&view=editor&layout=${layout}`, async (page) => {
    const card = page.getByText('Review the navigation changes').first();
    await card.waitFor();
    await card.click();
    await page.waitForTimeout(300);
    assert.ok(await page.getByText('Review the navigation changes').count());
  });
}

for (const layout of ['control', 'lanes']) {
  pageTest(`a card in the ${layout} layout says Goal and Swarm, and not what Settings leaves out`, `command=0.30.2&view=editor&layout=${layout}`, async (page) => {
    const marks = () => page.evaluate(() => [...document.querySelectorAll('[data-part="card.goal"], [data-part="card.swarm"]')].filter(isShown).map((mark) => mark.textContent));
    assert.deepEqual(await marks(), ['Goal', 'Swarm']);
    await page.evaluate(() => saveParts({ 'card.goal': false }));
    assert.deepEqual(await marks(), ['Swarm']);
  });
}
