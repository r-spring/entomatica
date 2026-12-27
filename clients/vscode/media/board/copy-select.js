// Copy on select (F142): copies non-editable selections via editor (Settings: keys.copyOnSelect) and holds redraws until release.
// Adapted from r-spring/entomatical (development/entomatica at 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee,
// GNU GPL version 3): media/copy-select.js.
const copyOnSelect = (() => {
  const HOLD_MS = 2_000, DOWN_CAP_MS = 10_000, MAX = 1_000_000;
  let down = false, downAt = 0, since = 0, held = false, timer, release = null;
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
  const copy = () => { const text = picked(); if (!text) return; since = Date.now(); held = true; clearTimeout(timer); timer = setTimeout(letGo, HOLD_MS); if (partOn("keys.copyOnSelect")) send("copyText", { text: text.slice(0, MAX) }); };
  const cancel = () => { if (down) { down = false; downAt = 0; letGo(); } };
  window.addEventListener("pointerdown", (e) => { if (e.button === 0) { down = true; downAt = Date.now(); held = true; } }, true);
  window.addEventListener("pointermove", (e) => { if (down && !(e.buttons & 1)) cancel(); }, true);
  window.addEventListener("pointerup", (e) => { if (e.button === 0) { down = false; downAt = 0; setTimeout(() => { copy(); if (!picked()) letGo(); }, 0); } }, true);
  for (const ev of ["pointercancel", "dragstart", "dragend"]) window.addEventListener(ev, cancel, true);
  window.addEventListener("blur", cancel);
  window.addEventListener("keyup", (e) => { if (e.shiftKey || ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "a")) setTimeout(copy, 0); }, true);
  document.addEventListener("selectionchange", () => { if (!down && held && !picked()) letGo(); });
  return {
    holding: () => {
      if (down && Date.now() - downAt > DOWN_CAP_MS) cancel();
      return down || (held && Date.now() - since < HOLD_MS && !!picked());
    },
    onRelease: (fn) => { release = fn; },
  };
})();
