'use strict';
// Tooltips on the real page: a second and a half on a control before its own shows, and the browser
// never shows one of its own in the meantime. The page's clock stands still but for what a test runs.
const assert = require('node:assert/strict');
const { pageTest } = require('./browser');

const BOARD = 'command=0.28.0&view=editor&layout=lanes';
const TITLE = '#board [data-id="1"] button.tt', AGO = '#board [data-id="1"] .ln-ago', TEXT = 'Review the navigation changes';

const stopClock = async (page) => { await page.clock.install(); await page.clock.pauseAt(Date.now() + 1000); };
const pointAt = async (page, selector) => {
  const box = await page.locator(selector).first().boundingBox(), at = { x: box.x + box.width / 2, y: box.y + box.height / 2 };
  await page.mouse.move(at.x, at.y);
  return at;
};
const tip = (page) => page.evaluate(() => document.querySelector('.ea-tip:not([hidden])')?.textContent || '');
// What the browser would show by itself there: the nearest title around what is under the pointer.
const browsersOwn = (page, at) => page.evaluate(({ x, y }) => document.elementFromPoint(x, y).closest('[title]')?.getAttribute('title') || '', at);
// Task 1's title is drawn anew, as a new node: now, or once the page's clock has run `after` ms.
const redraw = (page, after = 0) => page.evaluate(({ title, after }) => {
  const draw = () => {
    const was = document.querySelector(title);
    window.titleBack = false;
    document.addEventListener('pointerover', function seen(e) {
      if (!e.target.closest(title)) return;
      document.removeEventListener('pointerover', seen, true);
      window.titleBack = !was.isConnected;
    }, true);
    const fresh = was.cloneNode(true), focused = document.activeElement === was;
    BoardTooltip.restoreTitle(fresh); was.replaceWith(fresh); if (focused) fresh.focus({ preventScroll: true });
  };
  if (after) setTimeout(draw, after); else draw();
}, { title: TITLE, after });
// The browser says by itself, a frame or two later, that the new title is under the still pointer.
const titleBack = (page) => page.waitForFunction(() => window.titleBack, null, { polling: 25 });

pageTest('a tooltip shows after a second and a half on a control, and the next control waits as long', BOARD, async (page) => {
  await stopClock(page);
  for (const [selector, text] of [[TITLE, TEXT], [AGO, 'Since it said this']]) {
    await pointAt(page, selector);
    assert.equal(await tip(page), '');
    await page.clock.runFor(1499);
    assert.equal(await tip(page), '');
    await page.clock.runFor(1);
    assert.equal(await tip(page), text);
  }
});

pageTest('a disabled button says what it is, and the blank beside it nothing of the card it covers', BOARD, async (page) => {
  await stopClock(page);
  await page.evaluate((title) => {
    const box = document.querySelector(title).getBoundingClientRect(), off = button('Off', () => {}, 'Why it is off'), row = el('div', { cls: 'row', id: 'cover' }, off);
    off.disabled = true; off.id = 'cover-off';
    Object.assign(row.style, { position: 'fixed', zIndex: 99, left: box.left + 'px', top: box.top + 'px', width: box.width + 'px', height: Math.max(40, box.height) + 'px', background: 'black' });
    boardRoot.append(row);
  }, TITLE);
  await pointAt(page, '#cover');
  await page.clock.runFor(1600);
  assert.equal(await tip(page), '');
  await pointAt(page, '#cover-off');
  await page.clock.runFor(1600);
  assert.equal(await tip(page), 'Why it is off');
});

pageTest('a card drawn anew under the pointer keeps the wait, and then the tooltip', BOARD, async (page) => {
  // The click leaves the keyboard in the card, so each redraw takes the focus out and puts it back.
  const at = await pointAt(page, TITLE);
  await page.mouse.click(at.x, at.y);
  await stopClock(page);
  await page.mouse.move(at.x + 2, at.y);
  await page.clock.runFor(1000);
  await redraw(page);
  await titleBack(page);
  // The board puts a lane back in its place by itself, too.
  await page.evaluate((title) => document.querySelector(title).closest('[data-scroll]').dispatchEvent(new Event('scroll')), TITLE);
  await page.clock.runFor(499);
  assert.equal(await tip(page), '');
  await page.clock.runFor(1);
  assert.equal(await tip(page), TEXT);
  await redraw(page);
  await titleBack(page);
  assert.equal(await tip(page), TEXT);
});

pageTest('a card drawn anew just as the wait ends shows the tooltip all the same', BOARD, async (page) => {
  await stopClock(page);
  await pointAt(page, TITLE);
  await redraw(page, 1499);
  await page.clock.runFor(1500);
  await titleBack(page);
  assert.equal(await tip(page), TEXT);
});

pageTest('the browser is left no title to show by itself while the pointer is on a control', BOARD, async (page) => {
  // One with a title of its own inside another with a title.
  assert.equal(await browsersOwn(page, await pointAt(page, AGO)), '');
  // One whose card is drawn anew.
  let at = await pointAt(page, TITLE);
  await redraw(page);
  await titleBack(page);
  assert.equal(await browsersOwn(page, at), '');
  // One that was just clicked, with the pointer left on it. Its title is back once the pointer is gone.
  const button = page.locator('.usage-btn').first();
  at = await pointAt(page, '.usage-btn');
  await page.mouse.click(at.x, at.y);
  assert.equal(await browsersOwn(page, at), '');
  await page.mouse.move(1, 1);
  assert.match(await button.getAttribute('title'), /^Every sign-in/);
  // One whose title is set again each time the board is drawn: Start in the New task form.
  await page.evaluate(() => { openComposer(); taskButton.id = 'start-button'; });
  at = await pointAt(page, '#start-button');
  await page.evaluate(() => render());
  assert.equal(await browsersOwn(page, at), '');
  assert.equal(await page.evaluate(() => !!taskButton.dataset.tipSaved), true);
});
