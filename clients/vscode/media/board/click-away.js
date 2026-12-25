// A click elsewhere on the board closes what is open in front of the cards (an open card, New task,
// the chat, the filters), as the X on it does. One click closes the topmost of them only. The page
// says what is open (shell.js, openLayers). A dialog does this for itself (core.js, openDialog).
// The tests read this file too, so it is written to load in both, as order.js is.
//
// The click still does what it was for: the layer closes after the click's own handlers have run.
// Closing it at the press would redraw the cards, and the button under the pointer would lose its
// click. A layer the click has changed is left alone: another card shows in its place, or the
// keyboard went into it, as when a recipe fills in New task.
(function (root) {
  // The pointer moving this far, in pixels, between press and release is a drag or a selection.
  const SLIP = 6;
  // layers(): what is open, topmost first, each { el, id, busy, close }. `el` is the part in front of
  // the cards; a layer without one is a page of its own, with nothing beside it to click. `id` says
  // what it shows, and a busy one stays. menuOpen(): a small menu is open, which this press closes.
  function create({ layers, menuOpen = () => false, focused = () => null, later = (fn) => setTimeout(fn, 0) }) {
    let pressed = null;
    return {
      down(e) {
        pressed = null;
        if (e.button !== 0 || menuOpen() || e.target?.closest?.('dialog, .sel-action')) return;
        const top = layers().find((layer) => layer.el);
        if (top && !top.el.contains(e.target)) pressed = { el: top.el, id: top.id, x: e.clientX, y: e.clientY };
      },
      // A second click of a double-click, and a button pressed from the keyboard, close nothing.
      click(e) {
        const was = pressed;
        pressed = null;
        if (!was || e.detail !== 1 || Math.hypot(e.clientX - was.x, e.clientY - was.y) >= SLIP) return;
        later(() => {
          const now = layers().find((layer) => layer.el === was.el && layer.id === was.id);
          if (now && !now.busy && !now.el.contains(focused())) now.close({ away: true });
        });
      },
    };
  }
  const api = { SLIP, create };
  if (typeof module === 'object' && module.exports) module.exports = api;
  else root.BoardClickAway = api;
})(typeof globalThis !== 'undefined' ? globalThis : this);
