// Where the New task form starts: on the agent, sign-in, model, effort, permission and place of the
// last task added on this board, with its switches (Ultracode, Own worktree, Start it now). The board keeps
// them as the pref ui.new-task, written when a task is added, so every view and window starts
// there. A view's own unsent draft wins: one with words in it, or one you changed since its last
// add. The page uses it (card.js) and the host test reads it, so it loads in both, as order.js does.
//
// The idea is the original app's: a new card starts on what was used last in the workspace
// (media/board/form.js: startOnLastUsed and the lastUsed sent with an add;
// Robert's own Entomatical board, r-spring/entomatical development/entomatica at
// 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee, GNU GPL version 3 by its LICENSE file). Changed: kept by
// the board for every view and window rather than by the editor for the workspace; the place and
// both switches come too; a draft you changed in this view is not overwritten; and each agent keeps
// its own (Robert, 2026-12-25): what you set for it in Settings (the pref ui.defaults), else what
// its last task used (ui.last.<agent>), else, for the permission, the most permissive it has.
(function (root) {
  const PROVIDERS = ['claude', 'codex', 'grok', 'antigravity'];
  // An effort as a model's list may name one (extension.js, modelsOf).
  const EFFORT = /^[a-z0-9_-]{1,20}$/i;
  const PERMISSIONS = ['ask', 'edits', 'auto', 'plan', 'bypass'];
  const PLACES = ['terminal', 'held', 'panel'];
  // Every agent has a panel of its own. The form falls back to a terminal when the command is too
  // old to open it.
  const PANELS = PROVIDERS;
  const SETTINGS = ['account', 'model', 'effort', 'permission', 'ultracode', 'place'];
  // The most permissive permission, which every agent has under a name of its own.
  const MOST_PERMISSIVE = 'bypass';
  const text = (value, most) => (typeof value === 'string' && value.length <= most && !/[\r\n]/.test(value) ? value.trim() : '');
  function cleanOrch(raw) {
    if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return null;
    const out = {};
    for (const k of ['planner', 'executor']) { const v = text(raw[k], 200); if (v) out[k] = v; }
    for (const k of ['plannerEffort', 'executorEffort']) {
      const v = typeof raw[k] === 'string' && EFFORT.test(raw[k]) ? raw[k].toLowerCase() : '';
      if (v) out[k] = v;
    }
    return Object.keys(out).length ? out : null;
  }
  // What the board kept, made safe to use. Null when it holds nothing usable.
  function take(value) {
    if (!value || typeof value !== 'object' || Array.isArray(value)) return null;
    const provider = PROVIDERS.includes(value.provider) ? value.provider : '';
    const agyOrchestrator = provider === 'antigravity' ? cleanOrch(value.agyOrchestrator) : null;
    return {
      provider,
      account: provider ? text(value.account, 200) : '',
      model: provider ? text(value.model, 200) : '',
      effort: provider && typeof value.effort === 'string' && EFFORT.test(value.effort) ? value.effort : '',
      permission: provider && PERMISSIONS.includes(value.permission) ? value.permission : '',
      // Claude's alone.
      ultracode: provider === 'claude' && ['on', 'off'].includes(value.ultracode) ? value.ultracode : '',
      place: PLACES.includes(value.place) && (value.place !== 'panel' || PANELS.includes(provider)) ? value.place : 'terminal',
      worktree: value.worktree === true,
      start: value.start === true,
      ...(agyOrchestrator ? { agyOrchestrator } : {}),
    };
  }
  // What a task added from the form leaves for the next one: the form's values, never its words.
  function of(form) {
    return take(form) || take({});
  }
  // What you set for one agent in Settings: only the settings you set. A name left out follows the
  // last task. An account set to '' is this computer's own sign-in, so it counts as set.
  function setFor(defaults, provider) {
    const given = defaults && typeof defaults === 'object' && !Array.isArray(defaults) && Object.hasOwn(defaults, provider) ? defaults[provider] : null;
    const clean = given && typeof given === 'object' ? take({ ...given, provider }) : null, out = {};
    if (!clean) return out;
    for (const key of SETTINGS) if (typeof given[key] === 'string' && (clean[key] || key === 'account') && clean[key] === given[key]) out[key] = clean[key];
    return out;
  }
  // The settings the form starts on for one agent. `kept` is { defaults, last, recent }: the prefs
  // ui.defaults, ui.last.<agent> and ui.new-task (all there was before each agent kept its own). A
  // model or an effort nobody chose stays empty, and the menus pick the agent's own first choice.
  function forProvider(provider, { defaults, last, recent } = {}) {
    if (!PROVIDERS.includes(provider)) return { account: '', model: '', effort: '', permission: '', ultracode: '', place: 'terminal' };
    const used = take(last && typeof last === 'object' ? { ...last, provider } : recent && recent.provider === provider ? recent : {}) || {};
    const out = { account: '', model: '', effort: '', permission: '', ultracode: '', place: 'terminal' };
    for (const key of SETTINGS) if (used[key]) out[key] = used[key];
    if (provider === 'antigravity' && used.agyOrchestrator) out.agyOrchestrator = used.agyOrchestrator;
    Object.assign(out, setFor(defaults, provider));
    if (!out.permission) out.permission = MOST_PERMISSIVE;
    return out;
  }
  // Whether a view's saved draft is its own and unsent: you changed it since its last add, or it has
  // words in it (a draft from before this was kept has only its words to go by).
  function own(draft) {
    if (!draft || typeof draft !== 'object') return false;
    return draft.own === true || ['title', 'prompt', 'after', 'checks'].some((key) => typeof draft[key] === 'string' && draft[key].trim() !== '');
  }
  // The settings the form starts on: the view's own draft, else the board's last task, else the
  // draft as it is (empty in a view that has none).
  function startsFrom(draft, kept) {
    if (own(draft)) return take(draft);
    return take(kept) || take(draft) || take({});
  }
  const api = { take, of, own, startsFrom, setFor, forProvider, MOST_PERMISSIVE };
  if (typeof module === 'object' && module.exports) module.exports = api;
  else root.BoardStart = api;
})(typeof globalThis !== 'undefined' ? globalThis : this);
