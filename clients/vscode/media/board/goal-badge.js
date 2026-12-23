// Entomatica board page, Codex goal badge: the label, elapsed time, token use and budget meter of a
// card's Codex goal (the standalone command's `codex.goal` fact), with an optional Pause/Resume
// button.
//
// Adapted from Robert's own Entomatical board (the reference snapshot in this repository, imported
// from r-spring/entomatical, branch development/entomatica, revision
// 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee, GNU GPL version 3 by its LICENSE file):
//   media/board/ui.js (cardGoal, goalLabel, goalProgress, about L276-299)
// Changed: packaged as a UMD module (`BoardGoalBadge` in the browser, CommonJS export in Node) with
// no dependencies. It reads the `codex.goal` fact directly rather than a card's codexGoal, so the
// card/thread match is the caller's. The text parts are pure helpers; the DOM is built with
// textContent and attributes only (never innerHTML) from a document handed in, so Node tests can
// pass a fake. Budget percent and exceeded state are computed here, the meter carries an
// aria-label, and the button calls onAction(control) instead of posting to the extension itself.
(function (root) {
  'use strict';

  const SEP = ' \u00B7 ';

  function goalLabel(status) {
    const s = typeof status === 'string' ? status : '';
    if (s === 'active') return 'Goal active';
    if (s === 'paused') return 'Goal paused';
    if (s === 'blocked' || s === 'stalled') return 'Goal blocked';
    if (s === 'complete') return 'Goal complete';
    if (/limited/i.test(s)) return 'Goal limited';
    return 'Goal unavailable';
  }

  const isResumable = (status) => status === 'paused' || status === 'blocked' || status === 'stalled';

  function elapsedText(sec) {
    if (typeof sec !== 'number' || !Number.isFinite(sec)) return '';
    const s = Math.max(0, Math.floor(sec));
    if (s < 60) return `${s}s`;
    if (s < 3600) return `${Math.floor(s / 60)}m`;
    return `${Math.floor(s / 3600)}h`;
  }

  const finite = (n) => typeof n === 'number' && Number.isFinite(n);
  const num = (n) => n.toLocaleString('en-US');

  function tokensText(used, budget) {
    if (!finite(used)) return '';
    return finite(budget) && budget > 0 ? `${num(used)} / ${num(budget)} tokens` : `${num(used)} tokens`;
  }

  function budgetPercent(used, budget) {
    if (!finite(budget) || budget <= 0 || !finite(used)) return null;
    return Math.min(100, Math.max(0, Math.round((used / budget) * 100)));
  }

  const validGoal = (goal) => !!goal && typeof goal === 'object' && typeof goal.status === 'string';

  // Parses a task's `codex.goal` fact (JSON string or already-parsed object), returning a valid
  // goal snapshot or null.
  function parseGoalFact(raw) {
    if (!raw) return null;
    if (typeof raw === 'string') {
      const t = raw.trim();
      if (!t || t === 'null') return null;
      try {
        const parsed = JSON.parse(t);
        return validGoal(parsed) ? parsed : null;
      } catch {
        return null;
      }
    }
    return validGoal(raw) ? raw : null;
  }

  function goalInfo(goal) {
    if (!validGoal(goal)) return null;
    const label = goalLabel(goal.status);
    const elapsed = elapsedText(goal.timeUsedSeconds);
    const tokens = tokensText(goal.tokensUsed, goal.tokenBudget);
    let percent = budgetPercent(goal.tokensUsed, goal.tokenBudget);
    if (percent === null && finite(goal.budgetPercent)) percent = Math.min(100, Math.max(0, Math.round(goal.budgetPercent)));
    const exceeded = goal.budgetExceeded === true
      || (finite(goal.tokenBudget) && goal.tokenBudget > 0 && finite(goal.tokensUsed) && goal.tokensUsed >= goal.tokenBudget);
    const info = [label, elapsed, tokens].filter(Boolean).join(SEP);
    const objective = typeof goal.objective === 'string' ? goal.objective : '';
    const control = goal.status === 'active' ? 'pauseGoal' : isResumable(goal.status) ? 'resumeGoal' : null;
    return {
      label,
      phase: goal.status.toLowerCase(),
      elapsed,
      tokens,
      percent,
      exceeded,
      info,
      title: objective ? `${info}\n${objective}` : info,
      control,
    };
  }

  // Builds span.goal-mark for a goal, or null. Text goes in through textContent only.
  function renderGoalBadge(goal, opts) {
    const o = opts || {};
    const doc = o.doc || (typeof document !== 'undefined' ? document : null);
    const g = goalInfo(goal);
    if (!g || !doc) return null;
    const mark = doc.createElement('span');
    mark.className = 'goal-mark' + (g.exceeded ? ' goal-exceeded' : '');
    mark.setAttribute('data-phase', g.phase);
    if (g.exceeded) mark.setAttribute('data-exceeded', 'true');
    mark.setAttribute('aria-label', g.info);
    mark.title = g.title;

    let meter = null;
    if (finite(goal.tokenBudget) && goal.tokenBudget > 0 && finite(goal.tokensUsed)) {
      meter = doc.createElement('meter');
      meter.className = 'goal-meter';
      meter.setAttribute('min', '0');
      meter.setAttribute('max', String(goal.tokenBudget));
      meter.setAttribute('value', String(Math.min(goal.tokensUsed, goal.tokenBudget)));
      meter.setAttribute('aria-label', `${g.tokens}${g.percent !== null ? ` (${g.percent}%)` : ''}`);
      meter.title = g.tokens;
    }

    const text = doc.createElement('span');
    text.className = 'goal-text';
    text.textContent = o.compact ? (meter ? '' : g.elapsed || g.label) : g.info;
    if (text.textContent) mark.appendChild(text);
    if (meter) mark.appendChild(meter);

    if (o.controls === true && g.control) {
      const button = doc.createElement('button');
      button.className = 'goal-control';
      button.setAttribute('type', 'button');
      const name = g.control === 'pauseGoal' ? 'Pause goal' : 'Resume goal';
      button.textContent = g.control === 'pauseGoal' ? 'Pause' : 'Resume';
      button.setAttribute('aria-label', name);
      button.title = name;
      button.setAttribute('data-action', g.control);
      const control = g.control;
      button.addEventListener('click', (e) => {
        if (e && typeof e.stopPropagation === 'function') e.stopPropagation();
        if (typeof o.onAction === 'function') o.onAction(control);
      });
      mark.appendChild(button);
    }
    return mark;
  }

  const api = { goalLabel, isResumable, elapsedText, tokensText, budgetPercent, parseGoalFact, goalInfo, renderGoalBadge };

  if (typeof module === 'object' && module.exports) module.exports = api;
  else root.BoardGoalBadge = api;
})(typeof globalThis !== 'undefined' ? globalThis : this);
