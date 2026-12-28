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

test('ea-dialog has a solid opaque background', () => {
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

test('New task title box is left out by default, and its title then counts for nothing', () => {
  const cardSrc = fs.readFileSync(path.join(__dirname, '..', 'media', 'board', 'card.js'), 'utf8');
  assert.match(cardSrc, /^const showTitleBox = \(\) => partOn\("new\.title"\);$/m);
  assert.equal(require('../media/board/parts.json').parts.find((part) => part.id === 'new.title').default, false);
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
  assert.ok(nowFn, 'nowBlocks present');
  assert.doesNotMatch(nowFn[0], /board cannot fence it as it fences a terminal session/);
  assert.doesNotMatch(nowFn[0], /Its conversation runs in Codex’s own panel\./);
  assert.doesNotMatch(nowFn[0], /Its conversation runs in Grok’s own panel,/);
  assert.doesNotMatch(cardSrc, /function deliveryView\(/);
  assert.match(cardSrc, /Board commands it runs are not fenced\./);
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
  const pushMatch = barSrc.match(/^const FINISH_PUSH = [\s\S]*?^const finishPush = .+$/m);
  const conflictsMatch = barSrc.match(/^const FINISH_CONFLICTS = [\s\S]*?^const finishConflicts = .+$/m);
  const fnMatch = barSrc.match(/^function finishControls\(\) \{[\s\S]*?^\}/m);
  assert.ok(prefMatch && pushMatch && conflictsMatch && fnMatch, 'pruneWorktreeOnFinish, finishPush, finishConflicts and finishControls present');

  const prefs = {};
  const saved = [];
  const ctx = vm.createContext({
    boardPref: (k, fb) => (k in prefs ? JSON.parse(prefs[k]) : fb),
    saveBoardPref: (k, v) => { prefs[k] = JSON.stringify(v); saved.push([k, v]); },
    el: (tag, props = {}, ...kids) => ({ tag, ...props, kids }),
    choose: (label, items) => ({ tag: 'select', label, items, value: '' }),
    field: (label, ...controls) => ({ tag: 'field', label, kids: controls }),
    render: () => {},
  });
  const pruneWorktreeOnFinish = vm.runInContext(
    `${prefMatch[0]}\n${pushMatch[0]}\n${conflictsMatch[0]}\n${fnMatch[0]}\npruneWorktreeOnFinish;`,
    ctx,
    { filename: 'finish-prune-toggle.js' },
  );

  assert.equal(pruneWorktreeOnFinish(), true);
  const controls = ctx.finishControls();
  const labelNode = controls.find((n) => n.tag === 'label' && n.kids.includes(' Delete and prune worktrees when finished'));
  assert.ok(labelNode, 'worktree cleanup checkbox in Settings > Finish and sync');
  assert.equal(labelNode.kids[0].checked, true);

  labelNode.kids[0].checked = false;
  labelNode.kids[0].onchange();
  assert.deepEqual(saved.at(-1), ['prune-worktree-on-finish', false]);
  assert.equal(pruneWorktreeOnFinish(), false);

  // Whether Finish pushes: it does until he says otherwise, and a word that is not one of the three changes nothing.
  const asked = controls.flatMap((n) => n.kids || []).find((n) => n.tag === 'field');
  assert.equal(asked.label, 'Finish in Review and Needs you');
  const push = asked.kids[0];
  assert.deepEqual([push.value, Array.from(push.items, ([value]) => value)], ['push', ['push', 'local', 'ask']]);
  push.value = 'ask';
  push.onchange();
  assert.deepEqual(saved.at(-1), ['finish-push', 'ask']);
  assert.equal(vm.runInContext('finishPush()', ctx), 'ask');
  prefs['finish-push'] = '"always"';
  assert.equal(vm.runInContext('finishPush()', ctx), 'push');
});

test('a board setting that is a word is read with or without its quotes, as a terminal may have written it', () => {
  const core = fs.readFileSync(path.join(__dirname, '..', 'media', 'board', 'core.js'), 'utf8');
  const ctx = vm.createContext({ state: { prefs: { 'ui.finish-push': 'local', 'ui.defaults': 'local' } } });
  vm.runInContext(core.match(/^function boardPref\(key, fallback\) \{[\s\S]*?^\}/m)[0], ctx);
  assert.equal(vm.runInContext('boardPref("finish-push", "push")', ctx), 'local');
  assert.equal(vm.runInContext('boardPref("defaults", null)', ctx), null);
  ctx.state.prefs['ui.finish-push'] = '"ask"';
  assert.equal(vm.runInContext('boardPref("finish-push", "push")', ctx), 'ask');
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
    parseSignInValue: (v) => { const s = String(v || ''); const i = s.indexOf(':'); return !s ? { provider: '', account: '' } : i < 0 ? { provider: s, account: '' } : { provider: s.slice(0, i), account: s.slice(i + 1) }; },
    promptBox: { value: '', focus() {} },
    titleBox: { value: '' },
    providerBox: { value: 'claude:work' },
    modelBox: { value: 'opus' },
    effortBox: { value: 'high' },
    permissionBox: { value: '' },
    placeBox: { value: 'panel' },
    worktreeBox: { checked: true },
    ultracodeSet: () => 'on',
    goalBox: { hidden: true, checked: false },
    swarmBox: { hidden: true, checked: false },
    agyOrchPicker: { value: () => '' },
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
  assert.equal(sent.at(-1).payload.provider, 'claude');
  assert.equal(sent.at(-1).payload.account, 'work');
  assert.equal(sent.at(-1).payload.ultracode, 'on');
  assert.equal(announced.at(-1), 'Added Run this now');

  ctx.promptBox.value = 'Hold in queue';
  submitTask(false);
  assert.equal(sent.at(-1).type, 'add');
  assert.equal(sent.at(-1).payload.start, false);
  assert.equal(announced.at(-1), 'Queued Hold in queue');
});

test('The timelines name each stretch of a session by what it did, wait for you, and join the whole record to the feed', () => {
  const sent = [];
  const ctx = vm.createContext({ send: (type, m) => sent.push([type, ...m.ids]), state: {}, formatHostDate: (ms) => String(ms) });
  const T = vm.runInContext(fs.readFileSync(path.join(__dirname, '..', 'media', 'board', 'workspaces', 'time.js'), 'utf8') + '\nBoardTime', ctx);
  let id = 100;
  const line = (at, kind, data) => ({ id: ++id, task: 1, at, kind, data: typeof data === 'string' ? data : JSON.stringify(data) });
  const used = (at, tool, more) => line(at, 'hook', { event: 'PostToolUse', tool, ...more });
  const all = [
    line(1000, 'state', 'running'), line(1010, 'hook', { event: 'UserPromptSubmit' }),
    used(1030, 'Bash', { did: 'read', about: 'git status' }), used(1040, 'Edit', { about: 'src/a.rs' }), used(1050, 'Edit', { about: 'src/b.rs' }),
    used(1090, 'Bash', { did: 'test', about: 'cargo test' }), used(1100, 'Bash'),
    used(1105, 'Read', { agent: 'Explore', about: 'inner.md' }),
    line(1120, 'attention', 'idle'), line(1720, 'hook', { event: 'UserPromptSubmit' }), line(1730, 'attention', 'asked'),
  ];
  const task = { id: '1', n: 1, status: 'needs-input', state: 'running', attention: 'asked', updatedAt: 1730000, statusAt: 1730000, createdAt: 900000 };
  T.take(all.slice(6)); // the feed has only the newest lines
  T.want([task]); T.want([task]);
  assert.deepEqual(sent, [['history', 1]], 'the whole record is asked for once');
  T.takeHistory({ id: 1, events: all });
  const r = T.of(task, 1800000), segs = r.segs.map((s) => [s.k, s.a / 1000, s.b / 1000]);
  assert.equal(JSON.stringify(segs), JSON.stringify([['look', 1000, 1030], ['edit', 1030, 1050], ['test', 1050, 1090], ['run', 1090, 1100], ['think', 1100, 1120], ['idle', 1120, 1720], ['think', 1720, 1730]]));
  assert.equal(T.say(r.segs[1]), 'Editing files · 20s · src/b.rs, src/a.rs');
  assert.match(T.say(r.segs[3]), /Running commands · 10s · Bash$/, 'an older command has only its tool to go by');
  assert.equal(r.helpers.length, 1, "a sub-agent's steps are not the session's own");
  assert.equal(T.nowOf(task).k, 'ask');
  const sum = T.sum(task, 0, 1730000);
  assert.deepEqual([sum.you, sum.work, sum.tools, sum.prompts], [600000, 130000, 6, 2]);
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

  // Worktree auto-commit/sync lives in Settings (bar.js), not on individual cards (card.js).
  const cardSrc = fs.readFileSync(path.join(__dirname, '..', 'media', 'board', 'card.js'), 'utf8');
  const barSrc = fs.readFileSync(path.join(__dirname, '..', 'media', 'board', 'bar.js'), 'utf8');
  const extSrc = fs.readFileSync(path.join(__dirname, '..', 'extension.js'), 'utf8');
  assert.doesNotMatch(cardSrc, /"Deliver now…"/);
  assert.doesNotMatch(cardSrc, /"Deliver every…"/);
  assert.doesNotMatch(cardSrc, /"Sync to main now…"/);
  assert.doesNotMatch(cardSrc, /"Auto-sync to main…"/);
  assert.doesNotMatch(cardSrc, /textContent: "Sync to main"/);
  assert.match(barSrc, /textContent: "Auto-commit and sync worktrees"/);
  assert.match(barSrc, /choose\("Auto-commit and sync worktrees"/);
  assert.match(barSrc, /choose\("Sync destination"/);
  assert.match(extSrc, /deliverTarget\(/);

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
  assert.equal(btn.getAttribute('title'), '');
  assert.equal(tip.tipTextOf(btn), 'Plain-language help');
  tip.restoreTitle(btn);
  assert.equal(btn.getAttribute('title'), 'Plain-language help');

  tip.stashTitle(btn);
  btn.setAttribute('title', 'Updated while hovered');
  tip.restoreTitle(btn);
  assert.equal(btn.getAttribute('title'), 'Updated while hovered');
});

test('Model picker always stays a dropdown with fallback Claude choices and Refresh action', () => {
  const cardSrc = fs.readFileSync(path.join(__dirname, '..', 'media', 'board', 'card.js'), 'utf8');
  assert.doesNotThrow(() => new vm.Script(cardSrc, { filename: 'card.js' }));

  // Open panel on Claude tickets, and provider/account change uses startOn on provider switch.
  assert.match(cardSrc, /if \(t\.provider === "claude" && t\.place === "panel"\) main\.push\(taskAction\(t, "Open panel", "start"/);
  assert.match(cardSrc, /startOn\(provider, start, \{ pickFree: false \}\)/);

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
