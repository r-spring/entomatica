'use strict';
// Focused Node unit tests for Wave 4 card-badges (F143, F13/F211, F204/F225, F172, F12, F120, F130).
//
// Attribution: tests Entomatica's board card-badges module adapted from Robert's Entomatical board
// (media/board/{card.js,card-parts.js,ui.js,card.css}, r-spring/entomatical,
// branch development/entomatica, revision 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee, GPLv3).
// Uses a minimal fake DOM document only; zero VS Code host, zero network, zero real sessions.

const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');

const badges = require('../media/board/card-badges.js');

const JS_PATH = path.join(__dirname, '..', 'media', 'board', 'card-badges.js');
const CSS_PATH = path.join(__dirname, '..', 'media', 'board', 'card-badges.css');

function fakeDoc() {
  function make(tag) {
    const node = {
      tagName: String(tag).toLowerCase(),
      className: '',
      textContent: '',
      title: '',
      disabled: false,
      attrs: {},
      children: [],
      listeners: {},
      setAttribute(k, v) {
        this.attrs[k] = String(v);
        if (k === 'title') this.title = String(v);
      },
      getAttribute(k) {
        return Object.prototype.hasOwnProperty.call(this.attrs, k) ? this.attrs[k] : null;
      },
      appendChild(child) {
        this.children.push(child);
        return child;
      },
      addEventListener(type, fn) {
        this.listeners[type] = this.listeners[type] || [];
        this.listeners[type].push(fn);
      },
      click() {
        for (const fn of this.listeners.click || []) {
          fn({ stopPropagation() {} });
        }
      },
    };
    Object.defineProperty(node, 'innerHTML', {
      get() { return ''; },
      set() { throw new Error('innerHTML is forbidden in card-badges.js'); },
    });
    Object.defineProperty(node, 'outerHTML', {
      get() { return ''; },
      set() { throw new Error('outerHTML is forbidden in card-badges.js'); },
    });
    return node;
  }
  return { createElement: make };
}

function walk(node, fn) {
  if (!node) return;
  fn(node);
  for (const child of node.children || []) walk(child, fn);
}

function findAll(root, pred) {
  const out = [];
  walk(root, (n) => { if (pred(n)) out.push(n); });
  return out;
}

function hasClass(node, cls) {
  return String(node.className || '').split(/\s+/).includes(cls);
}

function collectText(node) {
  const parts = [];
  walk(node, (n) => { if (n.textContent) parts.push(n.textContent); });
  return parts.join(' ');
}

test('source hygiene: card-badges.js never references innerHTML or outerHTML and CSS uses Harbour tokens', () => {
  const jsSrc = fs.readFileSync(JS_PATH, 'utf8');
  assert.doesNotMatch(jsSrc, /innerHTML|outerHTML/i);
  assert.match(jsSrc, /1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee/);
  assert.match(jsSrc, /GPLv3|GPL version 3/i);

  const cssSrc = fs.readFileSync(CSS_PATH, 'utf8');
  for (const token of ['--bg-2', '--line', '--text', '--muted', '--ok', '--warn', '--err', '--accent']) {
    assert.ok(cssSrc.includes(token), `expected ${token} in card-badges.css`);
  }
});

test('F143: shortSessionId and formatSessionLabel format cleanly and omit missing parts', () => {
  assert.equal(badges.shortSessionId('  abc-123-def-456  '), 'abc123');
  assert.equal(badges.shortSessionId('9f8e7d6c5b4a'), '9f8e7d');
  assert.equal(badges.shortSessionId('ab12'), 'ab12');
  assert.equal(badges.shortSessionId('   '), '');
  assert.equal(badges.shortSessionId('---'), '');
  assert.equal(badges.shortSessionId(null), '');
  assert.equal(badges.shortSessionId(undefined), '');

  assert.deepEqual(
    badges.formatSessionLabel('Claude', 'Opus 5.5', 'abc123-def456-9999'),
    { text: 'Claude Opus 5.5 \u00B7 abc123', title: 'abc123-def456-9999' },
  );
  assert.deepEqual(
    badges.formatSessionLabel('Claude', 'Claude Opus 5.5', 'abc123-def456'),
    { text: 'Claude Opus 5.5 \u00B7 abc123', title: 'abc123-def456' },
  );
  assert.deepEqual(
    badges.formatSessionLabel('Codex', '', 'xyz789-0001'),
    { text: 'Codex \u00B7 xyz789', title: 'xyz789-0001' },
  );
  assert.deepEqual(
    badges.formatSessionLabel('', 'GPT-6.2', 'xyz789-0001'),
    { text: 'GPT-6.2 \u00B7 xyz789', title: 'xyz789-0001' },
  );
  assert.deepEqual(
    badges.formatSessionLabel('Claude', 'Opus 5.5', ''),
    { text: 'Claude Opus 5.5', title: '' },
  );
  assert.deepEqual(
    badges.formatSessionLabel('', '', '  abc-123-999  '),
    { text: 'abc123', title: 'abc-123-999' },
  );
  assert.deepEqual(
    badges.formatSessionLabel('', '', ''),
    { text: '', title: '' },
  );
});

test('F13 / F211: renderSubagents renders role, short id, state tones, and steps via textContent', () => {
  const doc = fakeDoc();
  assert.equal(badges.renderSubagents([], { doc }), null);
  assert.equal(badges.renderSubagents(null, { doc }), null);

  const el = badges.renderSubagents([
    { role: 'reviewer <b>x</b>', id: 'sub-a1b2c3-full', state: 'running', steps: 4 },
    { role: 'builder', id: '998877-long', state: 'done', steps: 1 },
    { role: 'linter', id: 'ff00ee-err', state: 'failed', steps: 2 },
    { role: 'planner', id: '112233-q', state: 'queued' },
  ], { doc });

  assert.ok(el);
  assert.ok(hasClass(el, 'cb-subagents'));
  const items = findAll(el, (n) => hasClass(n, 'cb-subagent'));
  assert.equal(items.length, 4);

  const roles = findAll(el, (n) => hasClass(n, 'cb-subagent-role')).map((n) => n.textContent);
  assert.deepEqual(roles, ['reviewer <b>x</b>', 'builder', 'linter', 'planner']);

  const ids = findAll(el, (n) => hasClass(n, 'cb-subagent-id'));
  assert.deepEqual(ids.map((n) => n.textContent), ['suba1b', '998877', 'ff00ee', '112233']);
  assert.equal(ids[0].title, 'sub-a1b2c3-full');

  const states = findAll(el, (n) => hasClass(n, 'cb-subagent-state'));
  assert.deepEqual(states.map((n) => n.attrs['data-tone']), ['running', 'done', 'failed', 'queued']);
  assert.ok(hasClass(states[0], 'running'));
  assert.ok(hasClass(states[1], 'done'));
  assert.ok(hasClass(states[2], 'failed'));
  assert.ok(hasClass(states[3], 'queued'));

  const steps = findAll(el, (n) => hasClass(n, 'cb-subagent-steps')).map((n) => n.textContent);
  assert.deepEqual(steps, ['4 steps', '1 step', '2 steps']);
});

test('F204 / F225: renderContextWarmth meters, tiers, click-only onHandoff, and cache warmth chip', () => {
  const doc = fakeDoc();
  assert.equal(badges.renderContextWarmth(null, null, { doc }), null);
  assert.equal(badges.renderContextWarmth(null, { remainingMs: 0 }, { doc }), null);

  // Normal tier: never shows Handoff & switch even when onHandoff is supplied.
  let handoffs = 0;
  const normalEl = badges.renderContextWarmth(
    { percent: 42 },
    null,
    { doc, onHandoff: () => { handoffs += 1; } },
  );
  assert.ok(normalEl);
  assert.ok(hasClass(normalEl, 'cb-context-warmth'));
  assert.equal(normalEl.attrs['data-tier'], 'normal');
  const normalMeter = findAll(normalEl, (n) => n.tagName === 'meter')[0];
  assert.equal(normalMeter.attrs.value, '42');
  assert.equal(findAll(normalEl, (n) => hasClass(n, 'cb-cw-cue'))[0].textContent, 'normal');
  assert.equal(findAll(normalEl, (n) => n.tagName === 'button').length, 0);

  // Warm tier + onHandoff + remainingMs cache warmth: button fires ONLY on click.
  const warmEl = badges.renderContextWarmth(
    { percent: 72, label: '144k / 200k' },
    { remainingMs: 180_000 },
    { doc, onHandoff: () => { handoffs += 1; } },
  );
  assert.equal(warmEl.attrs['data-tier'], 'warm');
  assert.equal(findAll(warmEl, (n) => hasClass(n, 'cb-cw-cue'))[0].textContent, 'warm');
  const warmBtn = findAll(warmEl, (n) => n.tagName === 'button')[0];
  assert.ok(warmBtn);
  assert.equal(warmBtn.textContent, 'Handoff & switch');
  assert.equal(handoffs, 0, 'onHandoff must not fire during render');
  warmBtn.click();
  assert.equal(handoffs, 1, 'onHandoff must fire on click');

  const cacheChip = findAll(warmEl, (n) => hasClass(n, 'cb-cw-cache'))[0];
  assert.ok(cacheChip);
  assert.equal(cacheChip.textContent, 'Cache warm \u00B7 ~3m left');
  assert.ok(cacheChip.title.includes('5 min'));

  // Hot tier without onHandoff: no button rendered; explicit { label, title } cache warmth works.
  const hotEl = badges.renderContextWarmth(
    { percent: 91 },
    { label: 'Cache warm \u00B7 <1m left', title: 'Custom warmth note' },
    { doc },
  );
  assert.equal(hotEl.attrs['data-tier'], 'hot');
  assert.equal(findAll(hotEl, (n) => hasClass(n, 'cb-cw-cue'))[0].textContent, 'hot');
  assert.equal(findAll(hotEl, (n) => n.tagName === 'button').length, 0);
  const customCache = findAll(hotEl, (n) => hasClass(n, 'cb-cw-cache'))[0];
  assert.equal(customCache.textContent, 'Cache warm \u00B7 <1m left');
  assert.equal(customCache.title, 'Custom warmth note');

  // Cache-only (no context): still renders chip cleanly.
  const cacheOnly = badges.renderContextWarmth(null, { remainingMs: 30_000 }, { doc });
  assert.ok(cacheOnly);
  assert.equal(findAll(cacheOnly, (n) => hasClass(n, 'cb-cw-cache'))[0].textContent, 'Cache warm \u00B7 <1m left');
});

test('F172: renderActivityStrip renders data-level 0..4 bars and clickable child-lane chips', () => {
  const doc = fakeDoc();
  assert.equal(badges.renderActivityStrip([], [], { doc }), null);
  assert.equal(badges.renderActivityStrip(null, null, { doc }), null);

  const opened = [];
  const el = badges.renderActivityStrip(
    [
      { count: 0, errors: 0 },
      { count: 1, errors: 0, dominant: 'read' },
      { count: 2, errors: 0, dominant: 'edit' },
      { count: 3, errors: 1, dominant: 'shell' },
      { count: 4, errors: 2, dominant: 'test' },
    ],
    [
      { id: 12, title: 'Fix <parser>', group: 'running' },
      { id: '13', title: 'Write docs', state: 'review' },
    ],
    { doc, onOpenTask: (id, lane) => opened.push({ id, title: lane.title }) },
  );

  assert.ok(el);
  const strip = findAll(el, (n) => hasClass(n, 'cb-act-strip'))[0];
  assert.ok(strip);
  const bars = findAll(strip, (n) => hasClass(n, 'cb-act-bar'));
  assert.deepEqual(bars.map((b) => b.attrs['data-level']), ['0', '1', '2', '3', '4']);
  assert.match(bars[0].title, /0 events/);
  assert.match(bars[3].title, /3 events.*1 error/);
  assert.ok(hasClass(bars[3], 'has-err'));
  assert.match(bars[4].title, /4 events.*2 errors/);

  const lanesWrap = findAll(el, (n) => hasClass(n, 'cb-child-lanes'))[0];
  assert.ok(lanesWrap);
  const laneNodes = findAll(lanesWrap, (n) => hasClass(n, 'cb-child-lane'));
  assert.equal(laneNodes.length, 2);
  assert.equal(laneNodes[0].tagName, 'button');
  assert.equal(collectText(laneNodes[0]), '#12 Fix <parser> running');
  assert.equal(collectText(laneNodes[1]), '#13 Write docs review');
  assert.equal(opened.length, 0);
  laneNodes[0].click();
  assert.deepEqual(opened, [{ id: 12, title: 'Fix <parser>' }]);

  // Without onOpenTask, child lane chips are non-interactive spans.
  const staticEl = badges.renderActivityStrip([], [{ id: 5, title: 'Readonly', state: 'done' }], { doc });
  const staticLane = findAll(staticEl, (n) => hasClass(n, 'cb-child-lane'))[0];
  assert.equal(staticLane.tagName, 'span');
});

test('F12: renderPartialReply renders streaming dot and trimmed text, or null when empty', () => {
  const doc = fakeDoc();
  assert.equal(badges.renderPartialReply(null, { doc }), null);
  assert.equal(badges.renderPartialReply(undefined, { doc }), null);
  assert.equal(badges.renderPartialReply('', { doc }), null);
  assert.equal(badges.renderPartialReply('   \n\t  ', { doc }), null);
  assert.equal(badges.renderPartialReply(42, { doc }), null);

  const el = badges.renderPartialReply('  Drafting <script>safe</script> response...  ', { doc });
  assert.ok(el);
  assert.ok(hasClass(el, 'cb-partial-reply'));
  assert.equal(findAll(el, (n) => hasClass(n, 'cb-partial-dot')).length, 1);
  const textNode = findAll(el, (n) => hasClass(n, 'cb-partial-text'))[0];
  assert.equal(textNode.textContent, 'Drafting <script>safe</script> response...');
});

test('F120: canCloseLanded enforces isolated worktree, review state, and inactive session', () => {
  assert.equal(badges.canCloseLanded({ isolated: true, state: 'review' }), true);
  assert.equal(badges.canCloseLanded({ isolated: true, state: 'review', held: false }), true);
  assert.equal(badges.canCloseLanded({ isolated: true, state: 'review', held: true }), false);
  assert.equal(badges.canCloseLanded({ isolated: false, state: 'review' }), false);
  assert.equal(badges.canCloseLanded({ isolated: 'true', state: 'review' }), false);
  assert.equal(badges.canCloseLanded({ state: 'review' }), false);
  assert.equal(badges.canCloseLanded({ isolated: true, state: 'running' }), false);
  assert.equal(badges.canCloseLanded({ isolated: true, state: 'starting' }), false);
  assert.equal(badges.canCloseLanded({ isolated: true, state: 'interrupted' }), false);
  assert.equal(badges.canCloseLanded({ isolated: true, state: 'queued' }), false);
  assert.equal(badges.canCloseLanded({ isolated: true, state: 'done' }), false);
  assert.equal(badges.canCloseLanded({ isolated: true, state: 'review', sessionState: 'running' }), false);
  assert.equal(badges.canCloseLanded({ isolated: true, state: 'review', session: { state: 'interrupted' } }), false);
  assert.equal(badges.canCloseLanded(null), false);
  assert.equal(badges.canCloseLanded(undefined), false);
});

test('F130: EXTRA_CARD_PART_DEFS exports subagents, goal, run, and activityStrip metadata', () => {
  assert.ok(Array.isArray(badges.EXTRA_CARD_PART_DEFS));
  assert.deepEqual(
    badges.EXTRA_CARD_PART_DEFS.map((d) => ({ key: d.key, label: d.label })),
    [
      { key: 'subagents', label: 'Sub-agents' },
      { key: 'goal', label: 'Goal' },
      { key: 'run', label: 'Governed run' },
      { key: 'activityStrip', label: 'Activity strip' },
    ],
  );
  for (const def of badges.EXTRA_CARD_PART_DEFS) {
    assert.equal(typeof def.description, 'string');
    assert.ok(def.description.trim().length > 0, `expected description for ${def.key}`);
  }
});

test('Wave 3 regressions: card.js, board.js, core.js, and attribution headers', () => {
  const boardDir = path.join(__dirname, '..', 'media', 'board');
  const cardSrc = fs.readFileSync(path.join(boardDir, 'card.js'), 'utf8');
  const boardSrc = fs.readFileSync(path.join(__dirname, '..', 'media', 'board.js'), 'utf8');
  const coreSrc = fs.readFileSync(path.join(boardDir, 'core.js'), 'utf8');
  const termSrc = fs.readFileSync(path.join(__dirname, '..', 'media', 'card-terminal.js'), 'utf8');

  assert.match(cardSrc, /onHandoff:\s*\(\)\s*=>\s*send\("writeHandoff",\s*\{\s*id:\s*t\.n\s*\}\)/);
  assert.match(cardSrc, /onOpenTask:\s*\(kidId\)\s*=>\s*openCard\(String\(kidId\)\)/);
  assert.match(cardSrc, /const parsedGoal = goalData[\s\S]*BoardGoalBadge\.parseGoalFact\(goalData\)/);
  assert.match(cardSrc, /objective:\s*parsedGoal\.objective/);
  assert.match(cardSrc, /function disposeCardTerminals\(\)/);
  assert.match(cardSrc, /function resetCardPanels\(\)/);

  assert.match(boardSrc, /disposeCardTerminals\(\)/);
  assert.match(boardSrc, /resetCardPanels\(\)/);
  assert.match(boardSrc, /BoardRuns\?\._reset\?\.\(\)/);
  assert.match(boardSrc, /BoardPr\?\.reset\?\.\(\)/);
  assert.match(boardSrc, /chat:\s*\[\]/);
  assert.match(boardSrc, /if \(e\.defaultPrevented\) return;/);
  assert.match(boardSrc, /BoardPlanSetup\.setPreview\(m\.preview \|\| null, m\.error \|\| null\)/);
  assert.match(boardSrc, /BoardPlanSetup\.setPresets\(Array\.isArray\(m\.presets\) \? m\.presets : \[\]\)/);

  assert.match(termSrc, /link\.onload\s*=/);
  assert.match(termSrc, /card\.term\.options\.theme\s*=\s*next\.theme/);
  assert.match(termSrc, /stopSweep\(\)/);

  const notBuiltMatch = /const NOT_BUILT = new Set\(\[([^\]]*)\]\)/.exec(coreSrc);
  assert.ok(notBuiltMatch);
  for (const built of ['cardTerminal', 'autoTitle', 'createPr', 'goalMode']) {
    assert.ok(!notBuiltMatch[1].includes(`"${built}"`), `${built} should not be in NOT_BUILT`);
  }

  for (const file of ['card.js', 'core.js', 'bar.js', 'shell.js']) {
    const head = fs.readFileSync(path.join(boardDir, file), 'utf8').slice(0, 1200);
    assert.match(head, /r-spring\/entomatical/, `${file} header missing r-spring/entomatical`);
  }
});
