'use strict';
// Grading a done card on the real page: Pass and Miss come with Long Horizon's capture, and give way to the grade.
const assert = require('node:assert/strict');
const { pageTest } = require('./browser');

const tell = (page, data) => page.evaluate((message) => window.dispatchEvent(new MessageEvent('message', { data: message })), data);
const finish = (page, what) => page.evaluate((more) => {
  Object.assign(board.tasks.find((t) => t.id === 7), { state: 'done', group: 'done' }, more);
  window.dispatchEvent(new MessageEvent('message', { data: { type: 'board', trusted: true, board: structuredClone(board) } }));
}, what);

for (const [view, layout, width] of [['sidebar', 'lanes', 300], ['editor', 'control', 1200]]) {
  pageTest(`a done card is graded with one press: ${layout} in the ${view}`, `command=0.32.1&horizon=1&view=${view}&layout=${layout}`, async (page, { sent }) => {
    await finish(page, {});
    await page.evaluate(() => { boardUi.sel = '7'; render(); });
    const grade = page.locator('[data-card-action="grade"]:visible');
    assert.equal(await grade.count(), 0, 'nothing to grade while capture is off');
    await tell(page, { type: 'horizon', horizon: { auto: true, grading: true } });
    await grade.first().waitFor();
    assert.deepEqual([...new Set(await grade.allTextContents())], ['Pass', 'Miss']);
    await grade.filter({ hasText: 'Miss' }).first().click();
    const [asked] = await sent('grade');
    assert.deepEqual([asked.id, asked.verdict], [7, 'miss']);
    await finish(page, { grade: 'fail' });
    await page.locator('[data-part~="card.grade"]:visible').first().waitFor();
    assert.equal(await grade.filter({ hasText: /^(Pass|Miss)$/ }).count(), 0);
  }, { width });
}
