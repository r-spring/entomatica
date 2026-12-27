'use strict';
// The small pieces that share the board's `.vs` class but not its place: `.vs` fills the window, so
// each of them has to say where it goes instead.
const assert = require('node:assert/strict');
const { pageTest } = require('./browser');

const box = (page, selector) => page.evaluate((s) => { const r = document.querySelector(s).getBoundingClientRect(); return { left: r.left, top: r.top, right: r.right, bottom: r.bottom, width: r.width, height: r.height }; }, selector);
// Whether a click in the middle of it lands on it.
const onTop = (page, selector) => page.evaluate((s) => { const e = document.querySelector(s), r = e.getBoundingClientRect(), hit = document.elementFromPoint(r.x + r.width / 2, r.y + r.height / 2); return !!hit && e.contains(hit); }, selector);

pageTest('selecting text in a card shows a small button by the text, and leaves the board in reach', 'command=0.28.0&view=editor&layout=lanes', async (page) => {
  await page.locator('#board [data-id="7"] button.tt').click();
  // What the card asks its host for moves the text when it comes: select once that is in.
  await page.waitForFunction(() => { const y = document.querySelector('.card[data-task="7"] .reply')?.getBoundingClientRect().y, still = y !== undefined && y === window.replyAt; window.replyAt = y; return still; }, null, { polling: 500 });
  await page.locator('.card[data-task="7"] .reply').first().selectText();
  await page.waitForSelector('.sel-action:not([hidden])');
  if (process.env.SHOT) await page.screenshot({ path: process.env.SHOT + '-selection.png' });
  const bar = await box(page, '.sel-action');
  assert.ok(bar.width < 260 && bar.height < 60, 'it is ' + bar.width + ' x ' + bar.height);
  assert.equal(await onTop(page, '.sel-action button'), true);
  const text = await page.evaluate(() => { const r = getSelection().getRangeAt(0).getBoundingClientRect(); return { left: r.left, bottom: r.bottom }; });
  assert.ok(Math.abs(bar.top - text.bottom) < 12 && Math.abs(bar.left - text.left) < 12, JSON.stringify({ bar, text }));
});

for (const width of [1200, 360]) {
  pageTest('the newer sidebar banner sits between the bar and the board, at ' + width + ' pixels', 'command=0.28.0&view=editor&layout=lanes&newer=0.6.4', async (page) => {
    await page.waitForSelector('.newer-bar:not([hidden])', { state: 'attached' });
    if (process.env.SHOT) await page.screenshot({ path: process.env.SHOT + '-newer-' + width + '.png' });
    const [head, banner, board] = [await box(page, '.ea-bar'), await box(page, '.newer-bar'), await box(page, '#board')];
    assert.ok(banner.height < 120, 'it is ' + banner.height + ' high');
    assert.ok(banner.top >= head.bottom - 1 && board.top >= banner.bottom - 1, JSON.stringify({ head, banner, board }));
    assert.equal(await onTop(page, '.newer-bar .b-sec'), true);
    // Dismissed, it gives its room back to the board.
    await page.locator('.newer-bar button[aria-label="Dismiss"]').click();
    await page.waitForFunction(() => Math.abs(document.querySelector('#board').getBoundingClientRect().top - document.querySelector('.ea-bar').getBoundingClientRect().bottom) <= 1);
  }, { width });
}
