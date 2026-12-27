// Entomatica board page: the agent chat board drawer (F218).
// SOURCE: media/board/chat.js (r-spring/entomatical, development/entomatica at
// 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee, GNU GPL version 3).
// Changes: UMD wrapper for Node tests; reads `state.chat`, posts `chatPost`; compact DOM helpers.
(function (root) {
  'use strict';
  const CB_TEXT_CAP = 8000, CB_MAX_TARGETS = 10;
  const isParentCard = (t) => !!t && !(t.parentId || t.parent);
  const parentCards = (tasks) => (Array.isArray(tasks) ? tasks : []).filter((t) => isParentCard(t) && t.state !== 'done');
  function unreadInfo(msgs, seenId) {
    if (!Array.isArray(msgs) || !msgs.length) return { count: 0, priority: false };
    const idx = seenId ? msgs.findIndex((m) => m.id === seenId) : -1;
    const tail = idx >= 0 ? msgs.slice(idx + 1) : msgs.filter((m) => m.from !== 'user');
    return { count: tail.length, priority: tail.some((m) => m.priority) };
  }
  function checkPost(tasks, text, targets, priority) {
    const body = String(text || '').trim();
    if (!body) return 'Write a message first.';
    if (body.length > CB_TEXT_CAP) return `Message exceeds the ${CB_TEXT_CAP}-character limit.`;
    const ids = [...new Set((targets || []).map(String))];
    if (ids.length > CB_MAX_TARGETS) return `At most ${CB_MAX_TARGETS} target cards per chat message.`;
    if (priority && !ids.length) return 'Choose a parent card for a priority message.';
    const open = new Map(parentCards(tasks).map((t) => [String(t.id), t])), all = new Map((tasks || []).map((t) => [String(t.id), t]));
    for (const id of ids) {
      const t = all.get(id);
      if (!t) return `No card ${id} on this board.`;
      if (!isParentCard(t)) return `Card ${id} is a subtask; chat targets must be parent cards.`;
      if (priority && !open.has(id)) return `Card ${id} is closed and cannot receive priority messages.`;
    }
    return '';
  }

  const api = { CB_TEXT_CAP, CB_MAX_TARGETS, isParentCard, parentCards, unreadInfo, checkPost };
  if (typeof module === 'object' && module.exports) { module.exports = api; return; }
  root.BoardChat = api;
  if (typeof document === 'undefined' || typeof el !== 'function' || typeof boardUi !== 'object') return;

  let cbExtraTargets = [], cbLastListSig = '', cbLastMsgsRef = null, cbLastOpen = false, cbLastParentSig = '', cbFailedError = '';
  const CB_RENDER_CAP = 200;
  const cbCapNote = el('div', { cls: 'cb-empty cb-cap', hidden: true });
  const cbParents = () => parentCards(state.tasks), cbMsgs = () => (Array.isArray(state.chat) ? state.chat : []);
  const cbTime = (at) => stamp(typeof at === 'number' ? at * 1000 : at), cbTitle = (t) => t.title || `Card ${t.id}`;
  const cbSelected = () => (cbTargetSelect.value ? [cbTargetSelect.value, ...cbExtraTargets.filter((id) => id && id !== cbTargetSelect.value)] : []);

  const cbBadge = el('span', { cls: 'cb-badge', hidden: true });
  const cbTopBtn = el('button', { type: 'button', cls: 'b b-ghost cb-btn', title: 'Open the agent chat board to read or send messages between parent cards.', ariaLabel: 'Chat', onclick: () => (boardUi.chatOpen ? cbCloseDrawer() : cbOpenDrawer()) }, icon('chat'), el('span', { text: 'Chat' }), cbBadge);
  const cbCount = el('span', { cls: 'cb-count' }), cbList = el('div', { cls: 'cb-list', data: { scroll: 'cb-list' } });
  const cbEmpty = el('div', { cls: 'cb-empty', text: 'No chat messages yet.' }), cbExtraWrap = el('div', { cls: 'cb-extra', hidden: true });
  const cbTargetSelect = el('select', { cls: 'cb-select', ariaLabel: 'Target card', title: 'Choose which parent card receives your message.', on: { change: () => cbSyncFormState() } });
  const cbAddSelect = el('select', { cls: 'cb-select cb-add-select', ariaLabel: 'Add target card', title: 'Add another parent card to send this message to multiple cards at once.', hidden: true,
    on: { change: () => { const id = cbAddSelect.value; if (id && !cbExtraTargets.includes(id) && cbSelected().length < CB_MAX_TARGETS) cbExtraTargets.push(id); cbAddSelect.value = ''; cbSyncFormState(); } } });
  const cbPriorityBox = el('input', { type: 'checkbox', on: { change: () => {
    if (cbPriorityBox.checked && !cbTargetSelect.value && boardUi.sel != null && cbParents().some((t) => String(t.id) === String(boardUi.sel))) cbTargetSelect.value = String(boardUi.sel);
    cbLastParentSig = ''; cbSyncFormState();
  } } });
  const cbHint = el('div', { cls: 'cb-hint', role: 'alert', hidden: true });
  const cbInput = el('textarea', { cls: 'cb-input', rows: 2, maxLength: CB_TEXT_CAP, placeholder: 'Leave a message for agents...', title: 'Write a message for the selected parent card(s). Press Enter to send.',
    on: { input: () => { cbFailedError = ''; cbSyncFormState(); }, keydown: (e) => { if (e.key === 'Enter' && !e.shiftKey && !e.isComposing) { e.preventDefault(); cbSubmit(); } } } });
  const cbSendBtn = button('Send', () => cbSubmit(), 'Send this message to the chosen parent card(s) (Enter).', 'b-pri', 'send');
  const cbDrawer = el('aside', { cls: 'cb-drawer', role: 'dialog', ariaLabel: 'Chat board', hidden: true },
    el('div', { cls: 'cb-head' }, el('div', { cls: 'cb-head-left' }, el('strong', { text: 'Chat board' }), cbCount), button('Close', () => cbCloseDrawer(), 'Close the chat board.', 'b-ghost', 'x')),
    cbList,
    el('form', { cls: 'cb-form', onsubmit: (e) => { e.preventDefault(); cbSubmit(); } },
      el('div', { cls: 'cb-controls' }, cbTargetSelect, el('label', { cls: 'cb-pri-toggle', title: 'Inject immediately into the chosen parent cards’ running sessions instead of leaving a passive note.' }, cbPriorityBox, el('span', { text: 'Priority (inject)' }))),
      cbExtraWrap, cbHint, el('div', { cls: 'cb-compose-row' }, cbInput, cbSendBtn)));

  let cbExtraDrawn = '';
  function cbSyncFormState() {
    const parents = cbParents(), parentIds = new Set(parents.map((t) => String(t.id)));
    cbExtraTargets = cbExtraTargets.filter((id) => parentIds.has(id));
    const sig = `${cbPriorityBox.checked ? 1 : 0}|${parents.map((t) => `${t.id}:${t.title}`).join('\0')}`;
    if (sig !== cbLastParentSig) {
      cbLastParentSig = sig; const prev = cbTargetSelect.value;
      fillSelect(cbTargetSelect, [['', 'All (board)', cbPriorityBox.checked], ...parents.map((t) => [String(t.id), cbTitle(t)])]);
      cbTargetSelect.value = prev && parentIds.has(prev) ? prev : (!cbPriorityBox.checked ? '' : parents[0] ? String(parents[0].id) : '');
    }
    const primary = cbTargetSelect.value;
    if (primary) cbExtraTargets = cbExtraTargets.filter((id) => id !== primary).slice(0, CB_MAX_TARGETS - 1);
    const remaining = parents.filter((t) => String(t.id) !== primary && !cbExtraTargets.includes(String(t.id)));
    const canAdd = cbSelected().length < CB_MAX_TARGETS, showExtra = !!primary && (cbExtraTargets.length > 0 || (remaining.length > 0 && canAdd));
    cbExtraWrap.hidden = !showExtra;
    if (showExtra) {
      const byId = new Map(parents.map((t) => [String(t.id), cbTitle(t)]));
      cbAddSelect.hidden = !remaining.length || !canAdd;
      // Put back only when it changed: a list a person has open closes, and loses the focus, otherwise.
      const drawn = JSON.stringify([cbExtraTargets, canAdd, remaining.map((t) => [t.id, cbTitle(t)]), cbExtraTargets.map((id) => byId.get(id))]);
      if (drawn !== cbExtraDrawn) {
        cbExtraDrawn = drawn;
        if (remaining.length && canAdd) { fillSelect(cbAddSelect, [['', '+ Add target'], ...remaining.map((t) => [String(t.id), cbTitle(t)])]); cbAddSelect.value = ''; }
        cbExtraWrap.replaceChildren(...cbExtraTargets.map((id) => el('span', { cls: 'cb-target-chip' }, el('span', { text: byId.get(id) || id }),
          el('button', { type: 'button', cls: 'cb-chip-x', ariaLabel: `Remove ${byId.get(id) || id}`, text: '\u00d7', onclick: () => { cbExtraTargets = cbExtraTargets.filter((x) => x !== id); cbSyncFormState(); } }))), cbAddSelect);
      }
    }
    const text = cbInput.value, problem = text.trim() ? checkPost(state.tasks, text, cbSelected(), cbPriorityBox.checked) : '';
    const priMissing = cbPriorityBox.checked && !cbSelected().length;
    const shown = priMissing ? (parents.length ? 'Choose a parent card for a priority message.' : 'No open parent cards available for priority injection.') : (problem || cbFailedError);
    cbHint.hidden = !shown; setText(cbHint, shown); cbSendBtn.disabled = !!problem || priMissing || !text.trim();
  }
  function cbSubmit() {
    const text = cbInput.value.trim(), targets = cbSelected(), priority = cbPriorityBox.checked;
    if (checkPost(state.tasks, text, targets, priority)) return;
    cbFailedError = ''; send('chatPost', { text, targets: targets.map(Number), priority });
    cbInput.value = ''; cbExtraTargets = []; cbSyncFormState(); cbInput.focus();
  }
  function cbRestoreFailed(m) {
    if (!m) return;
    cbFailedError = typeof m.error === 'string' && m.error.trim() ? m.error.trim() : 'Could not send chat message.';
    if (cbInput.value.trim()) { cbSyncFormState(); return; }
    if (typeof m.text === 'string') cbInput.value = m.text;
    cbPriorityBox.checked = !!m.priority; cbLastParentSig = ''; cbSyncFormState();
    const parents = new Set(cbParents().map((t) => String(t.id)));
    const valid = (Array.isArray(m.targets) ? m.targets.map(String).filter((id) => parents.has(id)) : []).slice(0, CB_MAX_TARGETS);
    if (valid.length) { cbTargetSelect.value = valid[0]; cbExtraTargets = valid.slice(1); } else { cbExtraTargets = []; if (!m.priority) cbTargetSelect.value = ''; }
    cbSyncFormState(); if (boardUi.chatOpen && !cbDrawer.hidden) cbInput.focus();
  }
  const cbOpenLink = (id) => { if (openCard(String(id))) cbCloseDrawer(); else announce('Card no longer exists.'); };
  const cbMsgSig = (m) => `${m.id}|${m.at}|${m.from}|${m.fromTitle || ''}|${Array.isArray(m.to) ? m.to.join(',') : m.to}|${m.toTitles ? rawHash(m.toTitles) : ''}|${m.priority ? 1 : 0}|${m.text}`;
  const cbRenderMsg = (m) => el('article', { cls: m.priority ? 'cb-msg pri' : 'cb-msg' },
    el('div', { cls: 'cb-msg-head' },
      m.from === 'user' ? el('span', { cls: 'cb-from', text: 'You' }) : el('button', { type: 'button', cls: 'cb-link', title: 'Open card', onclick: () => cbOpenLink(m.from) }, m.fromTitle || m.from),
      el('span', { cls: 'cb-arrow', text: '\u2192' }),
      m.to === 'all' || !Array.isArray(m.to) ? el('span', { cls: 'cb-to-all', text: 'All' })
        : m.to.flatMap((id, i) => [i ? ', ' : null, el('button', { type: 'button', cls: 'cb-link', title: 'Open target card', onclick: () => cbOpenLink(id) }, m.toTitles?.[id] || id)]),
      m.priority ? el('span', { cls: 'cb-pri-pill', text: 'Priority' }) : null,
      el('span', { cls: 'cb-time', text: m.at ? cbTime(m.at) : '' })),
    el('div', { cls: 'cb-text', text: m.text }));
  function cbRenderMessages(msgs, jump) {
    if (msgs === cbLastMsgsRef && !jump) return;
    if (msgs !== cbLastMsgsRef) {
      const sig = `${msgs.length}:${msgs[0]?.id || ''}:${msgs[msgs.length - 1]?.id || ''}:${msgs.map(cbMsgSig).join('\x1e')}`;
      cbLastMsgsRef = msgs;
      if (sig === cbLastListSig) { if (jump) cbList.scrollTop = cbList.scrollHeight; return; }
      const nearBottom = cbList.scrollHeight - cbList.clientHeight - cbList.scrollTop < 48;
      cbLastListSig = sig; setText(cbCount, msgs.length ? `${msgs.length}` : '');
      if (!msgs.length) { cbList._rk = new Map(); cbList.replaceChildren(cbEmpty); return; }
      const capped = msgs.length > CB_RENDER_CAP, shown = capped ? msgs.slice(-CB_RENDER_CAP) : msgs;
      if (capped) {
        setText(cbCapNote, `Showing latest ${CB_RENDER_CAP} of ${msgs.length} messages.`);
        cbCapNote.hidden = false;
        if (cbCapNote.parentNode !== cbList) cbList.prepend(cbCapNote);
      } else {
        cbCapNote.hidden = true;
        if (cbCapNote.parentNode === cbList) cbCapNote.remove();
      }
      if (cbEmpty.parentNode === cbList) cbEmpty.remove();
      if (typeof reconcileKeyed === 'function') reconcileKeyed(cbList, shown, (m, i) => String(m.id ?? i), cbMsgSig, cbRenderMsg, capped ? cbCapNote : null);
      else cbList.replaceChildren(...(capped ? [cbCapNote] : []), ...shown.map(cbRenderMsg));
      if (jump || nearBottom) cbList.scrollTop = cbList.scrollHeight;
    } else if (jump) {
      cbList.scrollTop = cbList.scrollHeight;
    }
  }
  function cbOpenDrawer() {
    const msgs = cbMsgs(), lastId = msgs.length ? msgs[msgs.length - 1].id : boardUi.chatSeenId;
    setUi({ ...overlayResetPatch('chat'), chatOpen: true, ...(lastId ? { chatSeenId: lastId } : {}) });
    requestAnimationFrame(() => { if (!cbDrawer.hidden) cbInput.focus(); });
  }
  function cbCloseDrawer({ away = false } = {}) { if (boardUi.chatOpen) { setUi({ chatOpen: false }); if (isShown(cbTopBtn)) focusBack(cbTopBtn, away); } }
  function syncChatBoard() {
    const msgs = cbMsgs(), open = !!boardUi.chatOpen;
    if (open && msgs.length && boardUi.chatSeenId !== msgs[msgs.length - 1].id) { boardUi.chatSeenId = msgs[msgs.length - 1].id; saveBoardUi(); }
    const unread = open ? { count: 0, priority: false } : unreadInfo(msgs, boardUi.chatSeenId);
    cbBadge.hidden = !unread.count; cbBadge.classList.toggle('pri', unread.priority);
    setText(cbBadge, unread.count > 99 ? '99+' : unread.count ? String(unread.count) : '');
    cbTopBtn.setAttribute('aria-expanded', String(open)); cbDrawer.hidden = !open;
    if (open) { cbRenderMessages(msgs, !cbLastOpen); cbSyncFormState(); }
    cbLastOpen = open;
  }
  Object.assign(root, { chatBoardTopControl: () => cbTopBtn, mountChatBoardOverlays: (host) => { if (cbDrawer.parentNode !== host) host.append(cbDrawer); }, chatBoardPopup: () => (boardUi.chatOpen && !cbDrawer.hidden ? { el: cbDrawer, close: cbCloseDrawer } : null), syncChatBoard, cbRestoreFailed });
})(typeof globalThis !== 'undefined' ? globalThis : this);
