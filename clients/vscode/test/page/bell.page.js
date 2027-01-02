'use strict';
// The bell's list while it stays open.
const assert = require('node:assert/strict');
const { pageTest } = require('./browser');

const openBell = async (page) => {
  await page.evaluate(() => window.postMessage({ type: 'notifications', unread: 1, items: [{ id: 'n1', kind: 'needs-you', title: '#3 asked you something.', cardId: '3', at: new Date(Date.now() - 5 * 60000).toISOString() }] }, '*'));
  await page.locator('.nf-badge', { hasText: '1' }).waitFor();
  await page.locator('#notif-btn').click();
  await page.locator('.nf-item').waitFor();
};

pageTest('Attention lists each current decision once, links to the card and remembers visits', 'command=0.36.1&view=sidebar', async (page, {sent}) => {
  await openBell(page);
  const pop = page.locator('.nf-pop');
  await pop.getByRole('button', { name: 'Attention', exact: true }).click();
  await pop.locator('.nf-decision').first().waitFor();
  const rows = await pop.locator('.nf-decision').allTextContents();
  assert.match(rows[0], /#3 Choose the column type/);
  assert.equal(rows.filter(row => row.includes('#7 Rename')).length, 1);
  assert.match(rows.find(row => row.includes('#7 Rename')), /Checks failed/);
  assert.match(rows.find(row => row.includes('#5 Check')), /Waiting on #7/);
  assert.equal(await pop.evaluate(p => p.scrollWidth > p.clientWidth), false);
  await pop.locator('.nf-decision').first().click();
  assert.equal(await page.evaluate(() => boardUi.sel), '3');
  assert.equal((await sent('start')).length, 0);
  await page.locator('#notif-btn').click();
  await pop.getByRole('button', { name: 'Attention', exact: true }).click();
  await pop.getByText(/^New since/).waitFor();
  await pop.getByRole('button', { name: 'Recent', exact: true }).click();
  await pop.locator('.nf-item').waitFor();
}, {width: 340, height: 680});

pageTest('the bell keeps saying how long ago each thing happened', 'command=0.28.0&view=editor', async (page) => {
  await openBell(page);
  assert.equal(await page.locator('.nf-age').textContent(), '5 min');
  // What the page does by itself every thirty seconds.
  await page.evaluate(() => paintAges(document.body));
  assert.equal(await page.locator('.nf-age').textContent(), '5 min');
});

pageTest('the bell’s list stays inside the window when the window is made narrower', 'command=0.28.0&view=editor', async (page) => {
  await openBell(page);
  await page.setViewportSize({ width: 760, height: 800 });
  await page.waitForFunction(() => boardRoot.clientWidth <= 760 && document.querySelector('.nf-pop').getBoundingClientRect().right <= innerWidth, null, { polling: 50 });
});
