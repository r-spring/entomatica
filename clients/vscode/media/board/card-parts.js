// Entomatica board page, card parts: per-part visibility & folding (F192 / F130), feature
// settings context metadata (F198), quiet/waiting helpers, and the passive 5-minute prompt-cache
// warmth cue chip (F225).
//
// Adapted from Robert's own Entomatical board (the reference snapshot in this repository, imported
// from r-spring/entomatical, branch development/entomatica, revision
// 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee, GNU GPL version 3 by its LICENSE file):
//   media/board/card-parts.js (quietMinutes, waitingOnCards, section helpers)
//   media/board/card.js       (cardCacheWarmth, CACHE_WARMTH_WINDOW_MS)
//   src/extension.ts          (F198 featureSettingsQuery topic map)
// Changed: packaged as a UMD module (`BoardCardParts` in the browser, CommonJS export in Node)
// accepting both millisecond and Unix-second timestamps from the standalone `entomatica` command,
// with zero dependencies on VS Code or live session handles.
(function (root) {
  'use strict';

  const CACHE_WARMTH_WINDOW_MS = 5 * 60_000;
  const CACHE_WARMTH_TOOLTIP = 'Prompt cache is likely still warm for a quick follow-up (~5 min window). Passive time estimate only.';

  const PART_MODES = ['shown', 'collapsed', 'hidden'];
  const EVERYDAY_HIDDEN_PARTS = new Set(['timeline']);

  const CARD_PART_DEFS = [
    { key: 'prompts', label: 'Prompts', description: 'Its prompt, and each prompt with the start of its answer' },
    { key: 'work', label: 'What changed', description: 'The files a task in its own worktree changed' },
    { key: 'checks', label: 'Checks', description: 'Its checks, and how they went the last time' },
    { key: 'subtasks', label: 'Subtasks', description: 'Its subtasks' },
    { key: 'activity', label: 'Activity', description: 'What its session did, step by step' },
    { key: 'timeline', label: 'Timeline', description: 'What its sessions did, as the command keeps it' },
    { key: 'screen', label: 'Screen', description: 'The screen of a session the command keeps running' },
    { key: 'todos', label: 'Its own list', description: 'The to-do list its session keeps' },
    { key: 'review', label: 'Review evidence', description: 'Changed files, check receipts and inline review notes' },
    { key: 'details', label: 'Details', description: 'Its number, agent, folder and times' },
    { key: 'subagents', label: 'Sub-agents', description: 'Native and delegated sub-agents spawned by this session, with their state and step counts' },
    { key: 'goal', label: 'Goal', description: 'Codex goal status, elapsed time, token budget meter and pause/resume controls' },
    { key: 'run', label: 'Governed run', description: 'Governed run status, cap usage, readiness checks and milestone council judgments' },
    { key: 'activityStrip', label: 'Activity strip', description: 'Time-sliced activity intensity bars, context warmth and child-lane status chips' },
  ];
  const KNOWN_PARTS = new Set(CARD_PART_DEFS.map((d) => d.key));

  // F198: feature id -> VS Code Settings search topic for right-click "Settings…".
  const FEATURE_SETTINGS_TOPICS = {
    all: '',
    board: '',
    composer: 'entomatica',
    dictate: 'speech',
    attach: 'entomatica',
    cardTerminal: 'cardTerminal',
    prompts: 'entomatica',
    usage: 'usage',
    usageSummary: 'usage',
    notifications: 'notifications',
    cacheWarmth: 'card.cacheWarmthCue',
    terminal: 'terminal',
    programs: 'programs',
    antigravity: 'antigravity',
    longHorizon: 'longHorizon',
    limits: 'limits',
  };

  function toMs(ts) {
    if (ts == null) return NaN;
    if (typeof ts === 'number') {
      if (!Number.isFinite(ts) || ts <= 0) return NaN;
      // Standalone engine emits seconds since epoch (< 1e12); JS dates are milliseconds.
      return ts < 1e12 ? ts * 1000 : ts;
    }
    const parsed = Date.parse(String(ts));
    return Number.isFinite(parsed) && parsed > 0 ? parsed : NaN;
  }

  function normalizeCardParts(raw) {
    const out = {};
    if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return out;
    for (const [key, val] of Object.entries(raw)) {
      if (KNOWN_PARTS.has(key) && (val === 'collapsed' || val === 'hidden')) {
        out[key] = val;
      }
    }
    return out;
  }

  /**
   * Resolve how a single open-card part should render, combining F192 shared-look visibility
   * overrides, Everyday vs Full preset, and per-board `ui.card-parts` preferences.
   */
  function resolvePartVisibility(part, prefs = {}, lookVisibility = {}, preset = 'full') {
    if (lookVisibility && lookVisibility[part] === false) {
      return { part, mode: 'hidden', visible: false, collapsed: false, reason: 'hidden-by-visibility' };
    }
    const cleanPrefs = normalizeCardParts(prefs);
    if (cleanPrefs[part] === 'hidden') {
      return { part, mode: 'hidden', visible: false, collapsed: false, reason: 'hidden-by-pref' };
    }
    if (cleanPrefs[part] === 'collapsed') {
      return { part, mode: 'collapsed', visible: true, collapsed: true, reason: 'collapsed-by-pref' };
    }
    if (preset === 'everyday' && EVERYDAY_HIDDEN_PARTS.has(part) && !(lookVisibility && lookVisibility[part] === true)) {
      return { part, mode: 'hidden', visible: false, collapsed: false, reason: 'hidden-by-everyday' };
    }
    return { part, mode: 'shown', visible: true, collapsed: false, reason: 'shown' };
  }

  /** F198: resolve the Settings search topic for a board feature id. */
  function featureSettingsTopic(featureId) {
    return Object.prototype.hasOwnProperty.call(FEATURE_SETTINGS_TOPICS, featureId)
      ? FEATURE_SETTINGS_TOPICS[featureId]
      : '';
  }

  /** F198: build the JSON string for `data-vscode-context` without blocking Copy/Paste defaults. */
  function featureContextAttr(featureId, extra = {}) {
    return JSON.stringify({
      entomaticaFeatureSettings: String(featureId || 'all'),
      preventDefaultContextMenuItems: false,
      ...extra,
    });
  }

  /**
   * F225: Passive 5-minute prompt-cache warmth indicator for open Review / Needs-you cards.
   * Returns `null` when disabled, expired, queued, cancelled, or when the task has no session.
   */
  function cardCacheWarmth(task, { nowMs = Date.now(), enabled = true } = {}) {
    if (!task || !enabled || task.nativeSubagent || task.cancelled || task.launchError) return null;
    const stateOrStatus = String(task.state || task.status || '');
    if (stateOrStatus === 'queued' || stateOrStatus === 'done') return null;
    const hasSession = Boolean(
      task.sessionId
      || task.session
      || task.providerPanel
      || task.cardTerminalStarted
      || task.held
      || task.place === 'panel',
    );
    if (!hasSession) return null;

    const col = String(task.group || task.status || task.state || '');
    if (col !== 'needs-input' && col !== 'review') return null;

    const at = toMs(task.lastEventAt ?? task.turned ?? task.statusAt ?? task.updatedAt ?? task.updated);
    if (!Number.isFinite(at)) return null;

    const elapsed = nowMs - at;
    if (elapsed < 0 || elapsed >= CACHE_WARMTH_WINDOW_MS) return null;

    const remainingMs = Math.max(0, CACHE_WARMTH_WINDOW_MS - elapsed);
    const mins = Math.ceil(remainingMs / 60_000);
    return {
      warm: true,
      remainingMs,
      mins,
      label: remainingMs < 60_000 ? 'Cache warm \u00b7 <1m left' : `Cache warm \u00b7 ~${mins}m left`,
      tooltip: CACHE_WARMTH_TOOLTIP,
    };
  }

  const api = {
    CACHE_WARMTH_WINDOW_MS,
    CACHE_WARMTH_TOOLTIP,
    PART_MODES,
    CARD_PART_DEFS,
    EVERYDAY_HIDDEN_PARTS,
    FEATURE_SETTINGS_TOPICS,
    normalizeCardParts,
    resolvePartVisibility,
    featureSettingsTopic,
    featureContextAttr,
    cardCacheWarmth,
  };

  if (typeof module === 'object' && module.exports) module.exports = api;
  else root.BoardCardParts = api;
})(typeof globalThis !== 'undefined' ? globalThis : this);
