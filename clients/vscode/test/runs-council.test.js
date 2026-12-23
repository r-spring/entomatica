'use strict';
// Focused unit tests for Wave 3 sidebar Governed Runs & Council module
// (clients/vscode/media/board/runs.js). Zero VS Code host, zero network, zero innerHTML.

const { test } = require('node:test');
const assert = require('node:assert/strict');
const runs = require('../media/board/runs.js');

function fakeDoc() {
  function make(tag) {
    const node = {
      tagName: String(tag).toUpperCase(),
      className: '',
      textContent: '',
      disabled: false,
      dataset: {},
      attrs: {},
      children: [],
      setAttribute(k, v) { this.attrs[k] = String(v); },
      getAttribute(k) { return this.attrs[k]; },
      append(...kids) {
        for (const k of kids) this.children.push(typeof k === 'string' ? { textContent: k, children: [] } : k);
      },
      appendChild(k) { this.children.push(k); },
    };
    Object.defineProperty(node, 'innerHTML', {
      get() { return ''; },
      set() { throw new Error('innerHTML is forbidden in runs.js'); },
    });
    return node;
  }
  return {
    createElement: make,
    createTextNode: (t) => ({ textContent: String(t), children: [] }),
  };
}

function walk(node, fn) {
  fn(node);
  for (const c of node.children || []) walk(c, fn);
}

function sampleReport(state = 'active') {
  return {
    run: {
      id: 7,
      root: 1,
      title: 'Wave 3 <script>alert(1)</script>',
      profile: 'profile:standard',
      state,
      watchers_suspended: false,
      plan: {
        caps: { max_open: 4, max_total: 10, max_depth: 3, max_running: 2 },
        checks: ['test'],
        allow: ['git merge'],
        deny: ['git push'],
        watchers: { enabled: true, pending_threshold: 2, max_watchers: 1, per_watcher_cap: 2 },
      },
    },
    tasks: [
      { card: 1, role: 'root', state: 'running' },
      { card: 2, role: 'worker', state: 'running' },
      { card: 3, role: 'worker', state: 'review' },
      { card: 4, role: 'worker', state: 'done' },
    ],
    checks: { passed: 2, failed: 0 },
    pending_ops: [],
    council: {
      verdict: 'concerns',
      package_digest: 'abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789',
      commit_sha: '1111111111111111111111111111111111111111',
      overridden: false,
      pending: [],
      reasons: ['c raised non-blocking concerns: naming'],
      pass_weight: 2,
      total_weight: 3,
      judgments: [
        { member: 'a', verdict: 'pass', rationale: 'solid' },
        { member: 'c', verdict: 'concerns', rationale: 'naming <b>nit</b>' },
      ],
    },
  };
}

const sampleMembers = [
  { id: 'a', role: 'reviewer', provider: 'claude', model: 'opus', effort: 'high', weight: 2, required: true },
  { id: 'c', role: 'reviewer', provider: 'codex', model: 'sol', effort: 'medium', weight: 1, required: false },
];

test('runStatusInfo and runCapsSummary reflect approval, caps, and watcher suspension', () => {
  const rep = sampleReport('active');
  const st = runs.runStatusInfo(rep.run);
  assert.equal(st.label, 'Active');
  assert.equal(st.approved, true);
  assert.equal(st.watchersLabel, 'Watchers: on');

  const caps = runs.runCapsSummary(rep.run, rep.tasks);
  assert.equal(caps.open, 2);
  assert.equal(caps.running, 1);
  assert.equal(caps.total, 3);
  assert.equal(caps.items.find((i) => i.key === 'open').text, '2 / 4');
  assert.equal(caps.items.some((i) => i.key === 'watchers'), true);

  const suspended = runs.runStatusInfo({ ...rep.run, watchers_suspended: true });
  assert.equal(suspended.watchersLabel, 'Watchers: suspended');

  const unapproved = runs.runStatusInfo({ id: 9, state: 'planned', plan: null });
  assert.equal(unapproved.approved, false);
  assert.equal(unapproved.watchersLabel, 'Watchers: unapproved');
});

test('runLifecycleActions enables only valid transitions and respects open children on Archive', () => {
  const rep = sampleReport('active');
  const active = Object.fromEntries(runs.runLifecycleActions(rep.run, rep.tasks).map((a) => [a.id, a]));
  assert.equal(active.pause.disabled, false);
  assert.equal(active.resume.disabled, true);
  assert.equal(active.stop.disabled, false);
  assert.equal(active.archive.disabled, true); // 2 open children

  const paused = Object.fromEntries(runs.runLifecycleActions({ ...rep.run, state: 'paused' }, rep.tasks).map((a) => [a.id, a]));
  assert.equal(paused.pause.disabled, true);
  assert.equal(paused.resume.disabled, false);

  const stopped = Object.fromEntries(runs.runLifecycleActions({ ...rep.run, state: 'stopped' }, rep.tasks).map((a) => [a.id, a]));
  assert.equal(stopped.resume.disabled, false);
  assert.equal(stopped.stop.disabled, true);
  assert.equal(stopped.archive.disabled, false);

  const doneOnly = [{ card: 1, role: 'root', state: 'running' }, { card: 2, role: 'worker', state: 'done' }];
  const finishable = Object.fromEntries(runs.runLifecycleActions(rep.run, doneOnly).map((a) => [a.id, a]));
  assert.equal(finishable.archive.disabled, false);
});

test('councilSummary and readinessChecklist surface blockers, verdicts, and non-auto push', () => {
  const rep = sampleReport('active');
  const cs = runs.councilSummary(rep.council, sampleMembers);
  assert.equal(cs.configured, true);
  assert.equal(cs.verdict, 'concerns');
  assert.equal(cs.digestShort, 'abcdef012345');
  assert.equal(cs.rows.length, 2);
  assert.equal(cs.rows[1].verdictLabel, 'Concerns');

  const blocked = runs.readinessChecklist(
    { ready: false, push: false, blockers: ['council verdict is concerns'] },
    rep,
  );
  assert.equal(blocked.ready, false);
  assert.equal(blocked.label, 'Blocked (1)');
  assert.equal(blocked.items.some((i) => !i.ok && i.text.includes('council verdict')), true);

  const okLocal = runs.readinessChecklist({ ready: true, push: false, blockers: [] }, rep);
  assert.equal(okLocal.ready, true);
  assert.equal(okLocal.pushRequested, false);
  assert.equal(okLocal.items.some((i) => i.ok && i.text.includes('push is a separate choice')), true);
});

test('renderRunSection builds safe DOM without innerHTML and dispatches explicit user clicks', () => {
  const doc = fakeDoc();
  const dispatched = [];
  const rep = sampleReport('active');
  const sec = runs.renderRunSection(
    {
      report: rep,
      members: sampleMembers,
      readiness: { ready: false, push: false, blockers: ['council verdict is concerns'] },
      exportStatus: 'Exported 2 artifacts',
    },
    { doc, onAction: (type, payload) => dispatched.push({ type, payload }) },
  );

  assert.equal(sec.tagName, 'SECTION');
  assert.equal(sec.dataset.runId, '7');
  assert.equal(sec.dataset.runState, 'active');

  const texts = [];
  const buttons = {};
  walk(sec, (n) => {
    if (n.textContent) texts.push(n.textContent);
    if (n.tagName === 'BUTTON' && n.dataset.runAction) buttons[n.dataset.runAction] = n;
  });

  // Untrusted title & rationale stay plain textContent (never HTML-parsed).
  assert.equal(texts.includes('Wave 3 <script>alert(1)</script>'), true);
  assert.equal(texts.includes('naming <b>nit</b>'), true);
  assert.equal(texts.includes('Exported 2 artifacts'), true);

  // Only enabled buttons dispatch on explicit click.
  buttons.pauseRun.onclick();
  buttons.resumeRun.onclick(); // disabled while active
  buttons.exportEvidence.onclick();
  assert.deepEqual(dispatched, [
    { type: 'pauseRun', payload: { runId: 7, root: 1 } },
    { type: 'exportEvidence', payload: { runId: 7, root: 1 } },
  ]);

  // Message receiver stores state by valid m.root only (never falls back to runId).
  runs._reset();
  assert.equal(runs.receive({ type: 'runReport', runId: 7, report: rep }), true);
  assert.equal(runs.section(7, { doc }), null);
  assert.equal(runs.receive({ type: 'runReport', root: 0, runId: 7, report: rep }), true);
  assert.equal(runs.section(0, { doc }), null);

  const reportWithMembers = {
    ...rep,
    council: { ...rep.council, members: sampleMembers },
  };
  assert.equal(runs.receive({ type: 'runReport', root: 1, report: reportWithMembers }), true);
  assert.equal(runs.receive({ type: 'runReadiness', root: 1, readiness: { ready: true, push: false, blockers: [] } }), true);
  assert.equal(runs.receive({ type: 'runEvidenceExported', root: 1, runId: 7, manifest: { path: 'C:/tmp/evidence/manifest.json' } }), true);
  assert.equal(runs.receive({ type: 'unrelated' }), false);
  const built = runs.section(1, { doc });
  assert.ok(built);
  assert.equal(built.dataset.runId, '7');
  const builtTexts = [];
  walk(built, (n) => { if (n.textContent) builtTexts.push(n.textContent); });
  assert.equal(builtTexts.includes('Evidence exported to C:/tmp/evidence/manifest.json'), true);
  assert.equal(builtTexts.includes('claude/opus (high)'), true);
  assert.equal(builtTexts.includes('codex/sol (medium)'), true);
  assert.equal(builtTexts.includes('required'), true);

  // Also accepts manifest.out_dir and omits misleading "optional" for judgment-only rows.
  assert.equal(runs.receive({ type: 'runEvidenceExported', root: 1, runId: 7, manifest: { out_dir: 'C:/tmp/out-dir' } }), true);
  const outTexts = [];
  walk(runs.section(1, { doc }), (n) => { if (n.textContent) outTexts.push(n.textContent); });
  assert.equal(outTexts.includes('Evidence exported to C:/tmp/out-dir'), true);

  const judgmentOnly = runs.renderRunSection({ report: rep }, { doc });
  const jTexts = [];
  walk(judgmentOnly, (n) => { if (n.textContent) jTexts.push(n.textContent); });
  assert.equal(jTexts.includes('optional'), false);
});
