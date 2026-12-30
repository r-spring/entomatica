'use strict';
// F89: the card terminal's frames, its attach process and its fallback. No provider session is
// started: the "command" is a fake child, or a small Node script standing in for entomatica.
const test = require('node:test');
const assert = require('node:assert/strict');
const { EventEmitter } = require('node:events');
const { PassThrough } = require('node:stream');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const ct = require('../card-terminal.js');

const { TAG } = ct;
const frames = (...list) => Buffer.concat(list.map(([tag, payload]) => ct.encodeFrame(tag, payload)));
const exitBytes = (code) => { const b = Buffer.alloc(4); b.writeInt32LE(code, 0); return b; };

function fakeChild() {
  const child = new EventEmitter();
  child.stdout = new PassThrough();
  child.stderr = new PassThrough();
  child.stdin = new PassThrough();
  child.written = [];
  child.stdin.on('data', (b) => child.written.push(b));
  child.exitCode = null;
  child.killed = false;
  child.kill = () => { child.killed = true; child.emit('close', null); };
  return child;
}

test('frames round-trip S/H/O/I/R/X, split at every byte', () => {
  const sent = [
    [TAG.SIZE, ct.sizeBytes(120, 40)],
    [TAG.HISTORY, 'old line\r\n'],
    [TAG.OUTPUT, 'h\u00e9llo \u{1F41C}'],
    [TAG.INPUT, 'ls\r'],
    [TAG.RESIZE, ct.sizeBytes(80, 24)],
    [TAG.EXIT, exitBytes(-2)],
    [0x5a, 'unknown tag kept as a frame'],
  ];
  const wire = frames(...sent);
  for (const step of [1, 2, 3, 5, 7, wire.length]) {
    const parser = new ct.FrameParser();
    const got = [];
    for (let at = 0; at < wire.length; at += step) got.push(...parser.push(wire.subarray(at, at + step)));
    assert.equal(parser.pending, 0);
    assert.equal(got.length, sent.length, `step ${step}`);
    assert.deepEqual(ct.readSize(got[0].payload), { cols: 120, rows: 40 });
    assert.equal(got[1].payload.toString(), 'old line\r\n');
    assert.equal(got[2].payload.toString(), 'h\u00e9llo \u{1F41C}');
    assert.equal(got[3].tag, TAG.INPUT);
    assert.deepEqual(ct.readSize(got[4].payload), { cols: 80, rows: 24 });
    assert.equal(got[5].payload.readInt32LE(0), -2);
  }
  assert.throws(() => new ct.FrameParser(10).push(ct.encodeFrame(TAG.OUTPUT, 'x'.repeat(11))), /larger/);
});

test('task numbers and versions are checked before anything runs', () => {
  assert.equal(ct.taskId(7), 7);
  assert.equal(ct.taskId('12'), 12);
  for (const bad of [0, -1, 1.5, '07', '1;rm', 'x', NaN, null, undefined, 2 ** 40]) assert.equal(ct.taskId(bad), 0, String(bad));
  assert.throws(() => new ct.CardTerminalSession({ cli: 'entomatica', id: '1 2', spawn: () => { throw new Error('spawned'); } }).start(), /positive whole number/);
  assert.equal(ct.supportsFrames('0.19.0'), true);
  assert.equal(ct.supportsFrames('0.18.9'), false);
  assert.equal(ct.supportsFrames(''), false);
});

test('a session parses split frames, batches output and encodes keys and size', async () => {
  const child = fakeChild();
  let spawned;
  const session = new ct.CardTerminalSession({ cli: 'entomatica', root: 'C:/work', id: 4, history: 500, spawn: (cli, args, opts) => { spawned = { cli, args, opts }; return child; } });
  const seen = [];
  for (const name of ['size', 'history', 'output', 'exit', 'closed', 'fallback']) session.on(name, (v) => seen.push([name, v]));
  session.start();
  assert.deepEqual(spawned.args, ['--project', 'C:/work', 'attach', '4', '--frames', '--history', '500']);
  assert.equal(spawned.opts.windowsHide, true);
  assert.deepEqual(spawned.opts.stdio, ['pipe', 'pipe', 'pipe']);
  assert.equal(spawned.opts.detached, undefined);

  // The emoji's four bytes are split across two O frames, and every frame across two reads.
  const emoji = Buffer.from('\u{1F41C}');
  const wire = frames([TAG.SIZE, ct.sizeBytes(100, 30)], [TAG.HISTORY, 'before\r\n'], [TAG.OUTPUT, Buffer.concat([Buffer.from('a'), emoji.subarray(0, 2)])], [TAG.OUTPUT, Buffer.concat([emoji.subarray(2), Buffer.from('b')])]);
  child.stdout.write(wire.subarray(0, 3));
  child.stdout.write(wire.subarray(3, 17));
  child.stdout.write(wire.subarray(17));
  await new Promise((r) => setTimeout(r, 40));
  assert.deepEqual(seen, [['size', { cols: 100, rows: 30 }], ['history', 'before\r\n'], ['output', 'a\u{1F41C}b']]);

  // 16 KiB or more goes at once, without waiting for the timer.
  child.stdout.write(frames([TAG.OUTPUT, 'x'.repeat(ct.BATCH_BYTES)]));
  await new Promise((r) => setImmediate(r));
  assert.equal(seen.at(-1)[1].length, ct.BATCH_BYTES);

  assert.equal(session.input('q\u00e9'), true);
  assert.equal(session.resize(90, 20), true);
  assert.equal(session.resize(90, 20), true);
  assert.equal(session.resize(1, 20), false);
  await new Promise((r) => setImmediate(r));
  const back = new ct.FrameParser().push(Buffer.concat(child.written));
  assert.deepEqual(back.map((f) => f.tag), [TAG.INPUT, TAG.RESIZE]);
  assert.equal(back[0].payload.toString(), 'q\u00e9');
  assert.deepEqual(ct.readSize(back[1].payload), { cols: 90, rows: 20 });

  child.stdout.write(frames([TAG.EXIT, exitBytes(0)]));
  await new Promise((r) => setImmediate(r));
  child.emit('close', 0);
  assert.deepEqual(seen.slice(-2), [['exit', { code: 0 }], ['closed', { code: 0, error: '' }]]);
});

test('exit code 3 before any size falls back, through the host to the page', async () => {
  const child = fakeChild();
  const posted = [];
  const host = new ct.CardTerminalHost({ cliPath: () => 'entomatica', root: () => 'C:/work', command: () => '0.19.0', settings: () => ct.readSettings({ get: (k, d) => (k === 'scrollback' ? 300 : d) }), spawn: () => child, post: (w, m) => posted.push(m) });
  const page = {};
  assert.equal(host.handle({ type: 'cardTermOpen', id: 9, gen: 2 }, page), true);
  child.stderr.write('Task #9 is held by a command from before 0.19.0\n');
  // The old holder's picture arrives with no size first; the command itself prints nothing then.
  await new Promise((r) => setImmediate(r));
  child.emit('close', ct.NO_SIZE);
  assert.deepEqual(posted, [{ type: 'cardTermFallback', id: 9, gen: 2, code: 3, old: true, reason: 'Task #9 is held by a command from before 0.19.0' }]);
  assert.equal(host.pages.get(page).size, 0);

  // A command from before 0.19.0, or the setting turned off: the page is told at once, nothing runs.
  const old = new ct.CardTerminalHost({ cliPath: () => 'entomatica', command: () => '0.18.0', spawn: () => { throw new Error('spawned'); }, post: (w, m) => posted.push(m) });
  old.handle({ type: 'cardTermOpen', id: 9, gen: 3 }, page);
  assert.equal(posted.at(-1).type, 'cardTermFallback');
  assert.match(posted.at(-1).reason, /0\.19\.0 or later/);
  const off = new ct.CardTerminalHost({ cliPath: () => 'entomatica', command: () => '0.30.0', settings: () => ({ enabled: false }), spawn: () => { throw new Error('spawned'); }, post: (w, m) => said.push(m) }), said = [];
  off.handle({ type: 'cardTermOpen', id: 9, gen: 3 }, page);
  assert.match(said[0].reason, /turned off in Settings/);
  assert.equal(host.handle({ type: 'cardTermOpen', id: 'bad', gen: 4 }, page), true);
  assert.equal(posted.length, 2);
  assert.equal(host.handle({ type: 'other' }, page), false);
});

test('a real process: frames both ways over piped stdio, and exit 3 from an old holder', async () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'entomatica-card-term-'));
  const fake = path.join(dir, 'fake-entomatica.js');
  // Stands in for `entomatica attach ID --frames`: task 3 is an old holder, task 5 echoes keys.
  fs.writeFileSync(fake, `
const frame = (t, p) => { const b = Buffer.from(p); const h = Buffer.alloc(5); h[0] = t; h.writeUInt32LE(b.length, 1); return Buffer.concat([h, b]); };
const size = (c, r) => { const b = Buffer.alloc(4); b.writeUInt16LE(c, 0); b.writeUInt16LE(r, 2); return b; };
const args = process.argv.slice(2);
if (args.join(' ') !== '--project ' + process.cwd() + ' attach ' + args[3] + ' --frames --history 50') { process.stderr.write('bad args ' + args.join(' ')); process.exit(9); }
if (args[3] === '3') { process.stderr.write('Task #3 is held by a command from before 0.19.0'); process.exit(3); }
process.stdout.write(frame(0x53, size(80, 24)));
process.stdout.write(frame(0x48, 'scrolled\\r\\n'));
let buf = Buffer.alloc(0);
process.stdin.on('data', (d) => {
  buf = Buffer.concat([buf, d]);
  while (buf.length >= 5 && buf.length >= 5 + buf.readUInt32LE(1)) {
    const tag = buf[0], p = buf.subarray(5, 5 + buf.readUInt32LE(1)); buf = buf.subarray(5 + p.length);
    if (tag === 0x52) process.stdout.write(frame(0x53, p));
    if (tag === 0x49 && p.toString() === 'q') { const e = Buffer.alloc(4); e.writeInt32LE(7, 0); process.stdout.write(frame(0x58, e), () => process.exit(0)); }
    else if (tag === 0x49) process.stdout.write(frame(0x4f, 'echo:' + p.toString()));
  }
});
process.stdin.on('end', () => process.exit(0));
`);
  const run = (id, drive) => new Promise((resolve) => {
    const s = new ct.CardTerminalSession({ cli: process.execPath, prefix: [fake], root: dir, id, history: 50 });
    const seen = [];
    for (const name of ['size', 'history', 'output', 'exit']) s.on(name, (v) => { seen.push([name, v]); if (drive) drive(s, name, v); });
    s.on('fallback', (v) => resolve({ seen, end: ['fallback', v] }));
    s.on('closed', (v) => resolve({ seen, end: ['closed', v] }));
    s.start();
  });
  try {
    const old = await run(3);
    assert.deepEqual(old.end, ['fallback', { code: 3, old: true, reason: 'Task #3 is held by a command from before 0.19.0' }]);
    const live = await run(5, (s, name, v) => {
      if (name === 'history') { s.input('hi'); s.resize(100, 30); }
      if (name === 'output' && v.includes('echo:hi')) s.input('q');
    });
    assert.deepEqual(live.seen, [['size', { cols: 80, rows: 24 }], ['history', 'scrolled\r\n'], ['output', 'echo:hi'], ['size', { cols: 100, rows: 30 }], ['exit', { code: 7 }]]);
    assert.deepEqual(live.end, ['closed', { code: 0, error: '' }]);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

const soon = () => new Promise((resolve) => setImmediate(resolve));
// A host whose attaches are fake children, in the order they were started, and what its pages were told.
function fakeHost(extra = {}) {
  const children = [], posted = [];
  const host = new ct.CardTerminalHost({
    cliPath: () => 'entomatica', root: () => 'C:/work', command: () => '0.19.0', settings: () => ct.readSettings(undefined),
    spawn: () => { const child = fakeChild(); children.push(child); return child; },
    post: (page, message) => posted.push({ page, ...message }), ...extra,
  });
  return { host, children, posted };
}

test('Fit to card resizes the session again after another terminal changed its size', async () => {
  const { host, children, posted } = fakeHost();
  const page = {};
  host.handle({ type: 'cardTermOpen', id: 4, gen: 1 }, page);
  const [child] = children;
  const sizes = () => new ct.FrameParser().push(Buffer.concat(child.written)).filter((f) => f.tag === TAG.RESIZE).map((f) => ct.readSize(f.payload));
  child.stdout.write(frames([TAG.SIZE, ct.sizeBytes(120, 40)]));
  await soon();
  host.handle({ type: 'cardTermResize', id: 4, gen: 1, cols: 80, rows: 20 }, page);
  child.stdout.write(frames([TAG.SIZE, ct.sizeBytes(80, 20)]));
  await soon();
  // A terminal attached to the same session is made larger, and the page is told.
  child.stdout.write(frames([TAG.SIZE, ct.sizeBytes(120, 40)]));
  await soon();
  assert.deepEqual(posted.filter((m) => m.type === 'cardTermSize').map((m) => m.cols), [120, 80, 120]);
  host.handle({ type: 'cardTermResize', id: 4, gen: 1, cols: 80, rows: 20 }, page);
  await soon();
  assert.deepEqual(sizes(), [{ cols: 80, rows: 20 }, { cols: 80, rows: 20 }]);
  host.dispose();
});

test('an attach that was replaced says nothing more to the page, whose count starts again at 1 when it reloads', async () => {
  const { host, children, posted } = fakeHost();
  const page = {};
  host.handle({ type: 'cardTermOpen', id: 4, gen: 1 }, page);
  children[0].stdout.write(frames([TAG.SIZE, ct.sizeBytes(80, 24)]));
  await soon();
  // The page reloaded: the same task, and the same count as before.
  host.handle({ type: 'cardTermOpen', id: 4, gen: 1 }, page);
  children[1].stdout.write(frames([TAG.SIZE, ct.sizeBytes(80, 24)]));
  await soon();
  posted.length = 0;
  children[0].stdout.write(frames([TAG.OUTPUT, 'x'.repeat(ct.BATCH_BYTES)], [TAG.EXIT, exitBytes(0)]));
  await soon();
  children[0].emit('close', 0);
  assert.deepEqual(posted, [], 'the old attach is over for this page');
  children[1].stdout.write(frames([TAG.OUTPUT, 'y'.repeat(ct.BATCH_BYTES)]));
  await soon();
  assert.deepEqual(posted.map((m) => [m.type, m.data[0]]), [['cardTermData', 'y']]);
  host.dispose();
});

test('close is idempotent, clears timer on sync end throw, oversized frame stops processing, and MAX_HISTORY caps attach', async () => {
  const child = fakeChild();
  let endCalls = 0;
  let killCalls = 0;
  child.stdin.end = () => { endCalls += 1; throw new Error('broken pipe'); };
  child.kill = () => { killCalls += 1; child.killed = true; };
  const s = new ct.CardTerminalSession({ cli: 'entomatica', id: 2, history: 999999, spawn: () => child });
  assert.equal(s.history, ct.MAX_HISTORY);
  assert.equal(ct.readSettings({ get: (k, d) => (k === 'scrollback' ? 999999 : d) }).scrollback, ct.MAX_SCROLLBACK);
  s.start();
  s.close();
  s.close();
  assert.equal(endCalls, 1);
  assert.equal(killCalls, 1);
  assert.equal(s.late, undefined);

  const child2 = fakeChild();
  child2.kill = () => { child2.killed = true; };
  const fallbacks = [];
  const s2 = new ct.CardTerminalSession({ cli: 'entomatica', id: 3, spawn: () => child2 });
  s2.on('fallback', (v) => fallbacks.push(v));
  s2.start();
  const huge = Buffer.alloc(5);
  huge[0] = TAG.OUTPUT;
  huge.writeUInt32LE(ct.LARGEST_IN ? ct.LARGEST_IN + 1 : (64 << 20) + 1, 1);
  child2.stdout.write(huge);
  child2.stdout.write(huge);
  await new Promise((r) => setImmediate(r));
  assert.equal(s2.failed, true);
  assert.equal(s2.ended, true);
  assert.equal(fallbacks.length, 1);
  assert.match(fallbacks[0].reason, /larger than/);

  let spawnedArgs;
  const host = new ct.CardTerminalHost({
    cliPath: () => 'entomatica',
    command: () => '0.19.0',
    settings: () => ct.readSettings({ get: (k, d) => (k === 'scrollback' ? ct.MAX_SCROLLBACK : d) }),
    spawn: (cli, args) => { spawnedArgs = args; return fakeChild(); },
    post: () => {},
  });
  host.handle({ type: 'cardTermOpen', id: 4, gen: 1 }, {});
  assert.equal(spawnedArgs.at(-1), String(ct.MAX_HISTORY));
});

test('media/card-terminal.js handles Ctrl+C, Ctrl+Shift+C (selection & >1MiB), Ctrl+V, and Ctrl+Shift+V paste behaviorally', async () => {
  const vm = require('node:vm');
  const src = fs.readFileSync(path.join(__dirname, '..', 'media', 'card-terminal.js'), 'utf8');
  const winListeners = new Map();
  const docListeners = new Map();
  const makeNode = (tag) => {
    const node = {
      tagName: String(tag).toUpperCase(),
      style: {},
      dataset: {},
      className: '',
      textContent: '',
      hidden: false,
      isConnected: true,
      clientWidth: 640,
      children: [],
      listeners: new Map(),
      setAttribute(k, v) { this[k] = v; },
      addEventListener(ev, fn) { this.listeners.set(ev, fn); },
      append(...kids) { this.children.push(...kids); },
    };
    return node;
  };
  let keyHandler = null;
  let selectionText = '';
  let clearCount = 0;
  const pasted = [];
  let clipboardReadText = null;
  const sandbox = {
    console,
    setTimeout,
    clearTimeout,
    setInterval: () => 1,
    clearInterval: () => {},
    requestAnimationFrame: (fn) => { fn(); return 1; },
    cancelAnimationFrame: () => {},
    URL,
    navigator: {
      clipboard: {
        readText: () => (clipboardReadText ? clipboardReadText() : Promise.reject(new Error('denied'))),
      },
    },
    getComputedStyle: () => ({ getPropertyValue: () => '' }),
    document: {
      currentScript: { nonce: 'n1', src: 'https://example.invalid/media/card-terminal.js' },
      hidden: false,
      body: { className: '' },
      head: makeNode('head'),
      documentElement: makeNode('html'),
      createElement: (tag) => makeNode(tag),
      querySelector: () => null,
      addEventListener: (ev, fn) => docListeners.set(ev, fn),
    },
    EntomaticaCore: {
      el: (tag, props = {}, ...kids) => {
        const n = makeNode(tag);
        if (props.cls) n.className = props.cls;
        if (props.text != null) n.textContent = props.text;
        if (props.hidden != null) n.hidden = props.hidden;
        if (props.style) Object.assign(n.style, props.style);
        if (props.data) Object.assign(n.dataset, props.data);
        if (props.on) for (const [k, v] of Object.entries(props.on)) n.addEventListener(k, v);
        n.append(...kids.flat(Infinity).filter(Boolean));
        return n;
      },
    },
    Terminal: class {
      constructor(opts) { this.options = { ...opts }; this.cols = 80; this.rows = 24; }
      loadAddon() {}
      onData(fn) { this._onData = fn; }
      attachCustomKeyEventHandler(fn) { keyHandler = fn; }
      open() {}
      reset() {}
      write(_d, cb) { if (cb) cb(); }
      resize(cols, rows) { this.cols = cols; this.rows = rows; }
      hasSelection() { return selectionText.length > 0; }
      getSelection() { return selectionText; }
      clearSelection() { clearCount += 1; selectionText = ''; }
      paste(text) { pasted.push(text); }
      focus() {}
      dispose() {}
    },
    FitAddon: { FitAddon: class { proposeDimensions() { return { cols: 80, rows: 24 }; } } },
  };
  sandbox.window = {
    addEventListener: (ev, fn) => {
      const list = winListeners.get(ev) || [];
      list.push(fn);
      winListeners.set(ev, list);
    },
  };
  sandbox.globalThis = sandbox;
  vm.runInNewContext(src, sandbox);

  const sent = [];
  const mgr = sandbox.window.createCardTerminals((type, payload) => sent.push({ type, ...payload }));
  mgr.view({ id: '7', n: 7, title: 'Task 7', attempt: 1, state: 'running' }, { height: 320 });
  assert.equal(typeof keyHandler, 'function');

  // Make terminal live via cardTermSize message.
  const openMsg = sent.find((m) => m.type === 'cardTermOpen');
  assert.ok(openMsg);
  const dispatchMsg = (data) => {
    for (const fn of winListeners.get('message') || []) fn({ data });
  };
  dispatchMsg({ type: 'cardTermSize', id: 7, gen: openMsg.gen, cols: 80, rows: 24 });

  const makeKey = (key, mods = {}) => {
    let prevented = false, stopped = false;
    return {
      ev: {
        type: 'keydown',
        key,
        ctrlKey: !!mods.ctrl,
        shiftKey: !!mods.shift,
        metaKey: !!mods.meta,
        altKey: !!mods.alt,
        preventDefault() { prevented = true; },
        stopPropagation() { stopped = true; },
      },
      get prevented() { return prevented; },
      get stopped() { return stopped; },
    };
  };

  // 1. Plain Ctrl+C without selection passes through to xterm (sends SIGINT).
  selectionText = '';
  const plainC = makeKey('c', { ctrl: true });
  assert.equal(keyHandler(plainC.ev), true);
  assert.equal(plainC.prevented, false);
  assert.equal(sent.filter((m) => m.type === 'copyText').length, 0);

  // 2. Ctrl+Shift+C without selection is swallowed AND prevented/stopped (never opens native OS terminal).
  const shiftCNoSel = makeKey('C', { ctrl: true, shift: true });
  assert.equal(keyHandler(shiftCNoSel.ev), false);
  assert.equal(shiftCNoSel.prevented, true);
  assert.equal(shiftCNoSel.stopped, true);
  assert.equal(sent.filter((m) => m.type === 'copyText').length, 0);

  // 3. Ctrl+C with selection copies, clears selection, and prevents/stops native Chromium copyHandler race.
  selectionText = 'hello linux';
  clearCount = 0;
  const ctrlCSel = makeKey('c', { ctrl: true });
  assert.equal(keyHandler(ctrlCSel.ev), false);
  assert.equal(ctrlCSel.prevented, true);
  assert.equal(ctrlCSel.stopped, true);
  assert.equal(clearCount, 1);
  assert.equal(sent.at(-1).type, 'copyText');
  assert.equal(sent.at(-1).text, 'hello linux');

  // 4. Ctrl+Shift+C with selection copies, clears selection, and prevents/stops propagation.
  selectionText = 'shift copied';
  clearCount = 0;
  const shiftCSel = makeKey('C', { ctrl: true, shift: true });
  assert.equal(keyHandler(shiftCSel.ev), false);
  assert.equal(shiftCSel.prevented, true);
  assert.equal(shiftCSel.stopped, true);
  assert.equal(clearCount, 1);
  assert.equal(sent.at(-1).type, 'copyText');
  assert.equal(sent.at(-1).text, 'shift copied');

  // 5. Selection > 1 MiB truncates copy, STILL prevents/stops, AND clears selection.
  selectionText = 'a'.repeat(1_000_050);
  clearCount = 0;
  const hugeCopy = makeKey('c', { ctrl: true });
  assert.equal(keyHandler(hugeCopy.ev), false);
  assert.equal(hugeCopy.prevented, true);
  assert.equal(hugeCopy.stopped, true);
  assert.equal(clearCount, 1);
  assert.equal(sent.at(-1).type, 'copyText');
  assert.equal(sent.at(-1).text.length, 1_000_000);

  // 6. Plain Ctrl+V passes through to xterm (for terminal apps like vim/bash).
  const plainV = makeKey('v', { ctrl: true });
  assert.equal(keyHandler(plainV.ev), true);
  assert.equal(plainV.prevented, false);
  assert.equal(sent.filter((m) => m.type === 'cardTerminalPaste').length, 0);

  // 7. Cmd+V returns false for native macOS paste without triggering cardTerminalPaste.
  const cmdV = makeKey('v', { meta: true });
  assert.equal(keyHandler(cmdV.ev), false);
  assert.equal(sent.filter((m) => m.type === 'cardTerminalPaste').length, 0);

  // 8. Ctrl+Shift+V prevents/stops and requests host clipboard paste; host reply pastes once.
  const shiftV = makeKey('V', { ctrl: true, shift: true });
  assert.equal(keyHandler(shiftV.ev), false);
  assert.equal(shiftV.prevented, true);
  assert.equal(shiftV.stopped, true);
  assert.deepEqual(sent.at(-1), { type: 'cardTerminalPaste', id: 7, gen: openMsg.gen });
  dispatchMsg({ type: 'cardTerminalPasted', id: 7, gen: openMsg.gen, text: 'pasted from host' });
  assert.deepEqual(pasted, ['pasted from host']);

  // Also accepts host reply when gen is omitted, and ignores mismatched gen.
  dispatchMsg({ type: 'cardTerminalPasted', id: 7, gen: openMsg.gen + 99, text: 'stale' });
  dispatchMsg({ type: 'cardTerminalPasted', id: 7, text: 'no-gen reply' });
  assert.deepEqual(pasted, ['pasted from host', 'no-gen reply']);

  // 9. Standalone fallback via navigator.clipboard.readText() works when no host replies, and ignores late host reply.
  clipboardReadText = async () => 'fallback text';
  const shiftV2 = makeKey('V', { ctrl: true, shift: true });
  assert.equal(keyHandler(shiftV2.ev), false);
  await new Promise((r) => setTimeout(r, 200));
  assert.deepEqual(pasted, ['pasted from host', 'no-gen reply', 'fallback text']);
  dispatchMsg({ type: 'cardTerminalPasted', id: 7, gen: openMsg.gen, text: 'late duplicate' });
  assert.deepEqual(pasted, ['pasted from host', 'no-gen reply', 'fallback text']);

  mgr.dispose();
});
