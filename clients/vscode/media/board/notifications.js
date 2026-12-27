// Entomatica board page, compact header notification bell popover (F225: bounded 20-item ring buffer).
// Adapted from r-spring/entomatical (development/entomatica at 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee,
// GNU GPL version 3): media/board/notifications.js & src/notifications.ts.
(function (root) {
  'use strict';
  const DEFAULT_NOTIFICATION_CAPACITY = 20;
  const NF_KIND_LABELS = { 'needs-you': 'Needs you', finished: 'Finished', failover: 'Failover', error: 'Error', info: 'Info' };
  const VALID_KINDS = new Set(Object.keys(NF_KIND_LABELS));
  const clampText = (t, max) => { const s = String(t || '').trim(); return s.length > max ? `${s.slice(0, max - 1)}\u2026` : s; };

  function sanitizeNotifications(raw, capacity = DEFAULT_NOTIFICATION_CAPACITY) {
    if (!Array.isArray(raw)) return [];
    const cap = Number.isInteger(capacity) && capacity > 0 ? capacity : DEFAULT_NOTIFICATION_CAPACITY, out = [];
    for (const e of raw) {
      if (out.length >= cap) break;
      if (!e || typeof e !== 'object' || Array.isArray(e) || typeof e.id !== 'string' || !e.id
        || !VALID_KINDS.has(e.kind) || typeof e.title !== 'string' || !e.title.trim() || typeof e.at !== 'string' || !e.at) continue;
      const item = { id: e.id, kind: e.kind, title: clampText(e.title, 240), at: e.at };
      if (typeof e.detail === 'string' && e.detail.trim()) item.detail = clampText(e.detail, 400);
      if (typeof e.cardId === 'string' && e.cardId.trim()) item.cardId = e.cardId.trim();
      out.push(item);
    }
    return out;
  }

  class NotificationRingBuffer {
    constructor(opts = {}) {
      const cap = opts.capacity ?? DEFAULT_NOTIFICATION_CAPACITY;
      this.capacity = Number.isInteger(cap) && cap > 0 ? cap : DEFAULT_NOTIFICATION_CAPACITY;
      this.store = opts.store;
      this.storageKey = opts.storageKey || 'entomatica.notifications.v1';
      this.lastReadKey = opts.lastReadKey || `${this.storageKey}.lastReadId`;
      this.now = typeof opts.now === 'function' ? opts.now : () => new Date();
      this.onChange = typeof opts.onChange === 'function' ? opts.onChange : undefined;
      this.seq = 0;
      const read = typeof this.store?.get === 'function' ? this.store.get(this.lastReadKey) : '';
      this.lastReadId = typeof read === 'string' ? read : (typeof opts.lastReadId === 'string' ? opts.lastReadId : '');
      this.items = sanitizeNotifications(typeof this.store?.get === 'function' ? this.store.get(this.storageKey) : opts.initial, this.capacity);
    }
    keep(most) {
      if (!Number.isInteger(most) || most < 1 || most === this.capacity) return;
      this.capacity = most;
      if (this.items.length <= most) return;
      this.items.length = most;
      this._save(this.storageKey, this.items); this.onChange?.();
    }
    _save(key, val) {
      if (typeof this.store?.update !== 'function') return;
      try { const r = this.store.update(key, val); if (typeof r?.then === 'function') r.catch(() => undefined); } catch {}
    }
    push(input) {
      if (!input || typeof input !== 'object') return undefined;
      const title = typeof input.title === 'string' ? clampText(input.title, 240) : '';
      if (!title) return undefined;
      const kind = VALID_KINDS.has(input.kind) ? input.kind : 'info';
      const detail = typeof input.detail === 'string' && input.detail.trim() ? clampText(input.detail, 400) : undefined;
      const cardId = input.cardId != null && String(input.cardId).trim() ? String(input.cardId).trim() : undefined;
      const at = typeof input.at === 'string' && input.at.trim() ? input.at.trim() : this.now().toISOString();
      const head = this.items[0];
      if (head && head.id !== this.lastReadId && head.kind === kind && head.title === title && (head.detail || '') === (detail || '') && (head.cardId || '') === (cardId || '')) {
        if (head.at !== at) { this.items[0] = { ...head, at }; this._save(this.storageKey, this.items); this.onChange?.(); }
        return { ...this.items[0] };
      }
      const entry = { id: `n-${this.now().getTime().toString(36)}-${(++this.seq).toString(36)}`, kind, title, ...(detail ? { detail } : {}), ...(cardId ? { cardId } : {}), at };
      this.items.unshift(entry);
      if (this.items.length > this.capacity) this.items.length = this.capacity;
      this._save(this.storageKey, this.items); this.onChange?.();
      return { ...entry };
    }
    list() { return this.items.map((item) => ({ ...item })); }
    unreadCount() { if (!this.lastReadId) return this.items.length; const at = this.items.findIndex((i) => i.id === this.lastReadId); return at < 0 ? this.items.length : at; }
    markAllRead() { if (!this.unreadCount()) return false; this.lastReadId = this.items[0].id; this._save(this.lastReadKey, this.lastReadId); this.onChange?.(); return true; }
    clear() { if (!this.items.length) return; this.items = []; this.lastReadId = ''; this._save(this.storageKey, this.items); this._save(this.lastReadKey, ''); this.onChange?.(); }
  }

  function badgeState(items) {
    const list = Array.isArray(items) ? items : [], count = list.length;
    const err = list.some((n) => n?.kind === 'error'), needs = !err && list.some((n) => n?.kind === 'needs-you');
    return { count, hidden: count === 0, label: count > 99 ? '99+' : count ? String(count) : '', tone: err ? 'err' : needs ? 'needs' : '' };
  }

  function createNotificationBell(deps) {
    const { el, icon, button, iconButton, setText, shortAge, send, openCard, getState, getUi, setUi, getTasksById, getBoardRoot, uiScale, currentMode, isShown,
      raf = (fn) => (typeof requestAnimationFrame === 'function' ? requestAnimationFrame(fn) : fn()) } = deps;
    const nfBadge = el('span', { className: 'nf-badge', hidden: true });
    const nfTopBtn = el('button', {
      id: 'notif-btn', type: 'button', className: 'b b-ghost nf-btn', ariaLabel: 'Notifications',
      title: 'Show recent alerts for cards that need your input, finished, or hit errors.',
      data: { focusKey: 'notif-toggle' }, attr: { 'aria-expanded': 'false', 'aria-haspopup': 'dialog' },
      onclick: (e) => { e?.stopPropagation?.(); togglePopover(); },
    }, icon('bell'), nfBadge);
    const nfCount = el('span', { className: 'nf-count' });
    const nfClearBtn = button('Clear', () => send('clearNotifications'), 'Dismiss all notifications from this list.', 'b-ghost');
    const nfCloseBtn = iconButton('Close', 'x', () => closePopover());
    const nfList = el('div', { className: 'nf-list', data: { scroll: 'nf-list' } });
    const nfEmpty = el('div', { className: 'nf-empty', textContent: 'No recent notifications.' });
    const nfPop = el('div', { className: 'pop nf-pop', role: 'dialog', ariaLabel: 'Notifications', hidden: true },
      el('div', { className: 'nf-head' }, el('div', { className: 'nf-head-left' }, el('strong', { textContent: 'Notifications' }), nfCount), el('div', { className: 'nf-head-acts' }, nfClearBtn, nfCloseBtn)), nfList);

    let lastSig = '';
    const items = () => (Array.isArray(getState()?.notifications) ? getState().notifications : []);
    function renderList(list) {
      const byId = getTasksById(), cardTitles = list.map((n) => (n.cardId ? (byId.get(String(n.cardId))?.title || '') : ''));
      const sig = JSON.stringify([list.map((n) => [n.id, n.kind, n.title, n.detail || '', n.cardId || '', n.at]), cardTitles]);
      if (sig === lastSig) return;
      lastSig = sig; setText(nfCount, list.length ? String(list.length) : ''); nfClearBtn.disabled = !list.length;
      if (!list.length) { nfList.replaceChildren(nfEmpty); return; }
      nfList.replaceChildren(...list.map((n, i) => {
        const kind = n.kind in NF_KIND_LABELS ? n.kind : 'info';
        // In milliseconds, as every other age the page paints again (ui.js, paintAges).
        const at = Date.parse(n.at);
        const age = at ? el('span', { className: 'nf-age', textContent: shortAge(at), data: { age: String(at), ageForm: 'short' } }) : null;
        const link = n.cardId && byId.has(String(n.cardId))
          ? el('button', { type: 'button', className: 'nf-link', title: 'Open card', textContent: cardTitles[i] || `#${n.cardId}`, onclick: () => { closePopover(); openCard(String(n.cardId), { focus: true }); } })
          : n.cardId ? el('span', { className: 'nf-card-gone', textContent: `#${n.cardId}` }) : null;
        return el('article', { className: `nf-item k-${kind}` },
          el('div', { className: 'nf-item-head' }, el('span', { className: `nf-kind k-${kind}`, textContent: NF_KIND_LABELS[kind] }), link, age),
          el('div', { className: 'nf-title', textContent: n.title }),
          n.detail ? el('div', { className: 'nf-detail', textContent: n.detail }) : null);
      }));
    }
    function placePopover() {
      if (!getUi().notifOpen || nfPop.hidden) return;
      const rootEl = getBoardRoot();
      if (typeof rootEl?.getBoundingClientRect !== 'function') return;
      if (currentMode() === 'narrow') { nfPop.style.top = nfPop.style.bottom = nfPop.style.left = nfPop.style.right = ''; return; }
      if (!isShown(nfTopBtn)) { nfPop.style.top = '36px'; nfPop.style.right = '12px'; nfPop.style.bottom = nfPop.style.left = ''; return; }
      if (typeof root.EntomaticaCore?.clampPopup === 'function') { root.EntomaticaCore.clampPopup(nfPop, nfTopBtn, rootEl, { gap: 4, align: 'right', scale: uiScale(), margin: 8 }); return; }
      const fr = rootEl.getBoundingClientRect(), s = uiScale(), r = nfTopBtn.getBoundingClientRect();
      const fw = Math.round(fr.width / s), fh = Math.round(fr.height / s), maxW = Math.min(360, Math.max(220, fw - 16));
      const popH = Math.min(nfPop.offsetHeight || 320, Math.max(160, fh - 16));
      let top = Math.round((r.bottom - fr.top) / s) + 4;
      if (top + popH > fh - 8) top = Math.max(8, Math.round((r.top - fr.top) / s) - popH - 4);
      nfPop.style.top = `${Math.max(8, top)}px`; nfPop.style.left = `${Math.max(8, Math.min(Math.round((r.right - fr.left) / s) - maxW, fw - maxW - 8))}px`; nfPop.style.bottom = nfPop.style.right = '';
    }
    const openPopover = () => { setUi({ ...(typeof overlayResetPatch === 'function' ? overlayResetPatch('notif') : { accounts: false, filtersOpen: false }), notifOpen: true }); send('markNotificationsRead'); raf(() => { placePopover(); if (!nfPop.hidden) nfCloseBtn.focus?.(); }); };
    const closePopover = () => { if (!getUi().notifOpen) return; setUi({ notifOpen: false }); if (isShown(nfTopBtn)) nfTopBtn.focus?.(); };
    const togglePopover = () => (getUi().notifOpen ? closePopover() : openPopover());
    const mountOverlays = (c) => { if (c && nfPop.parentNode !== c) c.append(nfPop); };
    const activePopup = () => (getUi().notifOpen && !nfPop.hidden ? { el: nfPop, close: closePopover } : null);
    function sync() {
      const list = items(), open = !!getUi().notifOpen, st = getState();
      const unread = Number.isInteger(st?.notificationsUnread) && st.notificationsUnread >= 0 ? st.notificationsUnread : list.length;
      const badge = badgeState(list.slice(0, unread));
      nfBadge.hidden = badge.hidden; nfBadge.classList.toggle('err', badge.tone === 'err'); nfBadge.classList.toggle('needs', badge.tone === 'needs');
      setText(nfBadge, badge.label); nfTopBtn.setAttribute('aria-expanded', String(open)); nfPop.hidden = !open;
      if (open) { renderList(list); placePopover(); }
    }
    return { button: nfTopBtn, badge: nfBadge, popover: nfPop, listEl: nfList, clearBtn: nfClearBtn, closeBtn: nfCloseBtn, topControl: () => nfTopBtn, mountOverlays, activePopup, openPopover, closePopover, togglePopover, placePopover, sync };
  }

  const api = { DEFAULT_NOTIFICATION_CAPACITY, NF_KIND_LABELS, sanitizeNotifications, NotificationRingBuffer, badgeState, createNotificationBell };
  if (typeof module === 'object' && module.exports) module.exports = api;
  else {
    root.BoardNotifications = api;
    if (typeof document !== 'undefined' && typeof el === 'function' && typeof icon === 'function' && typeof button === 'function' && typeof iconButton === 'function' && typeof boardUi === 'object') {
      const bell = createNotificationBell({ el, icon, button, iconButton, setText, shortAge, send, openCard, getState: () => state, getUi: () => boardUi, setUi, getTasksById: () => renderTasksById, getBoardRoot: () => boardRoot, uiScale, currentMode, isShown });
      Object.assign(root, { notifBoardTopControl: bell.topControl, mountNotifOverlays: bell.mountOverlays, notifBoardPopup: bell.activePopup, syncNotifications: bell.sync });
    }
  }
})(typeof globalThis !== 'undefined' ? globalThis : this);
