// New task starting defaults (ui.new-task, ui.defaults, ui.last.<agent>). UMD for page + Node tests.
// Adapted from r-spring/entomatical (development/entomatica at 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee,
// GNU GPL version 3 by its LICENSE file): media/board/form.js (startOnLastUsed).
// Changed: board-scoped prefs, place/worktree/start flags, unsent draft precedence, per-agent defaults.
(function (root) {
  const PROVIDERS = ['claude', 'codex', 'grok', 'antigravity'], EFFORT = /^[a-z0-9_-]{1,20}$/i;
  const PERMISSIONS = ['ask', 'edits', 'auto', 'plan', 'bypass'], PLACES = ['terminal', 'held', 'panel'];
  const SETTINGS = ['account', 'model', 'effort', 'permission', 'place'], MOST_PERMISSIVE = 'bypass';
  const text = (v, max) => (typeof v === 'string' && v.length <= max && !/[\r\n]/.test(v) ? v.trim() : '');

  function take(v) {
    if (!v || typeof v !== 'object' || Array.isArray(v)) return null;
    const provider = PROVIDERS.includes(v.provider) ? v.provider : '';
    return {
      provider, account: provider ? text(v.account, 200) : '', model: provider ? text(v.model, 200) : '',
      effort: provider && typeof v.effort === 'string' && EFFORT.test(v.effort) ? v.effort : '',
      permission: provider && PERMISSIONS.includes(v.permission) ? v.permission : '',
      place: PLACES.includes(v.place) && (v.place !== 'panel' || PROVIDERS.includes(provider)) ? v.place : 'terminal',
      worktree: v.worktree === true, start: v.start === true,
    };
  }
  const of = (form) => take(form) || take({});
  function setFor(defaults, provider) {
    const given = defaults && typeof defaults === 'object' && !Array.isArray(defaults) && Object.hasOwn(defaults, provider) ? defaults[provider] : null;
    const clean = given && typeof given === 'object' ? take({ ...given, provider }) : null, out = {};
    if (clean) for (const k of SETTINGS) if (typeof given[k] === 'string' && (clean[k] || k === 'account') && clean[k] === given[k]) out[k] = clean[k];
    return out;
  }
  function forProvider(provider, { defaults, last, recent } = {}) {
    const out = { account: '', model: '', effort: '', permission: '', place: 'terminal' };
    if (!PROVIDERS.includes(provider)) return out;
    const used = take(last && typeof last === 'object' ? { ...last, provider } : recent?.provider === provider ? recent : {}) || {};
    for (const k of SETTINGS) if (used[k]) out[k] = used[k];
    Object.assign(out, setFor(defaults, provider));
    if (!out.permission) out.permission = MOST_PERMISSIVE;
    return out;
  }
  const own = (d) => !!d && typeof d === 'object' && (d.own === true || ['title', 'prompt', 'after', 'checks'].some((k) => typeof d[k] === 'string' && d[k].trim() !== ''));
  const startsFrom = (draft, kept) => (own(draft) ? take(draft) : take(kept) || take(draft) || take({}));
  const api = { take, of, own, startsFrom, setFor, forProvider, MOST_PERMISSIVE };
  if (typeof module === 'object' && module.exports) module.exports = api;
  else root.BoardStart = api;
})(typeof globalThis !== 'undefined' ? globalThis : this);
