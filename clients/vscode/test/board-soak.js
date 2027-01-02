'use strict';
// Replay eight hours of synthetic activity in bursts. BOARD_REALTIME=1
// spaces the same updates at 10-second intervals.
const assert = require('node:assert/strict');
const { pageTest } = require('./page/browser');

pageTest('eight hours of simulated board updates with periodic full resync', 'layout=starter&view=editor&command=0.36.1', async page => {
  const paced = process.env.BOARD_REALTIME === '1';
  await page.waitForFunction(() => mounted?.look === 'starter');
  const cdp = await page.context().newCDPSession(page);
  await cdp.send('Performance.enable');
  const metrics = async () => {
    await cdp.send('HeapProfiler.collectGarbage');
    const {metrics} = await cdp.send('Performance.getMetrics');
    const {JSHeapUsedSize, Nodes, JSEventListeners, TaskDuration} = Object.fromEntries(metrics.map(m => [m.name, m.value]));
    return {heap: JSHeapUsedSize, nodes: Nodes, listeners: JSEventListeners, taskSeconds: +TaskDuration.toFixed(3)};
  };
  const epoch = Math.floor(Date.now() / 1000) - (paced ? 0 : 8 * 3600);
  await page.evaluate(start => {
    const tasks = Array.from({length: 1000}, (_, i) => {
      const state = i < 8 ? 'running' : 'done';
      return {id: i + 101, title: 'Synthetic task ' + i, provider: ['codex', 'claude', 'grok', 'antigravity'][i % 4],
        state, group: state, attempt: 1, updated: start, created: start, attention: i < 8 ? 'working' : ''};
    });
    const post = data => {
      window.dispatchEvent(new MessageEvent('message', {data: {type: 'board', trusted: true, ...data}}));
      render();
    };
    const full = revision => post({revision, board: {version: 1, limit: 8, occupied: 8, tasks: structuredClone(tasks)}});
    full(1);
    window.replay = (first, count) => {
      for (let step = first; step < first + count; step++) {
        const slot = step % 8, round = Math.floor(step / 8);
        const [attention, group] = [['working', 'running'], ['asked', 'needs-input'], ['idle', 'review'], ['working', 'running']][round % 4];
        const line = 'Synthetic update ' + step;
        tasks[slot] = {...tasks[slot], attention, group, updated: start + step * 10, line};
        if (step % 120 === 0) full(step + 1);
        else post({base: step, revision: step + 1, patch: [{...tasks[slot]}]});
        const card = state.tasks[slot];
        if (card.line !== line || card.status !== group || state.tasks.length !== 1000) throw new Error('Lost update at step ' + step);
      }
      void boardRoot.offsetHeight;
    };
  }, epoch);
  let warm;
  const startTime = Date.now(), batch = paced ? 1 : 12;
  for (let n = 0; n < 2880; n += batch) {
    if (paced) await page.waitForTimeout(Math.max(0, startTime + (n + 1) * 10000 - Date.now()));
    await page.evaluate(([i, count]) => window.replay(i, count), [n + 1, batch]);
    if ((n + batch) % 360 !== 0) continue;
    const m = await metrics();
    console.log(JSON.stringify({paced, updates: n + batch, elapsedMs: Date.now() - startTime, ...m}));
    warm ??= m;
    assert.ok(m.heap < warm.heap + 16 * 1024 * 1024, 'retained JS heap grew by 16 MiB');
    assert.ok(m.nodes < warm.nodes + 1000 && m.listeners < warm.listeners + 500, 'retained DOM or listener growth');
  }
});
