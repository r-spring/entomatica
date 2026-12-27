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
  const text = await page.evaluate(() => { const r = getSelection().getRangeAt(0).getBoundingClientRect(); return { left: r.left, top: r.top, bottom: r.bottom }; });
  // Below the text, or above it where the window ends.
  assert.ok(Math.min(Math.abs(bar.top - text.bottom), Math.abs(text.top - bar.bottom)) < 12 && Math.abs(bar.left - text.left) < 12, JSON.stringify({ bar, text }));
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

pageTest('a button keeps the focus when the board is drawn again, though it has no key', 'command=0.28.0&view=editor&layout=lanes', async (page) => {
  const after = await page.evaluate(() => {
    const place = document.createElement('div'); boardRoot.append(place);
    const draw = () => place.replaceChildren(...['One', 'Next page', 'Next page'].map((text) => Object.assign(document.createElement('button'), { textContent: text })));
    draw(); place.children[2].focus(); keepFocus(draw);
    return [...place.children].indexOf(document.activeElement);
  });
  assert.equal(after, 2);
});

pageTest('a card is drawn again when what it shows beside its task changes', 'command=0.28.0&view=editor&layout=lanes', async (page) => {
  const changed = await page.evaluate(() => {
    const t = state.tasks[0], differs = (sig, change) => { const was = sig(t); change(); return sig(t) !== was; };
    state.occupied = state.limit;
    return {
      panel: differs(openCardSig, () => { state.codexPanel = 'changed'; }), terminal: differs(openCardSig, () => { state.cardTerminal = { enabled: true }; }),
      slots: differs(summarySig, () => { state.limit -= 1; }), closing: differs(summarySig, () => { renderClosingSet.add(t.id); }),
    };
  });
  assert.deepEqual(changed, { panel: true, terminal: true, slots: true, closing: true });
});

pageTest('the list of more targets stays open while the board is drawn again', 'command=0.28.0&view=editor&layout=lanes', async (page) => {
  const stays = await page.evaluate(() => {
    document.querySelector('.cb-btn').click();
    const target = document.querySelector('.cb-select');
    target.value = [...target.options].map((o) => o.value).filter(Boolean)[0]; target.dispatchEvent(new Event('change'));
    const add = document.querySelector('.cb-add-select'), was = add.options[1]; target.dispatchEvent(new Event('change'));
    return !!was && add.options[1] === was;
  });
  assert.equal(stays, true);
});

pageTest('selecting text copies nothing, and what is selected stays so until Ctrl+C has copied it', 'command=0.28.0&view=editor&layout=lanes', async (page, { sent }) => {
  await page.context().grantPermissions(['clipboard-read', 'clipboard-write']);
  await page.evaluate(() => navigator.clipboard.writeText('what was there'));
  await page.locator('#board [data-id="7"] button.tt').click();
  await page.waitForFunction(() => { const y = document.querySelector('.card[data-task="7"] .reply')?.getBoundingClientRect().y, still = y !== undefined && y === window.replyAt; window.replyAt = y; return still; }, null, { polling: 500 });
  // Three presses take a whole paragraph, as a person does it.
  await page.locator('.card[data-task="7"] .reply').first().click({ clickCount: 3, position: { x: 40, y: 10 } });
  const text = await page.evaluate(() => getSelection().toString().trim());
  assert.ok(text.length > 3);
  // Longer than the two seconds that a selection used to be kept for, with the board asked to draw meanwhile.
  await page.waitForTimeout(2300);
  assert.equal(await page.evaluate(() => { queueRender(); return renderHeld; }), true, 'the board waits');
  assert.equal(await page.evaluate(() => getSelection().toString().trim()), text);
  assert.deepEqual([(await sent('copyText')).length, await page.evaluate(() => navigator.clipboard.readText())], [0, 'what was there']);
  await page.keyboard.press('Control+C');
  await page.waitForFunction(() => !selectHold.holding() && !renderHeld, null, { polling: 50 });
  assert.equal((await page.evaluate(() => navigator.clipboard.readText())).trim(), text);
  // Right-click on it leaves the editor's own menu, with Copy, to come.
  assert.equal(await page.evaluate(() => { const n = getSelection().anchorNode?.parentElement || document.querySelector('.card[data-task="7"] .reply'); if (getSelection().isCollapsed) getSelection().selectAllChildren(n); return n.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true })); }), true);
});
