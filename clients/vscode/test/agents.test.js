'use strict';
// The tree of a task's agents and an agent's log, as agents.js works them out before it draws them.
const test = require('node:test');
const assert = require('node:assert/strict');
const {
  forest, flatten, stripRows, tally, tallyWords, pair, merge, inOrder, duration, mergeProcs, procRows, procWords,
  swarmCountsFrom, swarmHeadText, swarmHeadTooltip, swarmPreviewText, sortSwarmPosts, normalizeSwarmMembers, swarmStripMembers, clipLine,
} = require('../media/board/agents.js');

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

test('BoardAgents tracks runningCount, hasRunning, and runningRev and triggers re-render on running transitions', () => {
  const fs = require('node:fs');
  const path = require('node:path');
  const vm = require('node:vm');
  const src = fs.readFileSync(path.join(__dirname, '..', 'media', 'board', 'agents.js'), 'utf8');
  let renders = 0, paints = 0;
  const ctx = vm.createContext({
    Map, Set, Array, Number, String, JSON, Date, Object, Math, Infinity,
    document: { hidden: false },
    boardRoot: { querySelectorAll: () => [] },
    renderTasksById: new Map(),
    renderKidsByParent: new Map(),
    state: { mode: 'board', command: '0.32.1' },
    boardUi: { sel: null, subtasks: {} },
    selectHold: { holding: () => false },
    queueRender: () => { renders += 1; },
    requestAnimationFrame: (fn) => { paints += 1; fn(); return 1; },
    send: () => {},
  });
  ctx.globalThis = ctx;
  vm.runInContext(src, ctx);
  const ba = ctx.BoardAgents;
  const rev0 = ba.runningRev;
  assert.equal(ba.hasRunning('1'), false);
  assert.equal(ba.runningCount('1'), 0);

  // A running workflow group alone does not count as an active agent.
  ba.receive({ type: 'agents', id: 1, reset: true, agents: [{ id: 'g', state: 'running', group: true, title: 'Swarm' }, { id: 'w1', parent: 'g', state: 'completed', title: 'Worker 1' }] });
  assert.equal(ba.has('1'), true);
  assert.equal(ba.hasRunning('1'), false);
  assert.equal(ba.runningCount('1'), 0);
  assert.equal(ba.runningRev, rev0);
  assert.equal(renders, 1, 'initial presence triggers render');

  // Existing agent flips completed -> running: had === has('1'), must still bump runningRev and call queueRender().
  ba.receive({ type: 'agents', id: 1, agents: [{ id: 'w1', parent: 'g', state: 'running', title: 'Worker 1', started: 10 }] });
  assert.equal(ba.hasRunning('1'), true);
  assert.equal(ba.runningCount('1'), 1);
  assert.equal(ba.runningRev, rev0 + 1);
  assert.equal(renders, 2);

  // Second worker starts -> count goes 1 -> 2, runningRev bumps again.
  ba.receive({ type: 'agents', id: 1, agents: [{ id: 'w2', parent: 'g', state: 'running', title: 'Worker 2', started: 11 }] });
  assert.equal(ba.runningCount('1'), 2);
  assert.equal(ba.runningRev, rev0 + 2);
  assert.equal(renders, 3);

  // Both complete -> drops back to 0 and calls queueRender().
  ba.receive({ type: 'agents', id: 1, agents: [{ id: 'w1', parent: 'g', state: 'completed', title: 'Worker 1' }, { id: 'w2', parent: 'g', state: 'completed', title: 'Worker 2' }] });
  assert.equal(ba.hasRunning('1'), false);
  assert.equal(ba.runningCount('1'), 0);
  assert.equal(ba.runningRev, rev0 + 3);
  assert.equal(renders, 4);

  // agentsClear bumps runningRev and triggers render when running agents existed.
  ba.receive({ type: 'agents', id: 2, reset: true, agents: [{ id: 'a1', state: 'running', title: 'Solo' }] });
  const rBeforeClear = renders, revBeforeClear = ba.runningRev;
  ba.receive({ type: 'agentsClear' });
  assert.equal(ba.hasRunning('2'), false);
  assert.equal(ba.runningRev, revBeforeClear + 1);
  assert.equal(renders, rBeforeClear + 1);

  // prune bumps runningRev if a deleted task had running agents.
  ba.receive({ type: 'agents', id: 3, reset: true, agents: [{ id: 'a3', state: 'running', title: 'Sub' }] });
  const revBeforePrune = ba.runningRev;
  ba.prune(new Set(['99']));
  assert.equal(ba.hasRunning('3'), false);
  assert.equal(ba.runningRev, revBeforePrune + 1);
  assert.ok(paints > 0);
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

test('swarm summary text, tooltip, and preview cover active, attention, needs_user, done, and remote states', () => {
  assert.equal(swarmHeadText({ state: 'active', workers: 3, working: 2, waiting: 1, done: 0, killed: 0, attention: 0 }), 'Swarm · 2 working · 1 waiting');
  assert.equal(swarmHeadText({ state: 'active', workers: 3, working: 0, waiting: 2, done: 0, killed: 0, attention: 1 }, {
    state: 'active',
    members: [
      { name: 'w1', role: 'worker', phase: 'error' },
      { name: 'w2', role: 'worker', phase: 'waiting' },
      { name: 'w3', role: 'worker', phase: 'waiting' },
    ],
  }), 'Swarm · 1 error · 2 waiting');
  assert.equal(swarmHeadText({ state: 'needs_user', workers: 2, working: 0, waiting: 2, done: 0, killed: 0, attention: 0 }), 'Swarm · needs you');
  assert.equal(swarmHeadText({ state: 'done', workers: 3, working: 0, waiting: 3, done: 3, killed: 0, attention: 0 }), 'Swarm · 3 workers · done');
  assert.equal(swarmHeadText({ state: 'active', remote: true, workers: 0, working: 0, waiting: 0, done: 0, killed: 0, attention: 0 }), 'Swarm · remote · active');

  const counts = swarmCountsFrom(null, {
    members: [
      { name: 'coordinator', role: 'coordinator', phase: 'waiting' },
      { name: 'parser', role: 'worker', phase: 'working' },
      { name: 'monitor', role: 'monitor', phase: 'quota' },
      { name: 'old', role: 'worker', phase: 'killed', killed: true },
    ],
  });
  assert.deepEqual([counts.workers, counts.working, counts.killed, counts.quota, counts.attention], [2, 1, 1, 1, 1]);

  // Attention phases (error/quota/stuck) are not double-counted in working/done; stopped counts in killed.
  const fbCounts = swarmCountsFrom(null, {
    members: [
      { name: 'w-stuck', role: 'worker', phase: 'stuck', done: true },
      { name: 'w-err', role: 'worker', phase: 'error', done: true },
      { name: 'w-stop', role: 'worker', phase: 'stopped' },
      { name: 'w-ok', role: 'worker', phase: 'done', done: true },
    ],
  });
  assert.deepEqual([fbCounts.workers, fbCounts.working, fbCounts.waiting, fbCounts.done, fbCounts.killed, fbCounts.attention], [4, 0, 0, 1, 1, 2]);
  const agCounts = swarmCountsFrom(null, null, new Map([
    ['a1', { id: 'a1', swarm_role: 'worker', swarm_phase: 'stuck', state: 'running' }],
    ['a2', { id: 'a2', swarm_role: 'worker', swarm_phase: 'error', state: 'completed' }],
    ['a3', { id: 'a3', swarm_role: 'worker', swarm_phase: 'stopped', state: 'interrupted' }],
  ]));
  assert.deepEqual([agCounts.workers, agCounts.working, agCounts.done, agCounts.killed, agCounts.attention], [3, 0, 0, 1, 2]);

  const tip = swarmHeadTooltip({
    title: 'UI refactor', goal: 'Unify card badges', state: 'active',
    workers: 2, working: 1, waiting: 1, done: 0, killed: 0, attention: 0, posts: 4,
    latest: { seq: 4, agent: 'parser', tag: 'done', text: 'Finished   updating\nlines' },
  });
  assert.match(tip, /Swarm: UI refactor/);
  assert.match(tip, /Unify card badges/);
  assert.match(tip, /Latest #4 parser \[done\]: Finished updating lines/);
  assert.equal(swarmPreviewText({ latest: { seq: 9, agent: 'a', tag: 'brief', text: 'x'.repeat(200) } }), `#9 a [brief]: ${clipLine('x'.repeat(200), 140)}`);
});

test('swarm roster prioritizes attention and working workers, hides monitor/narrator/killed behind Show all, and sorts posts newest-first', () => {
  const detail = {
    members: [
      { name: 'coordinator', conversation_id: 'c-0', role: 'coordinator', phase: 'waiting' },
      { name: 'monitor', conversation_id: 'c-m', role: 'monitor', phase: 'waiting', wake_mode: 'anything' },
      { name: 'narrator', conversation_id: 'c-n', role: 'narrator', phase: 'waiting' },
      { name: 'old-worker', conversation_id: 'c-k', role: 'worker', phase: 'killed', killed: true },
      { name: 'done-worker', conversation_id: 'c-d', role: 'worker', phase: 'done', done: true },
      { name: 'wait-worker', conversation_id: 'c-w', role: 'worker', phase: 'waiting', wake_mode: 'mentions' },
      { name: 'busy-worker', conversation_id: 'c-b', role: 'worker', phase: 'working', doing: 'Running tests' },
      { name: 'err-worker', conversation_id: 'c-e', role: 'worker', phase: 'stuck' },
    ],
    posts: [
      { seq: 1, agent: 'coordinator', text: 'first' },
      { seq: 3, agent: 'busy-worker', tag: 'done', text: 'third' },
      { seq: 2, agent: 'wait-worker', channel: 'ops', text: 'second' },
    ],
  };
  const agMap = new Map([['c-b', { id: 'c-b', record: true, state: 'running', swarm_phase: 'working', swarm_role: 'worker' }]]);
  const full = normalizeSwarmMembers(detail, agMap);
  assert.deepEqual(full.map((m) => m.name), ['err-worker', 'busy-worker', 'wait-worker', 'monitor', 'narrator', 'done-worker', 'old-worker']);
  assert.equal(full[1].hasRecord, true);
  assert.deepEqual(swarmStripMembers(full, { all: false }).map((m) => m.name), ['err-worker', 'busy-worker', 'wait-worker']);
  assert.equal(swarmStripMembers(full, { all: true }).length, 7);

  // An attention phase on a monitor surfaces immediately even when collapsed from aux roles.
  const alerted = normalizeSwarmMembers({ members: [{ name: 'monitor', conversation_id: 'c-m', role: 'monitor', phase: 'error' }, { name: 'w', conversation_id: 'c-w', role: 'worker', phase: 'waiting' }] });
  assert.deepEqual(swarmStripMembers(alerted, { all: false }).map((m) => m.name), ['monitor', 'w']);

  assert.deepEqual(sortSwarmPosts(detail.posts).map((p) => p.seq), [3, 2, 1]);
  assert.equal(sortSwarmPosts(detail.posts)[1].channel, 'ops');
});

test('summary-card agent strips do not cap height while open-card trees keep max-height', () => {
  const fs = require('node:fs');
  const path = require('node:path');
  const agentsCss = fs.readFileSync(path.join(__dirname, '..', 'media', 'board', 'agents.css'), 'utf8');
  const lanesCss = fs.readFileSync(path.join(__dirname, '..', 'media', 'board', 'looks', 'lanes.css'), 'utf8');
  const stripBlock = agentsCss.match(/\.ag-strip\s*\{[^}]*\}/)?.[0] || '';
  assert.ok(stripBlock, 'expected .ag-strip rule in agents.css');
  assert.doesNotMatch(stripBlock, /max-height\s*:/);
  assert.doesNotMatch(agentsCss, /\.ag-strip\s*>\s*\.ag-rows\s*\{[^}]*max-height\s*:/);
  assert.match(agentsCss, /\.ag-strip:not\(\.ag-whole\)\s*>\s*\.ag-rows\s*>\s*\.ag-row\s*\{[^}]*content-visibility:\s*visible/);
  assert.match(agentsCss, /\.ag-tree\s*\{[^}]*max-height:\s*46vh/);
  assert.match(agentsCss, /\.ag-whole\s*>\s*\.ag-rows\s*\{[^}]*max-height:\s*46vh/);
  assert.doesNotMatch(lanesCss, /\.ag-strip\s*>\s*\.ag-rows\s*\{[^}]*max-height\s*:/);
});
