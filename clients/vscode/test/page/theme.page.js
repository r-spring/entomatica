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
