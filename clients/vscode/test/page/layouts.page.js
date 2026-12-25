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
