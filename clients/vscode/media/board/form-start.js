// Where the New task form starts: on the agent, sign-in, model, effort, permission and place of the
// last task added on this board, with its two switches (Own worktree, Start it now). The board keeps
// them as the pref ui.new-task, written when a task is added, so every view and window starts
// there. A view's own unsent draft wins: one with words in it, or one you changed since its last
// add. The page uses it (card.js) and the host test reads it, so it loads in both, as order.js does.
//
// The idea is the original app's: a new card starts on what was used last in the workspace
// (media/board/form.js: startOnLastUsed and the lastUsed sent with an add;
// Robert's own Entomatical board, r-spring/entomatical development/entomatica at
// 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee, GNU GPL version 3 by its LICENSE file). Changed: kept by
// the board for every view and window rather than by the editor for the workspace; the place and
// both switches come too; a draft you changed in this view is not overwritten; Bypass permissions
// is carried over only when you turn on "New tasks start on the permission used last" in Controls
// (the pref ui.carry-permission, off until then).
(function (root) {
  const PROVIDERS = ['claude', 'codex', 'grok', 'antigravity'];
  // An effort as a model's list may name one (extension.js, modelsOf).
  const EFFORT = /^[a-z0-9_-]{1,20}$/i;
  const PERMISSIONS = ['ask', 'edits', 'auto', 'plan', 'bypass'];
  const PLACES = ['terminal', 'held', 'panel'];
  // The agents that open in a panel of their own: Claude's, Antigravity's (sidebar 0.6.10, with a
  // 0.13.0 command) and Codex's (sidebar 0.6.14, with a 0.15.0 command). The form itself falls back
  // to a terminal when the command is older.
  const PANELS = ['claude', 'antigravity', 'codex'];
  const text = (value, most) => (typeof value === 'string' && value.length <= most && !/[\r\n]/.test(value) ? value.trim() : '');
  // What the board kept, made safe to use. Null when it holds nothing usable. Bypass comes through
  // only with { bypass: true }: the board's switch, or a view's own pick.
  function take(value, { bypass = false } = {}) {
    if (!value || typeof value !== 'object' || Array.isArray(value)) return null;
    const provider = PROVIDERS.includes(value.provider) ? value.provider : '';
    return {
      provider,
      account: provider ? text(value.account, 200) : '',
      model: provider ? text(value.model, 200) : '',
      effort: provider && typeof value.effort === 'string' && EFFORT.test(value.effort) ? value.effort : '',
      permission: provider && PERMISSIONS.includes(value.permission) && (value.permission !== 'bypass' || bypass === true) ? value.permission : '',
      place: PLACES.includes(value.place) && (value.place !== 'panel' || PANELS.includes(provider)) ? value.place : 'terminal',
      worktree: value.worktree === true,
      start: value.start === true,
    };
  }
  // What a task added from the form leaves for the next one: the form's values, never its words.
  function of(form, options) {
    return take(form, options) || take({});
  }
  // Whether a view's saved draft is its own and unsent: you changed it since its last add, or it has
  // words in it (a draft from before this was kept has only its words to go by).
  function own(draft) {
    if (!draft || typeof draft !== 'object') return false;
    return draft.own === true || ['title', 'prompt', 'after', 'checks'].some((key) => typeof draft[key] === 'string' && draft[key].trim() !== '');
  }
  // The settings the form starts on: the view's own draft (its own Bypass pick included), else the
  // board's last task, else the draft as it is (empty in a view that has none). `options.bypass` is
  // the board's switch.
  function startsFrom(draft, kept, options) {
    const last = take(kept, options);
    if (own(draft)) return take(draft, { bypass: true });
    return last || take(draft, options) || take({});
  }
  const api = { take, of, own, startsFrom };
  if (typeof module === 'object' && module.exports) module.exports = api;
  else root.BoardStart = api;
})(typeof globalThis !== 'undefined' ? globalThis : this);
