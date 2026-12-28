// Selected text stays selected: while some of the board's text is, what the engine sends waits to be drawn, so that it
// can be copied (Ctrl+C, or right-click and Copy). Nothing is copied by selecting it.
// Adapted from r-spring/entomatical (development/entomatica at 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee,
// GNU GPL version 3): media/copy-select.js, without its copying.
const selectHold = (() => {
  const HOLD_MS = 30_000, DOWN_CAP_MS = 10_000;
  let down = false, downAt = 0, since = 0, held = false, before = "", timer, release = null;
  const editable = (n) => !!n?.matches?.("textarea:not([readonly]), input:not([readonly]):not([type=button]):not([type=checkbox]):not([type=radio]), [contenteditable]:not([contenteditable=false])");
  const picked = () => {
    const a = document.activeElement;
    if (a?.matches?.("textarea[readonly], input[readonly]")) return a.value.slice(a.selectionStart, a.selectionEnd);
    if (editable(a)) return "";
    const s = document.getSelection();
    if (!s || s.isCollapsed || !s.rangeCount) return "";
    const at = s.anchorNode?.nodeType === 1 ? s.anchorNode : s.anchorNode?.parentElement;
    return at?.closest?.(".xterm") ? "" : s.toString();
  };
  const letGo = () => { clearTimeout(timer); if (held && !down) { held = false; release?.(); } };
  const hold = () => { since = Date.now(); held = true; clearTimeout(timer); timer = setTimeout(letGo, HOLD_MS); };
  const cancel = () => { if (down) { down = false; downAt = 0; letGo(); } };
  window.addEventListener("pointerdown", (e) => { if (e.button === 0) { before = picked(); down = true; downAt = Date.now(); held = true; } }, true);
  window.addEventListener("pointermove", (e) => { if (down && !(e.buttons & 1)) cancel(); }, true);
  // A press that selected nothing new, such as one on a button, ends the wait: what it does has to show.
  window.addEventListener("pointerup", (e) => { if (e.button === 0) { down = false; downAt = 0; setTimeout(() => { const text = picked(); if (text && text !== before) hold(); else letGo(); }, 0); } }, true);
  for (const ev of ["pointercancel", "dragstart", "dragend"]) window.addEventListener(ev, cancel, true);
  window.addEventListener("blur", cancel);
  window.addEventListener("keydown", (e) => { if (!e.ctrlKey && !e.metaKey && !e.altKey && !e.shiftKey && !["Control", "Meta", "Alt", "Shift"].includes(e.key)) setTimeout(letGo, 0); }, true);
  window.addEventListener("keyup", (e) => { if (e.shiftKey || ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "a")) setTimeout(() => { if (picked()) hold(); }, 0); }, true);
  document.addEventListener("copy", () => setTimeout(letGo, 0));
  document.addEventListener("selectionchange", () => { if (!down && held && !picked()) letGo(); });
  return {
    holding: () => {
      if (down && Date.now() - downAt > DOWN_CAP_MS) cancel();
      return down || (held && Date.now() - since < HOLD_MS && !!picked());
    },
    onRelease: (fn) => { release = fn; },
  };
})();
