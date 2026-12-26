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

pageTest('compact density and narrow sidebar keep card metadata above the title without overflow', 'command=0.30.2&layout=lanes', async (page) => {
  await page.evaluate(() => saveParts({ 'size.density': 'compact' }));
  const lanes = await page.locator('.tile').first().evaluate((el) => {
    const meta = el.querySelector('.t-m'), head = el.querySelector('.t-h');
    return {
      above: !!(meta && head && meta.getBoundingClientRect().bottom <= head.getBoundingClientRect().top + 1),
      overflowX: el.scrollWidth > el.clientWidth + 1,
      metaFont: meta ? getComputedStyle(meta).fontSize : '',
      pad: getComputedStyle(el).padding,
    };
  });
  assert.deepEqual(lanes, { above: true, overflowX: false, metaFont: '12px', pad: '5px 8px' });

  await page.evaluate(() => saveParts({ 'card.size': 'compact' }));
  const hidden = await page.locator('.tile .t-m').first().evaluate((m) => getComputedStyle(m).display);
  assert.equal(hidden, 'none');

  await page.evaluate(() => saveParts({ 'card.size': 'normal', 'layout.board': 'control' }));
  await page.locator('.cd-card, .cd-pod').first().waitFor();
  const control = await page.locator('.cd-card, .cd-pod').first().evaluate((el) => {
    const meta = el.querySelector('.cd-meta'), head = el.querySelector('.cd-head');
    return {
      above: !!(meta && head && meta.getBoundingClientRect().bottom <= head.getBoundingClientRect().top + 1),
      overflowX: el.scrollWidth > el.clientWidth + 1,
      pad: getComputedStyle(el).padding,
    };
  });
  assert.deepEqual(control, { above: true, overflowX: false, pad: '5px 8px' });
}, { width: 280, height: 800 });
