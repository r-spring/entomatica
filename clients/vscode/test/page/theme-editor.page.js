'use strict';
// The theme editor in a browser: its own page under the policy VS Code gives it, with the board drawn in it, and a
// host that only writes down what it is asked.
const assert = require('node:assert/strict');
const path = require('node:path');
const { pageTest } = require('./browser');
const { pageHtml, readSources } = require('../../theme-editor.js');

const NONCE = 'dGVzdA==', media = path.join(__dirname, '..', '..', 'media');
const COLORS = { foreground: '#cccccc', 'editor-foreground': '#d4d4d4', 'editor-background': '#1f1f1f', 'sideBar-background': '#181818', 'button-background': '#0078d4', 'button-foreground': '#ffffff', 'button-secondaryBackground': '#313131', 'input-background': '#313131', 'dropdown-background': '#313131', focusBorder: '#0078d4', descriptionForeground: '#9d9d9d', 'panel-border': '#2b2b2b', 'font-family': 'system-ui, sans-serif', 'font-size': '13px' };

function editorTest(name, start, run, size = { width: 1500, height: 950 }) {
  pageTest(name, 'command=0.31.2', async (page) => {
    const origin = new URL(page.url()).origin;
    await page.route('**/theme-editor-page', (route) => route.fulfill({ contentType: 'text/html', body: pageHtml({ file: (n) => `${origin}/media/${n}`, csp: origin, nonce: NONCE }) }));
    // Before any script of the page, as VS Code puts its own there.
    await page.addInitScript((colors) => {
      if (window !== window.top) return;
      window.asked = [];
      window.acquireVsCodeApi = () => ({ postMessage: (m) => window.asked.push(JSON.parse(JSON.stringify(m))) });
      document.addEventListener('DOMContentLoaded', () => { document.body.classList.add('vscode-dark'); for (const [n, v] of Object.entries(colors)) document.documentElement.style.setProperty('--vscode-' + n, v); });
    }, COLORS);
    await page.goto(origin + '/theme-editor-page');
    await page.waitForFunction(() => window.asked.some((m) => m.type === 'ready'), null, { polling: 50 });
    await page.evaluate((m) => window.postMessage(m, '*'), { type: 'start', sources: await readSources(media), ...start });
    await page.waitForFunction(() => document.body.dataset.ready, null, { polling: 50 });
    const board = page.frames().find((f) => f !== page.mainFrame());
    const asked = (type) => page.evaluate((t) => window.asked.filter((m) => m.type === t), type);
    // Where a part of the board is on the page around it.
    const spot = async (sel, fx = 0.5, fy = 0.5) => { const b = await board.locator(sel).first().boundingBox(); return [b.x + b.width * fx, b.y + b.height * fy]; };
    const drag = async (from, to) => { await page.mouse.move(...from); await page.mouse.down(); await page.mouse.move(from[0] + 8, from[1] + 2); await page.mouse.move(...to, { steps: 4 }); await page.mouse.up(); await page.waitForTimeout(120); };
    await run(page, { board, asked, spot, drag });
  }, size);
}
// A part from the list on the left, as a person finds it.
const choose = async (page, id) => { await page.locator(`.te-item[data-id="${id}"]`).evaluate((n) => { n.closest('details').open = true; }); await page.click(`.te-item[data-id="${id}"] .te-part`); await page.waitForTimeout(100); };
const draftOf = async (page, asked) => { await page.waitForTimeout(550); return (await asked('themeDraft')).at(-1)?.draft; };

editorTest('a part is picked, restyled, resized, hidden and saved, and Settings gives way where the theme says so', { look: { layout: 'control', palette: 'editor', parts: { 'card.age': false, 'card.said': false } } }, async (page, { board, asked, spot, drag }) => {
  await page.mouse.click(...await spot('.cd-card .tt'));
  assert.equal(await page.textContent('.te-head h2'), 'Card title');
  await page.fill('.te-f:has(label:text-is("Size")) input', '21');
  await page.waitForTimeout(100);
  assert.equal(await board.locator('.cd-card .tt').first().evaluate((n) => getComputedStyle(n).fontSize), '21px');
  // The width of an agent's box, by its edge.
  await choose(page, 'agent.claude');
  const before = (await board.locator('.cd-dock[data-provider="claude"]').boundingBox()).width, edge = await page.locator('.te-h-e').boundingBox();
  await drag([edge.x + 4, edge.y + 4], [edge.x + 64, edge.y + 4]);
  const wider = (await board.locator('.cd-dock[data-provider="claude"]').boundingBox()).width;
  assert.ok(wider > before + 30, `${before} became ${wider}`);
  // Off and on again by the eyes. Settings hides the age of a card: the theme shows it.
  await choose(page, 'recipes');
  await page.click('.te-item[data-id="recipes"] .te-eye');
  await page.click('.te-item[data-id="card.age"] .te-eye');
  await page.waitForTimeout(100);
  assert.deepEqual([await board.locator('.cd-recipes').isVisible(), await board.locator('.cd-card .age').first().isVisible()], [false, true]);
  assert.equal(await page.isDisabled('.te-item[data-id="card.title"] .te-eye'), true, 'a title cannot be hidden');
  await page.fill('#te-name', 'Big titles');
  await page.keyboard.press('Control+s');
  const { look } = (await asked('look')).at(-1), id = look.palette.slice(6);
  assert.equal(look.themes[0].theme.name, 'Big titles');
  assert.equal(look.designs[id].elements['card.title'].size, 21);
  assert.equal(look.themes[0].theme.properties['part.card.age'], 'on');
  assert.deepEqual(look.parts, { 'card.said': false }, 'only what the theme sets is cleared');
  assert.equal(await draftOf(page, asked), null, 'nothing is left to keep');
});

editorTest('parts are dragged to a new place, undone, stepped with the keys and nudged', { look: { layout: 'control', palette: 'editor' } }, async (page, { board, asked, spot, drag }) => {
  const id = '.cd-card .cd-id', title = '.cd-card .tt', left = async (sel) => (await board.locator(sel).first().boundingBox()).x;
  assert.ok(await left(id) < await left(title));
  await drag(await spot(id), await spot(title, 0.97));
  assert.ok(await left(id) > await left(title), 'the number is behind the title');
  await page.keyboard.press('Control+z');
  await page.waitForTimeout(100);
  assert.ok(await left(id) < await left(title), 'and back');
  await page.keyboard.press('Alt+ArrowRight');
  await page.waitForTimeout(100);
  assert.ok(await left(id) > await left(title), 'the keys do the same');
  // The columns, and the strip of agents beside them.
  await choose(page, 'col.queued');
  await page.focus('.te-stage');
  await page.keyboard.press('Alt+ArrowLeft'); await page.waitForTimeout(100);
  await choose(page, 'agents');
  await page.click('.te-place [title^="Move it left"]'); await page.waitForTimeout(100);
  // Alt and a drag leave the order alone.
  await page.keyboard.down('Alt');
  await drag(await spot('.ea-bar > strong'), (await spot('.ea-bar > strong')).map((v) => v + 20));
  await page.keyboard.up('Alt');
  const { design } = await draftOf(page, asked);
  assert.deepEqual(design.place.columns, ['col.active', 'col.queued', 'col.review']);
  assert.deepEqual(design.place['page.control'].left, ['agents']);
  const { x, y } = design.elements['bar.name'];
  assert.ok(x === y && x >= 20 && x < 30, `20 pixels here are ${x} on the board, which is drawn smaller`);
  assert.ok(await board.locator('.d-side[data-side="left"] .cd-fleet').isVisible());
});

editorTest('every layout and view is drawn, a theme of its own starts from a built-in one, and nothing reaches the board', { look: { layout: 'lanes', palette: 'paper' } }, async (page, { board, asked, spot }) => {
  assert.equal(await board.evaluate(() => getComputedStyle(boardRoot).backgroundColor), 'rgb(242, 237, 226)');
  for (const layout of await page.locator('#te-layout option').evaluateAll((list) => list.map((o) => o.value))) {
    await page.selectOption('#te-layout', layout);
    await board.waitForFunction((l) => boardRoot.dataset.look === l && mounted?.look === l, layout, { polling: 50 }); await page.waitForTimeout(50);
    assert.ok(await page.locator('.te-item:not(.te-away)').count() > 20, layout);
  }
  await page.selectOption('#te-layout', 'control');
  await page.selectOption('#te-view', 'card'); await page.waitForTimeout(100);
  await page.mouse.click(...await spot('.card[data-task] .d-title'));
  assert.match(await page.textContent('.te-head h2'), /title/i);
  await choose(page, 'form.prompt');
  assert.equal(await page.inputValue('#te-view'), 'form', 'a part that is not on the board brings the view it is in');
  assert.ok(await board.locator('.cmp-box').isVisible());
  // One that this layout does not have brings a layout that does.
  await page.selectOption('#te-layout', 'lanes');
  await choose(page, 'card.status');
  assert.notEqual(await page.inputValue('#te-layout'), 'lanes');
  await page.selectOption('#te-layout', 'control');
  // Trying it: the board answers the pointer, and what it asks for goes nowhere.
  await page.selectOption('#te-view', 'board');
  await page.click('text="Try it"');
  await board.locator('.cd-card[data-id="5"] .tt').click();
  await board.locator('.card[data-task]').waitFor();
  assert.deepEqual((await page.evaluate(() => window.asked.map((m) => m.type))).filter((t) => !['ready', 'themeDraft'].includes(t)), []);
});

editorTest('what was not saved is there the next time, a theme is imported, and one is deleted after a question', { look: { layout: 'control', palette: 'theme:a', themes: [{ id: 'a', theme: { version: 1, name: 'Mine', properties: { cornerRadius: 12 } } }] }, draft: { id: 'a', name: 'Mine', properties: { cornerRadius: 12 }, design: { elements: { 'card.title': { size: 20 } }, place: {} }, layout: 'lanes' } }, async (page, { board, asked }) => {
  assert.match(await page.textContent('.te-ask'), /not saved yet/);
  assert.equal(await board.evaluate(() => getComputedStyle(document.querySelector('.tile .tt')).fontSize), '20px');
  await page.click('.te-ask >> text="Discard them"'); await page.waitForTimeout(100);
  assert.notEqual(await board.evaluate(() => getComputedStyle(document.querySelector('.tile .tt')).fontSize), '20px');
  await page.evaluate(() => window.postMessage({ type: 'importedTheme', text: JSON.stringify({ version: 2, name: 'Mine', properties: {}, elements: { 'card.title': { size: 24 }, later: { size: 3 } } }) }, '*'));
  await page.waitForFunction(() => /Imported/.test(document.querySelector('.te-status').textContent), null, { polling: 50 });
  assert.match(await page.textContent('.te-status'), /1 setting this version cannot draw/);
  assert.equal(await page.inputValue('#te-name'), 'Mine 2');
  await page.selectOption('#te-theme', 'theme:a');
  await page.click('.te-ask >> text="Discard them"');
  await page.click('text="Delete"');
  await page.click('.te-ask >> text="Delete"');
  const { look } = (await asked('look')).at(-1);
  assert.deepEqual([look.themes, look.palette], [[], 'editor']);
});
