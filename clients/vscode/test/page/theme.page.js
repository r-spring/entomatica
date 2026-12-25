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
