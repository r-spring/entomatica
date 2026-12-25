'use strict';
// Host polish helper for the Entomatica sidebar: timings in the Output channel (F145).
// Adapted from r-spring/entomatical (src/extension.ts, development/entomatica at
// 1a7e7f0, GPL-3.0). Zero deps; timing lines never carry prompts, tokens, or secrets.

// eslint-disable-next-line no-control-regex
const CONTROL = /[\u0000-\u001f\u007f-\u009f\u2028\u2029]+/g;
const clean = (v, limit) => { const s = String(v ?? '').replace(CONTROL, ' ').replace(/\s+/g, ' ').trim(); return s.length > limit ? s.slice(0, limit - 1) + '\u2026' : s; };
const defaultNow = () => (typeof performance !== 'undefined' && typeof performance?.now === 'function' ? performance.now() : Date.now());

function formatTimingLine(op, id, ms, extra) {
  const name = clean(op, 60) || 'operation';
  const idText = id === undefined || id === null || id === '' ? '' : ` #${clean(id, 40)}`;
  const n = Number(ms), elapsed = Number.isFinite(n) && n >= 0 ? Math.round(n) : 0, note = clean(extra, 80);
  return `[timing] ${name}${idText}: ${elapsed} ms${note ? ' ' + note : ''}`;
}

async function measureTiming(outputChannel, op, id, fn, nowFn) {
  const now = typeof nowFn === 'function' ? nowFn : defaultNow, start = now();
  let failed = false;
  try { return await fn(); } catch (err) { failed = true; throw err; } finally {
    let elapsed = 0;
    try { elapsed = now() - start; } catch { elapsed = 0; }
    try { outputChannel?.appendLine?.(formatTimingLine(op, id, elapsed, failed ? '(failed)' : '')); } catch {}
  }
}

module.exports = { formatTimingLine, measureTiming };
