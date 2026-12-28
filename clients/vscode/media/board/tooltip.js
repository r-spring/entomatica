// Entomatica board page: theme-aware hover and focus tooltip layer for `title` controls.
// Shows after 1.5s on each control anew while suppressing native browser tooltips via title="",
// survives card redraws under a still pointer, fast-paths unchanged pointermove targets, and
// only runs elementsFromPoint over containers with disabled controls.
(function (root) {
  'use strict';
  const SHOW_DELAY_MS = 1500, FOCUS_DELAY_MS = 140, REDRAW_MS = 250, VIEWPORT_PAD = 8, ANCHOR_GAP = 7;

  const tipTextOf = (node) => { if (typeof node?.getAttribute !== 'function') return ''; const s = node.getAttribute('title') || node.dataset?.tipSaved || ''; return typeof s === 'string' ? s.trim() : ''; };
  function findTipTarget(start) { for (let c = start; c && c.nodeType === 1; c = c.parentElement) { if (c.tagName === 'OPTION') return null; if (tipTextOf(c)) return c; } return null; }
  function computeTipPosition(rect, tipSize, viewport, { gap = ANCHOR_GAP, pad = VIEWPORT_PAD } = {}) {
    const vw = Math.max(1, Number(viewport?.width) || 0), vh = Math.max(1, Number(viewport?.height) || 0), tw = Math.max(0, Number(tipSize?.width) || 0), th = Math.max(0, Number(tipSize?.height) || 0);
    const below = vh - rect.bottom - gap - pad, above = rect.top - gap - pad, up = below < th && above > below;
    return { left: Math.round(Math.min(Math.max(pad, vw - tw - pad), Math.max(pad, rect.left + (rect.width - tw) / 2))), top: Math.round(Math.min(Math.max(pad, vh - th - pad), Math.max(pad, up ? rect.top - gap - th : rect.bottom + gap))), placement: up ? 'top' : 'bottom' };
  }
  // Empty string rather than removeAttribute so the browser will not fall back to an ancestor's title.
  const stashTitle = (n) => { const v = n?.hasAttribute?.('title') ? n.getAttribute('title') : ''; if (typeof v === 'string' && v.trim()) { n.dataset.tipSaved = v; n.setAttribute('title', ''); } };
  const restoreTitle = (n) => { if (!n?.dataset || !('tipSaved' in n.dataset)) return; const s = n.dataset.tipSaved; delete n.dataset.tipSaved; if (s && n.getAttribute && !n.getAttribute('title')) n.setAttribute('title', s); };

  function attach(doc = typeof document !== 'undefined' ? document : null) {
    if (!doc?.body || typeof doc.createElement !== 'function') return { hide() {}, destroy() {} };
    const tip = doc.createElement('div');
    tip.className = 'vs ea-tip'; tip.setAttribute('role', 'tooltip'); tip.hidden = true;
    let active = null, hovered = null, shown = false, timer = null, gone = null, scrollRaf = null, lastRawTarget = null, lastRawHadActive = false;
    let lastX = -1, lastY = -1, lastHitAt = 0, lastHitX = -1, lastHitY = -1;
    const DISABLED_HOSTS = '.acts, .acts-end, .row, .add, .cmp-tools, .d-head, .cb-compose-row, .ac-a, .nf-head-acts, .ea-bar, .type-keys, .cmp-opts';

    const retitled = typeof MutationObserver === 'function' ? new MutationObserver(() => stashTitle(hovered)) : null;
    function hover(node) {
      if (node === hovered) return;
      retitled?.disconnect(); restoreTitle(hovered); hovered = node; stashTitle(node);
      if (node && retitled) retitled.observe(node, { attributes: true, attributeFilter: ['title'] });
    }
    function hide() {
      if (timer !== null) { clearTimeout(timer); timer = null; }
      if (scrollRaf !== null && typeof cancelAnimationFrame === 'function') { cancelAnimationFrame(scrollRaf); scrollRaf = null; }
      clearTimeout(gone); gone = null;
      lastRawTarget = null; lastRawHadActive = false;
      shown = false; active = null;
      tip.hidden = true; tip.removeAttribute('data-placement');
    }
    function lose() {
      lastRawTarget = null; lastRawHadActive = false;
      if (active.isConnected) hide();
      else if (gone === null) gone = setTimeout(hide, REDRAW_MS);
    }
    function showNow(node) {
      const text = node?.isConnected ? tipTextOf(node) : '';
      if (!text) { hide(); return; }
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
      if (typeof partOn === 'function' && !partOn('notice.tips')) { hide(); return; }
      if (node === active) return;
      if (active && !active.isConnected) {
        clearTimeout(gone); gone = null; active = node;
        if (timer === null) showNow(node);
        return;
      }
      hide(); active = node;
      timer = setTimeout(() => {
        timer = null;
        if (active?.isConnected) showNow(active);
        else {
          const hit = lastX >= 0 ? hitPoint(lastX, lastY) : null;
          if (hit) { active = hit; hover(hit); showNow(hit); } else lose();
        }
      }, delay);
    }
    const hitPoint = (x, y) => {
      if (typeof doc.elementsFromPoint !== 'function') return null;
      // Only what is on top there: under a dialog or a pop-up lie the cards it covers.
      return findTipTarget(doc.elementsFromPoint(x, y).find((item) => item !== tip));
    };
    const onPointerMove = (e) => {
      lastX = e.clientX; lastY = e.clientY;
      if (e.buttons) { lastRawTarget = null; lastRawHadActive = false; if (shown || active) hide(); return; }
      if (e.target === lastRawTarget && (!lastRawHadActive || active?.isConnected) && (e.type !== 'pointermove' || lastRawHadActive || !hovered)) return;
      const direct = findTipTarget(e.target);
      let hasDisabled = false, target = direct;
      if (!direct && e.target?.nodeType === 1 && e.target.matches?.(DISABLED_HOSTS)) {
        const now = Date.now();
        if (e.type !== 'pointermove' || now - lastHitAt >= 48 || Math.hypot(e.clientX - lastHitX, e.clientY - lastHitY) >= 4) {
          hasDisabled = !!e.target.querySelector?.(':disabled[title], :disabled[data-tip-saved]');
          if (hasDisabled) { lastHitAt = now; lastHitX = e.clientX; lastHitY = e.clientY; target = hitPoint(e.clientX, e.clientY); }
        } else {
          return;
        }
      }
      hover(target);
      if (!target) {
        if (active) lose();
        else { lastRawTarget = hasDisabled ? null : e.target; lastRawHadActive = false; }
        return;
      }
      if (active || e.type === 'pointermove') enter(target, SHOW_DELAY_MS);
      lastRawTarget = hasDisabled ? null : e.target; lastRawHadActive = !!active;
    };
    const onFocusIn = (e) => {
      const n = e.target;
      if (!n || n.nodeType !== 1 || (n.matches && (n.matches('input[type="text"], input[type="search"], textarea, [contenteditable]') || !n.matches(':focus-visible')))) return;
      const target = findTipTarget(n);
      if (target) enter(target, FOCUS_DELAY_MS);
    };
    const onWheel = () => { if (active) hide(); };
    const onFocusOut = () => { if (active !== hovered) hide(); };
    const onScroll = () => {
      if (!shown || !active?.isConnected || scrollRaf !== null) return;
      if (typeof requestAnimationFrame === 'function') {
        scrollRaf = requestAnimationFrame(() => { scrollRaf = null; if (shown && active?.isConnected) showNow(active); });
      } else showNow(active);
    };
    const onLeaveDoc = () => { hover(null); hide(); };
    const docEvs = [
      ['pointerover', onPointerMove, true], ['pointermove', onPointerMove, true], ['pointerdown', hide, true], ['click', hide, true], ['keydown', hide, true],
      ['wheel', onWheel, { capture: true, passive: true }], ['scroll', onScroll, { capture: true, passive: true }],
      ['focusin', onFocusIn, true], ['focusout', onFocusOut, true], ['pointerleave', onLeaveDoc, false],
    ];
    for (const [ev, fn, opt] of docEvs) doc.addEventListener(ev, fn, opt);
    if (typeof window !== 'undefined') window.addEventListener?.('blur', hide);
    return {
      hide,
      destroy() {
        onLeaveDoc();
        for (const [ev, fn, opt] of docEvs) doc.removeEventListener(ev, fn, typeof opt === 'object' ? opt.capture : opt);
        if (typeof window !== 'undefined') window.removeEventListener?.('blur', hide);
        tip.remove?.();
      },
    };
  }

  const api = { SHOW_DELAY_MS, FOCUS_DELAY_MS, tipTextOf, findTipTarget, computeTipPosition, stashTitle, restoreTitle, attach };
  if (typeof module === 'object' && module.exports) module.exports = api;
  else {
    root.BoardTooltip = api;
    if (typeof document !== 'undefined') {
      const start = () => { if (!root.__boardTooltipInstance) root.__boardTooltipInstance = attach(document); };
      if (document.body) start(); else document.addEventListener('DOMContentLoaded', start, { once: true });
    }
  }
})(typeof globalThis !== 'undefined' ? globalThis : this);
