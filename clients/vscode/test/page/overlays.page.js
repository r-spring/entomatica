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

pageTest('the Peek card auto-fits the tab, moves by its bar, resizes by its edges, re-clamps on shrink, and resets', 'command=0.28.0&view=editor&layout=lanes', async (page) => {
  await page.locator('#board [data-id="7"] button.tt').click();
  await page.waitForSelector('.drawer:not([hidden]) .card[data-task="7"]');
  const fit = async (label) => {
    const [b, d] = [await box(page, '#board'), await box(page, '.drawer')];
    assert.ok(d.left >= b.left - 1 && d.top >= b.top - 1 && d.right <= b.right + 1 && d.bottom <= b.bottom + 1, `${label}: ${JSON.stringify({ b, d })}`);
    assert.ok(d.width <= b.width + 1 && d.height <= b.height + 1, `${label} overflow: ${JSON.stringify({ b, d })}`);
    return { b, d };
  };
  const start = await fit('open');
  assert.equal(await page.locator('.drawer .dr-reset').isHidden(), true);

  // Drag the top bar left (full height clamps vertical drag to host bounds).
  const barBox = await box(page, '.drawer .dr-bar');
  await page.mouse.move(barBox.left + barBox.width / 2, barBox.top + barBox.height / 2);
  await page.mouse.down();
  await page.mouse.move(barBox.left + barBox.width / 2 - 180, barBox.top + barBox.height / 2, { steps: 5 });
  await page.mouse.up();
  assert.equal(await page.locator('.drawer').isVisible(), true);
  const moved = await fit('moved');
  assert.ok(moved.d.left < start.d.left - 100, JSON.stringify({ start: start.d, moved: moved.d }));
  assert.equal(await page.locator('.drawer .dr-reset').isVisible(), true);

  // Resize from the bottom-right corner (wider + shorter) and confirm it clamps inside the host tab.
  const se = await box(page, '.drawer .dr-edge[data-edge="se"]');
  await page.mouse.move(se.left + se.width / 2, se.top + se.height / 2);
  await page.mouse.down();
  await page.mouse.move(se.left + 120, se.top - 200, { steps: 5 });
  await page.mouse.up();
  const resized = await fit('resized');
  assert.ok(resized.d.width > moved.d.width + 60 && resized.d.height < moved.d.height - 140, JSON.stringify({ moved: moved.d, resized: resized.d }));

  // Now shorter than the host tab, dragging the top bar down moves it vertically.
  const bar2 = await box(page, '.drawer .dr-bar');
  await page.mouse.move(bar2.left + bar2.width / 2, bar2.top + bar2.height / 2);
  await page.mouse.down();
  await page.mouse.move(bar2.left + bar2.width / 2, bar2.top + bar2.height / 2 + 90, { steps: 5 });
  await page.mouse.up();
  const dropped = await fit('dropped');
  assert.ok(dropped.d.top > resized.d.top + 60, JSON.stringify({ resized: resized.d, dropped: dropped.d }));

  // Shrinking the host tab must re-clamp the card inside the smaller viewport.
  await page.setViewportSize({ width: 360, height: 340 });
  await page.waitForFunction(() => {
    const b = document.querySelector('#board').getBoundingClientRect();
    const d = document.querySelector('.drawer').getBoundingClientRect();
    return d.width <= b.width + 1 && d.height <= b.height + 1 && d.right <= b.right + 1 && d.bottom <= b.bottom + 1;
  });
  await fit('shrunk');

  // Reset restores auto-fit to the tab.
  await page.locator('.drawer .dr-reset').click();
  assert.equal(await page.locator('.drawer .dr-reset').isHidden(), true);
  const reset = await fit('reset');
  assert.ok(Math.abs(reset.d.width - reset.b.width) <= 1 && Math.abs(reset.d.height - reset.b.height) <= 1, JSON.stringify(reset));
});
