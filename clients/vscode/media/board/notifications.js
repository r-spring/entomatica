// Entomatica board page, compact header notification bell popover (F225: bounded 20-item ring buffer).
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

  // Current decisions are independent of the small, dismissible notification history.
  function attentionGroups(tasks, since) {
    const groups = new Map(['Waiting for you', 'Problems', 'Blocked', 'Ready for review', 'Completed', 'Other changes'].map(k => [k, []]));
    for (const t of tasks) {
      const changed = !!since && t.updatedAt > since;
      const waiting = t.attention === 'asked' && t.status === 'needs-input';
      const problem = t.status === 'needs-input' || (t.status === 'review' && t.checks === 'failed');
      const blocked = t.state === 'queued' && !t.ready;
      const key = waiting ? 'Waiting for you' : problem ? 'Problems' : blocked ? 'Blocked'
        : t.status === 'review' ? 'Ready for review' : t.status === 'done' ? 'Completed' : changed ? 'Other changes' : '';
      if (!key) continue;
      const detail = waiting ? t.said || t.line : blocked ? (t.needs?.length ? 'Waiting on ' + t.needs.map(n => '#' + n).join(', ') : 'Waiting for a dependency')
        : t.checks === 'failed' ? 'Checks failed' : t.state === 'interrupted' ? 'Session interrupted'
        : t.state === 'failed' ? t.line || 'Task failed' : t.checks === 'passed' ? 'Checks passed' : t.line;
      groups.get(key).push({ id: t.id, title: t.title, provider: t.provider, changed, detail: clampText(detail, 180), at: waiting ? t.statusAt : t.updatedAt });
    }
    for (const [key, rows] of groups) rows.sort((a, b) => key === 'Waiting for you' ? a.at - b.at : b.at - a.at);
    return groups;
  }

  function createNotificationBell(deps) {
    const { el, icon, button, iconButton, setText, shortAge, send, openCard, getState, getUi, setUi, getTasksById, getBoardRoot, uiScale, currentMode, isShown,
      raf = (fn) => (typeof requestAnimationFrame === 'function' ? requestAnimationFrame(fn) : fn()) } = deps;
    const nfBadge = el('span', { className: 'nf-badge', hidden: true });
    const nfTopBtn = el('button', {
      id: 'notif-btn', type: 'button', className: 'b b-ghost nf-btn', ariaLabel: 'Notifications',
      title: 'Notifications and attention centre. See questions, blockers, reviews and account limits.',
      data: { focusKey: 'notif-toggle' }, attr: { 'aria-expanded': 'false', 'aria-haspopup': 'dialog' },
      onclick: (e) => { e?.stopPropagation?.(); togglePopover(); },
    }, icon('bell'), nfBadge);
    const nfCount = el('span', { className: 'nf-count' });
    const nfClearBtn = button('Clear', () => send('clearNotifications'), 'Dismiss all notifications from this list.', 'b-ghost');
    const nfCloseBtn = iconButton('Close', 'x', () => closePopover());
    const nfList = el('div', { className: 'nf-list', data: { scroll: 'nf-list' } });
    const centre = el('div', { className: 'nf-list nf-centre', hidden: true, data: { scroll: 'attention' } });
    const attention = button('Attention', () => showCentre(true), 'Current questions, blockers, usage limits and results', 'b-ghost');
    const recent = button('Recent', () => showCentre(false), 'Recent notifications', 'b-ghost');
    const nfEmpty = el('div', { className: 'nf-empty', textContent: 'No recent notifications.' });
    const nfPop = el('div', { className: 'pop nf-pop', role: 'dialog', ariaLabel: 'Notifications', hidden: true },
      el('div', { className: 'nf-head' }, el('div', { className: 'nf-head-left' }, recent, nfCount, attention), el('div', { className: 'nf-head-acts' }, nfClearBtn, nfCloseBtn)), nfList, centre);

    let active = false, since = 0, lastCentre = '';
    const shown = new Map();
    function showCentre(on) {
      if (on && !active) {
        const saved = vscode.getState?.() || {};
        since = saved.attention?.folder === getState().folder ? saved.attention.at : 0;
        vscode.setState({ ...saved, attention: { folder: getState().folder, at: Date.now() } });
        shown.clear();
      }
      active = on;
      sync();
    }
    function renderCentre(st) {
      const sections = attentionGroups(st.tasks || [], since);
      const caps = [];
      for (const r of st.usage || []) {
        if (!r || r.missing || r.signed_in === false) continue;
        const limit = signInLimit(r);
        const peak = (Array.isArray(r.windows) ? r.windows : []).reduce((n, w) => w && (!w.resets || w.resets * 1000 > Date.now()) ? Math.max(n, Number(w.used) || 0) : n, 0);
        if (limit || peak >= 90) caps.push([r.provider, signInName(r), limit ? limitWords(limit) : 'Last reading · ' + Math.round(peak) + '% used in one window']);
      }
      const sig = JSON.stringify([since, caps, ...[...sections].map(([key, rows]) => [rows.length, rows.slice(0, shown.get(key) || 6)])]);
      if (sig === lastCentre) return;
      lastCentre = sig;
      const nodes = [];
      const heading = (name, count) => el('strong', { className: 'nf-section', text: name + ' · ' + count });
      const link = (label, detail, click) => el('button', { type: 'button', className: 'nf-decision', onclick: click },
        el('span', { text: label }), detail ? el('span', { className: 'nf-detail', text: detail }) : null);
      if (since) nodes.push(el('span', { className: 'nf-detail', text: 'New since ' + new Date(since).toLocaleString() }));
      for (const [key, rows] of sections) {
        if (key === 'Ready for review' && caps.length) {
          nodes.push(heading('Account limits', caps.length));
          for (const [provider, name, info] of caps) nodes.push(link(provider + ' · ' + name, info, () => { closePopover(); toggleAccounts(true, provider); }));
        }
        if (!rows.length) continue;
        nodes.push(heading(key, rows.length));
        const count = shown.get(key) || 6;
        for (const r of rows.slice(0, count)) {
          const label = (r.changed ? 'New · ' : '') + '#' + r.id + ' ' + r.title;
          nodes.push(link(label, [r.provider, r.at && shortAge(r.at), r.detail].filter(Boolean).join(' · '), () => { closePopover(); openCard(r.id); }));
        }
        if (rows.length > count) nodes.push(button('Show more ' + key.toLowerCase(), () => {
          shown.set(key, count + 20);
          renderCentre(getState());
        }, 'Show additional entries', 'b-ghost'));
      }
      if (!caps.length && ![...sections.values()].some(rows => rows.length)) nodes.push(el('div', { className: 'nf-empty', text: 'Nothing waiting for you.' }));
      const focus = Array.from(centre.children).indexOf(document.activeElement);
      centre.replaceChildren(...nodes);
      if (focus >= 0) centre.children[focus]?.focus({ preventScroll: true });
    }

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
      root.EntomaticaCore?.clampPopup?.(nfPop, nfTopBtn, rootEl, { gap: 4, align: 'right', scale: uiScale(), margin: 8 });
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
      if (open) {
        recent.setAttribute('aria-pressed', String(!active));
        attention.setAttribute('aria-pressed', String(active));
        nfList.hidden = nfClearBtn.hidden = nfCount.hidden = active;
        centre.hidden = !active;
        if (active) renderCentre(st); else renderList(list);
        placePopover();
      } else active = false;
    }
    return { button: nfTopBtn, badge: nfBadge, popover: nfPop, listEl: nfList, clearBtn: nfClearBtn, closeBtn: nfCloseBtn, topControl: () => nfTopBtn, mountOverlays, activePopup, openPopover, closePopover, togglePopover, placePopover, sync };
  }

  const api = { DEFAULT_NOTIFICATION_CAPACITY, NF_KIND_LABELS, sanitizeNotifications, NotificationRingBuffer, badgeState, attentionGroups, createNotificationBell };
  if (typeof module === 'object' && module.exports) module.exports = api;
  else {
    root.BoardNotifications = api;
    if (typeof document !== 'undefined' && typeof el === 'function' && typeof icon === 'function' && typeof button === 'function' && typeof iconButton === 'function' && typeof boardUi === 'object') {
      const bell = createNotificationBell({ el, icon, button, iconButton, setText, shortAge, send, openCard, getState: () => state, getUi: () => boardUi, setUi, getTasksById: () => renderTasksById, getBoardRoot: () => boardRoot, uiScale, currentMode, isShown });
      Object.assign(root, { notifBoardTopControl: bell.topControl, mountNotifOverlays: bell.mountOverlays, notifBoardPopup: bell.activePopup, syncNotifications: bell.sync });
    }
  }
})(typeof globalThis !== 'undefined' ? globalThis : this);
