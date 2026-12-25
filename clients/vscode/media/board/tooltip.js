// Entomatica board page: solid hover and keyboard-focus tooltip layer.
// Replaces single-line native browser tooltips with a crisp, readable, theme-aware popover
// for every control carrying a `title` attribute (including inside open modal dialogs and over
// disabled buttons). Never intercepts clicks or permanently strips `title`.
(function (root) {
  'use strict';

  // How long the pointer is on a control before its tip shows, on each control anew.
  const SHOW_DELAY_MS = 1500;
  const FOCUS_DELAY_MS = 140;
  // A card drawn anew is on the screen a frame or two before its controls are (content-visibility).
  const REDRAW_MS = 250;
  const VIEWPORT_PAD = 8;
  const ANCHOR_GAP = 7;

  function tipTextOf(node) {
    if (!node || typeof node.getAttribute !== 'function') return '';
    const live = node.getAttribute('title');
    if (typeof live === 'string' && live.trim()) return live.trim();
    const saved = node.dataset ? node.dataset.tipSaved : '';
    return typeof saved === 'string' && saved.trim() ? saved.trim() : '';
  }

  function findTipTarget(start) {
    let cur = start;
    while (cur && cur.nodeType === 1) {
      if (cur.tagName === 'OPTION') return null;
      if (tipTextOf(cur)) return cur;
      cur = cur.parentElement;
    }
    return null;
  }

  // Compute clamped viewport coordinates for a tooltip anchored to `rect`.
  // Prefers below the target; flips above if space below is insufficient and above has more room.
  function computeTipPosition(rect, tipSize, viewport, { gap = ANCHOR_GAP, pad = VIEWPORT_PAD } = {}) {
    const vw = Math.max(1, Number(viewport && viewport.width) || 0);
    const vh = Math.max(1, Number(viewport && viewport.height) || 0);
    const tw = Math.max(0, Number(tipSize && tipSize.width) || 0);
    const th = Math.max(0, Number(tipSize && tipSize.height) || 0);

    const spaceBelow = vh - rect.bottom - gap - pad;
    const spaceAbove = rect.top - gap - pad;
    const placeAbove = spaceBelow < th && spaceAbove > spaceBelow;

    let top = placeAbove ? rect.top - gap - th : rect.bottom + gap;
    const maxTop = Math.max(pad, vh - th - pad);
    top = Math.min(maxTop, Math.max(pad, top));

    let left = rect.left + (rect.width - tw) / 2;
    const maxLeft = Math.max(pad, vw - tw - pad);
    left = Math.min(maxLeft, Math.max(pad, left));

    return { left: Math.round(left), top: Math.round(top), placement: placeAbove ? 'top' : 'bottom' };
  }

  // Left empty, not taken off: without one, the browser shows the title of an element around it.
  function stashTitle(node) {
    if (!node || !node.hasAttribute || !node.hasAttribute('title')) return;
    const val = node.getAttribute('title');
    if (typeof val === 'string' && val.trim()) {
      node.dataset.tipSaved = val;
      node.setAttribute('title', '');
    }
  }

  function restoreTitle(node) {
    if (!node || !node.dataset || !('tipSaved' in node.dataset)) return;
    const saved = node.dataset.tipSaved;
    delete node.dataset.tipSaved;
    // Never overwrite if live code updated `title` while hovered.
    if (saved && node.getAttribute && !node.getAttribute('title')) {
      node.setAttribute('title', saved);
    }
  }

  function attach(doc = typeof document !== 'undefined' ? document : null) {
    if (!doc || !doc.body || typeof doc.createElement !== 'function') return { hide() {}, destroy() {} };

    const tip = doc.createElement('div');
    tip.className = 'vs ea-tip';
    tip.setAttribute('role', 'tooltip');
    tip.hidden = true;

    let active = null; // the control whose tip waits or shows
    let hovered = null; // the control under the pointer
    let shown = false;
    let timer = null; // its wait
    let gone = null; // its card was drawn anew, and no copy of it is there yet

    // The browser shows its own tooltip after half a second for any title left under the pointer. So a
    // control's title is away for as long as the pointer is on it, also when live code sets it again.
    const retitled = typeof MutationObserver === 'function' ? new MutationObserver(() => stashTitle(hovered)) : null;
    function hover(node) {
      if (node === hovered) return;
      if (retitled) retitled.disconnect();
      restoreTitle(hovered);
      hovered = node;
      stashTitle(node);
      if (node && retitled) retitled.observe(node, { attributes: true, attributeFilter: ['title'] });
    }

    function scaleOf() {
      const s = typeof uiScale === 'function' ? uiScale() : 1;
      return Number.isFinite(s) && s > 0 ? s : 1;
    }

    function clearTimer() {
      if (timer !== null) {
        clearTimeout(timer);
        timer = null;
      }
    }

    function hide() {
      clearTimer();
      clearTimeout(gone);
      gone = null;
      shown = false;
      active = null;
      tip.hidden = true;
      tip.removeAttribute('data-placement');
    }

    // The board draws a card anew each time its session reports something. The pointer is still where it
    // was, so the wait, or the tip, goes on with the copy of its control, unless none is there soon.
    function lose() {
      if (active.isConnected) hide();
      else if (gone === null) gone = setTimeout(hide, REDRAW_MS);
    }

    function showNow(node) {
      if (!node || !node.isConnected) {
        hide();
        return;
      }
      const text = tipTextOf(node);
      if (!text) {
        hide();
        return;
      }
      const host = (typeof node.closest === 'function' && node.closest('dialog[open]')) || doc.body;
      if (tip.parentNode !== host) host.appendChild(tip);

      tip.textContent = text;
      tip.style.left = '-9999px';
      tip.style.top = '-9999px';
      tip.hidden = false;

      const s = scaleOf();
      const raw = node.getBoundingClientRect();
      const rect = {
        left: raw.left / s,
        top: raw.top / s,
        right: raw.right / s,
        bottom: raw.bottom / s,
        width: raw.width / s,
        height: raw.height / s,
      };
      const tipRect = tip.getBoundingClientRect();
      const tipSize = { width: tipRect.width / s, height: tipRect.height / s };
      const viewport = {
        width: (doc.documentElement.clientWidth || (typeof window !== 'undefined' ? window.innerWidth : 800)) / s,
        height: (doc.documentElement.clientHeight || (typeof window !== 'undefined' ? window.innerHeight : 600)) / s,
      };
      const pos = computeTipPosition(rect, tipSize, viewport);
      tip.style.left = `${pos.left}px`;
      tip.style.top = `${pos.top}px`;
      tip.dataset.placement = pos.placement;
      shown = true;
    }

    function enter(node, delay) {
      // Turned off in Settings: neither this one nor the browser's own.
      if (typeof partOn === 'function' && !partOn('notice.tips')) { hide(); return; }
      if (node === active) return;
      if (active && !active.isConnected) {
        clearTimeout(gone);
        gone = null;
        active = node;
        if (timer === null) showNow(node);
        return;
      }
      hide();
      active = node;
      timer = setTimeout(() => {
        timer = null;
        if (active.isConnected) showNow(active);
        else lose();
      }, delay);
    }

    function hitUnderPointer(e) {
      const direct = findTipTarget(e.target);
      if (direct) return direct;
      if (typeof doc.elementsFromPoint !== 'function') return null;
      const list = doc.elementsFromPoint(e.clientX, e.clientY);
      for (const item of list) {
        if (item === tip) continue;
        const found = findTipTarget(item);
        if (found) return found;
      }
      return null;
    }

    const onPointerMove = (e) => {
      if (e.buttons) {
        if (shown || active) hide();
        return;
      }
      const target = hitUnderPointer(e);
      hover(target);
      if (!target) {
        if (active) lose();
        return;
      }
      // Only a move starts a wait. A redraw under a still pointer sends `pointerover` alone, which goes on with one.
      if (active || e.type === 'pointermove') enter(target, SHOW_DELAY_MS);
    };

    const onFocusIn = (e) => {
      const el = e.target;
      if (!el || el.nodeType !== 1) return;
      if (el.matches && (el.matches('input[type="text"], input[type="search"], textarea, [contenteditable]') || !el.matches(':focus-visible'))) return;
      const target = findTipTarget(el);
      if (target) enter(target, FOCUS_DELAY_MS);
    };

    const onPointerDown = () => hide();
    const onKeyDown = () => hide();
    const onWheel = () => { if (active) hide(); };
    const onBlur = () => hide();
    const onLeaveDoc = () => { hover(null); hide(); };
    // A card drawn anew also gets its focus and its place in the lane back. Neither is the person leaving
    // the control under the pointer: only a tip the keyboard brought goes with the focus.
    const onFocusOut = () => { if (active !== hovered) hide(); };
    const onScroll = () => { if (shown && active.isConnected) showNow(active); };

    doc.addEventListener('pointerover', onPointerMove, true);
    doc.addEventListener('pointermove', onPointerMove, true);
    doc.addEventListener('pointerdown', onPointerDown, true);
    doc.addEventListener('click', onPointerDown, true);
    doc.addEventListener('keydown', onKeyDown, true);
    doc.addEventListener('wheel', onWheel, { capture: true, passive: true });
    doc.addEventListener('scroll', onScroll, { capture: true, passive: true });
    doc.addEventListener('focusin', onFocusIn, true);
    doc.addEventListener('focusout', onFocusOut, true);
    doc.addEventListener('pointerleave', onLeaveDoc);
    if (typeof window !== 'undefined' && window.addEventListener) {
      window.addEventListener('blur', onBlur);
    }

    return {
      hide,
      destroy() {
        onLeaveDoc();
        doc.removeEventListener('pointerover', onPointerMove, true);
        doc.removeEventListener('pointermove', onPointerMove, true);
        doc.removeEventListener('pointerdown', onPointerDown, true);
        doc.removeEventListener('click', onPointerDown, true);
        doc.removeEventListener('keydown', onKeyDown, true);
        doc.removeEventListener('wheel', onWheel, true);
        doc.removeEventListener('scroll', onScroll, true);
        doc.removeEventListener('focusin', onFocusIn, true);
        doc.removeEventListener('focusout', onFocusOut, true);
        doc.removeEventListener('pointerleave', onLeaveDoc);
        if (typeof window !== 'undefined' && window.removeEventListener) {
          window.removeEventListener('blur', onBlur);
        }
        if (tip.parentNode) tip.remove();
      },
    };
  }

  const api = {
    SHOW_DELAY_MS,
    FOCUS_DELAY_MS,
    tipTextOf,
    findTipTarget,
    computeTipPosition,
    stashTitle,
    restoreTitle,
    attach,
  };

  if (typeof module === 'object' && module.exports) {
    module.exports = api;
  } else {
    root.BoardTooltip = api;
    if (typeof document !== 'undefined') {
      const start = () => {
        if (!root.__boardTooltipInstance) root.__boardTooltipInstance = attach(document);
      };
      if (document.body) start();
      else document.addEventListener('DOMContentLoaded', start, { once: true });
    }
  }
})(typeof globalThis !== 'undefined' ? globalThis : this);
