'use strict';
// What a card offers in each state. Its ways to end a task are Finish, Mark done and Delete, and its
// ways to carry one on are Resume and Carry on…: Robert cut ten and eight down to these (2026-12-24),
// and every button of a card is listed here so that another one is added on purpose or not at all.

const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

const source = fs.readFileSync(path.join(__dirname, '..', 'media', 'board', 'card.js'), 'utf8').replace(/\r\n/g, '\n');
const block = (start) => {
  const at = source.indexOf('\n' + start);
  assert.ok(at >= 0, start);
  const rest = source.slice(at + 1);
  return start.startsWith('function') ? rest.slice(0, rest.indexOf('\n}\n') + 3) : rest.slice(0, rest.indexOf('\n') + 1);
};

const made = (label, title, kind) => ({ label, title, kind, dataset: {} });
function page(more = {}) {
  const context = vm.createContext({
    state: { trusted: true, limit: 3, occupied: 0, command: '0.27.0', finishing: {}, ...more.state },
    changes: null, push: 'push', keeps: false, renderOwnSet: new Set(), renderTasksById: new Map(),
    PROVIDER_NAMES: { claude: 'Claude', codex: 'Codex' }, FLAG_WORDS: {},
    button: made,
    taskAction: (t, label, type, title, kind) => { const b = made(label, title, kind); b.dataset.cardAction = type; return b; },
    placeWords: () => 'this terminal', panelName: () => 'Claude’s panel', startHint: () => 'Start it', columnOf: (t) => t.group || t.state,
    scheduling: () => true, scheduledNow: () => false, waiting: () => false, handing: () => true, finishing: () => true, stopsAnywhere: () => true, agyPanels: () => true,
    partOn: () => true, asPart: (_id, node) => node, codexPanelTask: () => false, grokPanelTask: () => false, agyLive: () => false,
    detailOf: () => null, hasChecks: () => true, mayAllowDelegation: () => false, holdsDelegation: () => false, deliverable: (t) => t.isolated && t.state !== 'done',
    commandAtLeast: () => true, cardStopButton: () => null, composeSubtask() {}, openTaskEditor() {}, openCarryOn() {}, BoardPr: { openCreate() {} },
  });
  vm.runInContext([
    'const freeSlot = () => state.occupied < state.limit;',
    'const changesOf = () => (changes ? { data: changes } : null);',
    'const finishPush = () => push;',
    'const pruneWorktreeOnFinish = () => !keeps;',
    ...['const isRunning', 'const inSession', 'const showsSession', 'function landed', 'const mayCarryOn', 'function carryOnButton', 'function resumeHint', 'const grading', 'function cardActions'].map(block),
  ].join('\n'), context);
  Object.assign(context, more.set);
  return (t) => {
    const acts = context.cardActions({ id: '1', n: 1, title: 'One', provider: 'claude', place: 'terminal', isolated: false, runs: 1, flag: '', attention: '', ticket: false, held: false, ...t }, true);
    const named = (label) => [...acts.main, ...acts.all].find((b) => b.label === label);
    return { main: Array.from(acts.main, (b) => b.label), more: Array.from(acts.all, (b) => b.label), tip: (label) => named(label).title, off: (label) => !!named(label).disabled };
  };
}

test('a card in each state offers these buttons and no others', () => {
  const card = page();
  const common = ['Add subtask', 'Rename…'];
  // The two reviews are for a task that has run: its branch has something to review.
  const own = ['Review diff', 'Since my last review', 'Review diff with…', 'Create pull request…', 'Open folder in new window…', 'Copy folder path'];
  const later = ['Schedule after reset', 'Start at a time…'];

  // Never run: nothing to carry on, and nothing to finish.
  assert.deepEqual(card({ state: 'queued', runs: 0 }).main, ['Start']);
  assert.deepEqual(card({ state: 'queued', runs: 0 }).more, ['Run checks', ...later, 'Mark done…', 'Message…', ...common, 'Edit…', 'Delete…']);
  assert.deepEqual(card({ state: 'queued', runs: 0, isolated: true }).more.filter((label) => own.includes(label)), own.filter((label) => !/^Since|with…$/.test(label)));
  // Queued again after a run, with its own worktree.
  assert.deepEqual(card({ state: 'queued', isolated: true }).more,
    ['Finish…', 'Run checks', ...later, 'Mark done…', 'Carry on…', 'Message…', ...common, ...own, 'View transcript', 'Edit…', 'Delete…']);

  assert.deepEqual(card({ state: 'running', held: true }).main, ['Focus']);
  assert.deepEqual(card({ state: 'running', held: true }).more, ['Message…', 'Carry on…', ...common, 'View transcript']);
  assert.deepEqual(card({ state: 'interrupted', group: 'needs-input' }).main, ['Finish']);
  assert.deepEqual(card({ state: 'interrupted', group: 'needs-input' }).more, ['Carry on…', 'Message…', ...common, 'View transcript', 'Edit…', 'Delete…']);

  // Review: what shows its session, Resume, Finish (Robert, 2026-12-25), whether the session is open or
  // ended. Peek before them and Stop after them come with the row (page/review.page.js).
  assert.deepEqual(card({ state: 'review' }).main, ['Resume', 'Finish']);
  const panel = { place: 'panel', sessionId: 'session-7' };
  assert.deepEqual(card({ state: 'review', ...panel }).main, ['Open panel', 'Resume', 'Finish']);
  assert.deepEqual(card({ state: 'running', group: 'review', attention: 'idle', ...panel }).main, ['Open panel', 'Resume', 'Finish']);
  assert.deepEqual(card({ state: 'running', attention: 'working', ...panel }).main, ['Open panel']);
  assert.deepEqual(card({ state: 'done', ...panel }).main, ['Resume']);
  assert.match(card({ state: 'review', ...panel }).tip('Open panel'), /^Open this conversation in Claude’s panel/);
  assert.match(card({ state: 'review', provider: 'grok', ...panel }).tip('Open panel'), /^Open Grok’s panel, at the conversation it has in front/);
  assert.deepEqual(card({ state: 'review' }).more, ['Run checks', 'Mark done', 'Carry on…', 'Message…', ...common, 'View transcript', 'Edit…', 'Delete…']);
  assert.deepEqual(card({ state: 'review', isolated: true }).main, ['Resume', 'Finish']);
  assert.deepEqual(card({ state: 'review', isolated: true }).more,
    ['Run checks', 'Mark done', 'Carry on…', 'Message…', ...common, ...own, 'View transcript', 'Edit…', 'Delete…']);

  assert.deepEqual(card({ state: 'failed', group: 'needs-input', isolated: true }).main, ['Resume', 'Finish']);
  assert.deepEqual(card({ state: 'failed', group: 'needs-input', isolated: true }).more,
    ['Run checks', 'Mark done…', 'Carry on…', 'Message…', ...common, ...own, 'View transcript', 'Edit…', 'Delete…']);
  // Done: Resume first, then carry on. Its Finish is there only when its branch still is.
  assert.deepEqual(card({ state: 'done' }).main, ['Resume']);
  assert.deepEqual(card({ state: 'done' }).more, ['Run checks', 'Message…', ...common, 'View transcript', 'Edit…', 'Delete…']);
  const left = page({ set: { changes: { has_branch: true, has_folder: true } } });
  assert.deepEqual(left({ state: 'done', isolated: true }).more.slice(0, 2), ['Finish…', 'Run checks']);
});

test('a done card offers Pass and Miss only while Long Horizon records, and once graded only the other one, under More', () => {
  const on = page({ state: { longHorizon: true, horizon: { auto: true, grading: true } } });
  assert.deepEqual(on({ state: 'done' }).main, ['Resume', 'Pass', 'Miss']);
  assert.deepEqual(on({ state: 'review' }).main, ['Resume', 'Finish'], 'the row of a card in Review stays as it is');
  const graded = on({ state: 'done', grade: 'pass' });
  assert.deepEqual(graded.main, ['Resume']);
  assert.ok(graded.more.includes('Change grade to Miss') && !graded.more.includes('Change grade to Pass'));
  for (const state of [{ longHorizon: false, horizon: { auto: true, grading: true } }, { longHorizon: true, horizon: { auto: false } }, { longHorizon: true, horizon: { auto: true } }]) {
    assert.deepEqual(page({ state })({ state: 'done' }).main, ['Resume'], JSON.stringify(state));
  }
});

test('an idle session in Review goes on or is finished from its card, a limit brings Carry on… forward, and a Finish under way says so', () => {
  const card = page();
  assert.deepEqual(card({ state: 'running', group: 'review', held: true, isolated: true }).main, ['Focus', 'Resume', 'Finish']);
  // One that asks keeps what answers it first, and Finish says the question goes unanswered.
  const asking = { state: 'running', group: 'needs-input', attention: 'asked', held: true, isolated: true };
  assert.deepEqual(card(asking).main, ['Focus', 'Finish']);
  assert.match(card(asking).tip('Finish'), /^Its question is left unanswered\. End its session/);
  assert.deepEqual(page({ set: { push: 'ask' } })(asking).main, ['Focus', 'Finish…']);
  assert.deepEqual(card({ state: 'review', flag: 'limited' }).main, ['Resume', 'Carry on…', 'Finish']);
  assert.ok(!card({ state: 'review', flag: 'limited' }).more.includes('Carry on…'));
  // A task waiting for its panel, one with no agent and one that has never run have no conversation to leave.
  for (const t of [{ state: 'starting', ticket: true }, { state: 'review', provider: '' }, { state: 'failed', runs: 0 }]) {
    assert.ok(![...card(t).main, ...card(t).more].includes('Carry on…'), JSON.stringify(t));
  }
  const busy = page({ state: { finishing: { 1: 'Running checks…' } } });
  assert.deepEqual(busy({ state: 'review', isolated: true }).main, ['Resume', 'Finishing…']);
  assert.ok(busy({ state: 'review', isolated: true }).off('Resume') && !card({ state: 'review' }).off('Resume'), 'nothing is resumed under a Finish');
});

// A card that went on showing a conflict its session had fixed had a second one sent to fix it (2026-12-25).
test('a conflict that stopped Finish is shown until the radar, read after the stop, finds it fixed', () => {
  const said = "Finish stopped while merging the project's branch into the task's: main and entomatica/1 changed the same places: bar.js. The project folder was not touched";
  const stopped = ({ text = said, at = 200, row = {} } = {}) => {
    const context = vm.createContext({
      state: { conflicts: { onto: 'main', at, tasks: [{ id: 1, ahead: 2, behind: 0, ...row }] } },
      detailOf: () => ({ finish: { ok: false, at: 100, text } }),
    });
    vm.runInContext(['let conflictsRef', 'function conflictOf', 'function conflictFixed', 'function finishStopped'].map(block).join('\n'), context);
    return context.finishStopped({ id: '1', n: 1, isolated: true, state: 'review' })?.text;
  };
  assert.equal(stopped(), undefined);
  assert.equal(stopped({ row: { behind: 1 } }), said, 'main is not in the task’s branch yet');
  assert.equal(stopped({ at: 50 }), said, 'the radar was read before the stop');
  assert.equal(stopped({ row: { ahead: 0 } }), said, 'git could not count');
  const remote = said.replace(': main and', ': origin/main and'), checks = 'Finish stopped while running the checks: Check 1 failed';
  assert.deepEqual([stopped({ text: remote }), stopped({ text: checks })], [remote, checks], 'the radar knows nothing of the remote’s branch or of checks');
});

// One whose session was at work on the conflict, with Finish waiting for it, still offered to stop that
// session or to send another (2026-12-26).
test('while its own session resolves a conflict for Finish, a card offers no second fix of it', () => {
  const offers = ({ armed, before }) => {
    const button = (label) => ({ label }), kids = (node) => (node?.label ? [node.label] : (node?.kids || []).flat().flatMap(kids));
    const context = vm.createContext({
      state: { conflicts: { onto: 'main', at: 50, tasks: [{ id: 1, ahead: 2, behind: 1, conflicts_with_main: ['bar.js'] }] }, pendingFinishes: armed ? { 1: { onto: 'main', files: ['bar.js'] } } : {} },
      detailOf: () => (before ? { finish: { ok: false, at: 100, text: 'main and entomatica/1 changed the same places: bar.js' } } : null),
      el: (_tag, _props, ...kids) => ({ kids }), icon: () => null, mutedP: () => null, clock: () => '', send() {}, button, taskAction: (_t, label) => button(label), carryOnButton: (_t, label) => button(label),
      finishing: () => true, handing: () => true, landed: () => false, changesOf: () => null, renderOwnSet: new Set(),
    });
    vm.runInContext(['let conflictsRef', 'const REMOTE_FINISH_RE', ...['conflictOf', 'conflictRadarView', 'conflictFixed', 'finishStopped', 'finishStopView'].map((name) => 'function ' + name)].map(block).join('\n'), context);
    const t = { id: '1', n: 1, isolated: true, state: 'running', runs: 1, sessionId: 'session-7' };
    return Array.from([...kids(context.finishStopView(t)), ...kids(context.conflictRadarView(t))]);
  };
  assert.deepEqual(offers({ before: true }), ['Resume to fix', 'Leave this for the task', 'Show output', 'Fix error…']);
  assert.deepEqual(offers({ before: false }), ['Resolve conflicts']);
  assert.deepEqual([offers({ armed: true, before: true }), offers({ armed: true, before: false })], [[], []]);
});

test('Resume is never dead: with no slot it queues, and Finish says what the board’s own settings make it do', () => {
  const full = page({ state: { occupied: 3 } });
  assert.match(full({ state: 'review' }).tip('Resume'), /^Put it back in Queued: all 3 slots are in use/);
  assert.match(page()({ state: 'done', runs: 0 }).tip('Resume'), /It has not run yet/);
  // It says whether “Resume.” is sent: to one that is open, and to one that says when it is open again.
  const says = (t) => page()({ sessionId: 'session-7', ...t }).tip('Resume');
  assert.match(says({ state: 'running', group: 'review', attention: 'idle', held: true }), /^Focus this session and send “Resume\.” as your message/);
  assert.match(says({ state: 'running', group: 'review', attention: 'idle' }), /in a terminal of another window/);
  assert.match(says({ state: 'review' }), /^Go on with the same conversation in this terminal: it is opened, focused and sent “Resume\.” as your message$/);
  assert.match(says({ state: 'review', provider: 'codex', place: 'panel' }), /focused and sent “Resume\.”/);
  assert.match(says({ state: 'done' }), /opened, focused and sent “Resume\.”/);
  assert.match(says({ state: 'review', provider: 'codex' }), /opened, focused and sent “Resume\.”/);
  assert.match(page({ set: { commandAtLeast: () => false } })({ sessionId: 'session-7', state: 'review', provider: 'codex' }).tip('Resume'), /^Open the same conversation again in this terminal\. Nothing is sent\.$/);
  assert.match(says({ state: 'review', sessionId: '' }), /in a new conversation with its prompt/);

  const mine = { state: 'review', isolated: true };
  assert.match(page()(mine).tip('Finish'), /checks pass, push, remove its folder and branch and mark it done\.$/);
  assert.match(page({ set: { push: 'local', keeps: true } })(mine).tip('Finish'), /checks pass and mark it done\. Nothing is pushed\.$/);
  assert.deepEqual(page({ set: { push: 'ask' } })(mine).main, ['Resume', 'Finish…']);
  assert.match(page()({ state: 'review' }).tip('Finish'), /nothing is merged or pushed/);
});

test('when related work is active, Finish stays under More without duplicating or hiding Resume', () => {
  const related = page({ set: { runningWhyOf: (t) => (t.id === '1' ? { kind: 'subcards', count: 1 } : null), columnOf: () => 'review' } });
  const panel = { place: 'panel', sessionId: 'session-7', isolated: true };
  const fromReview = related({ state: 'review', ...panel });
  assert.deepEqual(fromReview.main, ['Open panel', 'Resume']);
  assert.equal(fromReview.more.filter((l) => l === 'Finish…').length, 1);
  assert.match(fromReview.tip('Finish…'), /Related work is active/);
  const fromIdle = related({ state: 'running', attention: 'idle', ...panel });
  assert.deepEqual(fromIdle.main, ['Open panel', 'Resume']);
  assert.equal(fromIdle.more.filter((l) => l === 'Finish…').length, 1);
  const askPush = page({ set: { push: 'ask', runningWhyOf: () => ({ kind: 'agents', count: 2 }), columnOf: () => 'review' } });
  const asked = askPush({ state: 'review', isolated: true });
  assert.ok(!asked.main.some((l) => l.startsWith('Finish')));
  assert.deepEqual(asked.more.filter((l) => l.startsWith('Finish')), ['Finish…']);
});

test('Finish confirms related work and never finishes a changed attempt', async () => {
  const { createFinishMethods } = require('../host/finish');
  let task = { id: 7, attempt: 1, state: 'review', group: 'running', running_via: 'subcards', isolated: true };
  let answer = false, asked = 0, finished = 0;
  const client = {
    ...createFinishMethods({}), prefs: {}, finishingIds: new Set(), task: () => task, guard: () => true,
    async confirmModal(title, detail) { asked++; assert.match(title, /related work/); assert.match(detail.join(' '), /push/); return answer; },
    askGrade: () => '', finishReview: () => { finished++; }, warn: (text) => assert.match(text, /changed/),
  };
  await client.finishTask(7);
  assert.equal(finished, 0);
  answer = true;
  const pending = client.finishTask(7);
  task = { ...task, attempt: 2 };
  await pending;
  assert.equal(finished, 0);
  task = { ...task, group: 'review', running_via: undefined };
  await client.finishTask(7, { related: true });
  assert.deepEqual([asked, finished], [3, 1]);
});
