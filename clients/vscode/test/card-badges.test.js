'use strict';
// Focused Node unit tests for Wave 4 card-badges (F143, F13/F211, F204/F225, F172, F12, F130).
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
  assert.match(jsSrc, /Entomatica board page/);
  assert.doesNotMatch(jsSrc, /entomatical/i);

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

test('F204: renderContextWarmth meters, tiers and click-only Carry on…', () => {
  const doc = fakeDoc();
  assert.equal(badges.renderContextWarmth(null, { doc }), null);

  // Normal tier: never shows Carry on… even when onCarryOn is supplied.
  let asked = 0;
  const normalEl = badges.renderContextWarmth(
    { percent: 42 },
    { doc, onCarryOn: () => { asked += 1; } },
  );
  assert.ok(normalEl);
  assert.ok(hasClass(normalEl, 'cb-context-warmth'));
  assert.equal(normalEl.attrs['data-tier'], 'normal');
  const normalMeter = findAll(normalEl, (n) => n.tagName === 'meter')[0];
  assert.equal(normalMeter.attrs.value, '42');
  assert.equal(findAll(normalEl, (n) => hasClass(n, 'cb-cw-cue'))[0].textContent, 'normal');
  assert.equal(findAll(normalEl, (n) => n.tagName === 'button').length, 0);

  // Warm tier + onCarryOn: button fires ONLY on click.
  const warmEl = badges.renderContextWarmth(
    { percent: 72, label: '144k / 200k' },
    { doc, onCarryOn: () => { asked += 1; } },
  );
  assert.equal(warmEl.attrs['data-tier'], 'warm');
  assert.equal(findAll(warmEl, (n) => hasClass(n, 'cb-cw-cue'))[0].textContent, 'warm');
  const warmBtn = findAll(warmEl, (n) => n.tagName === 'button')[0];
  assert.ok(warmBtn);
  assert.equal(warmBtn.textContent, 'Carry on\u2026');
  assert.equal(asked, 0, 'onCarryOn must not fire during render');
  warmBtn.click();
  assert.equal(asked, 1, 'onCarryOn must fire on click');

  // Hot tier without onCarryOn: no button rendered.
  const hotEl = badges.renderContextWarmth(
    { percent: 91 },
    { doc },
  );
  assert.equal(hotEl.attrs['data-tier'], 'hot');
  assert.equal(findAll(hotEl, (n) => hasClass(n, 'cb-cw-cue'))[0].textContent, 'hot');
  assert.equal(findAll(hotEl, (n) => n.tagName === 'button').length, 0);

  // The command knows the tokens and not the limit: they are said, with Carry on…, once they are many.
  const many = badges.renderContextWarmth({ percent: null, tier: 'hot', tokens: 170000, limit: null }, { doc, onCarryOn: () => {} });
  assert.equal(findAll(many, (n) => hasClass(n, 'cb-cw-label'))[0].textContent, 'Context 170k tokens');
  assert.equal(findAll(many, (n) => n.tagName === 'button').length, 1);
  assert.equal(findAll(many, (n) => n.tagName === 'meter').length, 0);
  assert.equal(badges.renderContextWarmth({ percent: null, tier: 'normal', tokens: 9000, limit: null }, { doc }), null);
});

test('F172: renderActivityStrip renders data-level 0..4 bars and clickable child-lane chips', () => {
  const doc = fakeDoc();
  assert.equal(badges.renderActivityStrip([], [], { doc }), null);
  assert.equal(badges.renderActivityStrip(null, null, { doc }), null);
  // The command's own scale, where the busiest bar is 4 however few its events are.
  const scaled = badges.renderActivityStrip([{ count: 1, errors: 0, intensity: 4 }], [], { doc });
  assert.equal(findAll(scaled, (n) => hasClass(n, 'cb-act-bar'))[0].attrs['data-level'], '4');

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

test('F130: EXTRA_CARD_PART_DEFS exports subagents, goal, and activityStrip metadata', () => {
  assert.ok(Array.isArray(badges.EXTRA_CARD_PART_DEFS));
  assert.deepEqual(
    badges.EXTRA_CARD_PART_DEFS.map((d) => ({ key: d.key, label: d.label })),
    [
      { key: 'subagents', label: 'Sub-agents' },
      { key: 'goal', label: 'Goal' },
      { key: 'activityStrip', label: 'Activity strip' },
    ],
  );
  for (const def of badges.EXTRA_CARD_PART_DEFS) {
    assert.equal(typeof def.description, 'string');
    assert.ok(def.description.trim().length > 0, `expected description for ${def.key}`);
  }
});

test('Activity says how a session ended in words, and tells one step once', () => {
  const src = fs.readFileSync(path.join(__dirname, '..', 'media', 'board', 'core.js'), 'utf8');
  const from = src.indexOf('const STATE_WORDS'), to = src.indexOf("// The command's own lanes.");
  assert.ok(from > 0 && to > from, 'the part of core.js that reads events');
  const { takeEvents, timelines, eventWord } = new Function(`${src.slice(from, to)}\nreturn { takeEvents, timelines, eventWord };`)();
  const exit = (data) => eventWord({ kind: 'exit', data });
  assert.equal(exit('exit 1'), 'Ended with exit code 1');
  assert.equal(exit('no exit code'), 'Ended without an exit code');
  assert.equal(exit('killed by SIGKILL (9)'), 'Killed by SIGKILL (9)');
  assert.equal(exit('the editor closed the conversation'), 'Ended: the editor closed the conversation');
  const { noticeOf } = require('../host/helpers');
  assert.deepEqual(noticeOf({ kind: 'exit', data: 'killed by SIGKILL (9)' }, { before: 'idle' }), { text: 'failed.', warn: true, kind: 'error' });
  // The board and the session's hook both tell of the end of one turn.
  const stop = JSON.stringify({ event: 'Stop' });
  takeEvents([{ id: 1, task: 7, at: 100, kind: 'attention', data: 'idle' }, { id: 2, task: 7, at: 100, kind: 'hook', data: stop }]);
  assert.deepEqual(timelines.get('7').map((e) => [e.text, e.n]), [['Turn ended', undefined]]);
  const used = JSON.stringify({ event: 'PostToolUse', tool: 'Edit' });
  takeEvents([{ id: 3, task: 7, at: 101, kind: 'hook', data: used }, { id: 4, task: 7, at: 102, kind: 'hook', data: used }]);
  assert.deepEqual([timelines.get('7').at(-1).text, timelines.get('7').at(-1).n], ['Used Edit', 2]);
});

test('Wave 3 regressions: card.js, board.js, core.js, and attribution headers', () => {
  const boardDir = path.join(__dirname, '..', 'media', 'board');
  const cardSrc = fs.readFileSync(path.join(boardDir, 'card.js'), 'utf8');
  const boardSrc = fs.readFileSync(path.join(__dirname, '..', 'media', 'board.js'), 'utf8');
  const termSrc = fs.readFileSync(path.join(__dirname, '..', 'media', 'card-terminal.js'), 'utf8');

  assert.match(cardSrc, /onCarryOn: mayCarryOn\(t\) \? \(\) => openCarryOn\(/);
  assert.match(cardSrc, /onOpenTask:\s*\(kidId\)\s*=>\s*openCard\(String\(kidId\)\)/);
  assert.match(cardSrc, /const pg = goalData[\s\S]*BoardGoalBadge\.parseGoalFact\(goalData\)/);
  assert.match(cardSrc, /objective:\s*pg\.objective/);
  assert.match(cardSrc, /function disposeCardTerminals\(\)/);

  assert.match(boardSrc, /disposeCardTerminals\(\)/);
  assert.match(boardSrc, /BoardPr\?\.reset\?\.\(\)/);
  assert.match(boardSrc, /chat:\s*\[\]/);
  assert.match(boardSrc, /if \(e\.defaultPrevented\) return;/);
  assert.match(boardSrc, /BoardPlanSetup\.setPreview\(m\.preview \|\| null, m\.error \|\| null, m\.file\)/);
  assert.match(boardSrc, /planPresets: \(m\) => \{ const list = Array\.isArray\(m\.presets\) \? m\.presets : \[\]; if \(typeof BoardPlanSetup === "object" && BoardPlanSetup\.setPresets\) BoardPlanSetup\.setPresets\(list\); else pendingPlanPresets = list; \}/);

  assert.match(termSrc, /link\.onload\s*=/);
  assert.match(termSrc, /card\.term\.options\.theme\s*=\s*next\.theme/);
  assert.match(termSrc, /stopSweep\(\)/);

  for (const file of ['card.js', 'core.js', 'bar.js', 'shell.js']) {
    const head = fs.readFileSync(path.join(boardDir, file), 'utf8').slice(0, 1200);
    assert.match(head, /Entomatica board page/, `${file} header missing Entomatica board page`);
    assert.doesNotMatch(head, /entomatical/i, `${file} header should not reference entomatical`);
  }
});
