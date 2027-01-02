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

const previewTheme = async (page, name) => {
  await page.locator('.te-template').filter({ hasText: name }).click();
  await page.waitForFunction((n) => document.querySelector('#te-name').value === n, name);
};

editorTest('beginner themes preview without saving and round-trip as portable editor exports', { look: { layout: 'lanes' } }, async (page, { board, asked }) => {
  const { templates } = await readSources(media);
  const names = ['First Steps', 'Team View', 'Catch Up'];
  assert.deepEqual(await page.locator('.te-template strong').allTextContents(), names);
  assert.deepEqual(await page.locator('#te-theme optgroup[label="Beginner themes"] option').allTextContents(), names);
  for (const { text, layout, view } of templates) {
    const { name } = JSON.parse(text);
    await previewTheme(page, name);
    assert.deepEqual([await page.inputValue('#te-layout'), await page.inputValue('#te-view'), await page.isChecked('#te-layout-too')], [layout, view || 'board', true]);
    assert.equal(await page.isVisible('.te-ask'), false);
    const read = await board.evaluate((file) => BoardTheme.readFile(file), text);
    assert.deepEqual([read.dropped, read.hidden], [0, []]);
    await page.click('text="Export"');
    assert.equal((await asked('exportTheme')).at(-1).text, text);
  }
  assert.equal(await page.inputValue('#te-size'), 'fill');
  await board.locator('.card .goal-mark').waitFor();
  const order = await board.evaluate(() => ['goal', 'reply', 'checks', 'work', 'todos', 'timeline'].map((k) => document.querySelector(`.card [data-sec="${k}"]`).getBoundingClientRect().top));
  assert.ok(order.every((n, i) => !i || n > order[i - 1]), String(order));
  assert.equal(await board.locator('.card .quote.reply').evaluate((n) => getComputedStyle(n).whiteSpace), 'pre-wrap');
  assert.match(await board.locator('.card .goal-mark').innerText(), /Goal paused/);
  assert.equal((await asked('look')).length, 0);
  assert.equal(await draftOf(page, asked), null);
});

editorTest('the practice prompts lead to answers on the sample board without reaching the host', { look: {} }, async (page, { board }) => {
  const prompt = page.locator('.te-template[aria-current="true"]');
  await page.selectOption('#te-size', '340');
  await previewTheme(page, 'First Steps');
  assert.match(await prompt.innerText(), /Try it.*New task/);
  await page.click('text="Try it"');
  await board.getByRole('button', { name: 'New task', exact: true }).click();
  assert.match(await board.locator('#ea-run').innerText(), /Queue task saves it for later|Both buttons queue/);
  assert.ok(await board.getByRole('button', { name: 'Queue task', exact: true }).isVisible());

  await previewTheme(page, 'Team View');
  assert.match(await prompt.innerText(), /#1 under Claude/);
  await board.locator('.cd-dock[data-provider="claude"] .cd-live-dot').filter({ hasText: '#1' }).click();
  const subtasks = board.locator('.card[data-task="1"] [data-sec="run"]');
  await subtasks.waitFor();
  assert.match(await subtasks.innerText(), /3 subtasks · 2 running/);

  await previewTheme(page, 'Catch Up');
  assert.match(await prompt.innerText(), /Reply.*Checks.*#3/);
  const task = board.locator('.card[data-task="3"]');
  await task.locator('.quote.reply').waitFor();
  assert.match(await task.locator('.quote.reply').innerText(), /Review task #10 before finishing/);
  assert.match(await task.locator('[data-sec="checks"]').innerText(), /Every check passed/);
  await page.selectOption('#te-view', 'board');
  await task.waitFor({ state: 'hidden' });
  assert.doesNotMatch(await prompt.innerText(), /#3/);
  assert.deepEqual(await page.evaluate(() => window.asked.filter((m) => !['ready', 'themeDraft'].includes(m.type))), []);
});

editorTest('picking a template protects edits, saved names and the separate tab layout', { look: {
  layout: 'lanes', palette: 'editor', parts: { 'layout.tab': 'table', 'card.said': false },
  themes: [{ id: 'a', theme: { version: 1, name: 'Team View', properties: { cornerRadius: 9 } } }],
} }, async (page, { asked }) => {
  await previewTheme(page, 'First Steps');
  await page.fill('#te-name', 'My start');
  await page.locator('.te-template').filter({ hasText: 'Team View' }).click();
  await page.click('.te-ask >> text="Go back"');
  assert.equal(await page.inputValue('#te-name'), 'My start');
  assert.deepEqual(await asked('look'), []);
  await page.selectOption('#te-theme', 'template:team-view');
  await page.click('.te-ask >> text="Discard them"');
  await page.waitForFunction(() => document.querySelector('#te-name').value === 'Team View 2');
  await page.click('text="Save and use"');
  const { look } = (await asked('look')).at(-1), id = look.palette.slice(6);
  assert.notEqual(id, 'a');
  assert.deepEqual(look.themes.map((r) => r.theme.name), ['Team View', 'Team View 2']);
  assert.deepEqual([look.layout, look.parts], ['control', { 'layout.tab': 'table', 'card.said': false }]);
  assert.ok(look.designs[id].place.card);
  await previewTheme(page, 'Catch Up');
  await page.uncheck('#te-layout-too');
  await page.click('text="Save and use"');
  assert.equal((await asked('look')).at(-1).look.layout, 'control');
  await page.selectOption('#te-theme', 'theme:' + id);
  await page.waitForFunction(() => document.querySelector('#te-name').value === 'Team View 2');
  await page.click('text="Export"');
  assert.deepEqual(JSON.parse((await asked('exportTheme')).at(-1).text).place, look.designs[id].place);
});

editorTest('a side bar keeps the question, provider, subtask warnings and Stop readable', { look: { layout: 'lanes' } }, async (page, { board, asked }) => {
  const checkQuestion = async (card, selector) => {
    const text = card.locator(selector);
    assert.ok(await text.evaluate((n) => n.scrollHeight <= n.clientHeight && n.innerText.includes('\n- 2026-12-26')));
    // A long explanation leaves the actions nearby, with even the last answer still reachable.
    assert.ok(await text.evaluate((n) => {
      n.textContent = 'More context about these dates.\n'.repeat(80) + n.textContent;
      n.scrollTop = n.scrollHeight;
      return getComputedStyle(n).overflowY === 'auto' && n.scrollTop > 0 && n.clientHeight <= 10 * parseFloat(getComputedStyle(n).lineHeight) + 1
        && Math.abs(n.scrollHeight - n.clientHeight - n.scrollTop) < 2;
    }));
    assert.ok(await card.locator('[data-card-action="stop"]').isVisible());
  };
  await page.selectOption('#te-size', '340');
  await previewTheme(page, 'First Steps');
  const first = board.locator('.st-task').first();
  assert.match(await first.innerText(), /Reply in Terminal/);
  await checkQuestion(first, '.st-step');
  assert.equal(await first.locator('.tt').evaluate((n) => getComputedStyle(n).webkitLineClamp), '4');
  await page.selectOption('#te-view', 'form');
  await board.locator('.cmp-box').waitFor();
  assert.ok(await board.locator('.cmp-grid select:visible').first().evaluate((n) => n.offsetWidth > 200));
  await previewTheme(page, 'Team View');
  assert.equal(await page.inputValue('#te-size'), '340');
  const question = board.locator('.cd-dec-row').first();
  assert.equal(await question.locator('.cd-agent').innerText(), 'Codex');
  await checkQuestion(question, '.cd-dec-q');
  assert.match(await board.locator('.cd-kid[data-id="10"]').innerText(), /Checks failed/);
  assert.match(await board.locator('.cd-card[data-id="4"]').innerText(), /Waits for #3/);
  for (const width of [340, 860, 1180]) {
    await page.fill('#te-width', String(width)); await page.press('#te-width', 'Enter');
    await board.waitForFunction((w) => innerWidth === w, width);
    const clipped = await board.locator('.cd-dock-name, .cd-dock-room, .cd-live-dot, .cd-kid-title').evaluateAll((nodes) => nodes.filter((n) => n.scrollWidth > n.clientWidth + 1).map((n) => n.textContent));
    assert.deepEqual(clipped, [], String(width));
  }
  await previewTheme(page, 'Catch Up');
  assert.ok(await board.locator('.srow .agent-tag > [title]').last().evaluate((n) => n.scrollWidth <= n.clientWidth + 1));
  await page.selectOption('#te-size', '340');
  await page.selectOption('#te-view', 'board');
  await board.locator('.srow .agent-tag .vh').first().waitFor();
  assert.ok(await board.locator('.srow .agent-tag .vh').first().evaluate((n) => n.offsetWidth > 1));
  // The middle column of Inbox in a tab can be as narrow as a side bar.
  for (const width of [240, 746, 1180]) {
    await page.fill('#te-width', String(width)); await page.press('#te-width', 'Enter');
    await board.waitForFunction((w) => innerWidth === w && boardRoot.dataset.mode === (w < narrowBelow() ? 'narrow' : 'wide'), width);
    const parent = board.locator('.srow[data-id="1"]');
    await parent.scrollIntoViewIfNeeded();
    const names = board.locator('.srow:is([data-id="1"], [data-id="9"]) .tt, .srow[data-id="1"] .ag-t');
    assert.ok(await names.count() >= 3);
    const clipped = await names.evaluateAll((nodes) => nodes.filter((n) => !n.clientWidth || n.scrollWidth > n.clientWidth + 1 || n.scrollHeight > n.clientHeight + 1).map((n) => n.textContent));
    assert.deepEqual(clipped, [], String(width));
    assert.ok(await parent.locator('[data-card-action="stop"]').isVisible());
  }
  assert.deepEqual(await asked('look'), []);
}, { width: 1220, height: 930 });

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
