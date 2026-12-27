'use strict';
// A card in Review on the real page: its buttons, their order, and that they share one line.
const assert = require('node:assert/strict');
const { pageTest } = require('./browser');

// #13 waits at its prompt in Claude's panel. #7's session, in Codex's panel, ended. Each Review card's
// buttons as they are drawn, left to right, and on how many lines.
const rows = (page) => page.evaluate(() => {
  const task = (id, what) => Object.assign(board.tasks.find((t) => t.id === id), { place: 'panel', session: 'session-' + id }, what);
  task(13, { state: 'running', attention: 'idle', group: 'review', provider: 'claude', parent: null });
  task(7, { provider: 'codex' });
  window.dispatchEvent(new MessageEvent('message', { data: { type: 'board', trusted: true, board } }));
  render();
  return Object.fromEntries([...document.querySelectorAll('.s-review > :is(.acts, .cd-acts)')].filter((row) => row.getClientRects().length).map((row) => {
    const drawn = [...row.querySelectorAll('button')].map((b) => ({ words: b.textContent.trim() || b.title.split(' ')[0], at: b.getBoundingClientRect() }));
    return [row.closest('[data-id]').dataset.id, {
      words: drawn.sort((a, b) => a.at.left - b.at.left).map((b) => b.words).join(', '),
      lines: new Set(drawn.map((b) => Math.round(b.at.top + b.at.height / 2))).size,
    }];
  }));
});

// Linux's own fonts are wider than Segoe UI, about as wide as Verdana.
const WIDE = 'Verdana, "DejaVu Sans", sans-serif';
for (const [view, layout, width, font] of [['sidebar', 'lanes', 300], ['sidebar', 'lanes', 680], ['editor', 'lanes', 1200], ['editor', 'control', 1000], ['editor', 'control', 1600],
  ['sidebar', 'lanes', 300, WIDE], ['sidebar', 'lanes', 680, WIDE], ['editor', 'lanes', 1200, WIDE], ['editor', 'control', 1000, WIDE]]) {
  pageTest(`a card in Review has Peek, Open panel, Resume, Finish and Stop on one line: ${layout} in the ${view} at ${width} px${font ? ' in a wide font' : ''}`, `command=0.28.0&view=${view}&layout=${layout}`, async (page) => {
    if (font) await page.evaluate((name) => document.documentElement.style.setProperty('--vscode-font-family', name), font);
    const drawn = await rows(page);
    assert.deepEqual(drawn[13], { words: 'Peek, Open panel, Resume, Finish, Stop, Everything', lines: 1 }, 'its session waits');
    assert.deepEqual(drawn[7], { words: 'Peek, Open panel, Resume, Finish, Everything', lines: 1 }, 'its session ended');
  }, { width });
}
