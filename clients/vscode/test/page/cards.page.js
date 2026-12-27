'use strict';
// Cards on the real page: finding, moving, editing and opening them, and the pieces drawn over them.
const assert = require('node:assert/strict');
const { pageTest } = require('./browser');

const say = (page, ...messages) => page.evaluate(async (list) => {
  for (const m of list) window.dispatchEvent(new MessageEvent('message', { data: m }));
  render();
}, messages);

pageTest('the search popover stays where it is while you type', 'command=0.30.2&view=editor&layout=lanes', async (page) => {
  await page.evaluate(() => openSearch());
  const top = () => page.evaluate(() => { placeFilters(true); return Math.round(filterPop.getBoundingClientRect().top); });
  const first = await top();
  await page.locator('#board-search').fill('review');
  await page.waitForFunction(() => boardUi.query === 'review' && searchInputRaf === undefined, null, { polling: 50 });
  assert.deepEqual([await top(), await top()], [first, first]);
});

pageTest('narrow Inbox has its search box again once the popover that borrowed it closes', 'command=0.30.2&view=sidebar&layout=inbox&open=7', async (page) => {
  await page.evaluate(() => openSearch());
  assert.equal(await page.evaluate(() => searchBox.parentNode === popSearchSlot), true);
  await page.evaluate(() => { setUi({ filtersOpen: false }); closeCard(); });
  assert.equal(await page.locator('#board .ib-page #board-search').isVisible(), true);
}, { width: 420 });

pageTest('search finds a card by the session id its open card shows, and by the whole id', 'command=0.30.2&view=editor&layout=inbox', async (page) => {
  const found = await page.evaluate(() => {
    const t = state.tasks.find((x) => x.sessionId), short = BoardCardBadges.shortSessionId(t.sessionId);
    return [short, t.sessionId, short.slice(0, 2)].map((w) => matchesQuery({ ...t, title: '', prompt: '', line: '', account: '', model: '' }, [w.toLowerCase()]));
  });
  assert.deepEqual(found, [true, true, false]);
});

pageTest('a roomy tile says its status line once', 'command=0.30.2&view=editor&layout=lanes', async (page) => {
  await page.evaluate(() => saveParts({ 'card.size': 'roomy' }));
  const twice = await page.evaluate(() => [...document.querySelectorAll('#board .tile')].filter((n) => { const a = n.querySelector(':scope > .ln .ln-text')?.textContent, b = n.querySelector('.t-more')?.textContent; return a && b && b.startsWith(a); }).length);
  assert.equal(twice, 0);
  assert.ok(await page.locator('#board .tile .ln-ago').count(), 'a tile with a timer is there');
});

pageTest('a card moved by hand in a narrow lane stays moved while the pointer is on it', 'command=0.30.2&view=sidebar&layout=lanes', async (page) => {
  await page.evaluate(() => setUi({ tab: 'queued' }));
  const order = () => page.evaluate(() => [...document.querySelectorAll('#board .narrow-panel .tile')].map((n) => n.dataset.id));
  await page.locator('#board .narrow-panel .tile').first().hover();
  const before = await order();
  const moved = await page.evaluate(() => { const list = cachedBoardModel.byKey.queued.cards, at = list.findIndex((t) => laneNeighbours(t).length > 1); return moveBy(laneNeighbours(list[at])[0], 1) ? cachedBoardModel.byKey.queued.cards.map((t) => t.id) : null; });
  assert.ok(moved && moved.join() !== before.join(), 'the order changed');
  assert.deepEqual(await order(), moved);
}, { width: 420 });

pageTest('Edit shows no model, effort or permission for a task with no agent, and sends none', 'command=0.30.2&view=editor', async (page, { sent }) => {
  const id = await page.evaluate(() => { const t = state.tasks.find((x) => x.state === 'queued' && x.provider === 'claude'); openTaskEditor(t); return t.n; });
  const pick = (value) => page.evaluate((v) => { const box = document.querySelector('dialog.task-editor .fld select'); box.value = v; box.dispatchEvent(new Event('change')); }, value);
  const shown = () => page.evaluate(() => ['Model', 'Effort', 'Permissions'].filter((l) => [...document.querySelectorAll('dialog.task-editor .fld')].some((f) => f.firstChild?.textContent === l && isShown(f))));
  assert.deepEqual(await shown(), ['Model', 'Effort', 'Permissions']);
  await pick('');
  assert.deepEqual(await shown(), []);
  await page.locator('dialog.task-editor').getByRole('button', { name: 'Save' }).click();
  const edit = (await sent('edit')).at(-1);
  assert.equal(edit.id, id);
  for (const k of ['model', 'effort', 'permission', 'account']) assert.ok(!edit.changes[k], k + ' is ' + edit.changes[k]);
});

pageTest('an open card draws again when a panel connects or its terminal is closed', 'command=0.30.2&view=editor&layout=lanes', async (page) => {
  const sigs = await page.evaluate(() => {
    const t = state.tasks.find((x) => x.state === 'running'), out = [openCardSig(t)];
    state = { ...state, codexPanel: 'restart' }; out.push(openCardSig(t));
    state = { ...state, cardTerminal: { enabled: true, height: 200 } }; out.push(openCardSig(t));
    state = { ...state, closing: [t.n] }; syncRenderIndexes(); out.push(openCardSig(t));
    return out;
  });
  assert.equal(new Set(sigs).size, 4);
});

pageTest('the click that closes a menu opens no card, and the next one does', 'command=0.30.2&view=editor&layout=lanes', async (page) => {
  await page.locator('#board [data-id="7"] [aria-label^="More"]').first().click();
  await page.locator('.menu').waitFor();
  const title = page.locator('#board .tile[data-id="5"] button.tt');
  await title.click();
  assert.deepEqual(await page.evaluate(() => [openMenuEl, boardUi.sel]), [null, null]);
  await title.click();
  assert.equal(await page.evaluate(() => boardUi.sel), '5');
});

pageTest('Refine draft’s choices close with New task', 'command=0.30.2&view=editor&layout=lanes&compose=1', async (page) => {
  await page.evaluate(() => { openRefineWith(true); closeComposer(); });
  assert.equal(await page.evaluate(() => refineWith.hidden), true);
});

pageTest('board shortcuts rest while a button in Appearance has the focus', 'command=0.30.2&view=editor&layout=lanes', async (page) => {
  await page.evaluate(() => BoardTheme.openEditor());
  await page.locator('dialog.theme-editor button').first().focus();
  await page.keyboard.press('n');
  assert.equal(await page.evaluate(() => boardUi.compose), false);
});

pageTest('a recipe for Codex on another account keeps it when the form stood on Codex’s panel', 'command=0.30.2&view=editor&layout=control&compose=1', async (page) => {
  await say(page, { type: 'accounts', accounts: [{ name: 'studio', provider: 'codex', dir: 'C:/Users/sample/.codex-studio' }] });
  await page.evaluate(() => { providerBox.value = 'codex'; providerBox.dispatchEvent(new Event('change')); placeBox.value = 'panel'; placeBox.dispatchEvent(new Event('change')); });
  await page.evaluate(() => applyRecipeToComposer({ provider: 'codex', account: 'studio', place: 'terminal', model: '', effort: '', permission: 'ask' }));
  assert.deepEqual(await page.evaluate(() => [composerAccount(), placeBox.value]), ['studio', 'terminal']);
});

pageTest('a task that runs in Bypass has the shield on its chip', 'command=0.30.2&view=editor&layout=lanes', async (page) => {
  assert.equal(await page.evaluate(() => { const [chip] = cardChips({ ...state.tasks[0], provider: 'claude', permission: 'bypass' }).filter((c) => c.dataset.part === 'card.bypass'); return chip.classList.contains('bypass') && !!chip.querySelector('svg'); }), true);
});

pageTest('a card’s terminal takes a new size after the output drawn for the old one', 'command=0.30.2&view=editor', async (page) => {
  const seen = await page.evaluate(async () => {
    const seen = [];
    globalThis.FitAddon = { FitAddon: class {} };
    // As xterm does: what is written is parsed later, in order, and a resize is at once.
    globalThis.Terminal = class {
      constructor() { this.options = {}; this.cols = 80; this.rows = 24; this.queue = Promise.resolve(); }
      loadAddon() {} open() {} reset() {} dispose() {} onData() {} attachCustomKeyEventHandler() {} hasSelection() { return false; }
      write(data, done) { this.queue = this.queue.then(() => { if (data) seen.push(data + ' at ' + this.cols); done?.(); }); }
      resize(cols, rows) { this.cols = cols; this.rows = rows; }
    };
    let gen = 0;
    const cards = createCardTerminals((type, m) => { if (type === 'cardTermOpen') gen = m.gen; }), node = cards.view({ id: '901', n: 901, title: 'A task', state: 'running' }, { height: 200 });
    document.body.append(node);
    cards.view({ id: '901', n: 901, title: 'A task', state: 'running' }, { height: 200 });
    while (!gen) await new Promise((r) => setTimeout(r, 20));
    const say = (type, m) => cards.message({ type, id: 901, gen, ...m });
    say('cardTermSize', { cols: 120, rows: 40 }); say('cardTermData', { data: 'old' }); say('cardTermSize', { cols: 100, rows: 30 }); say('cardTermData', { data: 'new' });
    while (seen.length < 2) await new Promise((r) => setTimeout(r, 20));
    cards.dispose(); node.remove();
    return seen;
  });
  assert.deepEqual(seen, ['old at 120', 'new at 100']);
});
