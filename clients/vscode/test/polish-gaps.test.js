'use strict';
// Focused tests for the Wave 4 host polish helpers (clients/vscode/timings.js) and the F200 / F156
// contract checks. Zero VS Code host, zero network, no provider sessions.
// The helpers adapt src/extension.ts (r-spring/entomatical development/entomatica
// at 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee, GNU GPL version 3).

const { test } = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');
const t = require('../timings.js');

function fakeChannel() {
  const lines = [];
  return { lines, appendLine: (l) => lines.push(l) };
}

function clock(...times) {
  let i = 0;
  return () => times[Math.min(i++, times.length - 1)];
}

// F145
test('formatTimingLine prints one clean line', () => {
  assert.equal(t.formatTimingLine('show', 7, 14.4), '[timing] show #7: 14 ms');
  const line = t.formatTimingLine('sh\now\r\x1b', 'a\nb', 3, 'x\ny');
  assert.ok(!/[\r\n\x00-\x1f]/.test(line), line);
  assert.equal(line, '[timing] sh ow #a b: 3 ms x y');
  assert.equal(t.formatTimingLine('list', undefined, -5), '[timing] list: 0 ms');
});

test('measureTiming records elapsed ms and returns the result', async () => {
  const ch = fakeChannel();
  const result = await t.measureTiming(ch, 'show', 7, async () => 'ok', clock(100, 114));
  assert.equal(result, 'ok');
  assert.deepEqual(ch.lines, ['[timing] show #7: 14 ms']);
});

test('measureTiming notes (failed) and rethrows the same error', async () => {
  const ch = fakeChannel();
  const boom = new Error('boom');
  await assert.rejects(t.measureTiming(ch, 'merge', 3, () => { throw boom; }, clock(0, 5)), (e) => e === boom);
  assert.deepEqual(ch.lines, ['[timing] merge #3: 5 ms (failed)']);
});

test('measureTiming ignores a missing or broken output channel', async () => {
  assert.equal(await t.measureTiming(undefined, 'x', 1, () => 2), 2);
  const broken = { appendLine() { throw new Error('closed'); } };
  assert.equal(await t.measureTiming(broken, 'x', 1, () => 3), 3);
});

// F128
test('settings menu includes Speech / Dictate and maps queries', () => {
  const items = t.settingsQuickPickItems();
  const topics = items.map((i) => i.topic);
  assert.deepEqual(topics, ['usageMeters', 'all', 'speech', 'cardTerminal', 'usage', 'terminal', 'notifications', 'programs']);
  assert.equal(items.find((i) => i.topic === 'speech').label, 'Speech / Dictate Settings');
  assert.equal(t.settingsQuery('speech'), '@ext:r-spring.entomatica speech');
  assert.equal(t.settingsQuery('all'), '@ext:r-spring.entomatica');
  assert.equal(t.settingsQuery('nope'), '@ext:r-spring.entomatica');
  assert.equal(t.settingsQuery('cardTerminal'), '@ext:r-spring.entomatica cardTerminal');
});

test('openSettingsMenu opens the picked topic and does nothing on cancel', async () => {
  const opened = [];
  let answer = { label: 'x', topic: 'speech' };
  const vscode = { window: { showQuickPick: async (items) => { assert.ok(items.length >= 7); return answer; } } };
  await t.openSettingsMenu(vscode, (topic) => opened.push(topic));
  answer = undefined;
  await t.openSettingsMenu(vscode, (topic) => opened.push(topic));
  assert.deepEqual(opened, ['speech']);
});

// F120
test('confirmCloseLanded asks modally and only Close confirms', async () => {
  const calls = [];
  let reply;
  const vscode = { window: { showWarningMessage: async (msg, opts, ...buttons) => { calls.push({ msg, opts, buttons }); return reply; } } };
  const task = { id: 12, title: 'Line\none ' + 'x'.repeat(200) };
  reply = undefined;
  assert.equal(await t.confirmCloseLanded(vscode, task), false);
  reply = 'Cancel';
  assert.equal(await t.confirmCloseLanded(vscode, task), false);
  reply = 'Close';
  assert.equal(await t.confirmCloseLanded(vscode, task), true);
  const c = calls[0];
  assert.equal(c.opts.modal, true);
  assert.deepEqual(c.buttons, ['Close']);
  assert.match(c.msg, /#12 Line one x/);
  assert.ok(!c.msg.includes('\n') && c.msg.length < 100, c.msg);
  assert.match(c.opts.detail, /Nothing is committed, merged, or pushed\./);
  assert.match(c.opts.detail, /worktree and branch are removed/);
});

// F200
test('package.json has the focusBoard command and Ctrl+Alt+E / Cmd+Alt+E', () => {
  const pkg = JSON.parse(fs.readFileSync(path.join(__dirname, '..', 'package.json'), 'utf8'));
  assert.ok(pkg.contributes.commands.some((c) => c.command === 'entomatica.focusBoard'));
  const kb = pkg.contributes.keybindings.find((k) => k.command === 'entomatica.focusBoard');
  assert.ok(kb, 'keybinding for entomatica.focusBoard');
  assert.equal(kb.key, 'ctrl+alt+e');
  assert.equal(kb.mac, 'cmd+alt+e');
});

// F156
test('lanes.js parses and registers the Lanes look', () => {
  const src = fs.readFileSync(path.join(__dirname, '..', 'media', 'board', 'looks', 'lanes.js'), 'utf8');
  assert.doesNotThrow(() => new vm.Script(src, { filename: 'lanes.js' }));
  const registered = [];
  const ctx = vm.createContext({ registerLook: (name, look) => registered.push({ name, look }) });
  vm.runInContext(src, ctx, { filename: 'lanes.js' });
  assert.equal(registered.length, 1);
  assert.equal(registered[0].name, 'lanes');
  assert.equal(typeof registered[0].look.mount, 'function');
  assert.equal(typeof registered[0].look.update, 'function');
});

test('ea-dialog applies in classic mode with a solid opaque background', () => {
  const entomaticaCss = fs.readFileSync(path.join(__dirname, '..', 'media', 'board', 'entomatica.css'), 'utf8');
  const uiCss = fs.readFileSync(path.join(__dirname, '..', 'media', 'board', 'ui.css'), 'utf8');
  const manifest = require('../media/board/manifest.js');
  assert.ok(manifest.styles.indexOf('board/entomatica.css') > manifest.styles.indexOf('board/shell.css'));
  assert.doesNotMatch(entomaticaCss, /\.entomatica\s+\.ea-dialog\b/);
  const rule = entomaticaCss.match(/^\.ea-dialog\s*\{([^}]+)\}/m);
  assert.ok(rule, 'unscoped .ea-dialog rule');
  assert.match(rule[1], /background-color:\s*var\(--vscode-editor-background,\s*Canvas\)/);
  assert.match(rule[1], /background-image:\s*linear-gradient\(var\(--raise\),\s*var\(--raise\)\)/);
  assert.match(uiCss, /--raise:\s*var\(--vscode-editorWidget-background,\s*var\(--vscode-editor-background,\s*Canvas\)\)/);
});

test('New task title bar is hidden by default and toggled by ui.title-field', () => {
  const cardSrc = fs.readFileSync(path.join(__dirname, '..', 'media', 'board', 'card.js'), 'utf8');
  const barSrc = fs.readFileSync(path.join(__dirname, '..', 'media', 'board', 'bar.js'), 'utf8');
  assert.doesNotThrow(() => new vm.Script(cardSrc, { filename: 'card.js' }));
  assert.doesNotThrow(() => new vm.Script(barSrc, { filename: 'bar.js' }));

  const showMatch = cardSrc.match(/^const showTitleBox = .+$/m);
  const fnMatch = barSrc.match(/^function newTaskControls\(\) \{[\s\S]*?^\}/m);
  assert.ok(showMatch && fnMatch, 'showTitleBox and newTaskControls present');

  const prefs = {};
  const saved = [];
  let syncs = 0;
  const ctx = vm.createContext({
    boardPref: (k, fb) => (k in prefs ? JSON.parse(prefs[k]) : fb),
    saveBoardPref: (k, v) => { prefs[k] = JSON.stringify(v); saved.push([k, v]); },
    startWhereLeft: () => {},
    syncComposer: () => { syncs += 1; },
    el: (tag, props = {}, ...kids) => ({ tag, ...props, kids }),
  });
  const showTitleBox = vm.runInContext(`${showMatch[0]}\n${fnMatch[0]}\nshowTitleBox;`, ctx, { filename: 'title-toggle.js' });

  assert.equal(showTitleBox(), false);
  const offControls = ctx.newTaskControls();
  const titleLabelNode = offControls.find((n) => n.tag === 'label' && n.kids.includes(' Show title bar in New task'));
  assert.ok(titleLabelNode, 'title bar checkbox in Controls > New tasks');
  assert.equal(titleLabelNode.kids[0].checked, false);

  titleLabelNode.kids[0].checked = true;
  titleLabelNode.kids[0].onchange();
  assert.deepEqual(saved.at(-1), ['title-field', true]);
  assert.equal(showTitleBox(), true);
  assert.equal(syncs, 1);

  assert.match(cardSrc, /titleLabel\.hidden\s*=\s*!showTitle;/);
  assert.match(cardSrc, /titleBox\.hidden\s*=\s*!showTitle;/);
  assert.match(cardSrc, /const hasText = !!\(promptBox\.value\.trim\(\) \|\| \(showTitle && titleBox\.value\.trim\(\)\)\);/);
  assert.match(cardSrc, /const typed = showTitleBox\(\) \? titleBox\.value\.trim\(\) : ""/);
  assert.match(cardSrc, /const title = \(\(showTitleBox\(\) \? titleBox\.value\.trim\(\) : ""\) \|\| first\)/);
  assert.match(cardSrc, /if \(showTitleBox\(\) && !titleBox\.value\.trim\(\)/);
});

test('open card omits static panel and delivery boilerplate blurbs', () => {
  const cardSrc = fs.readFileSync(path.join(__dirname, '..', 'media', 'board', 'card.js'), 'utf8');
  assert.doesNotThrow(() => new vm.Script(cardSrc, { filename: 'card.js' }));
  const nowFn = cardSrc.match(/^function nowBlocks\(t\) \{[\s\S]*?^\}/m);
  const deliveryFn = cardSrc.match(/^function deliveryView\(t\) \{[\s\S]*?^\}/m);
  assert.ok(nowFn && deliveryFn, 'nowBlocks and deliveryView present');
  assert.doesNotMatch(nowFn[0], /board cannot fence it as it fences a terminal session/);
  assert.doesNotMatch(nowFn[0], /Its conversation runs in Codex’s own panel\./);
  assert.doesNotMatch(nowFn[0], /Its conversation runs in Grok’s own panel,/);
  assert.doesNotMatch(deliveryFn[0], /Its work is not brought into the main folder by itself\./);
  assert.doesNotMatch(deliveryFn[0], /Its work is brought into the main folder /);
  assert.match(cardSrc, /Board commands it runs are not fenced\./);
  assert.match(deliveryFn[0], /if \(t\.deliveryWaits\) out\.push/);
});

test('open card shows a waiting session\u2019s buttons once, in its top row, not again beside its question', () => {
  const cardSrc = fs.readFileSync(path.join(__dirname, '..', 'media', 'board', 'card.js'), 'utf8');
  const answerFn = cardSrc.match(/^function answerView\([\s\S]*?^\}/m);
  const nowFn = cardSrc.match(/^function nowBlocks\(t\) \{[\s\S]*?^\}/m);
  assert.ok(answerFn && nowFn, 'answerView and nowBlocks present');
  const ctx = vm.createContext({
    el: (tag, props, ...kids) => ({ ...props, kids: kids.filter(Boolean) }),
    cardActions: () => ({ main: ['Open panel'] }),
  });
  vm.runInContext(answerFn[0], ctx);
  const rows = (code) => vm.runInContext(code, ctx).kids.filter((k) => k.className === 'acts').length;
  assert.equal(rows('answerView({ line: "Which one?" }, false)'), 0);
  assert.equal(rows('answerView({ line: "Which one?" })'), 1, 'a workspace, which has no top row, keeps them');
  assert.match(nowFn[0], /blocks\.push\(answerView\(t, false\)\)/);
});

test('Finish worktree delete and prune is on by default and toggled by ui.prune-worktree-on-finish', () => {
  const barSrc = fs.readFileSync(path.join(__dirname, '..', 'media', 'board', 'bar.js'), 'utf8');
  assert.doesNotThrow(() => new vm.Script(barSrc, { filename: 'bar.js' }));

  const prefMatch = barSrc.match(/^const pruneWorktreeOnFinish = .+$/m);
  const fnMatch = barSrc.match(/^function finishControls\(\) \{[\s\S]*?^\}/m);
  assert.ok(prefMatch && fnMatch, 'pruneWorktreeOnFinish and finishControls present');

  const prefs = {};
  const saved = [];
  const ctx = vm.createContext({
    boardPref: (k, fb) => (k in prefs ? JSON.parse(prefs[k]) : fb),
    saveBoardPref: (k, v) => { prefs[k] = JSON.stringify(v); saved.push([k, v]); },
    el: (tag, props = {}, ...kids) => ({ tag, ...props, kids }),
  });
  const pruneWorktreeOnFinish = vm.runInContext(
    `${prefMatch[0]}\n${fnMatch[0]}\npruneWorktreeOnFinish;`,
    ctx,
    { filename: 'finish-prune-toggle.js' },
  );

  assert.equal(pruneWorktreeOnFinish(), true);
  const controls = ctx.finishControls();
  const labelNode = controls.find((n) => n.tag === 'label' && n.kids.includes(' Delete and prune worktrees when finished'));
  assert.ok(labelNode, 'worktree cleanup checkbox in Controls > Finish');
  assert.equal(labelNode.kids[0].checked, true);

  labelNode.kids[0].checked = false;
  labelNode.kids[0].onchange();
  assert.deepEqual(saved.at(-1), ['prune-worktree-on-finish', false]);
  assert.equal(pruneWorktreeOnFinish(), false);
});

test('Add task starts immediately by default and light-orange Queue task queues without starting', () => {
  const cardSrc = fs.readFileSync(path.join(__dirname, '..', 'media', 'board', 'card.js'), 'utf8');
  const extraCss = fs.readFileSync(path.join(__dirname, '..', 'media', 'board', 'extra.css'), 'utf8');
  const BoardStart = require('../media/board/form-start.js');
  assert.doesNotThrow(() => new vm.Script(cardSrc, { filename: 'card.js' }));

  assert.doesNotMatch(cardSrc, /\bstartBox\b/, 'Start it now toggle removed');
  assert.match(cardSrc, /const taskButton = button\("Add task", \(\) => submitTask\(true\)/);
  assert.match(cardSrc, /const queueButton = button\("Queue task", \(\) => submitTask\(false\), "[^"]+", "queue-task-btn"\)/);
  assert.match(cardSrc, /el\("div", \{ className: "add" \}, queueButton, taskButton\)/);
  assert.match(cardSrc, /e\.preventDefault\(\); submitTask\(true\); \} \}\);/);
  assert.match(extraCss, /\.vs \.cmp \.add \{[^}]*gap:\s*6px/);
  assert.match(extraCss, /\.vs \.b\.queue-task-btn \{[^}]*background:\s*linear-gradient\(/);

  const fnMatch = cardSrc.match(/^function submitTask\(startNow = true\) \{[\s\S]*?^\}/m);
  assert.ok(fnMatch, 'submitTask(startNow = true) present');

  const sent = [];
  const announced = [];
  const ctx = vm.createContext({
    BoardStart,
    promptBox: { value: '', focus() {} },
    titleBox: { value: '' },
    providerBox: { value: 'claude' },
    modelBox: { value: 'opus' },
    effortBox: { value: 'high' },
    permissionBox: { value: '' },
    placeBox: { value: 'panel' },
    accountBox: { value: '' },
    worktreeBox: { checked: true },
    afterBox: { value: '' },
    checksBox: { value: '' },
    deliverBox: { value: '0' },
    showTitleBox: () => false,
    filledTitle: '',
    finishing: () => false,
    delivering: () => false,
    startWhereLeft: () => {},
    parentId: '',
    formOwn: true,
    startPick: null,
    startSig: '',
    deliverTouched: false,
    send: (type, payload) => sent.push({ type, payload }),
    saveBoardPref: () => {},
    rememberDraft: () => {},
    announce: (msg) => announced.push(msg),
    closeComposer: () => {},
  });
  const submitTask = vm.runInContext(`${fnMatch[0]}\nsubmitTask;`, ctx, { filename: 'submit-task.js' });

  ctx.promptBox.value = 'Run this now';
  submitTask(true);
  assert.equal(sent.at(-1).type, 'add');
  assert.equal(sent.at(-1).payload.start, true);
  assert.equal(announced.at(-1), 'Added Run this now');

  ctx.promptBox.value = 'Hold in queue';
  submitTask(false);
  assert.equal(sent.at(-1).type, 'add');
  assert.equal(sent.at(-1).payload.start, false);
  assert.equal(announced.at(-1), 'Queued Hold in queue');
});

test('Timeline (Tracks) defaults to Current sessions, filters non-Done tasks, and handles empty states', () => {
  const tracksSrc = fs.readFileSync(path.join(__dirname, '..', 'media', 'board', 'workspaces', 'tracks.js'), 'utf8');
  const tracksCss = fs.readFileSync(path.join(__dirname, '..', 'media', 'board', 'workspaces', 'tracks.css'), 'utf8');
  assert.doesNotThrow(() => new vm.Script(tracksSrc, { filename: 'tracks.js' }));
  assert.match(tracksCss, /\.tr-empty\s*\{/);

  let registered = null;
  const makeNode = (tag, props = {}, ...kids) => {
    const node = {
      tag,
      ...props,
      dataset: { ...(props.data || {}) },
      style: {},
      attrs: {},
      children: kids.flat(Infinity).filter((k) => k != null && k !== false),
      append(...more) { this.children.push(...more.flat(Infinity).filter((k) => k != null && k !== false)); },
      replaceChildren(...more) { this.children = more.flat(Infinity).filter((k) => k != null && k !== false); },
      setAttribute(k, v) { this.attrs[k] = String(v); },
      querySelector() { return null; },
    };
    return node;
  };
  const findAll = (node, pred, out = []) => {
    if (!node || typeof node !== 'object') return out;
    if (pred(node)) out.push(node);
    for (const c of node.children || []) findAll(c, pred, out);
    return out;
  };

  const ctx = vm.createContext({ BoardAgents: { strip: () => null },
    Entomatica: { register(def) { registered = def; } },
    columnOf: (t) => t.status,
    formatHostDate: (time) => `T:${time}`,
    Date,
    Math,
    Map,
    Number,
    String,
    Array,
  });
  vm.runInContext(tracksSrc, ctx, { filename: 'tracks.js' });
  assert.ok(registered && registered.id === 'tracks', 'tracks workspace registered');

  const now = 1_700_000_000_000;
  const tasks = [
    { id: '1', title: 'Active run', status: 'running', provider: 'claude', createdAt: now - 300_000, updatedAt: now - 60_000, timeline: [] },
    { id: '2', title: 'Ready review', status: 'review', provider: 'codex', createdAt: now - 400_000, updatedAt: now - 120_000, timeline: [] },
    { id: '3', title: 'Needs answer', status: 'needs-input', provider: 'grok', createdAt: now - 500_000, updatedAt: now - 180_000, timeline: [] },
    { id: '4', title: 'Queued up', status: 'queued', provider: 'antigravity', createdAt: now - 600_000, updatedAt: now - 240_000, timeline: [] },
    { id: '5', title: 'Old done task', status: 'done', provider: 'claude', createdAt: now - 10_000_000, updatedAt: now - 9_000_000, timeline: [] },
  ];

  const renderWith = (list, view, selected, filter = 'all') => {
    const patches = [];
    let scoped = null;
    const v = {
      bar: makeNode('div'),
      timeline: makeNode('div'),
      summary: makeNode('div'),
      log: makeNode('div'),
    };
    const ui = {
      def: registered,
      profile: { options: { color: 'status', labels: 'clock' } },
      host: {},
      view,
      tasks: list,
      selected,
      filter,
      narrow: false,
      names: { 'needs-input': 'Needs you', review: 'Review', running: 'Running', queued: 'Queued', done: 'Done' },
      h: makeNode,
      box: (cls, ...kids) => makeNode('div', { className: cls }, ...kids),
      text: (cls, value, tag = 'span') => makeNode(tag, { className: cls, textContent: value ?? '' }),
      btn: (label, onclick, cls = '', glyph = null, key = null) => makeNode('button', { className: cls, onclick, data: key ? { focusKey: key } : {} }, glyph, label ? makeNode('span', { textContent: label }) : null),
      tool: (label, glyph, onclick, key) => makeNode('button', { ariaLabel: label, onclick, data: key ? { focusKey: key } : {} }, glyph),
      icon: (name) => makeNode('svg', { name }),
      shape: (d) => makeNode('svg', { d }),
      item: (task, cls, ...kids) => makeNode('div', { className: cls, task }, ...kids),
      title: (task, onclick, cls, label) => makeNode('button', { className: cls, onclick, task }, label),
      tint: (node, task) => { node.task = task; return node; },
      status: (task) => makeNode('span', { textContent: task.status }),
      provider: (task) => makeNode('span', { textContent: task.provider }),
      symbol: (task) => makeNode('span', { textContent: task.status }),
      providerName: (task) => task.provider,
      phase: (task) => task.status,
      brief: (task) => task.title,
      actions: (task) => makeNode('div', { className: 'ws-actions', task }),
      visible: () => true,
      shows: () => true,
      select: () => {},
      scroll: () => {},
      set: (patch) => { Object.assign(view, patch); patches.push(patch); },
      scope: (items, sel) => { scoped = { items, sel }; },
      paint: (node, ...kids) => node.replaceChildren(...kids),
    };
    registered.render(ui, v);
    return { v, patches, scoped };
  };

  // Default (unset view.window) selects Current sessions, excludes Done, and replaces a Done selection.
  const defaultView = {};
  const cur = renderWith(tasks, defaultView, tasks[4]);
  const curSelect = findAll(cur.v.bar, (n) => n.tag === 'select' && n.className === 'tr-window')[0];
  assert.ok(curSelect, 'time window selector rendered');
  assert.deepEqual(
    curSelect.children.map((o) => [o.value, o.textContent, !!o.selected]),
    [
      ['current', 'Current sessions', true],
      ['0', 'Fit all', false],
      ['3600000', 'Last hour', false],
      ['86400000', 'Last 24 hours', false],
    ],
  );
  assert.deepEqual(cur.scoped.items.map((x) => x.id), ['1', '2', '3', '4']);
  assert.equal(cur.scoped.sel.id, '1');
  const curRows = findAll(cur.v.timeline, (n) => (n.className || '').includes('tr-row'));
  assert.deepEqual(curRows.map((r) => r.task.id), ['1', '2', '3', '4']);
  const heading = findAll(cur.v.timeline, (n) => n.className === 'tr-heading')[0];
  assert.equal(heading.textContent, '4 sessions');
  const logItems = findAll(cur.v.log, (n) => (n.className || '').includes('tr-log-event'));
  assert.ok(logItems.length > 0 && logItems.every((b) => b.task.status !== 'done'));

  // Switching to Fit all (0) includes all 5 tasks including Done.
  curSelect.onchange({ target: { value: '0' } });
  assert.deepEqual({ ...cur.patches.at(-1) }, { window: 0, event: null });
  const fit = renderWith(tasks, { window: 0 }, tasks[0]);
  const fitSelect = findAll(fit.v.bar, (n) => n.tag === 'select' && n.className === 'tr-window')[0];
  assert.equal(fitSelect.children.find((o) => o.value === '0').selected, true);
  assert.equal(findAll(fit.v.timeline, (n) => (n.className || '').includes('tr-row')).length, 5);
  fitSelect.onchange({ target: { value: 'current' } });
  assert.deepEqual({ ...fit.patches.at(-1) }, { window: 'current', event: null });

  // Empty state when only Done tasks are present does not throw and offers a Fit all reset button.
  const emptyView = {};
  const empty = renderWith([tasks[4]], emptyView, tasks[4], 'done');
  assert.equal(findAll(empty.v.bar, (n) => n.tag === 'select').length, 1);
  assert.equal(findAll(empty.v.timeline, (n) => n.className === 'tr-heading')[0].textContent, '0 sessions');
  const fitBtn = findAll(empty.v.summary, (n) => n.tag === 'button' && n.dataset.focusKey === 'tr-fit-all')[0];
  assert.ok(fitBtn, 'Fit all recovery button shown in empty summary');
  fitBtn.onclick();
  assert.deepEqual({ ...empty.patches.at(-1) }, { window: 0, event: null });

  // reveal() keeps default/Current sessions for active tasks and resets to Fit all when revealing a Done task.
  const defaultRev = { event: 123 };
  registered.reveal(defaultRev, tasks[0]);
  assert.equal(defaultRev.window, undefined);
  assert.equal(defaultRev.event, null);
  registered.reveal(defaultRev, tasks[4]);
  assert.equal(defaultRev.window, 0);

  const explicitRev = { window: 'current', event: 456 };
  registered.reveal(explicitRev, tasks[4]);
  assert.equal(explicitRev.window, 0);
});

test('Deliver is renamed to Sync to main with plain-language mouseover and BoardTooltip positions and restores titles', () => {
  const manifest = require('../media/board/manifest.js');
  const tip = require('../media/board/tooltip.js');
  const extraCss = fs.readFileSync(path.join(__dirname, '..', 'media', 'board', 'extra.css'), 'utf8');
  const boardFiles = [
    'core.js', 'tooltip.js', 'ui.js', 'shell.js', 'card.js', 'bar.js',
    'accounts.js', 'arrange.js', 'chat.js', 'notifications.js', 'pr.js', 'theme.js',
    'looks/control.js', 'looks/lanes.js', 'looks/focus.js', 'looks/inbox.js', 'workspaces/kit.js',
  ];
  for (const rel of boardFiles) {
    const src = fs.readFileSync(path.join(__dirname, '..', 'media', 'board', ...rel.split('/')), 'utf8');
    assert.doesNotThrow(() => new vm.Script(src, { filename: rel }), `${rel} parses cleanly`);
  }

  // Manifest loads tooltip.js and extra.css styles .vs.ea-tip.
  assert.ok(manifest.scripts.includes('board/tooltip.js'), 'manifest includes board/tooltip.js');
  assert.ok(manifest.scripts.indexOf('board/tooltip.js') < manifest.scripts.indexOf('board/ui.js'));
  assert.match(extraCss, /\.vs\.ea-tip\s*\{/);

  // Deliver UI labels are renamed to Sync to main with clear three-step explanations.
  const cardSrc = fs.readFileSync(path.join(__dirname, '..', 'media', 'board', 'card.js'), 'utf8');
  const barSrc = fs.readFileSync(path.join(__dirname, '..', 'media', 'board', 'bar.js'), 'utf8');
  const extSrc = fs.readFileSync(path.join(__dirname, '..', 'extension.js'), 'utf8');
  assert.doesNotMatch(cardSrc, /"Deliver now…"/);
  assert.doesNotMatch(cardSrc, /"Deliver every…"/);
  assert.match(cardSrc, /"Sync to main now…"/);
  assert.match(cardSrc, /"Auto-sync to main…"/);
  assert.match(cardSrc, /textContent: "Sync to main"/);
  assert.match(cardSrc, /SYNC_TO_MAIN_TIP = "Automatically commits uncommitted work in this task’s worktree, merges main into its branch, and fast-forwards your main project folder/);
  assert.match(barSrc, /textContent: "Sync worktrees to main"/);
  assert.match(barSrc, /choose\("Auto-sync worktree tasks to main"/);
  assert.match(extSrc, /const yes = 'Sync to main';/);

  // BoardTooltip positioning: below by default, flips above near bottom, clamps horizontally.
  const below = tip.computeTipPosition(
    { left: 100, top: 80, right: 180, bottom: 104, width: 80, height: 24 },
    { width: 200, height: 40 },
    { width: 800, height: 600 },
  );
  assert.equal(below.placement, 'bottom');
  assert.equal(below.top, 111);
  assert.equal(below.left, 40);

  const above = tip.computeTipPosition(
    { left: 740, top: 560, right: 790, bottom: 584, width: 50, height: 24 },
    { width: 220, height: 60 },
    { width: 800, height: 600 },
  );
  assert.equal(above.placement, 'top');
  assert.equal(above.top, 493);
  assert.equal(above.left, 572);

  // stashTitle / restoreTitle suppress native tooltips and never clobber a dynamically updated title.
  const makeEl = (tag, title, parentElement = null) => {
    const attrs = new Map();
    if (title) attrs.set('title', title);
    return {
      nodeType: 1,
      tagName: tag,
      parentElement,
      dataset: {},
      hasAttribute: (k) => attrs.has(k),
      getAttribute: (k) => (attrs.has(k) ? attrs.get(k) : null),
      setAttribute: (k, v) => attrs.set(k, String(v)),
      removeAttribute: (k) => attrs.delete(k),
    };
  };
  const btn = makeEl('BUTTON', 'Plain-language help');
  const childIcon = makeEl('SVG', '', btn);
  assert.equal(tip.findTipTarget(childIcon), btn);
  assert.equal(tip.findTipTarget(makeEl('OPTION', 'Choice')), null);

  tip.stashTitle(btn);
  assert.equal(btn.hasAttribute('title'), false);
  assert.equal(tip.tipTextOf(btn), 'Plain-language help');
  tip.restoreTitle(btn);
  assert.equal(btn.getAttribute('title'), 'Plain-language help');

  tip.stashTitle(btn);
  btn.setAttribute('title', 'Updated while hovered');
  tip.restoreTitle(btn);
  assert.equal(btn.getAttribute('title'), 'Updated while hovered');
});

test('Model picker always stays a dropdown with fallback Claude choices and Refresh action, and Resume is immediate in cardActions', () => {
  const cardSrc = fs.readFileSync(path.join(__dirname, '..', 'media', 'board', 'card.js'), 'utf8');
  assert.doesNotThrow(() => new vm.Script(cardSrc, { filename: 'card.js' }));

  // Card actions expose immediate Resume on main for review, failed, and done, plus Open panel on Claude tickets.
  assert.match(cardSrc, /const label = t\.runs >= 1 \? "Resume" : "Start again";/);
  assert.match(cardSrc, /const returnToQueue = \(\) => taskAction\(t, "Return to queue", "requeue"/);
  assert.match(cardSrc, /if \(t\.provider === "claude" && t\.place === "panel"\) main\.push\(taskAction\(t, "Open panel", "start"/);
  assert.match(cardSrc, /providerBox\.addEventListener\("change", \(\) => startOn\(providerBox\.value\)\);/);

  // Exercise modelMenu directly in a lightweight DOM stub.
  const menuBlock = cardSrc.match(/^const OTHER_MODEL =[\s\S]*?^function modelMenu[\s\S]*?^\}/m);
  assert.ok(menuBlock, 'modelMenu block found');
  const makeSelect = () => {
    const listeners = {};
    const sel = {
      tagName: 'SELECT',
      hidden: false,
      value: '',
      options: [],
      dataset: {},
      replaceChildren(...opts) { this.options = opts; },
      addEventListener(ev, fn) { (listeners[ev] ||= []).push(fn); },
      dispatchEvent(ev) { for (const fn of listeners[ev.type] || []) fn(ev); },
    };
    return sel;
  };
  const makeInput = () => {
    const listeners = {};
    return {
      tagName: 'INPUT',
      hidden: false,
      value: '',
      focused: false,
      focus() { this.focused = true; },
      addEventListener(ev, fn) { (listeners[ev] ||= []).push(fn); },
      dispatchEvent(ev) { for (const fn of listeners[ev.type] || []) fn(ev); },
    };
  };
  const sent = [];
  let currentProvider = 'claude';
  const effort = makeSelect();
  const input = makeInput();
  const ctx = vm.createContext({
    state: { models: { claude: { at: 0, choices: [] }, codex: { at: 0, choices: [] } } },
    PROVIDER_NAMES: { claude: 'Claude', codex: 'Codex', grok: 'Grok', antigravity: 'Antigravity' },
    EFFORT_NAMES: { low: 'Low', medium: 'Medium', high: 'High', xhigh: 'ExtraHigh', max: 'Max' },
    handing: () => true,
    shortAge: () => 'now',
    setText: (node, text) => { node.textContent = text; },
    send: (type, extra) => sent.push({ type, ...extra }),
    choose: () => makeSelect(),
    fillSelect: (box, items) => { box.options = items.map(([value, textContent]) => ({ value, textContent })); return box; },
    el: (tag, props = {}, ...kids) => ({ tag, ...props, kids }),
    button: (label, onclick) => ({ tag: 'button', label, onclick }),
    Event: function Event(type) { this.type = type; },
  });
  // Each agent's own names for its efforts come from agent-settings.js, loaded before card.js.
  const settingsSrc = fs.readFileSync(path.join(__dirname, '..', 'media', 'board', 'agent-settings.js'), 'utf8');
  const modelMenu = vm.runInContext(`${settingsSrc}\n${menuBlock[0]}\nmodelMenu;`, ctx, { filename: 'model-menu.js' });
  const menu = modelMenu(() => currentProvider, input, effort);
  menu.sync();

  // Showing an agent asks for its models once, with no click.
  menu.sync();
  assert.deepEqual(sent.splice(0), [{ type: 'modelsWanted', provider: 'claude' }]);

  // Even before Claude models are synced, dropdown stays visible (never bare text input) with standard Claude models + Fetch + Custom.
  assert.equal(menu.pick.hidden, false);
  assert.equal(input.hidden, true);
  assert.ok(menu.pick.options.some((o) => o.value === 'opus'));
  assert.ok(menu.pick.options.some((o) => o.value === 'fable'));
  assert.ok(menu.pick.options.some((o) => o.value === '\u0001sync'));
  assert.ok(menu.pick.options.some((o) => o.value === '\u0001other'));

  // Picking Fetch models sends modelsSync without losing current selection.
  menu.pick.value = '\u0001sync';
  menu.pick.dispatchEvent({ type: 'change' });
  assert.deepEqual(sent.at(-1), { type: 'modelsSync', provider: 'claude' });
  assert.equal(menu.pick.value, 'opus', 'with nothing chosen it is on a model, not on a default entry');
  assert.ok(!menu.pick.options.some((o) => o.value === '' || /default/i.test(o.textContent)));
  assert.ok(!effort.options.some((o) => o.value === ''));

  // Switching to unsynced Codex STILL renders the dropdown (not a bare type-in box), and takes
  // neither the model nor the effort picked for Claude with it.
  menu.pick.value = 'opus';
  menu.pick.dispatchEvent({ type: 'change' });
  effort.value = 'max';
  assert.equal(input.value, 'opus');
  currentProvider = 'codex';
  menu.agentPicked();
  assert.deepEqual([input.value, effort.value, menu.pick.value], ['', 'high', '']);
  assert.deepEqual(sent.at(-1), { type: 'modelsWanted', provider: 'codex' });
  assert.ok(!menu.pick.options.some((o) => o.value === 'opus'));
  assert.equal(menu.pick.hidden, false);
  assert.equal(input.hidden, true);
  assert.ok(menu.pick.options.some((o) => o.value === '\u0001sync'));

  // Picking Custom model ID reveals the text box.
  menu.pick.value = '\u0001other';
  menu.pick.dispatchEvent({ type: 'change' });
  assert.equal(input.hidden, false);
  assert.equal(input.focused, true);
});
