// The order of the cards in a lane that you set by dragging, or with Move up and Move down. The
// board keeps it under the pref ui.order: lane -> [[task number, attempt], ...], in the order set.
// The page draws with it (shell.js, orderedCards) and the host test reads it, so it is written to
// load in both, as manifest.js is.
//
// The idea is F197 in the original app's list (media/board/arrange.js, its
// handPlaces and placeTile; Robert's own Entomatical board, r-spring/entomatical development/entomatica
// at 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee, GNU GPL version 3 by its LICENSE file). Changed: kept
// as a board pref and not in the editor's workspace state, and a card keeps its place while it has
// the attempt it had when it was placed, since the command says when a task last changed but not
// when it entered its lane. Only the order shown changes: no task's state does.
(function (root) {
  const LANES = ['needs-input', 'review', 'running', 'queued', 'done'];
  const MOST = 500;
  // What the board kept, made safe to use: known lanes only, each a list of whole-number pairs.
  function take(value) {
    const out = {};
    if (!value || typeof value !== 'object' || Array.isArray(value)) return out;
    for (const lane of LANES) {
      const list = value[lane];
      if (!Array.isArray(list)) continue;
      const seen = new Set();
      const kept = [];
      for (const item of list) {
        if (!Array.isArray(item) || !Number.isInteger(item[0]) || item[0] <= 0 || !Number.isInteger(item[1]) || item[1] < 0 || seen.has(item[0])) continue;
        seen.add(item[0]);
        kept.push([item[0], item[1]]);
        if (kept.length >= MOST) break;
      }
      if (kept.length) out[lane] = kept;
    }
    return out;
  }
  // The cards that keep a place you set: each named in the lane's list with the attempt it has now.
  // A card that ran again since then goes where a new arrival goes. Answers number -> place.
  function places(list, cards) {
    const set = new Map();
    (Array.isArray(list) ? list : []).forEach(([n, attempt], i) => set.set(n, { i, attempt }));
    const out = new Map();
    for (const card of cards) {
      const at = set.get(card.n);
      if (at && at.attempt === card.attempt) out.set(card.n, at.i);
    }
    return out;
  }
  // The lane's cards, given in the lane's own order, with those you placed in your order. The others
  // arrive where the lane's own order puts something new: last where the oldest lead, else first.
  // Where the newest lead, a card the lane's own order puts after every placed one is older than
  // them all (one past the most a list keeps) and stays at the end.
  function arrange(cards, list, arrivalsLast) {
    const placed = places(list, cards);
    if (!placed.size) return cards.slice();
    const hand = cards.filter((c) => placed.has(c.n)).sort((a, b) => placed.get(a.n) - placed.get(b.n));
    if (arrivalsLast) return [...hand, ...cards.filter((c) => !placed.has(c.n))];
    let last = -1;
    cards.forEach((c, i) => { if (placed.has(c.n)) last = i; });
    const first = cards.filter((c, i) => !placed.has(c.n) && i < last), tail = cards.filter((c, i) => !placed.has(c.n) && i > last);
    return [...first, ...hand, ...tail];
  }
  // The lane's new list once a card is put just before or just after another: every card of the
  // lane in the order drawn now, with the moved one taken out and put back beside the other.
  function move(shown, moved, beside, after) {
    const rest = shown.filter((c) => c.n !== moved.n);
    const at = rest.findIndex((c) => c.n === beside);
    if (at < 0) return null;
    rest.splice(at + (after ? 1 : 0), 0, moved);
    return rest.slice(0, MOST).map((c) => [c.n, c.attempt]);
  }
  const api = { LANES, take, places, arrange, move };
  if (typeof module === 'object' && module.exports) module.exports = api;
  else root.BoardOrder = api;
})(typeof globalThis !== 'undefined' ? globalThis : this);
