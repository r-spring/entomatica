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
