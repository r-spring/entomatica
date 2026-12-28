'use strict';
// The tree of a task's agents and an agent's log, as agents.js works them out before it draws them.
const test = require('node:test');
const assert = require('node:assert/strict');
const { forest, flatten, stripRows, tally, tallyWords, pair, merge, inOrder, duration, mergeProcs, procRows, procWords } = require('../media/board/agents.js');

const agent = (id, parent, state = 'completed', started = 0) => ({ id, parent, state, started, title: id });
const boardOf = (lists) => new Map(Object.entries(lists).map(([task, list]) => [task, new Map(list.map((a) => [a.id, a]))]));

test('one tree holds agents at every depth, subtasks, and the agents of subtasks', () => {
  const agents = boardOf({ 1: [agent('b', null, 'completed', 20), agent('a', null, 'completed', 10), agent('a1', 'a', 'completed', 11), agent('a2', 'a1', 'running', 12)], 2: [agent('x', null, 'running')] });
  // A task that names itself as its own ancestor ends the tree and does not hang it.
  const tasks = [{ id: '1', parentId: '2', status: 'running' }, { id: '2', parentId: '1', status: 'review' }];
  const rows = flatten(forest(agents, '1', tasks));
  assert.deepEqual(rows.map((r) => [r.node.key, r.lines.length, r.last]), [['1:a', 0, false], ['1:a1', 1, true], ['1:a2', 2, true], ['#2', 0, false], ['2:x', 1, true], ['1:b', 0, true]]);
  // Only what is at work, with those above it, which is what a card on the board shows.
  assert.deepEqual(flatten(forest(agents, '1'), { pick: (n) => n.work }).map((r) => r.node.key), ['1:a', '1:a1', '1:a2']);
});

test('running and needs-input subtasks sort ahead of ended ones, and default strip never drops running rows', () => {
  const ended = Array.from({ length: 10 }, (_, i) => ({ ...agent(`done${i}`, null, 'completed', 100 + i), ended: 200 + i }));
  const running = Array.from({ length: 8 }, (_, i) => agent(`run${i}`, null, 'running', 500 + i));
  const agents = boardOf({ 1: [...ended, ...running] });
  const tasks = [
    { id: '2', parentId: '1', status: 'done', updatedAt: 400_000 },
    { id: '3', parentId: '1', status: 'needs-input', updatedAt: 300_000 },
    { id: '4', parentId: '1', status: 'queued', updatedAt: 350_000 },
  ];
  const nodes = forest(agents, '1', tasks);
  const allKeys = flatten(nodes).map((r) => r.node.key);
  assert.equal(allKeys[0], '#3', 'needs-input comes first');
  assert.deepEqual(allKeys.slice(1, 9), running.map((a) => `1:${a.id}`), 'all running agents follow in start order');
  assert.equal(allKeys[9], '#4', 'queued/non-done sits between running and ended');
  assert.equal(allKeys[10], '#2', 'most recently ended comes first among ended items');
  assert.equal(allKeys[11], '1:done9', 'ended agents sort newest-ended first');

  // Default card strip keeps every needs-input and running row (even past STRIP=6) and hides done.
  const defKeys = stripRows(nodes, { pick: undefined }).map((r) => r.node.key);
  assert.deepEqual(defKeys, ['#3', ...running.map((a) => `1:${a.id}`)]);

  // When fewer than STRIP (6) are running, trailing queued subtasks are capped at STRIP total.
  const manyQueued = Array.from({ length: 8 }, (_, i) => ({ id: String(10 + i), parentId: '1', status: 'queued' }));
  const mixed = forest(boardOf({ 1: [agent('r1', null, 'running', 10), agent('r2', null, 'running', 20)] }), '1', manyQueued);
  const capped = stripRows(mixed, { pick: undefined }).map((r) => r.node.key);
  assert.deepEqual(capped, ['1:r1', '1:r2', '#10', '#11', '#12', '#13']);
});

test('an agent whose parent is gone, or that names itself, still shows', () => {
  assert.deepEqual(flatten(forest(boardOf({ 1: [agent('a', 'lost'), agent('b', 'b')] }), '1')).map((r) => r.node.key), ['1:a', '1:b']);
});

test('the count holds tasks, agents and commands alike, and leaves out workflow runs, which only hold agents', () => {
  const agents = boardOf({ 1: [{ ...agent('w', null, 'running'), group: true }, agent('a', 'w', 'running'), agent('b', 'w', 'failed'), { ...agent('c', 'w', 'quiet'), cli: true }] });
  const tasks = [{ id: '1', status: 'running' }, { id: '2', parentId: '1', status: 'needs-input' }, { id: '3', parentId: '2', status: 'done' }];
  assert.equal(tallyWords(tally(forest(agents, '1', tasks))), '5 subtasks · 1 running · 1 needs you · 1 quiet · 1 failed');
  assert.equal(tallyWords(tally(forest(boardOf({ 1: [agent('a')] }), '1'))), '1 subtask');
  assert.equal(duration(3700), '1 h 1 min');
});

test('a log puts each answer with its call, and pages read in any order fall into place', () => {
  const entry = (o, kind, extra) => ({ o, i: 0, kind, text: kind, ...extra });
  const kept = merge(new Map(), [entry(30, 'tool', { call: 'c2' }), entry(40, 'result', { call: 'c1' }), entry(50, 'result', { call: 'c2' }), entry(60, 'text')]);
  merge(kept, [entry(10, 'prompt'), entry(20, 'tool', { call: 'c1' })]);
  const parts = pair(inOrder(kept));
  assert.deepEqual(parts.map((p) => [p.key, p.results?.map((r) => r.o)]), [['10:0', undefined], ['20:0', [40]], ['30:0', [50]], ['60:0', undefined]]);
  // An answer whose call is on a page not read yet stands alone.
  assert.equal(pair([entry(40, 'result', { call: 'c1' })])[0].one.kind, 'result');
});

test('processes merge by id, and a running one hangs under the nearest shown one above it', () => {
  const proc = (id, parent, state = 'running', started = 0) => ({ id, parent, state, started });
  const names = (kept, all) => procRows(kept.rows, all).map((r) => [r.node.agent.id, r.lines.length]);
  let kept = mergeProcs(undefined, { reset: true, hidden: 2, processes: [proc('sh', null, 'running', 1), proc('npm', 'sh', 'ended', 2), proc('node', 'npm', 'running', 3), proc('lone', 'lost', 'running', 4)] });
  assert.deepEqual(names(kept, false), [['sh', 0], ['node', 1], ['lone', 0]]);
  assert.deepEqual(names(kept, true), [['sh', 0], ['npm', 1], ['node', 2], ['lone', 0]]);
  assert.equal(procWords(kept), '3 running · 3 ended');
  kept = mergeProcs(kept, { reset: false, hidden: 2, processes: [proc('sh', null, 'ended', 1)], gone: ['lone'] });
  assert.deepEqual(names(kept, false), [['node', 0]]);
  assert.deepEqual(names(mergeProcs(kept, { reset: true, processes: [] }), true), []);
});
