// Entomatica board page, Codex goal badge (`codex.goal` fact): label, elapsed time, budget meter & Pause/Resume.
// Adapted from r-spring/entomatical (development/entomatica at 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee,
// GNU GPL version 3): media/board/ui.js (cardGoal, goalLabel, goalProgress).
(function (root) {
  'use strict';
  const LABELS = { active: 'Goal active', paused: 'Goal paused', blocked: 'Goal blocked', stalled: 'Goal blocked', complete: 'Goal complete' };
  const finite = (n) => typeof n === 'number' && Number.isFinite(n);
  const num = (n) => n.toLocaleString('en-US');
  const validGoal = (g) => !!g && typeof g === 'object' && typeof g.status === 'string';
  const goalLabel = (s) => LABELS[s] || (/limited/i.test(String(s || '')) ? 'Goal limited' : 'Goal unavailable');
  const isResumable = (s) => s === 'paused' || s === 'blocked' || s === 'stalled';
  const elapsedText = (sec) => { if (!finite(sec)) return ''; const s = Math.max(0, Math.floor(sec)); return s < 60 ? `${s}s` : s < 3600 ? `${Math.floor(s / 60)}m` : `${Math.floor(s / 3600)}h`; };
  const tokensText = (u, b) => (!finite(u) ? '' : finite(b) && b > 0 ? `${num(u)} / ${num(b)} tokens` : `${num(u)} tokens`);
  const budgetPercent = (u, b) => (!finite(b) || b <= 0 || !finite(u) ? null : Math.min(100, Math.max(0, Math.round((u / b) * 100))));
  const makeEl = (tag, props, ...kids) => {
    if (root.EntomaticaCore?.el) return root.EntomaticaCore.el(tag, props, ...kids);
    const { doc, cls, text, title, attr, on } = props || {}, e = doc.createElement(tag);
    if (cls) e.className = cls; if (text != null) e.textContent = String(text); if (title) e.title = title;
    if (attr) for (const [k, v] of Object.entries(attr)) if (v != null && v !== false) e.setAttribute(k, String(v));
    if (on) for (const [ev, fn] of Object.entries(on)) if (fn) e.addEventListener(ev, fn);
    for (const c of kids.flat(Infinity)) if (c) e.appendChild(c);
    return e;
  };
  function parseGoalFact(raw) {
    if (!raw) return null;
    if (typeof raw !== 'string') return validGoal(raw) ? raw : null;
    const t = raw.trim();
    if (!t || t === 'null') return null;
    try { const p = JSON.parse(t); return validGoal(p) ? p : null; } catch { return null; }
  }
  function goalInfo(goal) {
    if (!validGoal(goal)) return null;
    const label = goalLabel(goal.status), elapsed = elapsedText(goal.timeUsedSeconds), tokens = tokensText(goal.tokensUsed, goal.tokenBudget);
    const pct = budgetPercent(goal.tokensUsed, goal.tokenBudget);
    const percent = pct !== null ? pct : finite(goal.budgetPercent) ? Math.min(100, Math.max(0, Math.round(goal.budgetPercent))) : null;
    const exceeded = goal.budgetExceeded === true || (finite(goal.tokenBudget) && goal.tokenBudget > 0 && finite(goal.tokensUsed) && goal.tokensUsed >= goal.tokenBudget);
    const info = [label, elapsed, tokens].filter(Boolean).join(' \u00B7 '), objective = typeof goal.objective === 'string' ? goal.objective : '';
    const control = goal.status === 'active' ? 'pauseGoal' : isResumable(goal.status) ? 'resumeGoal' : null;
    return { label, phase: goal.status.toLowerCase(), elapsed, tokens, percent, exceeded, info, title: objective ? `${info}\n${objective}` : info, control };
  }
  function renderGoalBadge(goal, opts) {
    const o = opts || {}, doc = o.doc || (typeof document !== 'undefined' ? document : null), g = goalInfo(goal);
    if (!g || !doc) return null;
    const meter = finite(goal.tokenBudget) && goal.tokenBudget > 0 && finite(goal.tokensUsed) ? makeEl('meter', {
      doc, cls: 'goal-meter', title: g.tokens,
      attr: { min: '0', max: String(goal.tokenBudget), value: String(Math.min(goal.tokensUsed, goal.tokenBudget)), 'aria-label': `${g.tokens}${g.percent !== null ? ` (${g.percent}%)` : ''}` },
    }) : null;
    const labelText = o.compact ? (meter ? '' : g.elapsed || g.label) : g.info, btnName = g.control === 'pauseGoal' ? 'Pause goal' : 'Resume goal';
    const btn = o.controls === true && g.control ? makeEl('button', {
      doc, cls: 'goal-control', text: g.control === 'pauseGoal' ? 'Pause' : 'Resume', title: btnName,
      attr: { type: 'button', 'aria-label': btnName, 'data-action': g.control }, on: { click: (e) => { e?.stopPropagation?.(); o.onAction?.(g.control); } },
    }) : null;
    return makeEl('span', { doc, cls: `goal-mark${g.exceeded ? ' goal-exceeded' : ''}`, title: g.title, attr: { 'data-phase': g.phase, ...(g.exceeded ? { 'data-exceeded': 'true' } : {}), 'aria-label': g.info } },
      labelText ? makeEl('span', { doc, cls: 'goal-text', text: labelText }) : null, meter, btn);
  }
  const api = { goalLabel, isResumable, elapsedText, tokensText, budgetPercent, parseGoalFact, goalInfo, renderGoalBadge };
  if (typeof module === 'object' && module.exports) module.exports = api;
  else root.BoardGoalBadge = api;
})(typeof globalThis !== 'undefined' ? globalThis : this);
