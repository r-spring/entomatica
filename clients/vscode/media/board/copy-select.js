// Entomatica board page, copy on select: text selected anywhere on the board that cannot be typed
// into goes to the clipboard through the editor, and the editor's redraws wait while it is being
// selected, so that a selection is not wiped out under the pointer.
//
// Adapted from Robert's own Entomatical board (r-spring/entomatical, the reference snapshot in this
// repository, imported from development/entomatica at 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee,
// GNU GPL version 3 by its LICENSE file): media/copy-select.js (F142 in its list).
// Changed: made once here for this page, sending "copyText" to the editor, and holding only the
// redraws the editor asks for (queueRender in board.js). It is a switch in Settings (keys.copyOnSelect).
const copyOnSelect = (() => {
  const HOLD_MS = 2_000, MAX = 1_000_000;
  let down = false, since = 0, held = false, timer;
  let release = null;
  const editable = (n) => !!n?.matches?.("textarea:not([readonly]), input:not([readonly]):not([type=button]):not([type=checkbox]):not([type=radio]), [contenteditable]:not([contenteditable=false])");
  const selected = () => {
    if (editable(document.activeElement)) return "";
    const s = document.getSelection();
    if (!s || s.isCollapsed || !s.rangeCount) return "";
    const at = s.anchorNode?.nodeType === 1 ? s.anchorNode : s.anchorNode?.parentElement;
    return at?.closest?.(".xterm") ? "" : s.toString();
  };
  const readOnlyBox = () => { const a = document.activeElement; return a?.matches?.("textarea[readonly], input[readonly]") ? a.value.slice(a.selectionStart, a.selectionEnd) : ""; };
  const letGo = () => { clearTimeout(timer); if (held && !down) { held = false; release?.(); } };
  const copy = () => {
    const text = readOnlyBox() || selected();
    if (!text) return;
    since = Date.now(); held = true; clearTimeout(timer); timer = setTimeout(letGo, HOLD_MS);
    if (partOn("keys.copyOnSelect")) send("copyText", { text: text.length > MAX ? text.slice(0, MAX) : text });
  };
  const cancelPointer = () => { if (down) { down = false; letGo(); } };
  window.addEventListener("pointerdown", (e) => { if (e.button === 0) { down = true; held = true; } }, true);
  window.addEventListener("pointerup", (e) => { if (e.button === 0) { down = false; setTimeout(() => { copy(); if (!selected() && !readOnlyBox()) letGo(); }, 0); } }, true);
  for (const ev of ["pointercancel", "dragstart", "dragend"]) window.addEventListener(ev, cancelPointer, true);
  window.addEventListener("blur", cancelPointer);
  window.addEventListener("keyup", (e) => { if (e.shiftKey || ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "a")) setTimeout(copy, 0); }, true);
  document.addEventListener("selectionchange", () => { if (!down && held && !selected() && !readOnlyBox()) letGo(); });
  return {
    holding: () => down || (held && Date.now() - since < HOLD_MS && !!(selected() || readOnlyBox())),
    // What to do once the hold ends: board.js draws what waited.
    onRelease: (fn) => { release = fn; },
  };
})();
