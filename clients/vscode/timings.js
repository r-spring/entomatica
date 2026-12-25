'use strict';
// Host polish helper for the Entomatica sidebar: timings in the Output channel (F145).
//
// Adapted from Robert's own Entomatical board (the reference snapshot in this repository, imported
// from r-spring/entomatical development/entomatica at 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee,
// GNU GPL version 3 by its LICENSE file):
//   src/extension.ts
// Changed: written as a small CommonJS module with no dependencies so it can be tested without a
// VS Code host; the timing line is new to this project and never carries prompts or tokens.
// This file is GPLv3, as the source it adapts.

// Control characters (newlines included) are turned into spaces so a line stays one line.
// eslint-disable-next-line no-control-regex
const CONTROL = /[\u0000-\u001f\u007f-\u009f\u2028\u2029]+/g;

function clean(value, limit) {
  const text = String(value === undefined || value === null ? '' : value).replace(CONTROL, ' ').replace(/\s+/g, ' ').trim();
  return text.length > limit ? text.slice(0, limit - 1) + '\u2026' : text;
}

// One line for the Output channel, e.g. "[timing] show #7: 14 ms". Only the operation name, the
// task id, the elapsed time and a short note are printed: never a prompt, a token or a secret.
function formatTimingLine(op, id, ms, extra) {
  const name = clean(op, 60) || 'operation';
  const idText = id === undefined || id === null || id === '' ? '' : ` #${clean(id, 40)}`;
  const n = Number(ms);
  const elapsed = Number.isFinite(n) && n >= 0 ? Math.round(n) : 0;
  const note = clean(extra, 80);
  return `[timing] ${name}${idText}: ${elapsed} ms${note ? ' ' + note : ''}`;
}

function defaultNow() {
  if (typeof performance !== 'undefined' && performance && typeof performance.now === 'function') return performance.now();
  return Date.now();
}

function appendSafely(outputChannel, line) {
  try {
    if (outputChannel && typeof outputChannel.appendLine === 'function') outputChannel.appendLine(line);
  } catch {
    // A closed or broken channel never breaks the operation it was timing.
  }
}

// Runs fn, then writes how long it took. A throw is noted as "(failed)" and rethrown unchanged.
async function measureTiming(outputChannel, op, id, fn, nowFn) {
  const now = typeof nowFn === 'function' ? nowFn : defaultNow;
  const start = now();
  let failed = false;
  try {
    return await fn();
  } catch (err) {
    failed = true;
    throw err;
  } finally {
    let elapsed = 0;
    try { elapsed = now() - start; } catch { elapsed = 0; }
    appendSafely(outputChannel, formatTimingLine(op, id, elapsed, failed ? '(failed)' : ''));
  }
}

module.exports = {
  formatTimingLine,
  measureTiming,
};
