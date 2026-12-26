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

for (const [layout, cardSel, metaSel, headSel] of [
  ['lanes', '.tile', '.t-m', '.t-h'],
  ['control', '.cd-card, .cd-pod', '.cd-meta', '.cd-head'],
]) {
  pageTest(`a card in the ${layout} layout puts its metadata line above the title`, `command=0.30.2&view=editor&layout=${layout}`, async (page) => {
    const card = page.locator(cardSel).first();
    await card.waitFor();
    const order = await card.evaluate((el, [mSel, hSel]) => {
      const meta = el.querySelector(mSel), head = el.querySelector(hSel);
      return !!(meta && head && (meta.compareDocumentPosition(head) & Node.DOCUMENT_POSITION_FOLLOWING) && meta.getBoundingClientRect().top < head.getBoundingClientRect().top);
    }, [metaSel, headSel]);
    assert.equal(order, true);
    if (layout === 'lanes') {
      await card.locator('button.tt').click();
      const openHead = page.locator('.card.d .d-head').first();
      await openHead.waitFor();
      const openOrder = await openHead.evaluate((head) => {
        const meta = head.querySelector('.d-meta'), title = head.querySelector('.d-title');
        return !!(meta && title && (meta.compareDocumentPosition(title) & Node.DOCUMENT_POSITION_FOLLOWING) && meta.getBoundingClientRect().top < title.getBoundingClientRect().top);
      });
      assert.equal(openOrder, true);
    }
  });
}
