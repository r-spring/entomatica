'use strict';
// The board's colours: following VS Code, and a look kept by another version of the board.
const assert = require('node:assert/strict');
const { pageTest } = require('./browser');

const side = (page) => page.evaluate(() => document.body.style.getPropertyValue('--side'));

pageTest('the board follows VS Code when it goes from dark to light, with nothing else sent', 'palette=harbour', async (page) => {
  await page.waitForFunction(() => document.body.style.getPropertyValue('--side') === '#10171F', null, { polling: 50 });
  // All VS Code does then is change the classes of the page's body.
  await page.evaluate(() => { document.body.classList.remove('vscode-dark'); document.body.classList.add('vscode-light'); });
  await page.waitForFunction(() => document.body.style.getPropertyValue('--side') === '#EDF2F6', null, { polling: 50 });
});

for (const [what, look] of [['a palette of a newer version', { palette: 'aurora' }], ['a saved theme that is gone', { palette: 'theme:gone' }]]) {
  pageTest(`${what} is drawn as the Follow VS Code that the picker says`, 'palette=harbour', async (page) => {
    await page.evaluate((next) => window.postMessage({ type: 'look', look: { ...next, layout: 'control' } }, '*'), look);
    await page.waitForFunction(() => document.querySelector('select[aria-label="Appearance"]').value === 'editor', null, { polling: 50 });
    assert.equal(await side(page), '', 'no colour of a built-in theme is left on the page');
    assert.equal(await page.evaluate(() => document.body.dataset.boardTheme), undefined);
  });
}

pageTest('header themes across layouts, launch choices and saved board parts', 'command=0.31.2&palette=paper', async (page) => {
  const summary = await page.evaluate(() => {
    const layouts = PARTS.get('layout.board').choices.map(([layout]) => {
      state = { ...state, look: { layout, palette: 'paper' } };
      render();
      const header = eaPalette.closest('.ea-bar, .ws-header');
      return [currentLook(), !!header && isShown(eaPalette), isShown(eaSearch) && isShown(searchBox),
        getComputedStyle(boardRoot).getPropertyValue('--side').trim()];
    });
    return { layouts, options: placeOptions('claude'), plain: placeOptions('') };
  });
  assert.deepEqual(summary.options, [['panel', 'Panel'], ['held', 'Terminal'], ['terminal', 'VS Code terminal']]);
  assert.deepEqual(summary.plain, summary.options.slice(1));
  assert.deepEqual(summary.layouts, ['control', 'lanes', 'inbox', 'focus', 'table', 'orbit', 'tracks', 'edition', 'deck']
    .map((layout) => [layout, true, false, '#F2EDE2']));
  await page.selectOption('select[aria-label="Appearance"]', 'edit');
  await page.fill('#board-theme-name', 'Quiet');
  await page.click('.theme-editor .theme-fields > details > summary');
  await page.fill('#theme-background', '#783456');
  await page.fill('.theme-groups input[type=search]', 'top bar');
  await page.selectOption('[id="board-theme-part.bar.logo"]', 'off');
  await page.click('.theme-editor button[type=submit]');
  await page.click('.theme-editor header button');
  await page.waitForFunction(() => !previewParts && !partOn('bar.logo'));
  assert.equal(await page.locator('.ws-header').evaluate((n) => getComputedStyle(n).backgroundColor), 'rgb(120, 52, 86)');
  const saved = await page.evaluate(() => eaPalette.value);
  assert.match(saved, /^theme:/);
  for (const [palette, color, logo] of [['spruce', '#0E1C19', true], ['graphite', '#151519', true], [saved, '#F2EDE2', false]]) {
    await page.selectOption('select[aria-label="Appearance"]', palette);
    assert.deepEqual(await page.evaluate(() => [getComputedStyle(boardRoot).backgroundColor, partOn('bar.logo')]),
      [await page.evaluate((hex) => { const e = document.createElement('span'); e.style.color = hex; return e.style.color; }, color), logo]);
  }
});

pageTest('compact header, recipe disclosure and picking a part without triggering its action', 'command=0.31.2&palette=paper&horizon=1', async (page, { sent }) => {
  const header = page.locator('.ea-bar');
  assert.ok(await header.evaluate((n) => n.scrollWidth <= n.clientWidth && eaSettings.offsetTop < eaPalette.offsetTop + eaPalette.offsetHeight && n.getBoundingClientRect().bottom <= boardRoot.getBoundingClientRect().top + 1));
  const task = page.locator('.cd-fleet .task-btn');
  await task.click();
  assert.equal(await page.locator('.cmp-recipes').evaluate((n) => n.open), false);
  await page.evaluate(() => { providerBox.value = 'claude'; providerBox.dispatchEvent(new Event('change')); });
  assert.deepEqual(await page.evaluate(() => [...placeBox.options].map((o) => o.textContent)), ['Panel', 'Terminal', 'VS Code terminal']);
  assert.equal(await page.evaluate(() => getComputedStyle(placeBox).backgroundColor), 'rgb(250, 246, 236)');
  await page.evaluate(() => closeComposer());
  await page.selectOption('select[aria-label="Appearance"]', 'edit');
  await page.click('.theme-editor .theme-fields > details > summary');
  const pick = page.getByRole('button', { name: 'Pick on board' });
  const choose = async (locator) => {
    await pick.click();
    const box = await locator.boundingBox();
    await page.mouse.click(box.x + box.width / 2, box.y + box.height / 2);
    return page.inputValue('#theme-target');
  };
  assert.equal(await choose(task), 'strip.newTask');
  assert.equal(await page.evaluate(() => boardUi.compose), false);
  const name = page.locator('.cd-dock-name').first();
  assert.equal(await choose(name), 'element:span:cd-dock-name');
  await page.fill('#theme-color', '#394812');
  await page.fill('#board-theme-name', 'Studio');
  await page.click('.theme-editor button[type=submit]');
  await page.click('.theme-editor header button');
  await page.waitForFunction(() => !previewParts && getComputedStyle(document.querySelector('.cd-dock-name')).color === 'rgb(57, 72, 18)');
  assert.equal((await sent('look')).at(-1).look.themes.at(-1).theme.properties['style.element:span:cd-dock-name.color'], '#394812');
  await page.selectOption('select[aria-label="Appearance"]', 'graphite');
  assert.notEqual(await name.evaluate((node) => getComputedStyle(node).color), 'rgb(57, 72, 18)');
}, { width: 360, height: 680 });

pageTest('the editor covers the visual parts catalog and preserves high contrast', 'command=0.31.2&layout=control&theme=hc', async (page) => {
  await page.selectOption('select[aria-label="Appearance"]', 'edit');
  const coverage = await page.evaluate(() => {
    const target = document.querySelector('#theme-target');
    const ids = new Set([...target.options].map((o) => o.value));
    const outside = new Set(['strip.pillMenu', 'card.drag', 'new.pasteFiles', 'new.mention', 'control.dockDrop', 'control.pods',
      'bell.finished', 'bell.error', 'bell.other', 'bell.keep', 'motion.all']);
    const visual = PART_LIST.parts.filter((p) => !outside.has(p.id) && !/^(keys|msg|vscode|layout)\./.test(p.id));
    const missing = visual.filter((p) => !ids.has(p.id) && !document.getElementById('board-theme-' + (p.theme || 'part.' + p.id)));
    const invalid = [...ids].filter((id) => {
      target.value = id;
      target.dispatchEvent(new Event('change'));
      return document.querySelectorAll('.theme-editor .theme-grid #theme-color').length !== 1;
    });
    return { missing: missing.map((p) => p.id), invalid, targets: ids.size, catalog: visual.length };
  });
  assert.deepEqual(coverage.missing, []);
  assert.deepEqual(coverage.invalid, []);
  assert.ok(coverage.targets > 200 && coverage.catalog > 250);
  const headerColor = () => page.locator('.ea-bar').evaluate((n) => getComputedStyle(n).backgroundColor);
  const before = await headerColor();
  await page.click('.theme-fields > details > summary');
  await page.selectOption('#theme-target', 'header');
  await page.fill('#theme-background', '#AABBCC');
  await page.fill('#theme-font-size', '17');
  await page.waitForFunction(() => getComputedStyle(eaBar).fontSize === '17px');
  assert.equal(await headerColor(), before);
});
