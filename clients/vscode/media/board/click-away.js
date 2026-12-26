// A click elsewhere on the board closes the topmost open layer (shell.js, openLayers), after the
// click's own handlers run. Dialogs handle click-away themselves (core.js, openDialog).
(function (root) {
  const SLIP = 6;
  function create({ layers, menuOpen = () => false, focused = () => null, later = (fn) => setTimeout(fn, 0) }) {
    let pressed = null;
    return {
      down(e) {
        pressed = null;
        if (e.button !== 0 || menuOpen() || e.target?.closest?.('dialog, .sel-action, .theme-pick')) return;
        const top = layers().find((layer) => layer.el);
        if (top && !top.el.contains(e.target)) pressed = { el: top.el, id: top.id, x: e.clientX, y: e.clientY };
      },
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
