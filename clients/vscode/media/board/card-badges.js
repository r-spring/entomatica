// Entomatica board page, card badges & compact card helpers (F143, F13/F211, F204, F172, F12, F130).
// Adapted from r-spring/entomatical (development/entomatica at 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee,
// GNU GPL version 3 / GPLv3): media/board/{card.js,card-parts.js,ui.js}.
// Changed: UMD module (`BoardCardBadges` / CommonJS), safe DOM only via createElement/textContent/setAttribute.
(function (root) {
  'use strict';
  const SEP = ' \u00B7 ';
  const CARRY_ON_TIP = 'Its context is getting full. Go on in a new conversation, from its handoff doc or its last answer.';
  const PARTIAL_TITLE = 'Partial reply; the turn has not completed.';
  const EXTRA_CARD_PART_DEFS = Object.freeze([
    Object.freeze({ key: 'subagents', label: 'Sub-agents', description: 'Native and delegated sub-agents spawned by this session, with their state and step counts' }),
    Object.freeze({ key: 'goal', label: 'Goal', description: 'Codex goal status, elapsed time, token budget meter and pause/resume controls' }),
    Object.freeze({ key: 'activityStrip', label: 'Activity strip', description: 'Time-sliced activity intensity bars, context warmth and child-lane status chips' }),
  ]);

  const SUB_TONES = {
    running: 'running', working: 'running', active: 'running', in_progress: 'running', starting: 'running',
    done: 'done', complete: 'done', completed: 'done', finished: 'done', passed: 'done', succeeded: 'done',
    failed: 'failed', error: 'failed', errored: 'failed', cancelled: 'failed', canceled: 'failed', crashed: 'failed', timeout: 'failed', timed_out: 'failed',
    queued: 'queued', pending: 'queued', waiting: 'queued', idle: 'queued', paused: 'queued', stopped: 'queued',
  };
  const LANE_TONES = {
    running: 'running', starting: 'running', working: 'running', active: 'running',
    'needs-input': 'needs-input', needs: 'needs-input', waiting: 'needs-input', blocked: 'needs-input',
    review: 'review', ready: 'review', failed: 'failed', error: 'failed', errored: 'failed',
    done: 'done', complete: 'done', completed: 'done',
  };

  const resolveDoc = (o) => (o && o.doc) || (typeof document !== 'undefined' ? document : null);
  const cleanStr = (v) => (v == null ? '' : String(v).trim());
  const numOr = (v, fb = NaN) => (typeof v === 'number' && Number.isFinite(v) ? v : fb);
  const makeEl = (tag, props, ...kids) => {
    if (root.EntomaticaCore?.el) return root.EntomaticaCore.el(tag, props, ...kids);
    const { doc, cls, text, attr, on } = props || {};
    const e = doc.createElement(tag);
    if (cls) e.className = cls;
    if (text != null) e.textContent = String(text);
    if (attr) for (const [k, v] of Object.entries(attr)) if (v != null && v !== false) e.setAttribute(k, String(v));
    if (on) for (const [ev, fn] of Object.entries(on)) if (fn) e.addEventListener(ev, fn);
    for (const c of kids.flat(Infinity)) if (c) e.appendChild(c);
    return e;
  };

  function shortSessionId(id) {
    const s = cleanStr(id);
    return s ? s.replace(/[^a-zA-Z0-9]/g, '').slice(0, 6) : '';
  }

  function formatSessionLabel(providerLabel, modelName, sessionId) {
    const p = cleanStr(providerLabel), m = cleanStr(modelName), full = cleanStr(sessionId), short = shortSessionId(full);
    const agent = p && m ? (m.toLowerCase() === p.toLowerCase() || m.toLowerCase().startsWith(p.toLowerCase() + ' ') ? m : `${p} ${m}`) : (p || m);
    return { text: [agent, short].filter(Boolean).join(SEP), title: full };
  }

  function normalizeSubagentState(sub) {
    const raw = cleanStr(sub && (sub.state ?? sub.status)).toLowerCase();
    if (raw) return { tone: SUB_TONES[raw] || 'queued', label: raw };
    if (sub && (sub.failed === true || sub.error)) return { tone: 'failed', label: 'failed' };
    if (sub && sub.done === true) return { tone: 'done', label: 'done' };
    if (sub && sub.done === false) return { tone: 'running', label: 'running' };
    return { tone: 'queued', label: 'queued' };
  }

  function renderSubagents(subagents, opts = {}) {
    const o = opts || {}, doc = resolveDoc(o);
    const valid = doc && Array.isArray(subagents) ? subagents.filter((a) => a && typeof a === 'object') : [];
    if (!valid.length) return null;
    return makeEl('div', { doc, cls: 'cb-subagents', attr: { role: 'list', 'aria-label': o.ariaLabel || 'Sub-agents' } },
      valid.map((a) => {
        const role = cleanStr(a.role || a.type || a.name) || 'subagent';
        const fullId = cleanStr(a.id || a.sessionId || a.session_id), shortId = shortSessionId(fullId);
        const { tone, label } = normalizeSubagentState(a);
        const n = numOr(a.steps);
        const steps = n >= 0 ? `${Math.floor(n)} ${Math.floor(n) === 1 ? 'step' : 'steps'}` : '';
        const tip = [role, fullId ? `id: ${fullId}` : '', label, steps, cleanStr(a.doing || a.description)].filter(Boolean).join(SEP);
        return makeEl('div', { doc, cls: `cb-subagent ${tone}`, attr: { role: 'listitem', 'data-state': tone, title: tip } },
          makeEl('span', { doc, cls: 'cb-subagent-role', text: role }),
          shortId ? makeEl('span', { doc, cls: 'cb-subagent-id', text: shortId, attr: { title: fullId } }) : null,
          makeEl('span', { doc, cls: `cb-subagent-state ${tone}`, text: label, attr: { 'data-tone': tone } }),
          steps ? makeEl('span', { doc, cls: 'cb-subagent-steps', text: steps }) : null);
      }));
  }

  function resolveContextPercent(ctx) {
    if (!ctx || typeof ctx !== 'object') return null;
    const pct = numOr(ctx.percent);
    if (Number.isFinite(pct)) return Math.min(100, Math.max(0, Math.round(pct)));
    const used = numOr(ctx.tokens, numOr(ctx.used)), limit = numOr(ctx.limit, numOr(ctx.max, numOr(ctx.maxTokens, numOr(ctx.budget))));
    return Number.isFinite(used) && limit > 0 ? Math.min(100, Math.max(0, Math.round((used / limit) * 100))) : null;
  }

  function resolveContextTier(ctx, pct, o) {
    const warmAt = numOr(o?.warmAt, 65), hotAt = numOr(o?.hotAt, 85);
    const explicit = cleanStr(ctx && (ctx.tier || ctx.level)).toLowerCase();
    if (explicit === 'normal' || explicit === 'warm' || explicit === 'hot') return explicit;
    if (ctx?.source === 'unknown') return 'normal';
    if (pct !== null) return pct >= hotAt ? 'hot' : pct >= warmAt ? 'warm' : 'normal';
    const tok = numOr(ctx?.tokens);
    return tok >= 160_000 ? 'hot' : tok >= 100_000 ? 'warm' : 'normal';
  }

  function renderContextWarmth(context, opts = {}) {
    const o = opts || {}, doc = resolveDoc(o);
    if (!doc || !context || typeof context !== 'object') return null;
    const pct = resolveContextPercent(context), rawLabel = cleanStr(context.label), tier = resolveContextTier(context, pct, o);
    // With no known limit there is no percentage: the tokens say it, and only once they are many.
    if (pct === null && !rawLabel && tier === 'normal') return null;
    const tokens = numOr(context.tokens), pctText = pct !== null ? `${pct}%` : tokens > 0 ? `${Math.round(tokens / 1000)}k tokens` : tier;
    const displayLabel = rawLabel ? (pct !== null && !rawLabel.includes('%') ? `${rawLabel} (${pctText})` : rawLabel) : `Context ${pctText}`;
    const carryBtn = (tier === 'warm' || tier === 'hot') && typeof o.onCarryOn === 'function'
      ? makeEl('button', {
        doc, cls: 'cb-cw-carry', text: 'Carry on\u2026',
        attr: { type: 'button', 'data-action': 'carry-on', title: CARRY_ON_TIP },
        on: { click: (e) => { e?.stopPropagation?.(); o.onCarryOn(); } },
      }) : null;
    const cueTitle = tier === 'hot' ? `Context usage is hot (${pct === null ? pctText : `${numOr(o.hotAt, 85)}%+`})`
      : tier === 'warm' ? `Context usage is warm (${pct === null ? pctText : `${numOr(o.warmAt, 65)}%+`})` : 'Context usage is normal';
    return makeEl('div', { doc, cls: 'cb-context-warmth', attr: { 'data-tier': tier } },
      makeEl('div', { doc, cls: `cb-cw-ctx ctx-${tier}`, attr: { 'data-tier': tier } },
        pct !== null ? makeEl('meter', {
          doc, cls: 'cb-cw-meter',
          attr: { min: '0', max: '100', low: String(numOr(o.warmAt, 65)), high: String(numOr(o.hotAt, 85)), optimum: '30', value: String(pct), 'aria-label': `Context usage ${pctText}`, title: displayLabel },
        }) : null,
        makeEl('span', { doc, cls: 'cb-cw-label', text: displayLabel }),
        makeEl('span', { doc, cls: `cb-cw-cue ${tier}`, text: tier, attr: { 'data-tier': tier, title: cueTitle } }),
        carryBtn));
  }

  function renderActivityStrip(strip, childLanes, opts = {}) {
    const o = opts || {}, doc = resolveDoc(o);
    const slices = Array.isArray(strip) ? strip : (strip && Array.isArray(strip.slices) ? strip.slices : []);
    const lanes = Array.isArray(childLanes) ? childLanes.filter((ch) => ch && typeof ch === 'object') : [];
    if (!doc || (!slices.length && !lanes.length)) return null;

    let stripEl = null;
    if (slices.length) {
      let maxCount = 0;
      const parsed = slices.map((s) => {
        const rawC = typeof s === 'number' ? s : s && (s.count ?? s.total ?? s.events);
        const count = Math.max(0, Math.floor(numOr(rawC, 0)));
        const errors = Math.max(0, Math.floor(numOr(s && typeof s === 'object' ? s.errors : 0, 0)));
        if (count > maxCount) maxCount = count;
        return { raw: s, count, errors };
      });
      stripEl = makeEl('div', { doc, cls: 'cb-act-strip', attr: { role: 'img', 'aria-label': o.stripLabel || `Activity strip (${slices.length} ${slices.length === 1 ? 'slice' : 'slices'})` } },
        parsed.map(({ raw, count, errors }) => {
          const isObj = raw && typeof raw === 'object';
          const given = isObj ? numOr(raw.level, numOr(raw.intensity)) : NaN;
          const level = Number.isFinite(given) ? Math.min(4, Math.max(0, Math.round(given)))
            : count <= 0 ? 0 : maxCount <= 4 ? Math.min(4, Math.max(1, count)) : Math.min(4, Math.max(1, Math.ceil((count / maxCount) * 4)));
          const st = isObj ? cleanStr(raw.state).toLowerCase() : '', dom = isObj ? cleanStr(raw.dominant) : '';
          const base = st === 'unknown' ? 'Unknown interval' : count > 0 ? `${count} ${count === 1 ? 'event' : 'events'}${dom ? ` (${dom})` : ''}` : '0 events (idle)';
          const body = errors > 0 ? `${base}, ${errors} ${errors === 1 ? 'error' : 'errors'}` : base;
          const lbl = isObj ? cleanStr(raw.label || raw.window) : '';
          const domCls = dom.replace(/[^a-z0-9_-]/gi, '');
          const cls = ['cb-act-bar', domCls && `cat-${domCls}`, st === 'unknown' && 'is-unknown', errors > 0 && 'has-err'].filter(Boolean).join(' ');
          return makeEl('span', { doc, cls, attr: { 'data-level': String(level), 'data-count': String(count), 'data-errors': errors > 0 ? String(errors) : undefined, title: lbl ? `${lbl}: ${body}` : body } });
        }));
    }

    let lanesEl = null;
    if (lanes.length) {
      const clickable = typeof o.onOpenTask === 'function';
      lanesEl = makeEl('div', { doc, cls: 'cb-child-lanes', attr: { role: 'list', 'aria-label': o.lanesLabel || 'Child lanes' } },
        lanes.map((lane) => {
          const rawId = cleanStr(lane.id), idText = rawId ? (rawId.startsWith('#') ? rawId : `#${rawId}`) : '';
          const titleText = cleanStr(lane.title), stateText = cleanStr(lane.group || lane.state || lane.status);
          const tone = LANE_TONES[stateText.toLowerCase()] || 'queued';
          const summary = [idText, titleText, stateText].filter(Boolean).join(SEP);
          return makeEl(clickable ? 'button' : 'span', {
            doc, cls: `cb-child-lane ${tone}${clickable ? ' clickable' : ''}`,
            attr: { type: clickable ? 'button' : undefined, role: clickable ? undefined : 'listitem', 'data-state': tone, 'data-task-id': rawId || undefined, title: clickable ? (summary ? `Open ${summary}` : 'Open child task') : summary },
            on: clickable ? { click: (e) => { e?.stopPropagation?.(); o.onOpenTask(lane.id, lane); } } : undefined,
          },
          idText ? makeEl('span', { doc, cls: 'cb-child-id', text: idText }) : null,
          titleText ? makeEl('span', { doc, cls: 'cb-child-title', text: titleText }) : null,
          stateText ? makeEl('span', { doc, cls: 'cb-child-state', text: stateText }) : null);
        }));
    }
    return makeEl('div', { doc, cls: 'cb-activity' }, stripEl, lanesEl);
  }

  function renderPartialReply(partial, opts = {}) {
    const trimmed = typeof partial === 'string' ? partial.trim() : '';
    const o = opts || {}, doc = resolveDoc(o);
    if (!trimmed || !doc) return null;
    const maxLen = numOr(o.maxLength) > 0 ? Math.floor(o.maxLength) : 600;
    const preview = trimmed.length > maxLen ? `${trimmed.slice(0, Math.max(1, maxLen - 1))}\u2026` : trimmed;
    return makeEl('div', { doc, cls: 'cb-partial-reply', attr: { 'aria-live': 'off', title: o.title || PARTIAL_TITLE } },
      makeEl('span', { doc, cls: 'cb-partial-dot', attr: { 'aria-hidden': 'true' } }),
      makeEl('span', { doc, cls: 'cb-partial-text', text: preview }));
  }

  const api = { EXTRA_CARD_PART_DEFS, shortSessionId, formatSessionLabel, normalizeSubagentState, renderSubagents, renderContextWarmth, renderActivityStrip, renderPartialReply };
  if (typeof module === 'object' && module.exports) module.exports = api;
  else root.BoardCardBadges = api;
})(typeof globalThis !== 'undefined' ? globalThis : this);
