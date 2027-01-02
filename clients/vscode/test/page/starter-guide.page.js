'use strict';
const assert = require('node:assert/strict');
const { pageTest } = require('./browser');

const empty = 'command=0.36.1&layout=starter&tasks=0';
const firstTask = (page) => page.getByRole('region', { name: 'Your first task' });

pageTest('Starter offers a readable example in a narrow sidebar and edits it without starting work', empty, async (page, { sent }) => {
  const guide = firstTask(page), box = page.locator('#task-prompt');
  await guide.waitFor();
  assert.match(await guide.innerText(), /worktree[\s\S]*Review result/);
  assert.ok(await guide.evaluate((el) => el.scrollWidth <= el.clientWidth && el.getBoundingClientRect().right <= innerWidth));
  const sample = await guide.locator('blockquote').innerText();
  assert.match(sample, /don’t edit files or run commands/);
  assert.equal(await page.evaluate(() => vscode.getState()?.draft?.prompt || ''), '');
  await guide.getByRole('button', { name: 'Edit example' }).click();
  await box.waitFor();
  assert.equal(await box.inputValue(), sample);
  assert.equal(await page.evaluate(() => vscode.getState().draft.prompt), sample);
  await box.fill('Keep my edits');
  await page.keyboard.press('Escape');
  await guide.getByRole('button', { name: 'Continue draft' }).click();
  assert.equal(await box.inputValue(), 'Keep my edits');
  assert.deepEqual((await sent()).filter((m) => ['add', 'refine', 'start'].includes(m.type)), []);
}, { width: 320, height: 680 });

pageTest('Starter rechecks the draft when it changes between rendering and clicking', empty + '&view=editor', async (page) => {
  const guide = firstTask(page), box = page.locator('#task-prompt');
  await guide.getByRole('button', { name: 'Edit example' }).evaluate((button) => {
    promptBox.value = 'Arrived since render';
    button.click();
  });
  assert.equal(await box.inputValue(), 'Arrived since render');
  await page.keyboard.press('Escape');
  await guide.getByRole('button', { name: 'Continue draft' }).evaluate((button) => {
    promptBox.value = '';
    button.click();
  });
  assert.equal(await box.inputValue(), '');
});

pageTest('Starter preserves a restored title-only draft and remembers dismissal across resizes', empty + '&view=editor&compose=1&title=Keep', async (page) => {
  const guide = firstTask(page), box = page.locator('#task-prompt');
  await box.waitFor();
  await page.keyboard.press('Escape');
  await guide.getByRole('button', { name: 'Continue draft' }).click();
  assert.equal(await box.inputValue(), '');
  assert.equal(await page.evaluate(() => titleBox.value), 'Keep');
  await page.keyboard.press('Escape');
  await guide.getByRole('button', { name: 'Hide guide' }).click();
  assert.equal(await page.evaluate(() => vscode.getState().starterGuideDone), true);
  await page.setViewportSize({ width: 360, height: 700 });
  await page.locator('.role-empty').waitFor();
  assert.equal(await guide.count(), 0);
  await page.getByRole('button', { name: 'New task', exact: true }).click();
  await box.waitFor();
  assert.equal(await page.evaluate(() => titleBox.value), 'Keep');
});

pageTest('Starter retires the guide after the first card, even if the board empties again', empty + '&view=editor', async (page) => {
  await firstTask(page).waitFor();
  await page.evaluate(() => {
    for (const tasks of [[{ id: 1, title: 'First task', state: 'queued', group: 'queued' }], []]) {
      window.dispatchEvent(new MessageEvent('message', { data: { type: 'board', trusted: true, board: { version: 1, tasks, limit: 4, occupied: 0 } } }));
      render();
    }
  });
  await page.locator('.role-empty').waitFor();
  assert.equal(await firstTask(page).count(), 0);
});
