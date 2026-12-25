'use strict';
// F89: a real terminal inside the open card of a held running task (Sidebar 0.6.18, engine 0.19.0).
// The editor's half: it runs `entomatica attach ID --frames --history N` with piped input and
// output, reads the frames the command writes (src/attach.rs `frames`, src/wire.rs: one tag byte, a
// u32 little-endian length, the payload; out `S` size, `H` history, `O` output, `X` exit code; in
// `I` keys, `R` size as two u16 little-endian) and passes them to the board page.
//
// Adapted from the original app's card terminal host (src/cardTerminal.ts,
// r-spring/entomatical development/entomatica at 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee, GNU GPL
// version 3 by its LICENSE file): the output batching (16 ms or 16 KiB, DATA_BATCH_MS and
// DATA_BATCH_BYTES there) and the shape of the messages to the page. Changed: there is no pty and no
// headless xterm here. The session belongs to the command that holds it; this file only attaches to
// it, and closing the attach leaves the session running. Frames replace the original's IPC.

const { EventEmitter } = require('events');
const { StringDecoder } = require('string_decoder');
const cp = require('child_process');

const TAG = Object.freeze({ SIZE: 0x53, HISTORY: 0x48, OUTPUT: 0x4f, EXIT: 0x58, INPUT: 0x49, RESIZE: 0x52 });
const HEADER = 5;
// The command refuses a frame larger than 8 MiB from its client (wire.rs LARGEST). History it
// sends may be larger than one screen, so frames from it are allowed up to 64 MiB.
const LARGEST_OUT = 8 << 20;
const LARGEST_IN = 64 << 20;
const INPUT_CHUNK = 64 << 10;
// `attach ID --frames` ends with this when the session's holder is from before 0.19.0 (attach.rs NO_SIZE).
const NO_SIZE = 3;
const BATCH_MS = 16;
const BATCH_BYTES = 16 * 1024;
const FRAMES_SINCE = '0.19.0';
const STDERR_KEPT = 4096;
// entomatica.cardTerminal.scrollback keeps up to MAX_SCROLLBACK lines in xterm; initial attach
// fetches at most MAX_HISTORY scrolled-off lines via `attach --history`.
const MAX_SCROLLBACK = 100000;
const MAX_HISTORY = 10000;

function parts(version) {
  return String(version || '')
    .replace(/^v/, '')
    .split(/[.-]/)
    .slice(0, 3)
    .map((n) => parseInt(n, 10) || 0);
}

function atLeast(version, least) {
  if (!version) return false;
  const have = parts(version);
  const want = parts(least);
  for (let i = 0; i < 3; i++) {
    if ((have[i] || 0) !== (want[i] || 0)) return (have[i] || 0) > (want[i] || 0);
  }
  return true;
}

const supportsFrames = (version) => atLeast(version, FRAMES_SINCE);

// A task's number, as the page or a setting gives it: a positive whole number, or nothing.
function taskId(value) {
  const n = typeof value === 'number' ? value : typeof value === 'string' && /^[1-9]\d{0,9}$/.test(value) ? Number(value) : NaN;
  return Number.isSafeInteger(n) && n > 0 && n <= 0xffffffff ? n : 0;
}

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

function readSize(payload) {
  return payload && payload.length === 4 ? { cols: payload.readUInt16LE(0), rows: payload.readUInt16LE(2) } : null;
}

// Frames from a stream that arrives in pieces of any size: a header or a payload may be split
// across reads, and one read may hold many frames.
class FrameParser {
  constructor(largest = LARGEST_IN) {
    this.largest = largest;
    this.buffer = Buffer.alloc(0);
  }

  push(chunk) {
    this.buffer = this.buffer.length ? Buffer.concat([this.buffer, chunk]) : Buffer.from(chunk);
    const frames = [];
    while (this.buffer.length >= HEADER) {
      const size = this.buffer.readUInt32LE(1);
      if (size > this.largest) throw new Error(`A frame of ${size} bytes is larger than ${this.largest}`);
      if (this.buffer.length < HEADER + size) break;
      frames.push({ tag: this.buffer[0], payload: Buffer.from(this.buffer.subarray(HEADER, HEADER + size)) });
      this.buffer = this.buffer.subarray(HEADER + size);
    }
    return frames;
  }

  get pending() {
    return this.buffer.length;
  }
}

const clampInt = (value, least, most, fallback) => {
  const n = Number(value);
  return Number.isFinite(n) ? Math.max(least, Math.min(most, Math.round(n))) : fallback;
};

// entomatica.cardTerminal.* from the editor's settings, each checked and kept in range.
function readSettings(config) {
  const get = (key, fallback) => {
    try {
      const value = config && typeof config.get === 'function' ? config.get(key, fallback) : fallback;
      return value === undefined ? fallback : value;
    } catch {
      return fallback;
    }
  };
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

// One attach: the command's process, the frames both ways, and what it said when it ended.
// Events: size {cols, rows}, history string, output string (batched), exit {code},
// fallback {reason, old, code} when it ended before giving a size, closed {code, error} after.
class CardTerminalSession extends EventEmitter {
  constructor({ cli, root, id, history = 0, spawn = cp.spawn, prefix = [], batchMs = BATCH_MS, batchBytes = BATCH_BYTES } = {}) {
    super();
    this.cli = cli;
    this.root = root;
    this.id = taskId(id);
    this.history = clampInt(history, 0, MAX_HISTORY, 0);
    this.spawnFn = spawn;
    this.prefix = Array.isArray(prefix) ? prefix.map(String) : [];
    this.batchMs = batchMs;
    this.batchBytes = batchBytes;
    this.parser = new FrameParser();
    this.decoder = new StringDecoder('utf8');
    this.pending = '';
    this.pendingBytes = 0;
    this.timer = undefined;
    this.late = undefined;
    this.sized = false;
    this.exited = false;
    this.closing = false;
    this.failed = false;
    this.ended = false;
    this.stderr = '';
    this.lastSize = '';
    this.child = undefined;
  }

  args() {
    return [...this.prefix, ...(this.root ? ['--project', this.root] : []), 'attach', String(this.id), '--frames', '--history', String(this.history)];
  }

  start() {
    if (!this.id) throw new Error('A card terminal needs a task number that is a positive whole number');
    if (!this.cli) throw new Error('The entomatica command was not found');
    // Piped, with no window of its own: never DETACHED_PROCESS, so no console is left behind.
    const child = this.spawnFn(this.cli, this.args(), { cwd: this.root || undefined, windowsHide: true, stdio: ['pipe', 'pipe', 'pipe'] });
    this.child = child;
    child.stdout.on('data', (chunk) => this.take(chunk));
    child.stderr.on('data', (chunk) => {
      this.stderr = (this.stderr + chunk.toString('utf8')).slice(-STDERR_KEPT);
    });
    child.stdin.on('error', () => {});
    child.on('error', (error) => this.finish(null, error && error.message ? error.message : String(error)));
    child.on('close', (code) => this.finish(code, ''));
    return this;
  }

  take(chunk) {
    if (this.ended || this.failed) return;
    let frames;
    try {
      frames = this.parser.push(chunk);
    } catch (error) {
      this.failed = true;
      this.stderr = (this.stderr + `\n${error.message}`).slice(-STDERR_KEPT);
      this.kill();
      this.finish(null, '');
      return;
    }
    for (const { tag, payload } of frames) {
      if (tag === TAG.SIZE) {
        const size = readSize(payload);
        if (!size) continue;
        this.flush();
        this.sized = true;
        // Another terminal changed it: the size asked for last is no longer the session's.
        if (`${size.cols}x${size.rows}` !== this.lastSize) this.lastSize = '';
        this.emit('size', size);
      } else if (tag === TAG.HISTORY) {
        this.flush();
        this.emit('history', payload.toString('utf8'));
      } else if (tag === TAG.OUTPUT) {
        this.queue(payload);
      } else if (tag === TAG.EXIT && payload.length === 4) {
        this.flush(true);
        this.exited = true;
        this.emit('exit', { code: payload.readInt32LE(0) });
      }
      // Any other tag is passed over, as the command does.
    }
  }

  queue(payload) {
    this.pending += this.decoder.write(payload);
    this.pendingBytes += payload.length;
    if (this.pendingBytes >= this.batchBytes) return this.flush();
    if (!this.timer) {
      this.timer = setTimeout(() => this.flush(), this.batchMs);
      if (this.timer.unref) this.timer.unref();
    }
    return undefined;
  }

  flush(end = false) {
    clearTimeout(this.timer);
    this.timer = undefined;
    if (end) this.pending += this.decoder.end();
    const data = this.pending;
    this.pending = '';
    this.pendingBytes = 0;
    if (data) this.emit('output', data);
  }

  write(tag, payload) {
    const child = this.child;
    if (this.ended || !child || !child.stdin || child.stdin.destroyed || child.stdin.writableEnded) return false;
    try {
      child.stdin.write(encodeFrame(tag, payload));
      return true;
    } catch {
      return false;
    }
  }

  // Keys from the page: raw bytes for the session's terminal, sent in pieces the command accepts.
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

  // Leave: closing the command's input ends the attach and leaves the session running. One that
  // does not end by itself is ended, so that nothing outlives the card.
  close() {
    const child = this.child;
    if (!child || this.ended || this.closing) return;
    this.closing = true;
    this.late = setTimeout(() => this.kill(), 1500);
    if (this.late.unref) this.late.unref();
    try {
      child.stdin.end();
    } catch {
      clearTimeout(this.late);
      this.late = undefined;
      this.kill();
    }
  }

  kill() {
    try {
      if (this.child && this.child.exitCode === null && !this.child.killed) this.child.kill();
    } catch {
      // already gone
    }
  }

  finish(code, error) {
    if (this.ended) return;
    clearTimeout(this.late);
    this.late = undefined;
    this.flush(true);
    this.ended = true;
    const said = (error || this.stderr).trim();
    if (!this.sized) {
      const old = code === NO_SIZE;
      this.emit('fallback', {
        code,
        old,
        reason: said || (old ? 'The session is held by a command from before 0.19.0, which does not give its size.' : 'The terminal could not attach to this session.'),
      });
    } else this.emit('closed', { code, error: said });
  }
}

// The editor's side for every board page: one attach per page and task, started and stopped by
// the page. Messages in: cardTermOpen {id, gen}, cardTermInput {id, gen, data}, cardTermResize
// {id, gen, cols, rows}, cardTermClose {id, gen}. Out, each with id and gen: cardTermSize,
// cardTermHistory, cardTermData, cardTermExit, cardTermFallback, cardTermClosed.
class CardTerminalHost {
  constructor({ cliPath, root, command, settings, spawn = cp.spawn, post } = {}) {
    this.cliPath = cliPath || (() => '');
    this.root = root || (() => '');
    this.command = command || (() => '');
    this.settings = settings || (() => readSettings(undefined));
    this.spawn = spawn;
    this.post = post || ((webview, message) => webview.postMessage(message));
    this.pages = new Map();
  }

  static handles(message) {
    return !!message && typeof message.type === 'string' && message.type.startsWith('cardTerm');
  }

  handle(message, webview) {
    if (!CardTerminalHost.handles(message)) return false;
    const id = taskId(message.id);
    const gen = Number.isSafeInteger(message.gen) ? message.gen : 0;
    if (!id) return true;
    const sessions = this.pages.get(webview);
    const running = sessions && sessions.get(id);
    switch (message.type) {
      case 'cardTermOpen':
        this.open(webview, id, gen);
        break;
      case 'cardTermInput':
        if (running && running.gen === gen && typeof message.data === 'string' && message.data.length <= LARGEST_OUT / 4) running.session.input(message.data);
        break;
      case 'cardTermResize':
        if (running && running.gen === gen) running.session.resize(message.cols, message.rows);
        break;
      case 'cardTermClose':
        if (running && running.gen === gen) this.stop(webview, id);
        break;
      default:
        break;
    }
    return true;
  }

  open(webview, id, gen) {
    this.stop(webview, id);
    const tell = (type, extra = {}) => {
      try {
        this.post(webview, { type, id, gen, ...extra });
      } catch {
        // the page has gone
      }
    };
    const settings = this.settings() || {};
    if (settings.enabled === false || !supportsFrames(this.command())) {
      tell('cardTermFallback', { reason: 'The terminal in a card needs the entomatica command 0.19.0 or later.', old: true, code: null });
      return;
    }
    const session = new CardTerminalSession({ cli: this.cliPath(), root: this.root(), id, history: Math.min(settings.scrollback || 0, MAX_HISTORY), spawn: this.spawn });
    let sessions = this.pages.get(webview);
    if (!sessions) this.pages.set(webview, (sessions = new Map()));
    const entry = { gen, session };
    sessions.set(id, entry);
    // Only the attach the page has now is heard. A page that reloads counts from 1 again, so an
    // older attach that is still ending could not be told apart there.
    const hear = (event, type) => session.on(event, (what) => {
      if (sessions.get(id) !== entry) return;
      if (event === 'fallback' || event === 'closed') sessions.delete(id);
      tell(type, typeof what === 'string' ? { data: what } : what);
    });
    hear('size', 'cardTermSize');
    hear('history', 'cardTermHistory');
    hear('output', 'cardTermData');
    hear('exit', 'cardTermExit');
    hear('fallback', 'cardTermFallback');
    hear('closed', 'cardTermClosed');
    try {
      session.start();
    } catch (error) {
      sessions.delete(id);
      tell('cardTermFallback', { reason: error.message, old: false, code: null });
    }
  }

  stop(webview, id) {
    const sessions = this.pages.get(webview);
    const entry = sessions && sessions.get(id);
    if (!entry) return;
    sessions.delete(id);
    entry.session.close();
  }

  // A page that has gone: every attach it had is left, and its sessions keep running.
  detach(webview) {
    const sessions = this.pages.get(webview);
    if (!sessions) return;
    this.pages.delete(webview);
    for (const { session } of sessions.values()) session.close();
  }

  dispose() {
    for (const webview of [...this.pages.keys()]) this.detach(webview);
  }
}

module.exports = {
  TAG,
  NO_SIZE,
  BATCH_MS,
  BATCH_BYTES,
  FRAMES_SINCE,
  MAX_SCROLLBACK,
  MAX_HISTORY,
  atLeast,
  supportsFrames,
  taskId,
  encodeFrame,
  sizeBytes,
  readSize,
  FrameParser,
  readSettings,
  CardTerminalSession,
  CardTerminalHost,
};
