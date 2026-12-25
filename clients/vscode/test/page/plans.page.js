'use strict';
// Run a plan on the real page: the window opens with the plan the editor read, its menus say what each
// step runs on, and Run plan sends what was chosen. The editor's answers are made up here.
const assert = require('node:assert/strict');
const { pageTest } = require('./browser');

const say = (page, ...messages) => page.evaluate(async (list) => {
  for (const m of list) window.dispatchEvent(new MessageEvent('message', { data: m }));
  render();
}, messages);

const plan = {
  v: 1, name: 'Ship it', about: 'Three steps', review: 'model', model: 'opus', vars: { part: 'src' },
  steps: [
    { id: 'tests', title: 'Cover it', goal: 'Add the tests that are missing.' },
    { id: 'tidy', title: 'Tidy it', goal: 'Tidy the code.', after: ['tests'], model: 'haiku' },
    { id: 'other', title: 'Beside it', goal: 'Something else.' },
  ],
};

pageTest('Run a plan opens with the plan picked, and sends the agent and settings chosen in it', 'command=0.29.1&view=editor&compose=1', async (page, { sent }) => {
  await page.getByRole('button', { name: 'Run a plan…' }).first().click();
  assert.equal((await sent('planPick')).length, 1, 'the editor is asked for the list');
  await say(page, { type: 'planSetupOpen', file: 'shared/ship.plan.json', hash: 'h1', plan, presets: [] });
  const dialog = page.locator('.plan-setup-dialog');
  await dialog.getByRole('heading', { name: 'Ship it' }).waitFor();
  const run = dialog.getByRole('button', { name: 'Run plan' });
  assert.equal(await run.isDisabled(), true);
  await dialog.getByText('Choose an agent.', { exact: true }).waitFor();

  await dialog.getByLabel('Agent', { exact: true }).selectOption('claude');
  await dialog.getByLabel('Effort', { exact: true }).selectOption('high');
  await dialog.getByRole('tab', { name: 'Steps' }).click();
  // Each step says what it runs on, closed. The plan gave tidy a model of its own.
  const said = await dialog.locator('#plan-panel-steps .plan-setup-step-card > details:first-of-type > summary').allTextContents();
  assert.deepEqual(said, ['Claude · Opus · High', 'Claude · Haiku · High', 'Claude · Opus · High']);
  await dialog.getByText('Claude · Haiku · High').click();
  await dialog.getByLabel('Effort (tidy)').selectOption('low');
  // A redraw of the board leaves an open menu's choice alone.
  await page.evaluate(() => render());
  assert.equal(await dialog.getByLabel('Effort (tidy)').inputValue(), 'low');

  await run.click();
  const { type, ...asked } = (await sent('planRun'))[0];
  assert.deepEqual(asked, {
    file: 'shared/ship.plan.json', hash: 'h1', digest: null, values: { part: 'src' },
    defaults: { provider: 'claude', effort: 'high' }, steps: { tidy: { effort: 'low' } }, order: [], after: {},
  });
  await say(page, { type: 'planRunResult', ok: true, file: 'shared/ship.plan.json' });
  assert.equal(await dialog.isVisible(), false);
});
