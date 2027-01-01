'use strict';
// Settings: one page for every part of the board, what new tasks start on, and VS Code's settings.
const assert = require('node:assert/strict');
const { pageTest } = require('./browser');

const parts = require('../../media/board/parts.json').parts;
const settable = parts.filter((part) => !part.always);
const row = (page, id) => page.locator(`dialog.settings [data-setting="${id}"]`);

pageTest('every part of the board has its row in Settings, and every rule is one the browser reads', 'command=0.30.0&settings=1', async (page) => {
  await page.locator('dialog.settings[open]').waitFor();
  const shown = await page.evaluate(() => PART_LIST.groups.flatMap(([id]) => { goSettings(id); return [...document.querySelectorAll('dialog.settings [data-setting]')].map((r) => r.dataset.setting); }));
  assert.deepEqual(shown.toSorted(), settable.map((part) => part.id).toSorted());
  const wrong = await page.evaluate(() => PART_LIST.parts.filter((p) => { try { document.querySelector(p.css || '*'); return false; } catch { return true; } }).map((p) => p.id));
  assert.deepEqual(wrong, []);
  // A part that is always shown is named, with no switch.
  await page.evaluate(() => goSettings('act'));
  assert.match(await page.locator('dialog.settings .set-body').innerText(), /Always shown: Start, Stop, /);
});

pageTest('a switch hides its part at once, says so, and goes back to its default', 'command=0.30.0&layout=lanes&settings=card', async (page, { sent }) => {
  const ages = () => page.evaluate(() => [...document.querySelectorAll('.tile .age')].filter(isShown).length);
  assert.ok(await ages() > 0);
  await row(page, 'card.age').locator('input').uncheck();
  assert.equal(await ages(), 0);
  assert.deepEqual((await sent('lookParts')).map((m) => [m.set, m.unset]), [[{ 'card.age': false }, []]]);
  assert.equal(await page.locator('dialog.settings .set-nav [aria-current=true] .count').innerText(), '1');
  await row(page, 'card.age').locator('.set-back').click();
  assert.ok(await ages() > 0);
  assert.equal(await row(page, 'card.age').locator('input').isChecked(), true);
  // A number out of its range is refused, and an empty box is the default.
  const lines = row(page, 'card.titleLines').locator('input');
  await lines.fill('99'); await lines.press('Enter');
  assert.equal((await sent('lookParts')).length, 2);
  await lines.fill('1'); await lines.press('Enter');
  assert.equal(await page.evaluate(() => document.body.style.getPropertyValue('--tile-lines')), '1');
  await lines.fill(''); await lines.press('Enter');
  assert.deepEqual((await sent('lookParts')).at(-1).unset, ['card.titleLines']);
});

pageTest('Settings is searched as one, and its groups are one menu on a narrow board', 'command=0.30.0&settings=1', async (page) => {
  await page.locator('dialog.settings input[type=search]').fill('refresh min');
  assert.deepEqual(await page.locator('dialog.settings [data-setting]').evaluateAll((all) => all.map((r) => r.dataset.setting)), ['entomatica.usage.refreshMinutes']);
  await page.locator('dialog.settings input[type=search]').fill('zzz');
  assert.match(await page.locator('dialog.settings .set-body').innerText(), /No setting matches/);
  await page.setViewportSize({ width: 380, height: 700 });
  assert.equal(await page.locator('dialog.settings .set-nav').isVisible(), false);
  await page.locator('dialog.settings .set-pick').selectOption('editor');
  await row(page, 'entomatica.notifications').locator('input').uncheck();
  assert.deepEqual(await page.evaluate(() => window.harnessSent.filter((m) => m.type === 'vscodeSetting').map((m) => [m.key, m.value])), [['entomatica.notifications', false]]);
  assert.ok(await page.evaluate(() => document.querySelector('dialog.settings').scrollWidth <= document.querySelector('dialog.settings').clientWidth), 'nothing is cut off at the side');
});

pageTest('a menu of a card leaves out what Settings leaves out, and opens Settings there', 'command=0.30.0&layout=lanes&off=act.delete,act.edit,act.message', async (page) => {
  await page.locator('[data-id="7"] button[aria-haspopup=menu]').first().click();
  const items = await page.locator('.menu .menu-item').allInnerTexts();
  assert.ok(items.includes('Settings…') && !items.some((text) => /^(Delete|Edit|Message)…$/.test(text)), items.join(', '));
  await page.locator('.menu .menu-item', { hasText: 'Settings…' }).click();
  assert.equal(await page.locator('dialog.settings .set-body h3').first().innerText(), 'Card buttons and menu');
  assert.equal(await row(page, 'act.delete').locator('input').isChecked(), false);
});

pageTest('Measurement shows what is measured and offers only what fits its state, also on a narrow board', 'command=0.30.0&settings=1', async (page, { sent }) => {
  await page.evaluate(() => { state.trusted = true; goSettings('measure'); });
  assert.deepEqual((await sent('measure')).map((m) => m.action), ['status']);
  const body = page.locator('dialog.settings .set-body');
  const offered = (names) => Promise.all(names.map((name) => body.getByRole('button', { name, exact: true }).isEnabled()));
  const names = ['Start…', 'Pause', 'Resume', 'Stop', 'Export summary…', 'Delete kept measurements…'];
  assert.deepEqual(await offered(names), [false, false, false, false, false, false]);
  const tell = (state, days) => page.evaluate(([state, days]) => window.postMessage({ type: 'measureStatus', status: {
    state, providers: ['codex', 'claude'], transcripts: true, starts_counted: true, unreviewed: false, keep_days: 30,
    tasks: 3, calls: 41, readings: 44, set_aside: 2, gaps: null, last_stop: '', stored: { days, bytes: 48213, oldest: days ? '2026-12-20' : null },
  } }, '*'), [state, days]);
  await tell('active', 4);
  await body.getByText('active · Codex · Claude').waitFor();
  assert.match(await body.innerText(), /Calls · 41 .*Gaps · unknown\nKept · days 4 · 47\.1 KB/);
  assert.deepEqual(await offered(names), [false, true, false, true, true, true]);
  await body.getByRole('button', { name: 'Pause', exact: true }).click();
  assert.equal((await sent('measure')).at(-1).action, 'pause');
  await page.setViewportSize({ width: 380, height: 700 });
  assert.ok(await body.evaluate((it) => it.scrollWidth <= it.clientWidth), 'nothing is cut off at the side');
  await tell('off', 0);
  await body.getByText('Kept · none').waitFor();
  assert.deepEqual(await offered(names), [true, false, false, false, false, false]);
});

pageTest('Settings → Add-ons opens, with and without an add-on', 'command=0.36.0&settings=1', async (page) => {
  await page.evaluate(() => { state.trusted = true; goSettings('addons'); });
  await page.getByText('No add-ons installed yet.').waitFor();
  await page.evaluate(() => window.postMessage({ type: 'addonStatus', list: [{ id: 'a.one', name: 'Alpha', version: '1.0.0', state: 'running', enabled: true }] }, '*'));
  await page.getByText('Alpha').waitFor();
});

pageTest('add-ons are offered, switched and updated in one list, and news of one leaves the others in it', 'command=0.36.0&settings=1', async (page, { sent }) => {
  await page.evaluate(() => { state.trusted = true; goSettings('addons'); });
  const box = page.locator('dialog.settings .set-body'), row = (name) => box.locator('.addon-row', { hasText: name });
  const tell = (m) => page.evaluate((data) => window.postMessage(data, '*'), m);
  const offer = (id, name, more) => ({ id, name, about: 'About it.', needs: 'Needs nothing.', from: 'github.com/r-spring/x', extras: ['ui.panel'], ...more });
  const offers = [offer('a.one', 'Alpha'), offer('a.two', 'Beta'), offer('a.three', 'Gamma', { cannot: 'Runs only on Linux x64.' })];
  const one = { id: 'a.one', name: 'Alpha', version: '1.0.0', state: 'running', running: true, enabled: true, requires: ['ui.panel'], optional: [], granted: ['ui.panel'], board_scope: 'all' };
  const own = { id: 'my.own', name: 'Mine', version: '0.1.0', state: 'installed', enabled: false, requires: ['board.tasks'], optional: [], granted: [], board_scope: [] };
  await tell({ type: 'addonStore', offers, busy: {}, updates: { 'a.one': '1.1.0' }, note: '1 update found.' });
  await tell({ type: 'addonStatus', list: [one, own], status: one });
  await row('Beta').getByRole('button', { name: 'Install Beta' }).click();
  assert.equal(await row('Gamma').getByRole('button').isDisabled(), true);
  await row('Alpha').getByRole('button', { name: 'Update to 1.1.0' }).click();
  await row('Mine').getByRole('checkbox').first().click();
  await row('Alpha').getByRole('checkbox').first().click();
  assert.deepEqual((await sent('addon')).filter((m) => m.action !== 'list').map(({ action, id, caps }) => [action, id, caps]), [['get', 'a.two', undefined], ['get', 'a.one', undefined], ['enable', 'my.own', ['board.tasks']], ['disable', 'a.one', undefined]]);
  await row('Alpha').locator('summary').click();
  await tell({ type: 'addonStatus', status: { id: 'a.one', state: 'stopped', running: false, requires: [], granted: [] } });
  await row('Alpha').getByRole('button', { name: 'Start' }).waitFor();
  assert.equal(await row('Alpha').locator('details').evaluate((d) => d.open), true, 'More stays open');
  assert.match(await row('Alpha').innerText(), /May use · ui\.panel/);
  await tell({ type: 'addonStatus', error: 'It broke.' });
  await box.getByText('It broke.').waitFor();
  assert.equal(await row('Mine').count(), 1, 'an error keeps the list');
  await page.setViewportSize({ width: 380, height: 700 });
  assert.ok(await page.evaluate(() => { const d = document.querySelector('dialog.settings'); return d.scrollWidth <= d.clientWidth; }), 'nothing is cut off at the side');
});
