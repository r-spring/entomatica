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

pageTest('Deck keeps a filtered task on the wall once picked, numbers slots, and reserves colour for task state', 'command=0.32.1&view=editor&layout=deck', async (page) => {
  const wall = () => page.locator('.dk-monitor').evaluateAll((all) => all.map((n) => n.ariaLabel));
  const check = await page.evaluate(() => {
    const monitors = [...document.querySelectorAll('.dk-monitor')], bg = (n) => getComputedStyle(n).backgroundColor;
    const headsSame = monitors.length >= 2 && new Set(monitors.map((m) => bg(m.querySelector('.dk-head')))).size === 1;
    const modeTexts = monitors.map((m) => m.querySelector('.dk-mode')?.textContent.trim());
    const openTexts = monitors.map((m) => m.querySelector('.ws-open')?.textContent.trim());
    const slotLabels = monitors.map((m) => m.querySelector('.dk-address')?.textContent.trim());
    return { headsSame, createBg: bg(document.querySelector('.ws-create')), modeTexts, openTexts, slotLabels };
  });
  assert.equal(check.headsSame, true, 'monitor headers share neutral surface rather than slot-index rainbow');
  assert.equal(check.createBg, 'rgba(0, 0, 0, 0)');
  assert.ok(check.modeTexts.every((t) => t === 'Expand here'), `expected Expand here, got ${check.modeTexts}`);
  assert.ok(check.openTexts.every((t) => t === 'Open details'), `expected Open details, got ${check.openTexts}`);
  assert.ok(check.slotLabels[0].startsWith('Slot 1 · '), check.slotLabels[0]);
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

pageTest('usability polish: concrete defaults in Appearance, shared cues, and readable legacy layouts', 'command=0.32.1&view=editor&layout=control', async (page) => {
  // 1. Shared Review icon is document ("file"), never eye; Control Desk avoids duplicating urgent cards and uses "Details".
  const cd = await page.evaluate(() => {
    const decIds = [...document.querySelectorAll('.cd-dec-row[data-id]')].map((n) => n.dataset.id);
    const colIds = new Set([...document.querySelectorAll('.cd-grid [data-id]')].map((n) => n.dataset.id));
    const dupes = decIds.filter((id) => colIds.has(id));
    const detailsBtn = [...document.querySelectorAll('.cd-dec-acts button')].some((b) => b.textContent.trim() === 'Details');
    const inspectBtn = [...document.querySelectorAll('.cd-dec-acts button')].some((b) => b.textContent.trim() === 'Inspect');
    return { reviewIcon: STATUS_INFO.review.icon, decCount: decIds.length, dupes, detailsBtn, inspectBtn };
  });
  assert.equal(cd.reviewIcon, 'file');
  assert.ok(cd.decCount > 0);
  assert.deepEqual(cd.dupes, [], 'urgent tasks shown in Decisions are not repeated in columns below');
  assert.equal(cd.detailsBtn, true);
  assert.equal(cd.inspectBtn, false);

  // 2. Appearance editor removes "Default" dropdown entries and pre-selects concrete defaults cleanly.
  await page.evaluate(() => BoardTheme.openEditor());
  const themeCheck = await page.evaluate(() => {
    const selects = [...document.querySelectorAll('dialog.theme-editor .theme-groups select')];
    const withDefault = selects.filter((s) => [...s.options].some((o) => !o.value || /^default$/i.test(o.textContent.trim()))).map((s) => s.id);
    const density = document.getElementById('board-theme-density')?.value;
    const logo = document.getElementById('board-theme-part.bar.logo')?.value;
    const procs = document.getElementById('board-theme-part.open.processes')?.value;
    const restoreBtn = [...document.querySelectorAll('dialog.theme-editor button')].some((b) => b.textContent.trim() === 'Restore default theme');
    return { count: selects.length, withDefault, density, logo, procs, restoreBtn };
  });
  assert.ok(themeCheck.count > 10);
  assert.deepEqual(themeCheck.withDefault, [], 'no enum dropdown in Appearance has a Default option');
  assert.equal(themeCheck.density, 'comfortable');
  assert.equal(themeCheck.logo, 'on');
  assert.equal(themeCheck.procs, 'collapsed');
  assert.equal(themeCheck.restoreBtn, true, 'Restore default theme button stays intact');
  await page.evaluate(() => document.querySelector('dialog.theme-editor')?.close());

  // 3. Inbox empty inspector explains what selecting does (not bare "Select a card.").
  await page.evaluate(() => saveParts({ 'layout.board': 'inbox', 'layout.tab': 'inbox' }));
  const inboxText = await page.locator('.ib-insp').innerText();
  assert.doesNotMatch(inboxText, /^Select a card\.$/);
  assert.match(inboxText, /Select a task to inspect/);
  assert.match(inboxText, /never starts or runs anything/);

  // 4. Table avoids duplicating Waits for in both Task and Now, and keeps Focus question-first.
  await page.evaluate(() => saveParts({ 'layout.board': 'table', 'layout.tab': 'table' }));
  const tableCheck = await page.evaluate(() => {
    const row5 = document.querySelector('.tb tr.r[data-id="5"]');
    return {
      inTask: !!row5?.querySelector('td.c-task [data-part="card.waitsFor"]'),
      inNow: /Waits for #7/.test(row5?.querySelector('td.c-now')?.textContent || ''),
    };
  });
  assert.deepEqual(tableCheck, { inTask: false, inNow: true });

  await page.evaluate(() => saveParts({ 'layout.board': 'focus', 'layout.tab': 'focus' }));
  const focusCheck = await page.evaluate(() => ({
    hasLead: !!document.querySelector('.hero.f-asking .f-lead .f-question'),
    questionText: document.querySelector('.hero.f-asking .f-question')?.textContent || '',
  }));
  assert.equal(focusCheck.hasLead, true);
  assert.match(focusCheck.questionText, /allow empty values\?/);

  // 5. Edition preserves bullet choices, Orbit centers a parent with actual children, Tracks drops duplicate status.
  await page.evaluate(() => saveParts({ 'layout.board': 'edition', 'layout.tab': 'edition' }));
  assert.ok(await page.locator('.ed-lead .ed-choices li').count() >= 2, 'Edition preserves choice bullets');

  await page.evaluate(() => saveParts({ 'layout.board': 'orbit', 'layout.tab': 'orbit' }));
  await page.locator('.orb-roots button', { hasText: 'Review the navigation changes' }).click();
  const orbitCheck = await page.evaluate(() => ({
    centerTitle: document.querySelector('.orb-center .orb-title')?.textContent?.trim(),
    satIds: [...document.querySelectorAll('.orb-nodes .orb-node[data-id]')].map((n) => n.dataset.id).sort(),
  }));
  assert.equal(orbitCheck.centerTitle, 'Review the navigation changes');
  assert.deepEqual(orbitCheck.satIds, ['12', '14']);

  await page.evaluate(() => saveParts({ 'layout.board': 'tracks', 'layout.tab': 'tracks' }));
  const trackSub = await page.locator('.tr-row .tr-provider').first().textContent();
  assert.doesNotMatch(trackSub || '', /Needs you|Running|Review|Queued/);
});
