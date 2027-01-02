'use strict';
const assert = require('node:assert/strict');
const { pageTest } = require('./browser');

pageTest('Starter skips collapsed history, reveals matches and selected tasks, and releases rows on close', 'command=0.36.1&view=editor&layout=starter', async (page) => {
  await page.locator('summary.st-group').waitFor();
  await page.evaluate(() => {
    const tasks = Array.from({ length: 500 }, (_, i) => ({ id: i + 101, title: 'Completed task-' + i, state: 'done', group: 'done' }));
    tasks.push({ id: 700, title: 'Current work', state: 'running', group: 'running' });
    window.dispatchEvent(new MessageEvent('message', { data: { type: 'board', trusted: true, board: { version: 1, tasks, limit: 4, occupied: 1 } } }));
    render();
  });
  const summary = page.locator('summary.st-group'), done = page.locator('.st-task.s-done');
  assert.match(await summary.textContent(), /500/);
  assert.equal(await page.locator('.st-task').count(), 1);
  await page.evaluate(() => setUi({ query: 'task-499' }));
  assert.equal(await done.count(), 1);
  await done.locator('.tt').waitFor();
  assert.match(await done.textContent(), /Completed task-499/);
  await page.evaluate(() => setUi({ query: '' }));
  assert.equal(await done.count(), 0);
  await page.evaluate(() => openCard('600'));
  assert.equal(await done.locator('.tt').count(), 500);
  await page.evaluate(() => closeCard());
  assert.equal(await done.count(), 0);
  await summary.focus();
  await page.keyboard.press('Enter');
  await done.last().waitFor({ state: 'attached' });
  assert.equal(await done.count(), 500);
  await done.first().locator('.tt').focus();
  await page.keyboard.press('j');
  assert.ok(await done.nth(1).locator('.tt').evaluate((e) => e === document.activeElement));
  await summary.click();
  await done.first().waitFor({ state: 'detached' });
});

// The first one drawn, found and measured in one step: a card is drawn again when more about it arrives,
// and one found a moment before is then no longer on the page.
const measured = (page, selector, read, arg) => page.locator(selector).first().waitFor({ state: 'attached' })
  .then(() => page.evaluate(([at, code, given]) => (0, eval)('(' + code + ')')(document.querySelector(at), given), [selector, String(read), arg]));

for (const layout of ['control', 'lanes', 'inbox', 'focus', 'table', 'orbit', 'tracks', 'rundown', 'rails', 'timesheet', 'edition', 'deck']) {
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
    const order = await measured(page, cardSel, (el, [mSel, hSel]) => {
      const meta = el.querySelector(mSel), head = el.querySelector(hSel);
      return !!(meta && head && (meta.compareDocumentPosition(head) & Node.DOCUMENT_POSITION_FOLLOWING) && meta.getBoundingClientRect().top < head.getBoundingClientRect().top);
    }, [metaSel, headSel]);
    assert.equal(order, true);
    if (layout === 'lanes') {
      await card.locator('button.tt').click();
      await page.locator('.card.d .d-head').first().waitFor();
      const openOrder = await measured(page, '.card.d .d-head', (head) => {
        const meta = head.querySelector('.d-meta'), title = head.querySelector('.d-title');
        return !!(meta && title && (meta.compareDocumentPosition(title) & Node.DOCUMENT_POSITION_FOLLOWING) && meta.getBoundingClientRect().top < title.getBoundingClientRect().top);
      });
      assert.equal(openOrder, true);
    }
  });
}

pageTest('compact density and narrow sidebar keep card metadata above the title without overflow', 'command=0.30.2&layout=lanes', async (page) => {
  await page.evaluate(() => saveParts({ 'size.density': 'compact' }));
  const lanes = await measured(page, '.tile', (el) => {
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
  const hidden = await measured(page, '.tile .t-m', (m) => getComputedStyle(m).display);
  assert.equal(hidden, 'none');

  await page.evaluate(() => saveParts({ 'card.size': 'normal', 'layout.board': 'control' }));
  await page.locator('.cd-card, .cd-pod').first().waitFor();
  const control = await measured(page, '.cd-card, .cd-pod', (el) => {
    const meta = el.querySelector('.cd-meta'), head = el.querySelector('.cd-head');
    return {
      above: !!(meta && head && meta.getBoundingClientRect().bottom <= head.getBoundingClientRect().top + 1),
      overflowX: el.scrollWidth > el.clientWidth + 1,
      pad: getComputedStyle(el).padding,
    };
  });
  assert.deepEqual(control, { above: true, overflowX: false, pad: '5px 8px' });
}, { width: 280, height: 800 });

for (const layout of ['control', 'lanes', 'inbox', 'table', 'starter', 'operator', 'focus']) {
  pageTest(`a card in the ${layout} layout counts its subtasks, and collapses and expands them`, `command=0.30.2&view=editor&layout=${layout}`, async (page, { sent }) => {
    const head = page.locator('.ag-strip[data-agents="1"] > .ag-head').first();
    await head.waitFor();
    assert.match(await head.textContent(), /^\d+ subtasks/);
    const count = await head.textContent();
    // Told apart by the title: how a subtask is drawn is each layout's own.
    const shown = () => page.evaluate(() => [...document.querySelectorAll('.tt, .ag-t')].filter(isShown).filter((n) => n.textContent.includes('Read the two nav tests')).length);
    if (await head.getAttribute('aria-expanded') !== 'true') await head.click();
    await page.waitForTimeout(150);
    assert.ok(await shown() >= 1, 'expanded');
    await head.click();
    await page.waitForTimeout(150);
    assert.equal(await shown(), 0, 'collapsed');
    assert.deepEqual([await head.getAttribute('aria-expanded'), await head.textContent()], ['false', count]);
    assert.equal((await sent('pref')).at(-1).key, 'ui.subtasks');
    await head.click();
    await page.waitForTimeout(150);
    assert.ok(await shown() >= 1, 'expanded again');
  });
}

pageTest('an open card shows its processes only while the section is open, and a command as plain text', 'command=0.30.2&view=editor&layout=lanes', async (page, { sent }) => {
  const say = (message) => page.evaluate((m) => window.postMessage({ type: 'processes', id: 1, watched: true, shared: false, hidden: 0, gone: [], ...m }, '*'), message);
  const nasty = '<img src=x onerror="window.pwned=1">', now = Date.now();
  await page.evaluate(() => openCard('1'));
  await page.locator('.card.d').first().waitFor();
  assert.equal((await sent('procs')).length, 0, 'nothing is asked for while collapsed');
  await say({ reset: true, hidden: 4, processes: [
    { id: 'a', parent: null, pid: 10, program: 'bash', kind: 'shell', doing: 'Runs a shell', command: 'bash', state: 'ended', started: now - 9000, ended: now - 1000, exit: 2 },
    { id: 'b', parent: 'a', pid: 11, program: 'cargo', kind: 'test', doing: nasty, command: nasty, state: 'running', started: now - 5000, ended: null, exit: null, shared: true }] });
  const box = page.locator('[data-procs="1"]').first(), rows = box.locator('.ag-row');
  await box.waitFor({ state: 'attached' });
  assert.equal(await box.evaluate((n) => n.childNodes.length), 0, 'nothing is drawn while collapsed');
  await page.locator('[data-sec="processes"] summary').first().click();
  await rows.first().waitFor();
  assert.deepEqual((await sent('procs')).at(-1).ids, [1]);
  assert.equal(await rows.count(), 1);
  assert.match(await box.textContent(), /1 running · 5 ended/);
  assert.equal(await rows.locator('.ag-t').textContent(), nasty);
  assert.match(await rows.textContent(), /shared with the panel/);
  assert.ok((await rows.locator('.ag-open').getAttribute('title')).startsWith(nasty + '\nProcess 11'));
  assert.deepEqual(await page.evaluate(() => [document.querySelectorAll('[data-procs] img').length, window.pwned]), [0, undefined]);
  await box.getByText('Show ended').click();
  assert.equal(await rows.count(), 2);
  assert.match(await box.textContent(), /4 more that ended are left out.*exit 2/);
  await say({ reset: false, processes: [], gone: ['b'] });
  await page.waitForFunction(() => document.querySelectorAll('[data-procs="1"] .ag-row').length === 1, null, { polling: 50 });
});

pageTest('Tracks follows the clock until it is moved, and its columns can be sized and moved', 'command=0.32.1&view=editor&layout=tracks', async (page) => {
  await page.setViewportSize({ width: 1300, height: 800 });
  const names = () => page.$$eval('.tk-h', (all) => all.map((c) => c.dataset.col)), wide = () => page.$eval('.tk-h[data-col="session"]', (c) => c.offsetWidth);
  const drag = async (from, dx) => { const b = await from.boundingBox(), y = b.y + b.height / 2; await page.mouse.move(b.x + b.width / 2, y); await page.mouse.down(); await page.mouse.move(b.x + b.width / 2 + dx, y, { steps: 6 }); await page.mouse.up(); };
  await page.waitForSelector('.tr-row');
  const before = await wide();
  await drag(page.locator('.tk-h[data-col="session"] .tk-edge'), 60);
  assert.ok(await wide() > before + 40, 'the page may be zoomed, so the width is not checked to the pixel');
  assert.deepEqual((await names()).slice(0, 3), ['session', 'now', 'worked']);
  const grip = page.locator('.tk-h[data-col="now"] .tk-grip'), from = await grip.boundingBox(), past = await page.locator('.tk-h[data-col="worked"]').boundingBox();
  await drag(grip, past.x + past.width * .75 - from.x - from.width / 2);
  assert.deepEqual((await names()).slice(0, 3), ['session', 'worked', 'now']);
  const follow = page.locator('.tk-follow').first();
  assert.equal(await follow.getAttribute('aria-pressed'), 'true');
  await page.locator('.tr-seek').evaluate((el) => { el.value = '400'; el.dispatchEvent(new Event('input')); });
  assert.equal(await follow.getAttribute('aria-pressed'), 'false');
  await follow.click();
  assert.equal(await follow.getAttribute('aria-pressed'), 'true');
});
