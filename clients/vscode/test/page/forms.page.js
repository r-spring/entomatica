'use strict';
// New task and its drafts, Accounts, Refine draft, chat, Long Horizon and Pull Requests on the real page.
const assert = require('node:assert/strict');
const { pageTest } = require('./browser');

// What the editor would send, and the page drawn after it.
const say = (page, ...messages) => page.evaluate(async (list) => {
  for (const m of list) window.dispatchEvent(new MessageEvent('message', { data: m }));
  render();
}, messages);

pageTest('new task explains the selected folder, permission and launch result before submission', 'command=0.36.1&view=sidebar&compose=1', async (page, { sent }) => {
  const preview = (values) => page.evaluate((values) => {
    for (const [key, value] of Object.entries(values)) {
      const field = { providerBox, permissionBox, placeBox, afterBox, worktreeBox }[key];
      if (field === worktreeBox) field.checked = value;
      else field.value = value;
      field.dispatchEvent(new Event('change'));
    }
    syncComposerText();
    return eaRun.innerText;
  }, values);
  await page.locator('#task-prompt').fill('Check the build');
  await say(page, { type: 'board', trusted: true, board: await page.evaluate(() => ({ ...board, occupied: 6, limit: 6 })) });
  assert.match(await preview({}), /Both buttons queue.*All 6 slots/);
  await say(page, { type: 'board', trusted: true, board: await page.evaluate(() => ({ ...board, occupied: 5, limit: 6 })) });
  const initial = await preview({ providerBox: 'codex', placeBox: 'terminal', permissionBox: 'ask', worktreeBox: false });
  assert.match(initial, /Add task tries to start now.*Queue task saves it for later/);
  assert.match(initial, /Current project folder/);
  assert.match(initial, /Read only · Reads files, and asks before it changes anything/);
  const isolated = await preview({ worktreeBox: true, permissionBox: 'bypass', afterBox: '1' });
  assert.match(isolated, /Both buttons queue.*#1/);
  assert.match(isolated, /separate folder and branch/);
  assert.match(isolated, /Full access · Unrestricted access/);
  assert.ok(await page.locator('#ea-run .warn').isVisible());
  const panel = await preview({ providerBox: 'antigravity', placeBox: 'panel', afterBox: '' });
  assert.match(panel, /Permissions set in the panel/);
  assert.doesNotMatch(panel, /Bypass|Unrestricted access/);
  const none = await preview({ providerBox: '' });
  assert.match(none, /pick a program/);
  assert.doesNotMatch(none, /Permissions|Bypass/);
  assert.deepEqual(await sent('add'), []);
  await page.locator('.queue-task-btn').click();
  const add = (await sent('add')).at(-1);
  assert.deepEqual([add.start, add.provider, add.permission, add.worktree], [false, '', '', true]);
}, { width: 320 });

pageTest('a sign-in whose usage has not been read yet leaves the board drawn', 'command=0.28.0&view=editor&compose=1', async (page) => {
  await page.evaluate(() => { providerBox.value = 'claude'; providerBox.dispatchEvent(new Event('change')); });
  await say(page, { type: 'usage', usage: [] });
  assert.equal(await page.evaluate(() => accountRoom.textContent), 'Usage unknown');
});

pageTest('Add and restore stay visible above a long list and account buttons target the chosen sign-in', 'command=0.35.2&view=sidebar&accounts=1', async (page, { sent }) => {
  const box = page.getByRole('dialog', { name: 'Accounts' });
  const add = box.getByRole('combobox', { name: 'Add account' });
  await add.waitFor();
  const visible = () => add.evaluate((e) => {
    const r = e.getBoundingClientRect();
    return document.elementFromPoint(r.x + r.width / 2, r.y + r.height / 2) === e;
  });
  assert.ok(await visible());
  await box.locator('.ac-scroll').evaluate((e) => { e.scrollTop = e.scrollHeight; });
  assert.ok(await visible());
  await box.locator('.ac-tab[data-provider="claude"]').click();
  await add.selectOption('codex');
  assert.equal(await box.locator('.ac-tab.on').getAttribute('data-provider'), 'codex');
  await add.selectOption('restore');
  assert.equal(await box.locator('.ac-tab.on').textContent(), 'All');
  assert.equal(await add.inputValue(), '');
  assert.deepEqual((await sent('accountAdd')).at(-1), { type: 'accountAdd', provider: 'codex' });
  assert.equal((await sent('accountRestore')).length, 1);
  const work = box.locator('.account').filter({ hasText: 'work@example.com' });
  await work.getByRole('button', { name: 'Refresh usage' }).click();
  await box.locator('.account[data-provider="codex"]').filter({ hasText: 'you@example.com' }).getByRole('button', { name: 'Refresh usage' }).click();
  await box.locator('header').getByRole('button', { name: 'Refresh', exact: true }).click();
  assert.deepEqual(await sent('accountSync'), [
    { type: 'accountSync', provider: 'claude', account: 'work' },
    { type: 'accountSync', provider: 'codex', account: '' },
    { type: 'accountSync' },
  ]);
  await work.getByRole('button', { name: 'Remove', exact: true }).click();
  assert.deepEqual((await sent('accountRemove')).at(-1), { type: 'accountRemove', provider: 'claude', account: 'work' });
  const home = box.locator('.account').filter({ hasText: 'Signed out' });
  await home.getByRole('button', { name: 'Sign in', exact: true }).click();
  assert.deepEqual((await sent('accountLogin')).at(-1), { type: 'accountLogin', provider: 'claude', account: 'home' });
  assert.equal(await home.getByRole('button', { name: 'Log out' }).count(), 0);
  await box.getByRole('button', { name: 'Remove personal' }).click();
  assert.deepEqual((await sent('accountRemove')).at(-1), { type: 'accountRemove', provider: 'codex', account: 'personal' });
  assert.ok(await box.locator('.ac-privacy').isVisible());
  await page.evaluate(() => savePart('acct.note', false));
  assert.ok(await box.locator('.ac-privacy').isHidden());
  await page.evaluate(() => savePart('acct.refresh', false));
  assert.equal(await box.getByRole('button', { name: 'Refresh usage' }).count(), 0);
  assert.ok(await visible());
}, { width: 360, height: 680 });

pageTest('Accounts warns on a different login and still offers removal without an installed program', 'command=0.35.2&view=sidebar&accounts=1', async (page, { sent }) => {
  const box = page.getByRole('dialog', { name: 'Accounts' });
  await box.waitFor();
  const expected = 'work+design@example.com', alias = 'team+planning-and-illustration-with-a-long-name@example.com', asked = Math.floor(Date.now() / 1000);
  await say(page, { type: 'usage', usage: [
    { provider: 'claude', accounts: [expected], dir: 'work', signed_in: true, email: 'another@example.com', asked, windows: [] },
    { provider: 'codex', accounts: ['desk'], dir: 'desk', missing: true, windows: [] },
    { provider: 'codex', accounts: [alias, 'team@example.com'], dir: 'studio', signed_in: true, email: 'team@example.com', asked, windows: [] },
    { provider: 'grok', accounts: [], dir: '', default: true, windows: [] },
  ] });
  assert.match(await box.locator('.account .warn').first().innerText(), /Signed in as another@example.com.*work\+design@example.com/);
  const missing = box.locator('.account').filter({ hasText: 'Codex is not installed' });
  assert.equal(await missing.getByRole('button', { name: 'Sign in' }).count(), 0);
  await missing.getByRole('button', { name: 'Remove' }).click();
  assert.deepEqual((await sent('accountRemove')).at(-1), { type: 'accountRemove', provider: 'codex', account: 'desk' });
  const shared = box.locator('.account').filter({ hasText: alias });
  assert.equal(await shared.locator('.warn').count(), 0, 'one of the names already matches the login');
  assert.ok(await shared.locator('.ac-n > *').evaluateAll((labels) => labels.length && labels.every((e) => e.scrollWidth <= e.clientWidth)), 'the full email and aliases are readable in a narrow sidebar');
  await shared.getByRole('button', { name: 'Remove ' + alias }).click();
  assert.deepEqual((await sent('accountRemove')).at(-1), { type: 'accountRemove', provider: 'codex', account: alias });
  assert.equal(await box.locator('.account[data-provider="grok"]').getByRole('button', { name: /Remove/ }).count(), 0);
  assert.ok(await box.locator('.ac-task').count(), 'tasks whose sign-in is off the list stay visible');
  assert.ok(await box.locator('.ac-scroll').evaluate((e) => e.scrollWidth <= e.clientWidth));
}, { width: 320, height: 640 });

pageTest('Accounts separates saved labels, reported identity, usage resets and open sessions', 'command=0.35.2&view=sidebar&accounts=1', async (page) => {
  const box = page.getByRole('dialog', { name: 'Accounts' });
  await box.waitFor();
  const asked = Math.floor(Date.now() / 1000);
  const base = { provider: 'claude', signed_in: true, email: 'studio@example.com', asked, at: asked, windows: [] };
  await say(page, { type: 'usage', usage: [
    { ...base, accounts: ['studio'], default: true, dir: '', windows: [
      { minutes: 300, used: 25, resets: asked + 600 }, { minutes: 10080, used: 10 }, { minutes: 1440, used: 100, resets: asked - 5 },
    ] },
    { ...base, accounts: ['Studio@example.com'], dir: 'match' },
    { ...base, accounts: ['work'], dir: 'work', error: 'Status unavailable' },
    { ...base, accounts: ['last'], dir: 'last', asked: asked - 3600 },
    { ...base, accounts: ['home'], dir: 'home', email: '' },
    { ...base, accounts: ['lab'], dir: 'lab', provider: 'grok' },
    { ...base, accounts: ['test'], dir: 'test', signed_in: undefined },
  ] });
  assert.deepEqual(await box.locator('.ac-identity').allTextContents(), [
    'Signed in as studio@example.com', 'Signed in · Email matches account name',
    'Identity unknown · Last reported studio@example.com', 'Identity unknown · Last reported studio@example.com',
    'Signed in · Email unknown', 'Unconfirmed email · studio@example.com', 'Identity unknown · Last reported studio@example.com',
  ]);
  const first = box.locator('.account').first();
  assert.equal(await first.locator('.ac-n b').textContent(), 'studio');
  assert.match(await first.locator('.ac-run').innerText(), /#1 Review the navigation changes/);
  assert.equal(await first.getByRole('meter').count(), 2);
  assert.match(await first.innerText(), /75% left · Resets/);
  assert.match(await first.innerText(), /90% left · Reset time unknown/);
  assert.match(await first.innerText(), /Reset time passed · Refresh usage/);
  assert.match(await box.locator('.ac-switching').innerText(), /Carry on….*new conversation/);
  assert.ok(await box.locator('.ac-scroll').evaluate((e) => e.scrollWidth <= e.clientWidth));
}, { width: 320, height: 640 });

pageTest('New task explains an email conflict without changing the chosen account', 'command=0.35.2&view=editor&compose=1', async (page) => {
  const name = 'team@example.com', asked = Math.floor(Date.now() / 1000);
  await say(page, { type: 'accounts', accounts: [{ provider: 'claude', name }] },
    { type: 'usage', usage: [{ provider: 'claude', accounts: [name], dir: 'team', signed_in: true, asked, email: 'other@example.com', windows: [] }] });
  const result = await page.evaluate((name) => {
    providerBox.value = 'claude:' + name; providerBox.dispatchEvent(new Event('change'));
    return { account: composerAccount(), warning: accountNote.hidden ? '' : accountNote.textContent };
  }, name);
  assert.equal(result.account, name);
  assert.match(result.warning, /Signed in as other@example.com.*team@example.com/);
});

pageTest('New task drops a removed account from the choices and explains the change without losing the draft', 'command=0.35.2&view=editor&compose=1', async (page) => {
  const before = await page.evaluate(() => {
    providerBox.value = 'claude:home'; providerBox.dispatchEvent(new Event('change'));
    promptBox.value = 'Keep this draft'; promptBox.dispatchEvent(new Event('input'));
    return { selected: composerAccount(), accounts: state.accounts };
  });
  assert.equal(before.selected, 'home');
  await say(page, { type: 'accounts', accounts: before.accounts.filter((a) => a.name !== 'home') });
  const choice = () => page.evaluate(() => [composerAccount(), [...providerBox.options].some((o) => o.value === 'claude:home'), promptBox.value]);
  assert.deepEqual(await choice(), ['', false, 'Keep this draft']);
  assert.match(await page.evaluate(() => accountNote.hidden ? '' : accountNote.textContent), /home.*computer’s sign-in/);
  await say(page, { type: 'accounts', accounts: before.accounts });
  assert.deepEqual(await choice(), ['', true, 'Keep this draft']);
});

pageTest('a half-written subtask is still a subtask after the page is loaded again', 'command=0.28.0&view=editor&compose=1', async (page) => {
  const parent = await page.evaluate(() => { const t = state.tasks[0]; composeSubtask(t); promptBox.value = 'Fix the nav'; rememberDraft(); return t.id; });
  const draft = await page.evaluate(() => vscode.getState().draft);
  const again = (d) => page.goto(page.url().replace(/&draft=.*$/, '') + '&draft=' + encodeURIComponent(JSON.stringify(d)))
    .then(() => page.waitForFunction(() => window.harnessSent?.some((m) => m.type === 'ready') && state.tasks?.length, null, { polling: 100 })).then(() => say(page));
  await again(draft);
  assert.deepEqual(await page.evaluate(() => [promptBox.value, parentId, subtaskOf.hidden]), ['Fix the nav', parent, false]);
  // Taken off its parent, it stays off.
  await page.evaluate(() => subtaskOf.querySelector('button').click());
  await again(await page.evaluate(() => vscode.getState().draft));
  assert.deepEqual(await page.evaluate(() => [promptBox.value, parentId, subtaskOf.hidden]), ['Fix the nav', '', true]);
});

pageTest('a draft copied from the other view keeps the account it was written for', 'command=0.28.0&view=editor&compose=1', async (page) => {
  await say(page, { type: 'prefs', prefs: { 'ui.new-task': JSON.stringify({ provider: 'claude', account: '' }), 'ui.last.claude': JSON.stringify({ account: '', model: 'opus' }) } },
    { type: 'peerDraft', available: true, from: 'sidebar' });
  await page.evaluate(() => peerCopy.click());
  const requestId = await page.evaluate(() => window.harnessSent.findLast((m) => m.type === 'peerDraft' && m.action === 'request')?.requestId);
  assert.ok(requestId, 'the other view was asked for its draft');
  await say(page, { type: 'peerDraft', requestId, fields: { prompt: 'Fix the nav', provider: 'claude', model: 'opus', account: 'home', place: 'terminal' } });
  assert.deepEqual(await page.evaluate(() => [promptBox.value, composerProvider(), composerAccount(), providerBox.value]), ['Fix the nav', 'claude', 'home', 'claude:home']);
});

pageTest('New task removes Run with and puts provider and account in one grouped dropdown before Model', 'command=0.30.2&view=editor&compose=1', async (page, { sent }) => {
  // Add a second Antigravity account to verify multi-account providers in the single dropdown.
  await say(page, {
    type: 'accounts',
    accounts: [
      { name: 'work', provider: 'claude', dir: 'C:/Users/sample/.claude-work' },
      { name: 'home', provider: 'claude', dir: 'C:/Users/sample/.claude-home' },
      { name: 'studio', provider: 'antigravity', dir: 'C:/Users/sample/.agy-studio' },
    ],
  }, {
    type: 'usage',
    usage: [
      { provider: 'claude', dir: '', accounts: [], default: true, signed_in: true, email: 'you@example.com', windows: [{ minutes: 300, used: 12 }] },
      { provider: 'claude', dir: 'C:/Users/sample/.claude-work', accounts: ['work'], default: false, signed_in: true, email: 'work@example.com', windows: [{ minutes: 300, used: 40 }] },
      { provider: 'antigravity', dir: '', accounts: [], default: true, signed_in: true, email: 'main@example.com', windows: [{ minutes: 10080, used: 20, of: 'Gemini' }] },
      { provider: 'antigravity', dir: 'C:/Users/sample/.agy-studio', accounts: ['studio'], default: false, signed_in: true, email: 'studio@example.com', windows: [{ minutes: 10080, used: 10, of: 'Gemini' }] },
    ],
    limits: [],
  });
  const ui = await page.evaluate(() => ({
    hasRunWith: [...taskForm.querySelectorAll('.ea-label')].length > 0 || taskForm.textContent.includes('Run with'),
    selectAria: [...taskForm.querySelectorAll(':scope > .cmp-grid select')].map((s) => s.getAttribute('aria-label')),
    refineAria: [...taskForm.querySelectorAll('#refine-with .cmp-grid select')].map((s) => s.getAttribute('aria-label')),
    groups: [...providerBox.querySelectorAll('optgroup')].map((g) => [g.label, [...g.querySelectorAll('option')].map((o) => [o.value, o.textContent])]),
  }));
  assert.equal(ui.hasRunWith, false);
  assert.deepEqual(ui.selectAria, ['Agent and account', 'Model', 'Effort', 'Permissions', 'Opens in']);
  assert.deepEqual(ui.refineAria, ['Agent and account', 'Model', 'Effort']);
  const claudeGroup = ui.groups.find(([g]) => g === 'Claude')[1];
  assert.ok(claudeGroup.some(([v, t]) => v === 'claude' && t.includes('Claude') && t.includes('you@example.com')));
  assert.ok(claudeGroup.some(([v, t]) => v === 'claude:work' && t.includes('work@example.com')));
  const agyGroup = ui.groups.find(([g]) => g === 'Antigravity')[1];
  assert.ok(agyGroup.some(([v, t]) => v === 'antigravity' && t.includes('main@example.com')));
  assert.ok(agyGroup.some(([v, t]) => v === 'antigravity:studio' && t.includes('studio@example.com')));

  // Selecting an Antigravity account directly submits that provider + account without any second dropdown.
  await page.evaluate(() => {
    providerBox.value = 'antigravity:studio'; providerBox.dispatchEvent(new Event('change'));
    promptBox.value = 'Check studio account'; promptBox.dispatchEvent(new Event('input'));
    submitTask(false);
  });
  const add = (await sent('add')).at(-1);
  assert.deepEqual([add.provider, add.account], ['antigravity', 'studio']);
});

pageTest('Ultracode is a toggle for Claude on a model that has it, goes with the task and stays for the next one', 'command=0.30.2&view=editor&compose=1', async (page, { sent }) => {
  const shown = () => page.evaluate(() => (ultracodeBox.hidden ? '' : ultracodeBox.textContent));
  const choose = (box, value) => page.evaluate(([name, v]) => {
    const menu = name === 'agent' ? providerBox : modelPicker.pick;
    menu.value = v; menu.dispatchEvent(new Event('change'));
  }, [box, value]);
  await choose('agent', 'claude');
  await choose('model', 'opus');
  assert.equal(await shown(), 'Ultracode: Off');
  await page.getByRole('button', { name: 'Ultracode: Off' }).click();
  assert.equal(await shown(), 'Ultracode: On');
  assert.match(await page.evaluate(() => eaRun.textContent), / · Ultracode · /);
  // A model that does not have it, and back.
  await choose('model', 'sonnet');
  assert.equal(await shown(), '');
  await choose('model', 'opus');
  assert.equal(await shown(), 'Ultracode: On');
  await page.evaluate(() => { promptBox.value = 'Rename the page'; submitTask(false); });
  assert.equal((await sent('add'))[0].ultracode, 'on');
  // Claude's next task starts on it. No other agent has it.
  await page.evaluate(() => openComposer());
  assert.equal(await shown(), 'Ultracode: On');
  await choose('agent', 'codex');
  assert.equal(await shown(), '');
  await page.evaluate(() => { promptBox.value = 'Check the build'; submitTask(false); });
  assert.equal((await sent('add'))[1].ultracode, '');
  // Edit has what the task was given, and sends only a change.
  await page.evaluate(() => openTaskEditor(renderTasksById.get('7')));
  const menu = page.locator('.task-editor select[aria-label="Ultracode"]');
  assert.equal(await menu.inputValue(), 'on');
  await menu.selectOption('off');
  await page.locator('.task-editor').getByRole('button', { name: 'Save' }).click();
  assert.deepEqual((await sent('edit')).map((m) => m.changes), [{ ultracode: 'off' }]);
});

pageTest('Refine draft pressed twice asks once, and its answer is shown', 'command=0.28.0&view=editor&compose=1', async (page, { sent }) => {
  await page.evaluate(() => { promptBox.value = 'Rename the settings page'; refineButton.click(); refineButton.click(); });
  assert.equal((await sent('refine')).length, 1);
  await page.getByText('Proposed draft').first().waitFor();
});

pageTest('a name in the chat opens its card', 'command=0.28.0&view=editor', async (page) => {
  await say(page, { type: 'chat', messages: [{ id: 'm1', at: 1, from: '7', fromTitle: 'Rename the settings page', to: 'all', text: 'The router moved.' }] });
  await page.evaluate(() => { document.querySelector('.cb-btn').click(); document.querySelector('.cb-msg .cb-link').click(); });
  assert.equal(await page.evaluate(() => boardUi.sel), '7');
});

pageTest('Codex Goal toggle, Antigravity Goal+Swarm toggles, and Antigravity Orchestrator effort levels work in New task', 'command=0.28.0&view=editor&compose=1', async (page, { sent }) => {
  await say(page, {
    type: 'models',
    providers: {
      codex: { at: 1, choices: [{ value: 'gpt-6.2-sol', id: 'gpt-6.2-sol', label: 'GPT-6.2-Sol', efforts: ['low', 'medium', 'high'] }], efforts: ['low', 'medium', 'high'], effortNames: { low: 'Low', medium: 'Medium', high: 'High' } },
      antigravity: {
        at: 1,
        choices: [
          { value: 'gemini-4-neon', id: 'gemini-4-neon', label: 'Gemini Neon', efforts: ['low', 'medium', 'high', 'xhigh'] },
          { value: 'gemini-pro-orchestrator-neon', id: 'gemini-pro-orchestrator-neon', label: 'Orchestrator (Neon)', efforts: [] },
        ],
        efforts: ['low', 'medium', 'high', 'xhigh'],
        effortNames: { low: 'Low', medium: 'Medium', high: 'High', xhigh: 'XHigh' },
        orchestrator: {
          planners: [
            { id: 'gemini-4-neon', label: 'Gemini Neon', efforts: ['low', 'medium', 'high', 'xhigh'] },
            { id: 'gemini-4-carbon', label: 'Gemini Carbon', efforts: ['low', 'medium', 'high'] },
          ],
          executors: [
            { id: 'gemini-helium', label: 'Gemini Helium', efforts: ['low', 'medium', 'high', 'xhigh'] },
            { id: 'claude-sonnet-5-5', label: 'Claude Sonnet 5.5', efforts: ['low', 'medium', 'high'] },
          ],
          defaultPlannerFor: { 'gemini-pro-orchestrator-neon': 'gemini-4-neon' },
          defaultExecutor: 'gemini-helium',
        },
      },
    },
  });

  // Codex: Goal toggle visible, Swarm hidden; turning Goal ON selects Codex's panel.
  await page.evaluate(() => { providerBox.value = 'codex'; providerBox.dispatchEvent(new Event('change')); });
  assert.deepEqual(await page.evaluate(() => [goalBox.hidden, swarmBox.hidden]), [false, true]);
  await page.evaluate(() => { goalBox.click(); promptBox.value = 'Run Codex goal'; promptBox.dispatchEvent(new Event('input')); taskButton.click(); });
  const codexAdd = (await sent('add')).at(-1);
  assert.equal(codexAdd.provider, 'codex');
  assert.equal(codexAdd.place, 'panel');
  assert.equal(codexAdd.goalMode, true);
  assert.equal(codexAdd.swarmMode, undefined);

  // Antigravity: Goal and Swarm can BOTH be ON, and Orchestrator shows per-model Planner/Executor effort pickers.
  await page.evaluate(() => {
    openComposer();
    providerBox.value = 'antigravity'; providerBox.dispatchEvent(new Event('change'));
    modelPicker.pick.value = 'gemini-pro-orchestrator-neon'; modelPicker.pick.dispatchEvent(new Event('change'));
    goalBox.click();
    swarmBox.click();
  });
  const agyState = await page.evaluate(() => ({
    goal: [goalBox.hidden, goalBox.checked],
    swarm: [swarmBox.hidden, swarmBox.checked],
    effortDisabled: effortBox.disabled,
    effortText: effortBox.selectedOptions[0]?.textContent,
    orchHidden: agyOrchPicker.el.hidden,
    orchValues: agyOrchPicker.boxes.map((b) => b.value),
    hasDefaultOpt: agyOrchPicker.boxes.some((b) => [...b.options].some((o) => !o.value || /default/i.test(o.textContent))),
    initialOrch: agyOrchPicker.value(),
    plannerEfforts: [...agyOrchPicker.boxes[1].options].map((o) => o.value),
    executorEfforts: [...agyOrchPicker.boxes[3].options].map((o) => o.value),
  }));
  assert.deepEqual(agyState.goal, [false, true]);
  assert.deepEqual(agyState.swarm, [false, true]);
  assert.equal(agyState.effortDisabled, true);
  assert.equal(agyState.effortText, 'Configured below');
  assert.equal(agyState.orchHidden, false);
  assert.deepEqual(agyState.orchValues, ['gemini-4-neon', 'high', 'gemini-helium', 'high']);
  assert.equal(agyState.hasDefaultOpt, false, 'no Default dropdown option in Orchestrator pickers');
  assert.equal(agyState.initialOrch, undefined, 'pre-selected concrete defaults leave override empty');
  assert.deepEqual(agyState.plannerEfforts, ['low', 'medium', 'high', 'xhigh']);
  assert.deepEqual(agyState.executorEfforts, ['low', 'medium', 'high', 'xhigh']);

  // Picking Planner = Carbon restricts Planner effort to low/medium/high (no xhigh); Executor = Helium keeps xhigh.
  // Picking the concrete default ('high') clears an effort override; picking non-default ('medium') saves it.
  await page.evaluate(() => {
    agyOrchPicker.boxes[0].value = 'gemini-4-carbon'; agyOrchPicker.boxes[0].dispatchEvent(new Event('change'));
    agyOrchPicker.boxes[1].value = 'medium'; agyOrchPicker.boxes[1].dispatchEvent(new Event('change'));
    agyOrchPicker.boxes[3].value = 'xhigh'; agyOrchPicker.boxes[3].dispatchEvent(new Event('change'));
    promptBox.value = 'Run Antigravity goal+swarm+orch'; promptBox.dispatchEvent(new Event('input'));
    taskButton.click();
  });
  const carbonEfforts = await page.evaluate(() => [...agyOrchPicker.boxes[1].options].map((o) => o.value));
  assert.deepEqual(carbonEfforts, ['low', 'medium', 'high']);
  const agyAdd = (await sent('add')).at(-1);
  assert.equal(agyAdd.provider, 'antigravity');
  assert.equal(agyAdd.effort, '');
  assert.equal(agyAdd.goalMode, true);
  assert.equal(agyAdd.swarmMode, true);
  assert.deepEqual(agyAdd.agyOrchestrator, { planner: 'gemini-4-carbon', plannerEffort: 'medium', executorEffort: 'xhigh' });
});

pageTest('a copied draft and a recipe keep Goal, Swarm and the Orchestrator’s settings, and a toggle left out in Settings is not sent', 'command=0.30.2&view=editor&compose=1', async (page, { sent }) => {
  const orchestrator = { planner: 'gemini-4-carbon', plannerEffort: 'high', executorEffort: 'xhigh' };
  const chosen = () => page.evaluate(() => [goalBox.checked, swarmBox.checked, agyOrchPicker.value()]);
  await say(page, { type: 'peerDraft', available: true, from: 'sidebar' });
  await page.evaluate(() => peerCopy.click());
  const { requestId } = (await sent('peerDraft')).findLast((m) => m.action === 'request');
  await say(page, { type: 'peerDraft', requestId, fields: { prompt: 'Fix the nav', provider: 'antigravity', model: 'gemini-pro-orchestrator-neon', place: 'terminal', goalMode: true, swarmMode: true, agyOrchestrator: orchestrator } });
  assert.deepEqual(await chosen(), [true, true, orchestrator]);
  // Kept as a recipe, and used once the form is on another agent.
  await page.locator('.cmp-recipes > summary').click();
  await page.getByRole('button', { name: '+ Save recipe' }).click();
  await page.getByLabel('New recipe name').fill('Mine');
  await page.getByLabel('New recipe name').press('Enter');
  await page.evaluate(() => { providerBox.value = 'claude'; providerBox.dispatchEvent(new Event('change')); });
  assert.deepEqual(await chosen(), [false, false, undefined]);
  await page.locator('.cmp-recipes .cd-recipe', { hasText: 'Mine' }).click();
  assert.deepEqual(await chosen(), [true, true, orchestrator]);
  // Left out in Settings, a toggle goes at once and the task starts without it.
  await page.evaluate(() => saveParts({ 'new.goal': false, 'new.swarm': false }));
  assert.deepEqual(await page.evaluate(() => [goalBox.hidden, swarmBox.hidden, agyOrchPicker.el.hidden]), [true, true, false]);
  await page.evaluate(() => submitTask(false));
  const [add] = await sent('add');
  assert.deepEqual([add.goalMode, add.swarmMode, add.agyOrchestrator], [undefined, undefined, orchestrator]);
});

pageTest('a card shows its pull request once it was read, and offers both reviews', 'command=0.29.1&view=editor&open=7', async (page, { sent }) => {
  const box = page.locator('.pr-card-box');
  assert.equal(await box.count(), 0);
  const pr = { number: 12, host: 'github', title: 'Rename the settings page', url: 'https://github.com/x/y/pull/12', state: 'OPEN', headRefName: 'entomatica/7', baseRefName: 'main', checksState: 'FAILURE', checksSummary: '1 of 3 failed' };
  await say(page, { type: 'prStatus', taskId: 7, pr, at: Date.now(), error: '' });
  await box.getByText('PR #12: Rename the settings page').waitFor();
  await page.locator('.chip', { hasText: 'PR #12 · Open' }).first().waitFor();
  // Only a click reads it again. What was read stays when that fails, with why.
  assert.equal((await sent('prStatus')).length, 0);
  await box.getByRole('button', { name: 'Refresh PR' }).click();
  assert.deepEqual(await sent('prStatus'), [{ type: 'prStatus', id: 7 }]);
  await say(page, { type: 'prStatus', taskId: 7, pr: null, error: 'gh is not signed in' });
  await box.getByText('It could not be read: gh is not signed in').waitFor();
  assert.equal(await box.getByText('PR #12: Rename the settings page').count(), 1);

  await page.locator('.card.d[data-task="7"] [aria-label^="More"]').first().click();
  await page.getByRole('menuitem', { name: 'Since my last review' }).click();
  assert.deepEqual((await sent('reviewOpen'))[0], { type: 'reviewOpen', id: 7, title: 'Rename the settings page' });
});

pageTest('dictating into a card stops with it, as its Stop button goes', 'command=0.29.1&view=editor', async (page, { sent }) => {
  const id = await page.evaluate(() => {
    for (const key of renderTasksById.keys()) { openCard(key); if (document.querySelector('.type-in button[data-dictate]')) return key; }
    return '';
  });
  assert.ok(id, 'a card with a live session');
  await page.evaluate(() => document.querySelector('.type-in button[data-dictate]').click());
  await say(page, { type: 'dictating', state: 'recording', target: 'type:' + id, elsewhere: false });
  assert.equal((await sent('dictate')).length, 1);
  assert.equal((await sent('dictateCancel')).length, 0, 'a redraw is not the card closing');
  await page.evaluate(() => closeCard());
  assert.equal((await sent('dictateCancel')).length, 1);
});
