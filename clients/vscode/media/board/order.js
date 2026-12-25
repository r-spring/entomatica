// Manual per-lane card ordering persisted under pref ui.order: lane -> [[taskNumber, attempt], ...].
// Adapted from r-spring/entomatical (development/entomatica at 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee,
// GNU GPL version 3): media/board/arrange.js (F197 handPlaces/placeTile).
(function (root) {
  const LANES = ['needs-input', 'review', 'running', 'queued', 'done'];
  const MOST = 500;
  function take(value) {
    const out = {};
    if (!value || typeof value !== 'object' || Array.isArray(value)) return out;
    for (const lane of LANES) {
      if (!Array.isArray(value[lane])) continue;
      const seen = new Set(), kept = [];
      for (const item of value[lane]) {
        if (!Array.isArray(item) || !Number.isInteger(item[0]) || item[0] <= 0 || !Number.isInteger(item[1]) || item[1] < 0 || seen.has(item[0])) continue;
        seen.add(item[0]); kept.push([item[0], item[1]]);
        if (kept.length >= MOST) break;
      }
      if (kept.length) out[lane] = kept;
    }
    return out;
  }
  function places(list, cards) {
    const set = new Map((Array.isArray(list) ? list : []).map(([n, attempt], i) => [n, { i, attempt }]));
    const out = new Map();
    for (const c of cards) { const at = set.get(c.n); if (at && at.attempt === c.attempt) out.set(c.n, at.i); }
    return out;
  }
  function arrange(cards, list, arrivalsLast) {
    const placed = places(list, cards);
    if (!placed.size) return cards.slice();
    const hand = cards.filter((c) => placed.has(c.n)).sort((a, b) => placed.get(a.n) - placed.get(b.n));
    if (arrivalsLast) return [...hand, ...cards.filter((c) => !placed.has(c.n))];
    let last = -1;
    cards.forEach((c, i) => { if (placed.has(c.n)) last = i; });
    return [...cards.filter((c, i) => !placed.has(c.n) && i < last), ...hand, ...cards.filter((c, i) => !placed.has(c.n) && i > last)];
  }
  function move(shown, moved, beside, after) {
    const rest = shown.filter((c) => c.n !== moved.n), at = rest.findIndex((c) => c.n === beside);
    if (at < 0) return null;
    rest.splice(at + (after ? 1 : 0), 0, moved);
    return rest.slice(0, MOST).map((c) => [c.n, c.attempt]);
  }
  const api = { LANES, take, places, arrange, move };
  if (typeof module === 'object' && module.exports) module.exports = api;
  else root.BoardOrder = api;
})(typeof globalThis !== 'undefined' ? globalThis : this);
