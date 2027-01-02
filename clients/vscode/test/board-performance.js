'use strict';
// Synthetic board only. Run separately from parallel page tests to reduce timing noise.
const assert = require('node:assert/strict');
const { pageTest } = require('./page/browser');

for (const layout of ['starter', 'table']) {
  pageTest(layout + ' incremental board updates', 'layout=' + layout + '&view=editor&command=0.36.1', async page => {
    await page.waitForFunction(name => mounted?.look === name, layout);
    for (const count of [100, 1000, 5000]) {
      const result = await page.evaluate(async n => {
        const sample = state.tasks[0]._raw;
        const tasks = Array.from({length: n}, (_, i) => {
          const group = i < 6 ? 'running' : i % 10 === 0 ? 'queued' : 'done';
          return { ...sample, id: 101 + i, title: 'Example task ' + i, provider: 'codex', group, state: group,
            attention: i < 6 ? 'working' : '', line: 'Example task line ' + i };
        });
        let revision = 0;
        const update = data => {
          window.dispatchEvent(new MessageEvent('message', { data }));
          render();
          void boardRoot.offsetHeight;
        };
        const sampleMode = async patch => {
          const times = [];
          let bytes;
          for (let i = 0; i < 18; i++) {
            await new Promise(requestAnimationFrame);
            tasks[0].line = 'Update ' + revision;
            const frame = structuredClone(patch
              ? { type: 'board', base: revision, revision: ++revision, patch: [tasks[0]] }
              : { type: 'board', revision: ++revision, trusted: true, board: { version: 1, tasks, limit: 8, occupied: 6 } });
            bytes ??= new TextEncoder().encode(JSON.stringify(frame)).length;
            const start = performance.now();
            update(frame);
            if (i >= 3) times.push(performance.now() - start);
            if (state.tasks[0].line !== tasks[0].line) throw new Error('update lost');
          }
          times.sort((a, b) => a - b);
          return { bytes, medianMs: +times[7].toFixed(2), maxMs: +times.at(-1).toFixed(2) };
        };
        const full = await sampleMode(false), stable = state.tasks.at(-1)._raw;
        const patch = await sampleMode(true);
        return { full, patch, reused: stable === state.tasks.at(-1)._raw, elements: boardRoot.querySelectorAll('*').length };
      }, count);
      console.log(layout, count, JSON.stringify(result));
      assert.ok(result.reused);
      assert.ok(result.patch.bytes < result.full.bytes / 20);
      if (count >= 1000) assert.ok(result.patch.medianMs < result.full.medianMs, 'patch should beat full snapshot');
      if (count === 1000 && process.env.BOARD_BUDGET_MS) assert.ok(result.patch.medianMs <= Number(process.env.BOARD_BUDGET_MS));
    }
  }, { width: 1280, height: 800 });
}
