'use strict';
// Cards on the real page: finding, moving, editing and opening them, and the pieces drawn over them.
const assert = require('node:assert/strict');
const { pageTest } = require('./browser');

const say = (page, ...messages) => page.evaluate(async (list) => {
  for (const m of list) window.dispatchEvent(new MessageEvent('message', { data: m }));
  render();
}, messages);

pageTest('open cards distinguish recorded activity, questions, quiet sessions and interrupted work', 'command=0.36.1&view=editor&layout=lanes&quiet=1', async (page, { sent }) => {
  const open = async (id) => {
    await page.evaluate((n) => openCard(String(n)), id);
    const card = page.locator(`.card.d[data-task="${id}"]:visible`).first();
    await card.waitFor();
    return card;
  };
  const active = await open(1);
  assert.match(await active.locator('.session-health').innerText(), /Working · Recorded PID 18244 · 4 subagents running · Default sign-in/);
  await say(page, { type: 'agents', id: 1, reset: true, agents: [], gone: [] });
  assert.doesNotMatch(await active.locator('.session-health').innerText(), /subagents/);
  const quiet = await open(2);
  assert.match(await quiet.locator('.d-head').innerText(), /Updated 25 min ago/);
  assert.doesNotMatch(await quiet.locator('.d-head').innerText(), /Active now|Working/);
  assert.match(await quiet.innerText(), /Use Focus for progress or a question/);
  const asked = await open(3);
  assert.match(await asked.locator('.session-health').innerText(), /Waiting for reply/);
  const interrupted = await open(9);
  assert.match(await interrupted.innerText(), /Session status unknown/);
  assert.match(await interrupted.innerText(), /Check the original terminal/);
  assert.deepEqual((await sent()).filter(m => ['start', 'resume', 'show', 'stop'].includes(m.type)), []);
}, { width: 380 });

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

pageTest('swarm summary card stays collapsed by default, unfolds inline, and keeps regular subagents auto-expanded', 'command=0.34.3&view=editor&layout=control&swarm=1', async (page) => {
  const swStrip = page.locator('.ag-strip.sw-strip[data-agents="17"]').first();
  await swStrip.waitFor();
  const swHead = swStrip.locator('> .ag-head');
  assert.equal(await swHead.textContent(), 'Swarm · 2 working · 1 waiting');
  assert.equal(await swHead.getAttribute('aria-expanded'), 'false', 'swarm summary must default collapsed');
  assert.equal(await swStrip.locator('.sw-row').count(), 0);
  // Zero extra chips added past card.chipsMost.
  assert.ok(await page.evaluate(() => {
    const card = document.querySelector('.cd-card[data-id="17"], .cd-pod[data-id="17"]');
    const meta = card?.querySelector('.cd-meta'), head = card?.querySelector('.cd-head');
    return !!(meta && head && meta.getBoundingClientRect().top < head.getBoundingClientRect().top);
  }), 'metadata stays above title');

  // Non-swarm task #1 keeps auto-expanded behavior.
  const regHead = page.locator('.ag-strip:not(.sw-strip)[data-agents="1"] > .ag-head').first();
  await regHead.waitFor();
  assert.equal(await regHead.getAttribute('aria-expanded'), 'true', 'non-swarm subagents stay auto-expanded');

  // Clicking unfolds in-place: preview + 3 active/waiting workers; monitor & killed behind Show all 5.
  await swHead.click();
  await swStrip.locator('.sw-row').first().waitFor();
  assert.equal(await swHead.getAttribute('aria-expanded'), 'true');
  assert.match(await swStrip.locator('.sw-preview').textContent(), /^#6 redirect-check \[done\]:/);
  assert.deepEqual(await swStrip.locator('.sw-name').allTextContents(), ['link-scan', 'redirect-check', 'docs-audit']);
  const showAll = swStrip.locator('.ag-all');
  assert.equal(await showAll.textContent(), 'Show all 5');
  await showAll.click();
  await page.waitForFunction(() => document.querySelectorAll('.ag-strip.sw-strip[data-agents="17"] .sw-row').length === 5, null, { polling: 50 });
  assert.deepEqual(await swStrip.locator('.sw-name').allTextContents(), ['link-scan', 'redirect-check', 'docs-audit', 'monitor', 'old-probe']);
  assert.equal(await showAll.textContent(), 'Hide ended & roles');
});

pageTest('open swarm card renders header, roster drill-in, collapsed XSS-safe board feed, and adapts taskSig', 'command=0.34.3&view=editor&layout=control&swarm=1&open=17', async (page) => {
  const panel = page.locator('[data-swarm-panel="17"]').first();
  await panel.waitFor();
  assert.match(await panel.locator('.sw-head').textContent(), /Active.*Route audit swarm.*4 workers · 2 working · 1 waiting · 1 killed/);
  assert.match(await panel.locator('.sw-goal').textContent(), /Audit routes, links, and redirects/);
  assert.equal(await panel.locator('.sw-roster .sw-row').count(), 5);
  assert.match(await panel.locator('.sw-roster .sw-row').filter({ hasText: 'docs-audit' }).locator('.sw-phase').getAttribute('title'), /mentions/i);

  // Board feed starts collapsed.
  const board = panel.locator('details.sw-board');
  assert.equal(await board.evaluate((d) => d.open), false);
  assert.equal(await board.locator('summary.sw-board-sum').textContent(), 'Board · 6 posts');

  // Inject XSS payload via swarm frame + verify taskSig tracks summary fields.
  const sigCheck = await page.evaluate(() => {
    const raw = { id: 17, title: 'Coord', state: 'running', swarm: { state: 'active', workers: 2, working: 1, waiting: 1, done: 0, killed: 0, attention: 0, posts: 1, head_seq: 1 } };
    const t1 = EntomaticaCore.adaptTask(raw);
    const t2 = EntomaticaCore.adaptTask({ ...raw, swarm: { ...raw.swarm, working: 2, posts: 2, head_seq: 2 } });
    return { hasSw1: EntomaticaCore.taskSig(t1).includes('sw:active:2/1/1/0/0/0:1:1'), hasSw2: EntomaticaCore.taskSig(t2).includes('sw:active:2/2/1/0/0/0:2:2'), diff: EntomaticaCore.taskSig(t1) !== EntomaticaCore.taskSig(t2) };
  });
  assert.deepEqual(sigCheck, { hasSw1: true, hasSw2: true, diff: true });

  const xss = '<img src=x onerror="window.swPwned=1">';
  await say(page, {
    type: 'detail', id: 17,
    swarm: {
      title: xss, goal_line: xss, state: 'active',
      counts: { workers: 1, working: 1, waiting: 0, done: 0, killed: 0, attention: 0, total_members: 2 },
      threads: [], members: [{ name: 'w1', conversation_id: 'sw-links', role: 'worker', phase: 'working', task: xss, doing: xss }],
      posts: [{ seq: 7, agent: xss, channel: 'ops', tag: 'brief', text: xss + '\nsecond line', time: '2026-12-29 15:00:00' }],
      head_seq: 7, posts_total: 7,
    },
  });
  await board.locator('summary.sw-board-sum').click();
  await page.locator('.sw-post').first().waitFor();
  assert.equal(await page.locator('.sw-post').first().locator('.sw-author').textContent(), xss);
  assert.equal(await page.locator('.sw-post').first().locator('.sw-chan').textContent(), 'ops');
  assert.equal(await page.locator('.sw-post').first().locator('.sw-tag').textContent(), 'brief');
  await page.locator('.sw-post-det > summary').first().click();
  assert.match(await page.locator('.sw-post-det .sw-text-full').first().textContent(), /second line/);
  assert.deepEqual(await page.evaluate(() => [document.querySelectorAll('[data-swarm-panel] img').length, window.swPwned]), [0, undefined]);

  // Clicking a roster worker with a record drills into BoardAgents.card with breadcrumbs.
  await panel.locator('.sw-roster .sw-row button.ag-open').first().click();
  await page.locator('.ag-card').first().waitFor();
  assert.match(await page.locator('.ag-card .ag-crumbs').textContent(), /#17 Try the Antigravity panel/);
  assert.equal(await page.locator('.ag-card .pill').textContent(), 'Working');
});

for (const theme of ['dark', 'light', 'hc']) {
  pageTest(`swarm card fits 280px narrow sidebar with zero overflow (${theme})`, `command=0.34.3&view=sidebar&layout=control&swarm=1&theme=${theme}`, async (page) => {
    const swStrip = page.locator('.ag-strip.sw-strip[data-agents="17"]').first();
    await swStrip.waitFor();
    await swStrip.locator('> .ag-head').click();
    await swStrip.locator('.sw-row').first().waitFor();
    const metrics = await page.evaluate(() => {
      const card = document.querySelector('.ag-strip.sw-strip[data-agents="17"]').closest('.cd-card, .cd-pod');
      const meta = card.querySelector('.cd-meta'), head = card.querySelector('.cd-head');
      return { overflowX: card.scrollWidth > card.clientWidth + 1, metaAbove: meta.getBoundingClientRect().bottom <= head.getBoundingClientRect().top + 1 };
    });
    assert.deepEqual(metrics, { overflowX: false, metaAbove: true });
    await page.evaluate(() => openCard('17'));
    await page.locator('[data-swarm-panel="17"] details.sw-board > summary').click();
    await page.locator('.sw-post').first().waitFor();
    const openOverflow = await page.evaluate(() => {
      const p = document.querySelector('[data-swarm-panel="17"]');
      return p.scrollWidth > p.clientWidth + 1;
    });
    assert.equal(openOverflow, false, `open swarm panel must not overflow horizontally at 280px (${theme})`);
  }, { width: 280, height: 800 });
}

for (const layout of ['lanes', 'control']) {
  pageTest(`expanding a swarm strip grows the whole card and pushes lower cards down (${layout})`, `command=0.35.0&view=editor&layout=${layout}&swarm=1`, async (page) => {
    const swStrip = page.locator('.ag-strip.sw-strip[data-agents="17"]').first();
    await swStrip.waitFor();
    await page.evaluate(() => {
      const members = Array.from({ length: 10 }, (_, i) => ({
        name: `worker-${i + 1}`,
        conversation_id: `sw-w-${i}`,
        role: 'worker',
        phase: i < 8 ? 'working' : 'waiting',
        task: `Handle slice ${i + 1}`,
        doing: `Editing module_${i + 1}.rs and running unit tests`,
      }));
      window.dispatchEvent(new MessageEvent('message', {
        data: {
          type: 'swarm',
          id: 17,
          swarm: {
            title: 'Big swarm',
            goal_line: 'Do 10 things',
            state: 'active',
            counts: { workers: 10, working: 8, waiting: 2, done: 0, killed: 0, attention: 0 },
            members,
            posts: [],
          },
        },
      }));
    });
    await page.waitForFunction(() => document.querySelector('.ag-strip.sw-strip[data-agents="17"] > .ag-head')?.textContent.includes('8 working'), null, { polling: 50 });
    const measure = () => page.evaluate(() => {
      const strip = document.querySelector('.ag-strip.sw-strip[data-agents="17"]');
      const card = strip.closest('.cd-card, .cd-pod, .tile');
      const next = card.nextElementSibling;
      const rows = strip.querySelector('.ag-rows');
      const cr = card.getBoundingClientRect();
      const nr = next ? next.getBoundingClientRect() : null;
      return {
        cardH: cr.height,
        cardBottom: cr.bottom,
        nextTop: nr ? nr.top : null,
        gap: nr ? nr.top - cr.bottom : null,
        rowsMaxH: rows ? getComputedStyle(rows).maxHeight : '',
        rowsScrollH: rows ? rows.scrollHeight : 0,
        rowsClientH: rows ? rows.clientHeight : 0,
        rowsCount: rows ? rows.children.length : 0,
      };
    });
    await page.evaluate(() => {
      document.querySelector('.ag-strip.sw-strip[data-agents="17"]').closest('.cd-card, .cd-pod, .tile').scrollIntoView({ block: 'start' });
    });
    const before = await measure();
    assert.ok(before.nextTop !== null, 'expected a card below task #17');

    await swStrip.locator('> .ag-head').click();
    await page.waitForFunction(() => document.querySelectorAll('.ag-strip.sw-strip[data-agents="17"] .sw-row').length === 8, null, { polling: 50 });
    const after = await measure();
    assert.equal(after.rowsMaxH, 'none');
    assert.ok(after.rowsScrollH > 300, `expected 8 swarm rows taller than 300px, got ${after.rowsScrollH}`);
    assert.ok(after.rowsScrollH <= after.rowsClientH + 1, `rows should not scroll internally (${after.rowsScrollH} > ${after.rowsClientH})`);
    const cardDelta = after.cardH - before.cardH;
    const nextDelta = after.nextTop - before.nextTop;
    assert.ok(cardDelta >= after.rowsScrollH, `card grew by ${cardDelta}, expected >= ${after.rowsScrollH}`);
    assert.ok(after.gap >= 0 && Math.abs(after.gap - before.gap) <= 2, `gap changed from ${before.gap} to ${after.gap}`);
    assert.ok(Math.abs(nextDelta - cardDelta) <= 2, `next card shifted ${nextDelta}, expected ${cardDelta}`);

    await swStrip.locator('> .ag-head').click();
    await page.waitForFunction(() => document.querySelectorAll('.ag-strip.sw-strip[data-agents="17"] .sw-row').length === 0, null, { polling: 50 });
    const collapsed = await measure();
    assert.ok(Math.abs(collapsed.cardH - before.cardH) <= 2, `card did not collapse back (${collapsed.cardH} vs ${before.cardH})`);
    assert.ok(Math.abs(collapsed.nextTop - before.nextTop) <= 2, `next card did not move back (${collapsed.nextTop} vs ${before.nextTop})`);
  });
}
