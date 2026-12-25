// Entomatica board page: theme-aware hover and focus tooltip layer for `title` controls.
// Fast-paths unchanged pointermove targets, coalesces hit-testing in rAF, only runs elementsFromPoint
// over containers with disabled controls, and reuses clampPopup when in the browser.
(function (root) {
  'use strict';
  const SHOW_DELAY_MS = 260, SWITCH_DELAY_MS = 80, FOCUS_DELAY_MS = 140, VIEWPORT_PAD = 8, ANCHOR_GAP = 7;

  const tipTextOf = (node) => { if (typeof node?.getAttribute !== 'function') return ''; const s = node.getAttribute('title') || node.dataset?.tipSaved || ''; return typeof s === 'string' ? s.trim() : ''; };
  function findTipTarget(start) { for (let c = start; c && c.nodeType === 1; c = c.parentElement) { if (c.tagName === 'OPTION') return null; if (tipTextOf(c)) return c; } return null; }
  function computeTipPosition(rect, tipSize, viewport, { gap = ANCHOR_GAP, pad = VIEWPORT_PAD } = {}) {
    const vw = Math.max(1, Number(viewport?.width) || 0), vh = Math.max(1, Number(viewport?.height) || 0), tw = Math.max(0, Number(tipSize?.width) || 0), th = Math.max(0, Number(tipSize?.height) || 0);
    const below = vh - rect.bottom - gap - pad, above = rect.top - gap - pad, up = below < th && above > below;
    return { left: Math.round(Math.min(Math.max(pad, vw - tw - pad), Math.max(pad, rect.left + (rect.width - tw) / 2))), top: Math.round(Math.min(Math.max(pad, vh - th - pad), Math.max(pad, up ? rect.top - gap - th : rect.bottom + gap))), placement: up ? 'top' : 'bottom' };
  }
  const stashTitle = (n) => { const v = n?.hasAttribute?.('title') ? n.getAttribute('title') : ''; if (typeof v === 'string' && v.trim()) { n.dataset.tipSaved = v; n.removeAttribute('title'); } };
  const restoreTitle = (n) => { if (!n?.dataset || !('tipSaved' in n.dataset)) return; const s = n.dataset.tipSaved; delete n.dataset.tipSaved; if (s && n.hasAttribute && !n.hasAttribute('title')) n.setAttribute('title', s); };

  function attach(doc = typeof document !== 'undefined' ? document : null) {
    if (!doc?.body || typeof doc.createElement !== 'function') return { hide() {}, destroy() {} };
    const tip = doc.createElement('div');
    tip.className = 'vs ea-tip'; tip.setAttribute('role', 'tooltip'); tip.hidden = true;
    const raf = typeof requestAnimationFrame === 'function' ? requestAnimationFrame : (fn) => setTimeout(fn, 0);
    const caf = typeof cancelAnimationFrame === 'function' ? cancelAnimationFrame : clearTimeout;
    let active = null, shown = false, timer = null, moveRaf = null, pending = null, lastRawTarget = null, lastShownAt = 0;

    function hide() {
      if (timer !== null) { clearTimeout(timer); timer = null; }
      pending = null;
      if (moveRaf !== null) { caf(moveRaf); moveRaf = null; }
      lastRawTarget = null;
      if (shown) { shown = false; lastShownAt = Date.now(); }
      tip.hidden = true; tip.removeAttribute('data-placement');
      if (active) { restoreTitle(active); active = null; }
    }
    function showNow(node) {
      const text = node?.isConnected ? tipTextOf(node) : '';
      if (!text) { hide(); return; }
      stashTitle(node);
      const host = node.closest?.('dialog[open]') || doc.body;
      if (tip.parentNode !== host) host.appendChild(tip);
      tip.textContent = text; tip.style.left = '-9999px'; tip.style.top = '-9999px'; tip.hidden = false;
      if (typeof root.EntomaticaCore?.clampPopup === 'function') {
        const pos = root.EntomaticaCore.clampPopup(tip, node, null, { gap: ANCHOR_GAP, align: 'center', margin: VIEWPORT_PAD });
        tip.dataset.placement = pos.flipped ? 'top' : 'bottom';
      } else {
        const s = (typeof uiScale === 'function' && uiScale()) || 1, r = node.getBoundingClientRect(), tr = tip.getBoundingClientRect();
        const pos = computeTipPosition(
          { left: r.left / s, top: r.top / s, right: r.right / s, bottom: r.bottom / s, width: r.width / s, height: r.height / s },
          { width: tr.width / s, height: tr.height / s },
          { width: (doc.documentElement.clientWidth || (typeof window !== 'undefined' ? window.innerWidth : 800)) / s, height: (doc.documentElement.clientHeight || (typeof window !== 'undefined' ? window.innerHeight : 600)) / s },
        );
        tip.style.left = `${pos.left}px`; tip.style.top = `${pos.top}px`; tip.dataset.placement = pos.placement;
      }
      shown = true;
    }
    function enter(node, delay) {
      if (node === active && (shown || timer !== null)) return;
      if (active && active !== node) restoreTitle(active);
      if (timer !== null) clearTimeout(timer);
      active = node; stashTitle(node);
      const warm = shown || Date.now() - lastShownAt < 250;
      timer = setTimeout(() => { timer = null; showNow(node); }, warm ? Math.min(delay, SWITCH_DELAY_MS) : delay);
    }
    const hitPoint = (x, y) => {
      if (typeof doc.elementsFromPoint !== 'function') return null;
      for (const item of doc.elementsFromPoint(x, y)) if (item !== tip) { const f = findTipTarget(item); if (f) return f; }
      return null;
    };
    const flushMove = () => {
      moveRaf = null; const p = pending; pending = null;
      if (!p) return;
      const direct = findTipTarget(p.target);
      const hasDisabled = !direct && p.target?.nodeType === 1 && !!p.target.querySelector?.(':disabled');
      lastRawTarget = hasDisabled ? null : p.target;
      const target = direct || (hasDisabled ? hitPoint(p.x, p.y) : null);
      if (!target) { if (active) hide(); return; }
      if (target !== active) enter(target, SHOW_DELAY_MS);
    };
    const onPointerMove = (e) => {
      if (e.buttons) { lastRawTarget = null; if (shown || active) hide(); return; }
      if (e.target === lastRawTarget) return;
      pending = { target: e.target, x: e.clientX, y: e.clientY };
      if (moveRaf === null) moveRaf = raf(flushMove);
    };
    const onFocusIn = (e) => {
      const n = e.target;
      if (!n || n.nodeType !== 1 || (n.matches && (n.matches('input[type="text"], input[type="search"], textarea, [contenteditable]') || !n.matches(':focus-visible')))) return;
      const target = findTipTarget(n);
      if (target) enter(target, FOCUS_DELAY_MS);
    };
    const onScroll = () => { if (shown || active) hide(); };
    const docEvs = [
      ['pointermove', onPointerMove, true], ['pointerdown', hide, true], ['click', hide, true], ['keydown', hide, true],
      ['wheel', onScroll, { capture: true, passive: true }], ['scroll', onScroll, { capture: true, passive: true }],
      ['focusin', onFocusIn, true], ['focusout', hide, true], ['pointerleave', hide, false],
    ];
    for (const [ev, fn, opt] of docEvs) doc.addEventListener(ev, fn, opt);
    if (typeof window !== 'undefined') window.addEventListener?.('blur', hide);
    return {
      hide,
      destroy() {
        hide();
        for (const [ev, fn, opt] of docEvs) doc.removeEventListener(ev, fn, typeof opt === 'object' ? opt.capture : opt);
        if (typeof window !== 'undefined') window.removeEventListener?.('blur', hide);
        tip.remove?.();
      },
    };
  }

  const api = { SHOW_DELAY_MS, SWITCH_DELAY_MS, FOCUS_DELAY_MS, tipTextOf, findTipTarget, computeTipPosition, stashTitle, restoreTitle, attach };
  if (typeof module === 'object' && module.exports) module.exports = api;
  else {
    root.BoardTooltip = api;
    if (typeof document !== 'undefined') {
      const start = () => { if (!root.__boardTooltipInstance) root.__boardTooltipInstance = attach(document); };
      if (document.body) start(); else document.addEventListener('DOMContentLoaded', start, { once: true });
    }
  }
})(typeof globalThis !== 'undefined' ? globalThis : this);
