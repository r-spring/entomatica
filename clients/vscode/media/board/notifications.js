// Entomatica board page, compact header notification bell popover (F225: bounded 20-item recent
// notifications ring buffer with click-away popover; zero per-card unread chrome).
//
// Adapted from Robert's own Entomatical board (the reference snapshot in this repository, imported
// from r-spring/entomatical, branch development/entomatica, revision
// 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee, GNU GPL version 3 by its LICENSE file):
//   media/board/notifications.js (nfBadge, nfTopBtn, nfPop, nfRenderList,
//                                                        nfPlacePopover, syncNotifications)
//   src/notifications.ts         (NotificationRingBuffer, capacity 20,
//                                                        consecutive duplicate deduplication)
// Changed: packaged as a UMD module (`BoardNotifications` in the browser, CommonJS export in Node)
// so unit tests verify the ring buffer, badge severity rules, and popover controller without a
// live VS Code window; its button is in the board's bar, or at the foot of a workspace (bar.js).
(function (root) {
  'use strict';

  const DEFAULT_NOTIFICATION_CAPACITY = 20;
  const NF_KIND_LABELS = {
    'needs-you': 'Needs you',
    finished: 'Finished',
    failover: 'Failover',
    error: 'Error',
    info: 'Info',
  };
  const VALID_KINDS = new Set(Object.keys(NF_KIND_LABELS));

  function clampText(text, max) {
    const str = String(text || '').trim();
    return str.length > max ? `${str.slice(0, max - 1)}\u2026` : str;
  }

  function sanitizeNotifications(raw, capacity = DEFAULT_NOTIFICATION_CAPACITY) {
    if (!Array.isArray(raw)) return [];
    const cap = Number.isInteger(capacity) && capacity > 0 ? capacity : DEFAULT_NOTIFICATION_CAPACITY;
    const out = [];
    for (const entry of raw) {
      if (out.length >= cap) break;
      if (!entry || typeof entry !== 'object' || Array.isArray(entry)) continue;
      if (typeof entry.id !== 'string' || !entry.id) continue;
      if (typeof entry.kind !== 'string' || !VALID_KINDS.has(entry.kind)) continue;
      if (typeof entry.title !== 'string' || !entry.title.trim()) continue;
      if (typeof entry.at !== 'string' || !entry.at) continue;
      const item = {
        id: entry.id,
        kind: entry.kind,
        title: clampText(entry.title, 240),
        at: entry.at,
      };
      if (typeof entry.detail === 'string' && entry.detail.trim()) item.detail = clampText(entry.detail, 400);
      if (typeof entry.cardId === 'string' && entry.cardId.trim()) item.cardId = entry.cardId.trim();
      out.push(item);
    }
    return out;
  }

  /**
   * Bounded newest-first notification ring buffer (default capacity 20).
   * Deduplicates consecutive identical items and notifies optional persistence/change hooks.
   */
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
      // The newest item the person has seen in the open popover; everything above it is unread.
      const storedLastRead = this.store && typeof this.store.get === 'function' ? this.store.get(this.lastReadKey) : '';
      this.lastReadId = typeof storedLastRead === 'string' ? storedLastRead : (typeof opts.lastReadId === 'string' ? opts.lastReadId : '');
      const initial = this.store && typeof this.store.get === 'function' ? this.store.get(this.storageKey) : opts.initial;
      this.items = sanitizeNotifications(initial, this.capacity);
    }

    // Keep at most so many from now on.
    keep(most) {
      if (!Number.isInteger(most) || most < 1 || most === this.capacity) return;
      this.capacity = most;
      if (this.items.length <= most) return;
      this.items.length = most;
      this._persist();
      if (this.onChange) this.onChange();
    }

    _persist() {
      if (!this.store || typeof this.store.update !== 'function') return;
      try {
        const res = this.store.update(this.storageKey, this.items);
        if (res && typeof res.then === 'function') res.catch(() => undefined);
      } catch {
        // Persistence errors never break runtime notification display.
      }
    }

    _persistLastRead() {
      if (!this.store || typeof this.store.update !== 'function') return;
      try {
        const res = this.store.update(this.lastReadKey, this.lastReadId);
        if (res && typeof res.then === 'function') res.catch(() => undefined);
      } catch {
        // Persistence errors never break runtime notification display.
      }
    }

    push(input) {
      if (!input || typeof input !== 'object') return undefined;
      const title = typeof input.title === 'string' ? clampText(input.title, 240) : '';
      if (!title) return undefined;
      const kind = VALID_KINDS.has(input.kind) ? input.kind : 'info';
      const detail = typeof input.detail === 'string' && input.detail.trim() ? clampText(input.detail, 400) : undefined;
      const cardId = input.cardId != null && String(input.cardId).trim() ? String(input.cardId).trim() : undefined;
      const at = typeof input.at === 'string' && input.at.trim() ? input.at.trim() : this.now().toISOString();

      // The same thing again is the same line, until that line was read: then it is news.
      const head = this.items[0];
      if (
        head
        && head.id !== this.lastReadId
        && head.kind === kind
        && head.title === title
        && (head.detail || '') === (detail || '')
        && (head.cardId || '') === (cardId || '')
      ) {
        if (head.at !== at) {
          this.items[0] = { ...head, at };
          this._persist();
          if (this.onChange) this.onChange();
        }
        return { ...this.items[0] };
      }

      const entry = {
        id: `n-${this.now().getTime().toString(36)}-${(++this.seq).toString(36)}`,
        kind,
        title,
        ...(detail ? { detail } : {}),
        ...(cardId ? { cardId } : {}),
        at,
      };
      this.items.unshift(entry);
      if (this.items.length > this.capacity) this.items.length = this.capacity;
      this._persist();
      if (this.onChange) this.onChange();
      return { ...entry };
    }

    list() {
      return this.items.map((item) => ({ ...item }));
    }

    /** How many items arrived since the person last opened the popover (newest first). */
    unreadCount() {
      if (!this.lastReadId) return this.items.length;
      const at = this.items.findIndex((item) => item.id === this.lastReadId);
      return at < 0 ? this.items.length : at;
    }

    /** Marks every item read. True (and onChange fired) only when something was unread. */
    markAllRead() {
      if (!this.unreadCount()) return false;
      this.lastReadId = this.items[0].id;
      this._persistLastRead();
      if (this.onChange) this.onChange();
      return true;
    }

    clear() {
      if (!this.items.length) return;
      this.items = [];
      this.lastReadId = '';
      this._persist();
      this._persistLastRead();
      if (this.onChange) this.onChange();
    }
  }

  /** Compute badge count, label, and severity tone (`err` > `needs` > ``). */
  function badgeState(items) {
    const list = Array.isArray(items) ? items : [];
    const count = list.length;
    const hasError = list.some((n) => n && n.kind === 'error');
    const hasNeeds = !hasError && list.some((n) => n && n.kind === 'needs-you');
    return {
      count,
      hidden: count === 0,
      label: count > 99 ? '99+' : count ? String(count) : '',
      tone: hasError ? 'err' : hasNeeds ? 'needs' : '',
    };
  }

  /**
   * Build the DOM controller for the header Notification Bell and its click-away popover.
   * Accepts board helpers via `deps` so both the webview and Node tests can drive it.
   */
  function createNotificationBell(deps) {
    const {
      el, icon, button, iconButton, setText, shortAge, send, openCard,
      getState, getUi, setUi, getTasksById, getBoardRoot, uiScale, currentMode, isShown,
      raf = (fn) => (typeof requestAnimationFrame === 'function' ? requestAnimationFrame(fn) : fn()),
    } = deps;

    const nfBadge = el('span', { className: 'nf-badge', hidden: true });
    const nfTopBtn = el('button', {
      id: 'notif-btn',
      type: 'button',
      className: 'b b-ghost nf-btn',
      title: 'Show recent alerts for cards that need your input, finished, or hit errors.',
      ariaLabel: 'Notifications',
      data: { focusKey: 'notif-toggle' },
      attr: { 'aria-expanded': 'false', 'aria-haspopup': 'dialog' },
      onclick: (e) => {
        if (e && typeof e.stopPropagation === 'function') e.stopPropagation();
        togglePopover();
      },
    }, icon('bell'), nfBadge);

    const nfCount = el('span', { className: 'nf-count' });
    const nfClearBtn = button('Clear', () => send('clearNotifications'), 'Dismiss all notifications from this list.', 'b-ghost');
    const nfCloseBtn = iconButton('Close', 'x', () => closePopover());
    const nfList = el('div', { className: 'nf-list', data: { scroll: 'nf-list' } });
    const nfEmpty = el('div', { className: 'nf-empty', textContent: 'No recent notifications.' });
    const nfPop = el(
      'div',
      {
        className: 'pop nf-pop',
        role: 'dialog',
        ariaLabel: 'Notifications',
        hidden: true,
      },
      el(
        'div',
        { className: 'nf-head' },
        el('div', { className: 'nf-head-left' }, el('strong', { textContent: 'Notifications' }), nfCount),
        el('div', { className: 'nf-head-acts' }, nfClearBtn, nfCloseBtn),
      ),
      nfList,
    );

    let lastSig = '';

    function items() {
      const st = getState();
      return Array.isArray(st && st.notifications) ? st.notifications : [];
    }

    function openItemCard(cardId) {
      closePopover();
      openCard(String(cardId), { focus: true });
    }

    function renderList(list) {
      const byId = getTasksById();
      const cardTitles = list.map((n) => (n.cardId ? (byId.get(String(n.cardId))?.title || '') : ''));
      const sig = JSON.stringify([list.map((n) => [n.id, n.kind, n.title, n.detail || '', n.cardId || '', n.at]), cardTitles]);
      if (sig === lastSig) return;
      lastSig = sig;
      setText(nfCount, list.length ? String(list.length) : '');
      nfClearBtn.disabled = list.length === 0;
      if (!list.length) {
        nfList.replaceChildren(nfEmpty);
        return;
      }
      const nodes = list.map((n, idx) => {
        const kind = n.kind in NF_KIND_LABELS ? n.kind : 'info';
        const age = n.at ? el('span', { className: 'nf-age', textContent: shortAge(n.at), data: { age: n.at, ageForm: 'short' } }) : null;
        const cardTitle = cardTitles[idx];
        const hasCard = !!(n.cardId && byId.has(String(n.cardId)));
        const link = hasCard
          ? el('button', { type: 'button', className: 'nf-link', title: 'Open card', textContent: cardTitle || `#${n.cardId}`, onclick: () => openItemCard(n.cardId) })
          : n.cardId
            ? el('span', { className: 'nf-card-gone', textContent: `#${n.cardId}` })
            : null;
        return el(
          'article',
          { className: `nf-item k-${kind}` },
          el(
            'div',
            { className: 'nf-item-head' },
            el('span', { className: `nf-kind k-${kind}`, textContent: NF_KIND_LABELS[kind] }),
            link,
            age,
          ),
          el('div', { className: 'nf-title', textContent: n.title }),
          n.detail ? el('div', { className: 'nf-detail', textContent: n.detail }) : null,
        );
      });
      nfList.replaceChildren(...nodes);
    }

    function placePopover() {
      const ui = getUi();
      if (!ui.notifOpen || nfPop.hidden) return;
      const rootEl = getBoardRoot();
      if (!rootEl || typeof rootEl.getBoundingClientRect !== 'function') return;
      const frame = rootEl.getBoundingClientRect();
      const s = uiScale();
      if (currentMode() === 'narrow') {
        nfPop.style.top = '';
        nfPop.style.bottom = '';
        nfPop.style.left = '';
        nfPop.style.right = '';
        return;
      }
      const anchor = isShown(nfTopBtn) ? nfTopBtn : null;
      if (!anchor) {
        nfPop.style.top = '36px';
        nfPop.style.bottom = '';
        nfPop.style.right = '12px';
        nfPop.style.left = '';
        return;
      }
      const r = anchor.getBoundingClientRect();
      const frameW = Math.round(frame.width / s);
      const frameH = Math.round(frame.height / s);
      const maxW = Math.min(360, Math.max(220, frameW - 16));
      const left = Math.max(8, Math.min(Math.round((r.right - frame.left) / s) - maxW, frameW - maxW - 8));
      const popH = Math.min(nfPop.offsetHeight || 320, Math.max(160, frameH - 16));
      let top = Math.round((r.bottom - frame.top) / s) + 4;
      if (top + popH > frameH - 8) top = Math.max(8, Math.round((r.top - frame.top) / s) - popH - 4);
      nfPop.style.top = `${Math.max(8, top)}px`;
      nfPop.style.bottom = '';
      nfPop.style.left = `${left}px`;
      nfPop.style.right = '';
    }

    function openPopover() {
      setUi({ notifOpen: true, accounts: false, filtersOpen: false });
      // Opening the list is reading it: the editor clears the unread count in every view.
      send('markNotificationsRead');
      raf(() => {
        placePopover();
        if (!nfPop.hidden && typeof nfCloseBtn.focus === 'function') nfCloseBtn.focus();
      });
    }

    function closePopover() {
      if (!getUi().notifOpen) return;
      setUi({ notifOpen: false });
      if (isShown(nfTopBtn) && typeof nfTopBtn.focus === 'function') nfTopBtn.focus();
    }

    function togglePopover() {
      if (getUi().notifOpen) closePopover();
      else openPopover();
    }

    function mountOverlays(container) {
      if (container && nfPop.parentNode !== container) container.append(nfPop);
    }

    function activePopup() {
      return getUi().notifOpen && !nfPop.hidden ? { el: nfPop, close: closePopover } : null;
    }

    function sync() {
      const list = items();
      const open = !!getUi().notifOpen;
      // The badge counts only what is unread, when the editor says how much that is.
      const st = getState();
      const unread = st && Number.isInteger(st.notificationsUnread) && st.notificationsUnread >= 0 ? st.notificationsUnread : list.length;
      const badge = badgeState(list.slice(0, unread));
      nfBadge.hidden = badge.hidden;
      nfBadge.classList.toggle('err', badge.tone === 'err');
      nfBadge.classList.toggle('needs', badge.tone === 'needs');
      setText(nfBadge, badge.label);
      nfTopBtn.setAttribute('aria-expanded', String(open));
      nfPop.hidden = !open;
      if (open) {
        renderList(list);
        placePopover();
      }
    }

    return {
      button: nfTopBtn,
      badge: nfBadge,
      popover: nfPop,
      listEl: nfList,
      clearBtn: nfClearBtn,
      closeBtn: nfCloseBtn,
      topControl: () => nfTopBtn,
      mountOverlays,
      activePopup,
      openPopover,
      closePopover,
      togglePopover,
      placePopover,
      sync,
    };
  }

  const api = {
    DEFAULT_NOTIFICATION_CAPACITY,
    NF_KIND_LABELS,
    sanitizeNotifications,
    NotificationRingBuffer,
    badgeState,
    createNotificationBell,
  };

  if (typeof module === 'object' && module.exports) {
    module.exports = api;
  } else {
    root.BoardNotifications = api;
    // Wire classic-script board globals when loaded inside the Entomatica board webview.
    if (
      typeof document !== 'undefined'
      && typeof el === 'function'
      && typeof icon === 'function'
      && typeof button === 'function'
      && typeof iconButton === 'function'
      && typeof boardUi === 'object'
    ) {
      const bell = createNotificationBell({
        el,
        icon,
        button,
        iconButton,
        setText,
        shortAge,
        send,
        openCard,
        getState: () => state,
        getUi: () => boardUi,
        setUi,
        getTasksById: () => renderTasksById,
        getBoardRoot: () => boardRoot,
        uiScale,
        currentMode,
        isShown,
      });
      root.notifBoardTopControl = bell.topControl;
      root.mountNotifOverlays = bell.mountOverlays;
      root.notifBoardPopup = bell.activePopup;
      root.syncNotifications = bell.sync;
    }
  }
})(typeof globalThis !== 'undefined' ? globalThis : this);
