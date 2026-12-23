// Entomatica board page, card badges & compact card helpers:
//   - F143: short session ID & formatted session label above card title
//   - F13 / F211: compact sub-agent chips with tone-styled state pills & step counts
//   - F204 / F225: context usage meter with normal/warm/hot cue, click-only Handoff & switch,
//     and passive 5-minute prompt-cache warmth chip
//   - F172: time-sliced activity intensity strip and child-lane status chips
//   - F12: subtle live-streaming partial reply preview line
//   - F120: pure canCloseLanded(task) predicate
//   - F130: EXTRA_CARD_PART_DEFS metadata for additional card sections
//
// Adapted from Robert's own Entomatical board (the reference snapshot in this repository, imported
// from r-spring/entomatical, branch development/entomatica, revision
// 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee, GNU GPL version 3 (GPLv3) by its LICENSE file):
//   media/board/card.js       (session-label, subagentActivity, activityView,
//                                                    ctx-warm/ctx-hot & Handoff & switch,
//                                                    cardCacheWarmth, replyView partial reply)
//   media/board/card-parts.js (card-part definitions, landed close guards)
//   media/board/ui.js         (sessionShort)
// Changed: packaged as a standalone zero-dependency UMD module (`BoardCardBadges` in the browser,
// CommonJS export in Node). All DOM nodes are constructed exclusively with `doc.createElement`,
// `textContent`, and `setAttribute` (no raw HTML injection). Every renderer accepts an optional
// `{ doc }` so Node tests can pass a minimal fake document.
(function (root) {
  'use strict';

  const SEP = ' \u00B7 ';
  const CACHE_WARMTH_WINDOW_MS = 5 * 60_000;
  const DEFAULT_CACHE_WARMTH_TITLE = 'Prompt cache is likely still warm for a quick follow-up (~5 min window). Passive time estimate only.';
  const HANDOFF_TOOLTIP = 'Context is getting full. Write a handoff doc and continue in a fresh session.';
  const PARTIAL_REPLY_TITLE = 'Partial reply; the turn has not completed.';
  const DEFAULT_PARTIAL_MAX_LENGTH = 600;
  const ACTIVE_SESSION_STATES = new Set(['running', 'starting', 'interrupted']);

  // F130: Additional open-card part definitions extending CARD_PART_DEFS.
  const EXTRA_CARD_PART_DEFS = Object.freeze([
    Object.freeze({
      key: 'subagents',
      label: 'Sub-agents',
      description: 'Native and delegated sub-agents spawned by this session, with their state and step counts',
    }),
    Object.freeze({
      key: 'goal',
      label: 'Goal',
      description: 'Codex goal status, elapsed time, token budget meter and pause/resume controls',
    }),
    Object.freeze({
      key: 'run',
      label: 'Governed run',
      description: 'Governed run status, cap usage, readiness checks and milestone council judgments',
    }),
    Object.freeze({
      key: 'activityStrip',
      label: 'Activity strip',
      description: 'Time-sliced activity intensity bars, context warmth and child-lane status chips',
    }),
  ]);

  function resolveDoc(opts) {
    if (opts && opts.doc) return opts.doc;
    return typeof document !== 'undefined' ? document : null;
  }

  function setTitle(el, text) {
    if (!text) return;
    el.setAttribute('title', text);
    try { el.title = text; } catch (_) { /* ignore read-only fake DOMs */ }
  }

  function makeEl(doc, tag, className, attrs) {
    const el = doc.createElement(tag);
    if (className) el.className = className;
    if (attrs) {
      for (const [key, val] of Object.entries(attrs)) {
        if (val === undefined || val === null || val === false) continue;
        if (key === 'title') {
          setTitle(el, String(val));
        } else if (key === 'textContent') {
          el.textContent = String(val);
        } else {
          el.setAttribute(key, String(val));
        }
      }
    }
    return el;
  }

  function cleanStr(value) {
    if (value === null || value === undefined) return '';
    return String(value).trim();
  }

  // ---- F143: Short session ID and formatted session label ------------------------------------

  /**
   * Returns a crisp 6-character short session ID (first 6 alphanumeric characters after trimming).
   * Returns an empty string when missing or when no alphanumeric characters remain.
   */
  function shortSessionId(id) {
    if (id === null || id === undefined) return '';
    const trimmed = String(id).trim();
    if (!trimmed) return '';
    const alnum = trimmed.replace(/[^a-zA-Z0-9]/g, '');
    return alnum.slice(0, 6);
  }

  /**
   * Formats the open-card session label as `{ text, title }`, e.g.
   * `{ text: "Claude Opus 5.5 · abc123", title: "abc123-full-id" }`.
   * Omits missing parts cleanly and avoids repeating the provider prefix when `modelName`
   * already starts with `providerLabel`.
   */
  function formatSessionLabel(providerLabel, modelName, sessionId) {
    const provider = cleanStr(providerLabel);
    const model = cleanStr(modelName);
    const fullId = cleanStr(sessionId);
    const shortId = shortSessionId(fullId);

    let agent = '';
    if (provider && model) {
      const pLow = provider.toLowerCase();
      const mLow = model.toLowerCase();
      agent = (mLow === pLow || mLow.startsWith(pLow + ' ')) ? model : `${provider} ${model}`;
    } else {
      agent = provider || model;
    }

    const text = [agent, shortId].filter(Boolean).join(SEP);
    return { text, title: fullId };
  }

  // ---- F13 / F211: Compact sub-agent chips ---------------------------------------------------

  function normalizeSubagentState(subagent) {
    const raw = cleanStr(subagent && (subagent.state ?? subagent.status)).toLowerCase();
    if (raw) {
      if (raw === 'running' || raw === 'working' || raw === 'active' || raw === 'in_progress' || raw === 'starting') {
        return { tone: 'running', label: raw === 'running' ? 'running' : raw };
      }
      if (raw === 'done' || raw === 'complete' || raw === 'completed' || raw === 'finished' || raw === 'passed' || raw === 'succeeded') {
        return { tone: 'done', label: raw === 'done' ? 'done' : raw };
      }
      if (raw === 'failed' || raw === 'error' || raw === 'errored' || raw === 'cancelled' || raw === 'canceled' || raw === 'crashed' || raw === 'timeout' || raw === 'timed_out') {
        return { tone: 'failed', label: raw === 'failed' ? 'failed' : raw };
      }
      if (raw === 'queued' || raw === 'pending' || raw === 'waiting' || raw === 'idle' || raw === 'paused' || raw === 'stopped') {
        return { tone: 'queued', label: raw === 'queued' ? 'queued' : raw };
      }
      return { tone: 'queued', label: raw };
    }
    if (subagent && (subagent.failed === true || subagent.error)) return { tone: 'failed', label: 'failed' };
    if (subagent && subagent.done === true) return { tone: 'done', label: 'done' };
    if (subagent && subagent.done === false) return { tone: 'running', label: 'running' };
    return { tone: 'queued', label: 'queued' };
  }

  /**
   * Renders a compact `.cb-subagents` list of sub-agent chips (`role`, short `id`, `state` pill
   * with tone class `running`/`done`/`failed`/`queued`, and `steps` count). Returns `null` when empty.
   */
  function renderSubagents(subagents, opts = {}) {
    const o = opts || {};
    const doc = resolveDoc(o);
    if (!doc || !Array.isArray(subagents) || subagents.length === 0) return null;

    const valid = subagents.filter((a) => a && typeof a === 'object');
    if (valid.length === 0) return null;

    const wrap = makeEl(doc, 'div', 'cb-subagents', {
      role: 'list',
      'aria-label': o.ariaLabel || 'Sub-agents',
    });

    for (const agent of valid) {
      const role = cleanStr(agent.role || agent.type || agent.name) || 'subagent';
      const fullId = cleanStr(agent.id || agent.sessionId || agent.session_id);
      const shortId = shortSessionId(fullId);
      const { tone, label: stateLabel } = normalizeSubagentState(agent);
      const hasSteps = typeof agent.steps === 'number' && Number.isFinite(agent.steps) && agent.steps >= 0;
      const stepsCount = hasSteps ? Math.floor(agent.steps) : null;
      const stepsText = stepsCount !== null ? `${stepsCount} ${stepsCount === 1 ? 'step' : 'steps'}` : '';

      const tipParts = [
        role,
        fullId ? `id: ${fullId}` : '',
        stateLabel,
        stepsText,
        cleanStr(agent.doing || agent.description),
      ].filter(Boolean);

      const chip = makeEl(doc, 'div', `cb-subagent ${tone}`, {
        role: 'listitem',
        'data-state': tone,
        title: tipParts.join(SEP),
      });

      chip.appendChild(makeEl(doc, 'span', 'cb-subagent-role', { textContent: role }));

      if (shortId) {
        chip.appendChild(makeEl(doc, 'span', 'cb-subagent-id', {
          textContent: shortId,
          title: fullId,
        }));
      }

      chip.appendChild(makeEl(doc, 'span', `cb-subagent-state ${tone}`, {
        'data-tone': tone,
        textContent: stateLabel,
      }));

      if (stepsText) {
        chip.appendChild(makeEl(doc, 'span', 'cb-subagent-steps', {
          textContent: stepsText,
        }));
      }

      wrap.appendChild(chip);
    }

    return wrap;
  }

  // ---- F204 / F225: Context warmth meter + passive 5-min prompt-cache warmth chip -----------

  function resolveContextPercent(context) {
    if (!context || typeof context !== 'object') return null;
    if (typeof context.percent === 'number' && Number.isFinite(context.percent)) {
      return Math.min(100, Math.max(0, Math.round(context.percent)));
    }
    const used = typeof context.tokens === 'number' ? context.tokens
      : typeof context.used === 'number' ? context.used : NaN;
    const limit = typeof context.limit === 'number' ? context.limit
      : typeof context.max === 'number' ? context.max
      : typeof context.maxTokens === 'number' ? context.maxTokens
      : typeof context.budget === 'number' ? context.budget : NaN;
    if (Number.isFinite(used) && Number.isFinite(limit) && limit > 0) {
      return Math.min(100, Math.max(0, Math.round((used / limit) * 100)));
    }
    return null;
  }

  function resolveContextTier(context, percent, opts) {
    const o = opts || {};
    const warmAt = typeof o.warmAt === 'number' && Number.isFinite(o.warmAt) ? o.warmAt : 65;
    const hotAt = typeof o.hotAt === 'number' && Number.isFinite(o.hotAt) ? o.hotAt : 85;
    const explicit = cleanStr(context && (context.tier || context.level)).toLowerCase();
    if (explicit === 'normal' || explicit === 'warm' || explicit === 'hot') return explicit;
    if (context && context.source === 'unknown') return 'normal';
    if (percent !== null) {
      if (percent >= hotAt) return 'hot';
      if (percent >= warmAt) return 'warm';
      return 'normal';
    }
    if (context && typeof context.tokens === 'number' && Number.isFinite(context.tokens)) {
      if (context.tokens >= 160_000) return 'hot';
      if (context.tokens >= 100_000) return 'warm';
    }
    return 'normal';
  }

  function formatCacheWarmth(cacheWarmth) {
    if (!cacheWarmth || typeof cacheWarmth !== 'object') return null;
    if (cacheWarmth.warm === false) return null;

    const explicitLabel = cleanStr(cacheWarmth.label);
    const title = cleanStr(cacheWarmth.title || cacheWarmth.tooltip) || DEFAULT_CACHE_WARMTH_TITLE;

    if (explicitLabel) {
      return { label: explicitLabel, title };
    }

    if (typeof cacheWarmth.remainingMs === 'number' && Number.isFinite(cacheWarmth.remainingMs)) {
      if (cacheWarmth.remainingMs <= 0) return null;
      const clamped = Math.min(CACHE_WARMTH_WINDOW_MS, cacheWarmth.remainingMs);
      const mins = Math.ceil(clamped / 60_000);
      const label = clamped < 60_000
        ? `Cache warm${SEP}<1m left`
        : `Cache warm${SEP}~${mins}m left`;
      return { label, title };
    }

    return null;
  }

  /**
   * Renders `.cb-context-warmth` combining:
   *  - F204: context usage `%` meter + `normal`/`warm`/`hot` cue, plus an optional
   *    "Handoff & switch" button that emits `opts.onHandoff()` ONLY on click, ONLY when
   *    tier is `warm` or `hot` and `typeof opts.onHandoff === 'function'`.
   *  - F225: passive 5-minute prompt-cache warmth chip when `cacheWarmth` is provided
   *    (`{ label, title }` or `{ remainingMs }`).
   * Returns `null` when both parts are absent.
   */
  function renderContextWarmth(context, cacheWarmth, opts = {}) {
    const o = opts || {};
    const doc = resolveDoc(o);
    if (!doc) return null;

    const pct = resolveContextPercent(context);
    const ctxLabelRaw = context && typeof context === 'object' ? cleanStr(context.label) : '';
    const hasContext = Boolean(context && typeof context === 'object' && (pct !== null || ctxLabelRaw));
    const cacheInfo = formatCacheWarmth(cacheWarmth);

    if (!hasContext && !cacheInfo) return null;

    const wrap = makeEl(doc, 'div', 'cb-context-warmth');

    if (hasContext) {
      const tier = resolveContextTier(context, pct, o);
      wrap.setAttribute('data-tier', tier);

      const ctxRow = makeEl(doc, 'div', `cb-cw-ctx ctx-${tier}`, {
        'data-tier': tier,
      });

      const pctText = pct !== null ? `${pct}%` : '';
      const displayLabel = ctxLabelRaw
        ? (pct !== null && !ctxLabelRaw.includes('%') ? `${ctxLabelRaw} (${pctText})` : ctxLabelRaw)
        : `Context ${pctText}`;

      if (pct !== null) {
        const meter = makeEl(doc, 'meter', 'cb-cw-meter', {
          min: '0',
          max: '100',
          low: String(typeof o.warmAt === 'number' ? o.warmAt : 65),
          high: String(typeof o.hotAt === 'number' ? o.hotAt : 85),
          optimum: '30',
          value: String(pct),
          'aria-label': `Context usage ${pctText}`,
          title: displayLabel,
        });
        ctxRow.appendChild(meter);
      }

      ctxRow.appendChild(makeEl(doc, 'span', 'cb-cw-label', {
        textContent: displayLabel,
      }));

      const cueTitle = tier === 'hot'
        ? 'Context usage is hot (85%+)'
        : tier === 'warm'
          ? 'Context usage is warm (65%+)'
          : 'Context usage is normal';
      ctxRow.appendChild(makeEl(doc, 'span', `cb-cw-cue ${tier}`, {
        'data-tier': tier,
        textContent: tier,
        title: cueTitle,
      }));

      if ((tier === 'warm' || tier === 'hot') && typeof o.onHandoff === 'function') {
        const pending = Boolean(o.pendingHandoff || context.pendingHandoff);
        const btn = makeEl(doc, 'button', 'cb-cw-handoff', {
          type: 'button',
          'data-action': 'handoff',
          textContent: 'Handoff & switch',
          title: HANDOFF_TOOLTIP,
        });
        if (pending) {
          btn.disabled = true;
          btn.setAttribute('disabled', 'disabled');
        }
        const onHandoff = o.onHandoff;
        btn.addEventListener('click', (e) => {
          if (e && typeof e.stopPropagation === 'function') e.stopPropagation();
          if (btn.disabled) return;
          onHandoff();
        });
        ctxRow.appendChild(btn);
      }

      wrap.appendChild(ctxRow);
    }

    if (cacheInfo) {
      wrap.appendChild(makeEl(doc, 'span', 'cb-cw-cache', {
        'data-warmth': 'cache',
        textContent: cacheInfo.label,
        title: cacheInfo.title,
      }));
    }

    return wrap;
  }

  // ---- F172: Time-sliced activity intensity strip & child-lane status chips ------------------

  function extractSlices(strip) {
    if (Array.isArray(strip)) return strip;
    if (strip && typeof strip === 'object' && Array.isArray(strip.slices)) return strip.slices;
    return [];
  }

  function sliceCount(slice) {
    if (typeof slice === 'number' && Number.isFinite(slice)) return Math.max(0, Math.floor(slice));
    if (!slice || typeof slice !== 'object') return 0;
    const raw = slice.count ?? slice.total ?? slice.events ?? 0;
    return typeof raw === 'number' && Number.isFinite(raw) ? Math.max(0, Math.floor(raw)) : 0;
  }

  function sliceErrors(slice) {
    if (!slice || typeof slice !== 'object') return 0;
    const raw = slice.errors ?? 0;
    return typeof raw === 'number' && Number.isFinite(raw) ? Math.max(0, Math.floor(raw)) : 0;
  }

  function computeBarLevel(slice, count, maxCount) {
    if (slice && typeof slice === 'object' && typeof slice.level === 'number' && Number.isFinite(slice.level)) {
      return Math.min(4, Math.max(0, Math.round(slice.level)));
    }
    if (count <= 0) return 0;
    if (maxCount <= 4) return Math.min(4, Math.max(1, count));
    return Math.min(4, Math.max(1, Math.ceil((count / maxCount) * 4)));
  }

  function sliceTooltip(slice, count, errors) {
    const isObj = slice && typeof slice === 'object';
    const label = isObj ? cleanStr(slice.label || slice.window) : '';
    const state = isObj ? cleanStr(slice.state).toLowerCase() : '';
    const dominant = isObj ? cleanStr(slice.dominant) : '';

    let base;
    if (state === 'unknown') {
      base = 'Unknown interval';
    } else if (count > 0) {
      base = `${count} ${count === 1 ? 'event' : 'events'}${dominant ? ` (${dominant})` : ''}`;
    } else {
      base = '0 events (idle)';
    }

    const parts = [base];
    if (errors > 0) parts.push(`${errors} ${errors === 1 ? 'error' : 'errors'}`);
    const body = parts.join(', ');
    return label ? `${label}: ${body}` : body;
  }

  function normalizeLaneTone(raw) {
    const s = cleanStr(raw).toLowerCase();
    if (s === 'running' || s === 'starting' || s === 'working' || s === 'active') return 'running';
    if (s === 'needs-input' || s === 'needs' || s === 'waiting' || s === 'blocked') return 'needs-input';
    if (s === 'review' || s === 'ready') return 'review';
    if (s === 'failed' || s === 'error' || s === 'errored') return 'failed';
    if (s === 'done' || s === 'complete' || s === 'completed') return 'done';
    return 'queued';
  }

  /**
   * Renders compact time-sliced activity intensity bars (`.cb-act-strip`, each bar with
   * `data-level="0..4"` and `title` containing count/errors) and compact `.cb-child-lanes`
   * status chips (`#id`, `title`, `group`/`state`, clickable when `opts.onOpenTask` is provided).
   * Returns `null` when both are empty.
   */
  function renderActivityStrip(strip, childLanes, opts = {}) {
    const o = opts || {};
    const doc = resolveDoc(o);
    if (!doc) return null;

    const slices = extractSlices(strip);
    const lanes = Array.isArray(childLanes)
      ? childLanes.filter((ch) => ch && typeof ch === 'object')
      : [];

    if (slices.length === 0 && lanes.length === 0) return null;

    const wrap = makeEl(doc, 'div', 'cb-activity');

    if (slices.length > 0) {
      let maxCount = 0;
      const parsed = slices.map((s) => {
        const count = sliceCount(s);
        const errors = sliceErrors(s);
        if (count > maxCount) maxCount = count;
        return { raw: s, count, errors };
      });

      const stripEl = makeEl(doc, 'div', 'cb-act-strip', {
        role: 'img',
        'aria-label': o.stripLabel || `Activity strip (${slices.length} ${slices.length === 1 ? 'slice' : 'slices'})`,
      });

      for (const item of parsed) {
        const level = computeBarLevel(item.raw, item.count, maxCount);
        const isUnknown = item.raw && typeof item.raw === 'object' && cleanStr(item.raw.state).toLowerCase() === 'unknown';
        const dominant = item.raw && typeof item.raw === 'object' ? cleanStr(item.raw.dominant).replace(/[^a-z0-9_-]/gi, '') : '';
        const classes = ['cb-act-bar'];
        if (dominant) classes.push(`cat-${dominant}`);
        if (isUnknown) classes.push('is-unknown');
        if (item.errors > 0) classes.push('has-err');

        const bar = makeEl(doc, 'span', classes.join(' '), {
          'data-level': String(level),
          'data-count': String(item.count),
          'data-errors': item.errors > 0 ? String(item.errors) : undefined,
          title: sliceTooltip(item.raw, item.count, item.errors),
        });
        stripEl.appendChild(bar);
      }

      wrap.appendChild(stripEl);
    }

    if (lanes.length > 0) {
      const clickable = typeof o.onOpenTask === 'function';
      const lanesEl = makeEl(doc, 'div', 'cb-child-lanes', {
        role: 'list',
        'aria-label': o.lanesLabel || 'Child lanes',
      });

      for (const lane of lanes) {
        const rawId = cleanStr(lane.id);
        const idText = rawId ? (rawId.startsWith('#') ? rawId : `#${rawId}`) : '';
        const titleText = cleanStr(lane.title);
        const stateText = cleanStr(lane.group || lane.state || lane.status);
        const tone = normalizeLaneTone(stateText);
        const summary = [idText, titleText, stateText].filter(Boolean).join(SEP);
        const chipClasses = `cb-child-lane ${tone}${clickable ? ' clickable' : ''}`;

        const chip = makeEl(doc, clickable ? 'button' : 'span', chipClasses, {
          type: clickable ? 'button' : undefined,
          role: clickable ? undefined : 'listitem',
          'data-state': tone,
          'data-task-id': rawId || undefined,
          title: clickable ? (summary ? `Open ${summary}` : 'Open child task') : summary,
        });

        if (idText) {
          chip.appendChild(makeEl(doc, 'span', 'cb-child-id', { textContent: idText }));
        }
        if (titleText) {
          chip.appendChild(makeEl(doc, 'span', 'cb-child-title', { textContent: titleText }));
        }
        if (stateText) {
          chip.appendChild(makeEl(doc, 'span', 'cb-child-state', { textContent: stateText }));
        }

        if (clickable) {
          const onOpenTask = o.onOpenTask;
          const taskId = lane.id;
          const laneRef = lane;
          chip.addEventListener('click', (e) => {
            if (e && typeof e.stopPropagation === 'function') e.stopPropagation();
            onOpenTask(taskId, laneRef);
          });
        }

        lanesEl.appendChild(chip);
      }

      wrap.appendChild(lanesEl);
    }

    return wrap;
  }

  // ---- F12: Partial reply streaming preview line ---------------------------------------------

  /**
   * Renders a subtle `.cb-partial-reply` preview line (live streaming indicator dot + trimmed text)
   * when `partial` is a non-empty string. Returns `null` otherwise.
   */
  function renderPartialReply(partial, opts = {}) {
    if (typeof partial !== 'string') return null;
    const trimmed = partial.trim();
    if (!trimmed) return null;

    const o = opts || {};
    const doc = resolveDoc(o);
    if (!doc) return null;

    const maxLen = typeof o.maxLength === 'number' && Number.isFinite(o.maxLength) && o.maxLength > 0
      ? Math.floor(o.maxLength)
      : DEFAULT_PARTIAL_MAX_LENGTH;
    const preview = trimmed.length > maxLen
      ? `${trimmed.slice(0, Math.max(1, maxLen - 1))}\u2026`
      : trimmed;

    const line = makeEl(doc, 'div', 'cb-partial-reply', {
      role: 'status',
      'aria-live': 'polite',
      title: o.title || PARTIAL_REPLY_TITLE,
    });

    line.appendChild(makeEl(doc, 'span', 'cb-partial-dot', {
      'aria-hidden': 'true',
    }));
    line.appendChild(makeEl(doc, 'span', 'cb-partial-text', {
      textContent: preview,
    }));

    return line;
  }

  // ---- F120: Close (work landed) pure predicate ----------------------------------------------

  /**
   * Returns `true` only for an isolated worktree task (`task.isolated === true`) whose state is
   * `'review'` and whose session is neither held nor running/starting/interrupted.
   */
  function canCloseLanded(task) {
    if (!task || typeof task !== 'object') return false;
    if (task.isolated !== true) return false;
    if (task.state !== 'review') return false;
    if (task.held) return false;
    if (ACTIVE_SESSION_STATES.has(task.state)) return false;
    if (typeof task.sessionState === 'string' && ACTIVE_SESSION_STATES.has(task.sessionState)) return false;
    if (task.session && typeof task.session === 'object' && ACTIVE_SESSION_STATES.has(task.session.state)) return false;
    return true;
  }

  const api = {
    EXTRA_CARD_PART_DEFS,
    CACHE_WARMTH_WINDOW_MS,
    shortSessionId,
    formatSessionLabel,
    normalizeSubagentState,
    renderSubagents,
    renderContextWarmth,
    renderActivityStrip,
    renderPartialReply,
    canCloseLanded,
  };

  if (typeof module === 'object' && module.exports) module.exports = api;
  else root.BoardCardBadges = api;
})(typeof globalThis !== 'undefined' ? globalThis : this);
