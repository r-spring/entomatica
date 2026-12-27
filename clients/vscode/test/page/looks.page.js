'use strict';
// What a layout shows and in which colours, where it once fell back to another's or to none.
const assert = require('node:assert/strict');
const { pageTest } = require('./browser');

const tell = (page, data) => page.evaluate((message) => window.dispatchEvent(new MessageEvent('message', { data: message })), data);
// How far the text of a node stands from what is painted behind it: the contrast ratio of WCAG.
const contrast = (page, selector) => page.evaluate((sel) => {
  const node = [...document.querySelectorAll(sel)].find(isShown), ctx = Object.assign(document.createElement('canvas'), { width: 1, height: 1 }).getContext('2d');
  const behind = []; for (let n = node; n; n = n.parentElement) behind.unshift(getComputedStyle(n).backgroundColor);
  const light = () => { const [r, g, b] = [...ctx.getImageData(0, 0, 1, 1).data].map((v) => ((v /= 255) <= 0.04045 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4)); return 0.2126 * r + 0.7152 * g + 0.0722 * b; };
  for (const color of behind) { ctx.fillStyle = color; ctx.fillRect(0, 0, 1, 1); }
  const back = light(); ctx.fillStyle = getComputedStyle(node).color; ctx.fillRect(0, 0, 1, 1); const text = light();
  return (Math.max(back, text) + 0.05) / (Math.min(back, text) + 0.05);
}, selector);
const readable = async (page, selector) => { const ratio = await contrast(page, selector); assert.ok(ratio >= 4.5, `${selector} is at ${ratio.toFixed(2)}`); };
const highContrastLight = (page) => page.evaluate(() => {
  for (const [name, value] of Object.entries({ 'editor-background': '#ffffff', 'sideBar-background': '#ffffff', foreground: '#292929', 'editor-foreground': '#292929', contrastBorder: '#0f4a85', focusBorder: '#006bbd', 'button-background': '#0f4a85', 'button-foreground': '#ffffff' })) document.documentElement.style.setProperty('--vscode-' + name, value);
  document.body.className = document.body.className.replace(/vscode-[\w-]+/g, '') + ' vscode-high-contrast vscode-high-contrast-light';
});

for (const [layout, theme, palette] of [['edition', 'dark', 'editor'], ['orbit', 'light', 'editor'], ['lanes', 'dark', 'paper']]) {
  pageTest(`code in an open card can be read: ${layout} with ${palette} in a ${theme} editor`, `command=0.32.1&view=editor&layout=${layout}&theme=${theme}&palette=${palette}&open=7`, async (page) => {
    await page.waitForSelector('.card.d');
    await page.evaluate(() => document.querySelector('.card.d').append(el('div', { cls: 'sec' }, el('pre', { id: 'code', text: 'let a = 1;' }))));
    await readable(page, '#code');
  });
}

pageTest('Long Horizon is drawn on a ground of its own, and keeps to what the board says of capture', 'command=0.32.1&horizon=1&view=editor&layout=control', async (page, { sent }) => {
  await tell(page, { type: 'horizon', horizon: { auto: true, active_alerts: 1 } });
  assert.notEqual(await page.locator('.lh-badge').evaluate((n) => getComputedStyle(n).backgroundColor), 'rgba(0, 0, 0, 0)');
  await page.click('.lh-open');
  assert.match(await page.locator('.lh-inspector').evaluate((n) => getComputedStyle(n).backgroundColor), /^rgb\(/);
  await readable(page, '.lh-inspector h3');
  await tell(page, { type: 'longHorizonInsights', ok: true, data: { status: { auto: true, through: 3 }, controls: [] } });
  const capture = () => page.locator('.lh-kpi .v').first().textContent();
  assert.equal(await capture(), 'On');
  await tell(page, { type: 'horizon', horizon: { auto: false } });
  assert.equal(await capture(), 'Off');
  await page.getByRole('button', { name: 'Scope: This Workspace' }).click();
  await page.getByRole('button', { name: 'Backfill Completed Tasks' }).click();
  assert.equal((await sent('longHorizonBackfill'))[0].allProjects, true);
});

pageTest('a kept Long Horizon case outlives a reload, and goes when the setting is off', 'command=0.32.1&horizon=1', async (page) => {
  const held = await page.evaluate(() => {
    keepHorizonAttachment({ selected: { family: 'validation' } });
    const was = state.longHorizon, out = [];
    for (const said of [undefined, false]) { state = { ...state, longHorizon: said }; paintHorizon(); out.push(!!horizonAttachment); }
    state = { ...state, longHorizon: was }; return out;
  });
  assert.deepEqual(held, [true, false]);
});

pageTest('Focus says when nothing matches, and Control Desk decides only on what does', 'command=0.32.1&view=editor&layout=focus', async (page) => {
  await page.evaluate(() => setUi({ query: 'zzzz-no-match' }));
  assert.match(await page.locator('.f-body').innerText(), /No matches for zzzz-no-match[\s\S]*Clear filters/);
  await page.evaluate(() => saveParts({ 'layout.board': 'control', 'layout.tab': 'control' }));
  assert.equal(await page.locator('.cd-decisions').isVisible(), false);
  await page.evaluate(() => setUi({ query: '' }));
  assert.equal(await page.locator('.cd-decisions').isVisible(), true);
});

pageTest('Deck keeps a filtered task on the wall once picked, and its colours on its buttons', 'command=0.32.1&view=editor&layout=deck', async (page) => {
  const wall = () => page.locator('.dk-monitor').evaluateAll((all) => all.map((n) => n.ariaLabel));
  const shades = await page.evaluate(() => {
    const lead = document.querySelector('.dk-foot .b.b-pri'), head = lead.closest('.dk-monitor').querySelector('.dk-head'), bg = (n) => getComputedStyle(n).backgroundColor;
    return [bg(lead) === bg(head), bg(document.querySelector('.ws-create'))];
  });
  assert.deepEqual(shades, [true, 'rgba(0, 0, 0, 0)']);
  await page.evaluate(() => setUi({ query: 'e' }));
  const picked = page.locator('.dk-entry:not([data-slot]) .dk-pick').first(), title = await picked.getAttribute('title');
  await picked.click();
  assert.ok((await wall()).includes(title));
  await page.locator('.dk-hot .dk-mode').click();
  assert.ok((await wall()).includes(title));
  assert.equal(await page.locator('.dk-hot').getAttribute('aria-label') ?? (await page.locator('.dk-hot').evaluate((n) => n.ariaLabel)), title);
});

pageTest('Deck and its dialogs can be read in high contrast light', 'command=0.32.1&view=editor&layout=deck&theme=hc', async (page) => {
  await highContrastLight(page);
  await readable(page, '.dk-entry[data-slot] .dk-num');
  await page.click('.ws-custom');
  for (const part of ['header h3', '.ws-kicker', '.ws-primary', '.ws-edit-tabs [aria-pressed=true]', '.ws-edit-grid input']) await readable(page, '.ws-dialog ' + part);
});

pageTest('Tracks draws Terminal tasks by agent, and a workspace follows the look and lists kept elsewhere', 'command=0.32.1&view=editor&layout=tracks', async (page) => {
  const follows = await page.evaluate(() => {
    const def = Entomatica.themes.get('tracks'), recipe = WorkspaceEditor.base(def);
    recipe.options.color = 'provider'; recipe.name = 'Mine';
    takeLook({ ...state.look, workspaces: { tracks: recipe } }); render();
    const row = document.querySelector('.tr-row[data-agent="none"]'), agent = row && getComputedStyle(row).getPropertyValue('--tr-color').trim(), out = [!!agent, Entomatica.nameOf('tracks')];
    takeLook({ ...state.look, workspaces: {} }); out.push(Entomatica.nameOf('tracks'));
    const saved = () => Entomatica.preferences().views.edition.saved;
    for (const ids of [['1'], ['1', '2']]) { Entomatica.loadLists({ edition: { saved: ids } }); out.push(saved().length); }
    return out;
  });
  assert.deepEqual(follows, [true, 'Mine', 'Tracks', 1, 2]);
  await page.locator('.ws-filter[data-phase="review"]').click();
  await page.evaluate(() => openSearch());
  await page.click('.flt-btn >> visible=true');
  await page.locator('.flt-pop').getByRole('button', { name: 'Clear filters' }).click();
  assert.equal(await page.locator('.ws-filter[data-phase="all"]').getAttribute('aria-pressed'), 'true');
});

pageTest('J reaches a subtask in Control Desk, and a colour that is not one is not saved', 'command=0.32.1&view=editor&layout=control&palette=harbour-dark', async (page, { sent }) => {
  await page.waitForSelector('button.tt.cd-kid-btn');
  await page.evaluate(() => BoardTheme.openEditor());
  const before = (await sent('look')).length;
  await page.fill('#board-theme-boardBackground', '#123');
  await page.click('.theme-editor button[type=submit]');
  assert.equal((await sent('look')).length, before);
  assert.notEqual(await page.locator('.theme-status').textContent(), 'Theme saved.');
});

pageTest('a pull request setting that arrives by itself is taken', 'command=0.32.1', async (page) => {
  await tell(page, { type: 'prConfig', refreshSeconds: 0 });
  assert.match(await page.evaluate(() => eaPrs.dataset.tipSaved || eaPrs.title), /Manual refresh/);
});
