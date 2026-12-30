'use strict';
// Headless Chromium DOM checks for Resume buttons, tooltips, disabled state during Finish,
// and the Codex Goal badge Resume control on the real rendered board page.
const assert = require('node:assert/strict');
const { pageTest } = require('./browser');

const pushBoard = (page, patch) => page.evaluate((updates) => {
  for (const [id, fields] of Object.entries(updates.tasks || {})) {
    const task = board.tasks.find((t) => String(t.id) === String(id));
    if (task) Object.assign(task, fields);
  }
  if (typeof updates.occupied === 'number') board.occupied = updates.occupied;
  if (typeof updates.limit === 'number') board.limit = updates.limit;
  window.dispatchEvent(new MessageEvent('message', { data: { type: 'board', trusted: true, board } }));
  render();
}, patch);

const expandDoneIfCollapsed = async (page) => {
  const toggle = page.locator('button[aria-expanded="false"]', { hasText: /^Done\d*$/i }).first();
  if (await toggle.count()) {
    await toggle.click();
  }
};

for (const layout of ['lanes', 'control']) {
  pageTest(`Resume button works across providers, places and lanes (${layout})`, `command=0.35.0&view=editor&layout=${layout}`, async (page, { sent }) => {
    await pushBoard(page, {
      limit: 10,
      occupied: 1,
      tasks: {
        27: { state: 'running', group: 'review', attention: 'idle', provider: 'claude', place: 'panel', session: 's-cl-idle', held: false, attempt: 1, parent: null },
        7: { state: 'review', group: 'review', attention: '', provider: 'claude', place: 'panel', session: 's-cl-rev', held: false, attempt: 1, parent: null },
        19: { state: 'review', group: 'review', attention: '', provider: 'codex', place: 'panel', session: 's-cx-rev', held: false, attempt: 1, parent: null },
        8: { state: 'failed', group: 'needs-input', attention: '', provider: 'codex', place: 'held', session: 's-cx-fail', held: false, flag: '', attempt: 1, parent: null },
        13: { state: 'review', group: 'review', attention: '', provider: 'grok', place: 'terminal', session: 's-gk-term', held: false, attempt: 1, parent: null },
        10: { state: 'done', group: 'done', attention: '', provider: 'grok', place: 'panel', session: 's-gk-done', held: false, attempt: 1, parent: null },
        11: { state: 'done', group: 'done', attention: '', provider: 'antigravity', place: 'panel', session: 's-ag-done', held: false, attempt: 1, parent: null },
      },
    });
    await expandDoneIfCollapsed(page);

    const cases = [
      [27, /Focus this session and send “Resume\.”/],
      [7, /opened, focused and sent “Resume\.”/],
      [19, /opened, focused and sent “Resume\.”/],
      [8, /opened, focused and sent “Resume\.”/],
      [13, /opened, focused and sent “Resume\.”/],
      [10, /opened, focused and sent “Resume\.”/],
      [11, /opened, focused and sent “Resume\.”/],
    ];
    for (const [id, tipRe] of cases) {
      const btn = page.locator(`[data-id="${id}"] button`, { hasText: /^Resume$/ }).first();
      await btn.scrollIntoViewIfNeeded();
      assert.equal(await btn.isVisible(), true, `card #${id} Resume must be visible (${layout})`);
      assert.equal(await btn.isEnabled(), true, `card #${id} Resume must be enabled (${layout})`);
      const title = await btn.getAttribute('title');
      assert.match(title || '', tipRe, `card #${id} unexpected tooltip (${layout}): ${title}`);
      await btn.click();
    }

    const got = (await sent('resume')).map((m) => m.id);
    assert.deepEqual(got, cases.map(([id]) => id), `expected resume messages for all cards (${layout})`);
  }, { width: 1400, height: 900 });
}

pageTest('Resume shows no-slot tooltip, disables during Finish, and reflects older CLI fallback', 'command=0.35.0&view=editor&layout=lanes', async (page) => {
  await pushBoard(page, {
    limit: 2,
    occupied: 2,
    tasks: {
      7: { state: 'review', group: 'review', provider: 'claude', place: 'panel', session: 's-cl-rev', attempt: 1, isolated: true, parent: null },
    },
  });
  const btn = page.locator('[data-id="7"] button', { hasText: /^Resume$/ }).first();
  await btn.waitFor();
  assert.match((await btn.getAttribute('title')) || '', /^Put it back in Queued: all 2 slots are in use/);

  await page.evaluate(() => {
    window.dispatchEvent(new MessageEvent('message', { data: { type: 'finishing', active: { 7: 'Running checks\u2026' } } }));
    render();
  });
  assert.equal(await page.locator('[data-id="7"] button', { hasText: /^Resume$/ }).first().isDisabled(), true, 'Resume must be disabled while Finish runs');
});

pageTest('Resume tooltip omits sending on CLI older than 0.35.0', 'command=0.30.0&view=editor&layout=lanes', async (page) => {
  await pushBoard(page, {
    limit: 5,
    occupied: 0,
    tasks: {
      7: { state: 'review', group: 'review', provider: 'codex', place: 'held', session: 's-cx-old', attempt: 1, parent: null },
    },
  });
  const btn = page.locator('[data-id="7"] button', { hasText: /^Resume$/ }).first();
  await btn.waitFor();
  assert.match((await btn.getAttribute('title')) || '', /^Open the same conversation again in Terminal\. Nothing is sent\.$/);
});

pageTest('Codex Goal badge Resume button dispatches resumeGoal with objective', 'command=0.35.0&view=editor&layout=lanes&open=19', async (page, { sent }) => {
  await page.evaluate(() => {
    window.dispatchEvent(new MessageEvent('message', {
      data: {
        type: 'codexGoal',
        id: 19,
        goal: { status: 'paused', objective: 'Finish the migration', tokensUsed: 1200, tokenBudget: 5000, timeUsedSeconds: 90 },
      },
    }));
    render();
  });
  const goalBtn = page.locator('button.goal-control[data-action="resumeGoal"]').first();
  await goalBtn.waitFor();
  assert.equal(await goalBtn.textContent(), 'Resume');
  assert.equal(await goalBtn.getAttribute('title'), 'Resume goal');
  await goalBtn.click();
  assert.deepEqual(await sent('resumeGoal'), [{ type: 'resumeGoal', id: '19', objective: 'Finish the migration' }]);
});
