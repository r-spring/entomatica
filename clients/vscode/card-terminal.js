'use strict';
// F89: real terminal inside an open card of a held running task (Sidebar 0.6.18, engine 0.19.0).
// Runs `entomatica attach ID --frames --history N` over piped stdio (`S`/`H`/`O`/`X`/`I`/`R` frames).
// Adapted from r-spring/entomatical (src/cardTerminal.ts, development/entomatica at 1a7e7f0, GPL-3.0):
// 16 ms / 16 KiB output batching and webview message shapes. Changed: attaches via frames, no local pty.

const { EventEmitter } = require('events');
const { StringDecoder } = require('string_decoder');
const cp = require('child_process');
const { atLeast, clampInt, cliEnv, endChild, reason, setTimer } = require('./host-util');

const TAG = Object.freeze({ SIZE: 0x53, HISTORY: 0x48, OUTPUT: 0x4f, EXIT: 0x58, INPUT: 0x49, RESIZE: 0x52 });
const HEADER = 5, LARGEST_OUT = 8 << 20, LARGEST_IN = 64 << 20, INPUT_CHUNK = 64 << 10;
const NO_SIZE = 3, BATCH_MS = 16, BATCH_BYTES = 16 * 1024, FRAMES_SINCE = '0.19.0';
const STDERR_KEPT = 4096, MAX_SCROLLBACK = 100000, MAX_HISTORY = 10000;
const SESSION_EVENTS = [
  ['size', 'cardTermSize'], ['history', 'cardTermHistory'], ['output', 'cardTermData'],
  ['exit', 'cardTermExit'], ['fallback', 'cardTermFallback'], ['closed', 'cardTermClosed'],
];
const HANDLED_TYPES = new Set(['cardTermOpen', 'cardTermInput', 'cardTermResize', 'cardTermClose']);

const supportsFrames = (version) => atLeast(version, FRAMES_SINCE);
const taskId = (v) => {
  const n = typeof v === 'number' ? v : typeof v === 'string' && /^[1-9]\d{0,9}$/.test(v) ? Number(v) : NaN;
  return Number.isSafeInteger(n) && n > 0 && n <= 0xffffffff ? n : 0;
};

function encodeFrame(tag, payload) {
  const body = Buffer.isBuffer(payload) ? payload : Buffer.from(payload == null ? '' : String(payload), 'utf8');
  const head = Buffer.alloc(HEADER);
  head[0] = tag;
  head.writeUInt32LE(body.length, 1);
  return Buffer.concat([head, body]);
}

function sizeBytes(cols, rows) {
  const out = Buffer.alloc(4);
  out.writeUInt16LE(cols, 0);
  out.writeUInt16LE(rows, 2);
  return out;
}

const readSize = (p) => (p && p.length === 4 ? { cols: p.readUInt16LE(0), rows: p.readUInt16LE(2) } : null);

class FrameParser {
  constructor(largest = LARGEST_IN) {
    this.largest = largest;
    this.chunks = [];
    this.head = 0;
    this.offset = 0;
    this.buffered = 0;
    this.hdr = Buffer.allocUnsafe(HEADER);
  }
  peekHeader() {
    const first = this.chunks[this.head];
    if (first.length - this.offset >= HEADER) {
      return { tag: first[this.offset], size: first.readUInt32LE(this.offset + 1) };
    }
    let copied = 0, ci = this.head, off = this.offset;
    while (copied < HEADER) {
      const c = this.chunks[ci], take = Math.min(HEADER - copied, c.length - off);
      c.copy(this.hdr, copied, off, off + take);
      copied += take;
      ci += 1;
      off = 0;
    }
    return { tag: this.hdr[0], size: this.hdr.readUInt32LE(1) };
  }
  consume(n, dest) {
    let copied = 0;
    while (copied < n) {
      const c = this.chunks[this.head], avail = c.length - this.offset, take = Math.min(n - copied, avail);
      if (dest) c.copy(dest, copied, this.offset, this.offset + take);
      copied += take;
      this.offset += take;
      if (this.offset === c.length) { this.head += 1; this.offset = 0; }
    }
    this.buffered -= n;
    if (this.buffered === 0) { this.chunks.length = 0; this.head = 0; this.offset = 0; }
    else if (this.head >= 64) { this.chunks = this.chunks.slice(this.head); this.head = 0; }
  }
  push(chunk) {
    const buf = Buffer.isBuffer(chunk) ? chunk : Buffer.from(chunk);
    if (buf.length) { this.chunks.push(buf); this.buffered += buf.length; }
    const frames = [];
    while (this.buffered >= HEADER) {
      const { tag, size } = this.peekHeader();
      if (size > this.largest) throw new Error(`A frame of ${size} bytes is larger than ${this.largest}`);
      if (this.buffered < HEADER + size) break;
      this.consume(HEADER);
      const payload = Buffer.allocUnsafe(size);
      if (size > 0) this.consume(size, payload);
      frames.push({ tag, payload });
    }
    return frames;
  }
  get pending() { return this.buffered; }
}

function readSettings(config) {
  const get = (k, fb) => { try { const v = config?.get?.(k, fb); return v === undefined ? fb : v; } catch { return fb; } };
  const family = get('fontFamily', '');
  return {
    enabled: get('enabled', true) !== false,
    fontSize: clampInt(get('fontSize', 12), 6, 48, 12),
    fontFamily: typeof family === 'string' ? family.trim().slice(0, 200) : '',
    scrollback: clampInt(get('scrollback', 2000), 0, MAX_SCROLLBACK, 2000),
    height: clampInt(get('height', 320), 120, 2000, 320),
    cursorBlink: get('cursorBlink', false) === true,
  };
}

class CardTerminalSession extends EventEmitter {
  constructor({ cli, root, id, history = 0, spawn = cp.spawn, prefix = [], batchMs = BATCH_MS, batchBytes = BATCH_BYTES } = {}) {
    super();
    Object.assign(this, {
      cli, root, id: taskId(id), history: clampInt(history, 0, MAX_HISTORY, 0), spawnFn: spawn,
      prefix: Array.isArray(prefix) ? prefix.map(String) : [], batchMs, batchBytes,
      parser: new FrameParser(), decoder: new StringDecoder('utf8'),
      pending: '', pendingBytes: 0, timer: undefined, late: undefined, clearClose: undefined,
      sized: false, exited: false, closing: false, failed: false, ended: false, stderr: '', lastSize: '', child: undefined,
    });
  }

  args() { return [...this.prefix, ...(this.root ? ['--project', this.root] : []), 'attach', String(this.id), '--frames', '--history', String(this.history)]; }

  start() {
    if (!this.id) throw new Error('A card terminal needs a task number that is a positive whole number');
    if (!this.cli) throw new Error('The entomatica command was not found');
    const child = (this.child = this.spawnFn(this.cli, this.args(), { cwd: this.root || undefined, env: cliEnv(), windowsHide: true, stdio: ['pipe', 'pipe', 'pipe'] }));
    child.stdout.on('data', (c) => this.take(c));
    child.stderr.on('data', (c) => { this.stderr = (this.stderr + c.toString('utf8')).slice(-STDERR_KEPT); });
    child.stdin.on('error', () => {});
    child.on('error', (err) => this.finish(null, reason(err)));
    child.on('close', (code) => this.finish(code, ''));
    return this;
  }

  take(chunk) {
    if (this.ended || this.failed) return;
    let frames;
    try { frames = this.parser.push(chunk); } catch (err) {
      this.failed = true;
      this.stderr = (this.stderr + `\n${err.message}`).slice(-STDERR_KEPT);
      this.kill();
      this.finish(null, '');
      return;
    }
    for (const { tag, payload } of frames) {
      if (tag === TAG.SIZE) {
        const size = readSize(payload);
        if (!size) continue;
        this.flush(); this.sized = true;
        if (`${size.cols}x${size.rows}` !== this.lastSize) this.lastSize = '';
        this.emit('size', size);
      } else if (tag === TAG.HISTORY) { this.flush(); this.emit('history', payload.toString('utf8')); }
      else if (tag === TAG.OUTPUT) this.queue(payload);
      else if (tag === TAG.EXIT && payload.length === 4) { this.flush(true); this.exited = true; this.emit('exit', { code: payload.readInt32LE(0) }); }
    }
  }

  queue(payload) {
    this.pending += this.decoder.write(payload);
    this.pendingBytes += payload.length;
    if (this.pendingBytes >= this.batchBytes) return this.flush();
    if (!this.timer) this.timer = setTimer(() => this.flush(), this.batchMs);
  }

  flush(end = false) {
    clearTimeout(this.timer); this.timer = undefined;
    if (end) this.pending += this.decoder.end();
    const data = this.pending; this.pending = ''; this.pendingBytes = 0;
    if (data) this.emit('output', data);
  }

  write(tag, payload) {
    const s = this.child?.stdin;
    if (this.ended || !s || s.destroyed || s.writableEnded) return false;
    try { s.write(encodeFrame(tag, payload)); return true; } catch { return false; }
  }

  input(data) {
    const bytes = Buffer.isBuffer(data) ? data : Buffer.from(typeof data === 'string' ? data : '', 'utf8');
    if (!bytes.length) return false;
    for (let at = 0; at < bytes.length; at += INPUT_CHUNK) {
      if (!this.write(TAG.INPUT, bytes.subarray(at, Math.min(bytes.length, at + INPUT_CHUNK)))) return false;
    }
    return true;
  }

  resize(cols, rows) {
    if (!Number.isInteger(cols) || !Number.isInteger(rows) || cols < 2 || rows < 2 || cols > 1000 || rows > 1000) return false;
    const key = `${cols}x${rows}`;
    if (key === this.lastSize) return true;
    if (!this.write(TAG.RESIZE, sizeBytes(cols, rows))) return false;
    this.lastSize = key;
    return true;
  }

  close() {
    if (!this.child || this.ended || this.closing) return;
    this.closing = true;
    this.clearClose = endChild(this.child, 1500);
  }

  kill() { try { if (this.child && this.child.exitCode === null && !this.child.killed) this.child.kill(); } catch {} }

  finish(code, error) {
    if (this.ended) return;
    if (this.clearClose) { this.clearClose(); this.clearClose = undefined; }
    this.flush(true); this.ended = true;
    const said = (error || this.stderr).trim();
    if (!this.sized) {
      const old = code === NO_SIZE;
      this.emit('fallback', { code, old, reason: said || (old ? 'The session is held by a command from before 0.19.0, which does not give its size.' : 'The terminal could not attach to this session.') });
    } else this.emit('closed', { code, error: said });
  }
}

class CardTerminalHost {
  constructor({ cliPath, root, command, settings, spawn = cp.spawn, post } = {}) {
    Object.assign(this, {
      cliPath: cliPath || (() => ''), root: root || (() => ''), command: command || (() => ''),
      settings: settings || (() => readSettings(undefined)), spawn, post: post || ((w, m) => w.postMessage(m)), pages: new Map(),
    });
  }

  static handles(m) { return Boolean(m && typeof m.type === 'string' && HANDLED_TYPES.has(m.type)); }

  handle(message, webview) {
    if (!CardTerminalHost.handles(message)) return false;
    const id = taskId(message.id);
    if (!id) return true;
    const gen = Number.isSafeInteger(message.gen) ? message.gen : 0;
    const running = this.pages.get(webview)?.get(id), same = running && running.gen === gen;
    if (message.type === 'cardTermOpen') this.open(webview, id, gen);
    else if (message.type === 'cardTermInput' && same && typeof message.data === 'string' && message.data.length <= LARGEST_OUT / 4) running.session.input(message.data);
    else if (message.type === 'cardTermResize' && same) running.session.resize(message.cols, message.rows);
    else if (message.type === 'cardTermClose' && same) this.stop(webview, id);
    return true;
  }

  open(webview, id, gen) {
    this.stop(webview, id);
    const tell = (type, extra = {}) => { try { this.post(webview, { type, id, gen, ...extra }); } catch {} };
    const settings = this.settings() || {};
    if (settings.enabled === false) return tell('cardTermFallback', { reason: 'The terminal in a card is turned off in Settings.', old: false, code: null });
    if (!supportsFrames(this.command())) {
      return tell('cardTermFallback', { reason: 'The terminal in a card needs the entomatica command 0.19.0 or later.', old: true, code: null });
    }
    const session = new CardTerminalSession({ cli: this.cliPath(), root: this.root(), id, history: Math.min(settings.scrollback || 0, MAX_HISTORY), spawn: this.spawn });
    let sessions = this.pages.get(webview);
    if (!sessions) this.pages.set(webview, (sessions = new Map()));
    const entry = { gen, session };
    sessions.set(id, entry);
    for (const [ev, type] of SESSION_EVENTS) {
      session.on(ev, (what) => {
        if (sessions.get(id) !== entry) return;
        if (ev === 'fallback' || ev === 'closed') sessions.delete(id);
        tell(type, typeof what === 'string' ? { data: what } : what);
      });
    }
    try { session.start(); } catch (err) { sessions.delete(id); tell('cardTermFallback', { reason: err.message, old: false, code: null }); }
  }

  stop(webview, id) { const s = this.pages.get(webview), e = s?.get(id); if (e) { s.delete(id); e.session.close(); } }
  detach(webview) { const s = this.pages.get(webview); if (s) { this.pages.delete(webview); for (const { session } of s.values()) session.close(); } }
  liveChildren() {
    const out = [];
    for (const s of this.pages.values()) for (const { session } of s.values()) if (session.child && !session.ended) out.push(session.child);
    return out;
  }
  dispose() { for (const w of [...this.pages.keys()]) this.detach(w); }
}

module.exports = {
  TAG, NO_SIZE, BATCH_MS, BATCH_BYTES, FRAMES_SINCE, MAX_SCROLLBACK, MAX_HISTORY,
  atLeast, supportsFrames, taskId, encodeFrame, sizeBytes, readSize, FrameParser,
  readSettings, CardTerminalSession, CardTerminalHost,
};
