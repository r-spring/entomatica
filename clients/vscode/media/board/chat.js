// Entomatica board page: the agent chat board drawer (F218). Any card, or the person, leaves a note
// for every card; a priority note goes only from the person or a parent card to named parent cards
// and is injected into their sessions by the command (`entomatica chat post --priority --to ...`).
// Subtask cards never appear as targets, and the drawer never sends anything without a click or
// Enter in its own box.
//
// SOURCE: media/board/chat.js (r-spring/entomatical, branch
// development/entomatica, revision 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee, GNU GPL version 3 by
// its LICENSE file; see board/LICENSE). Changes: wrapped so the pure rules (parent cards, unread
// count, target checks) load in Node for tests and the drawer is built only inside the board page;
// card ids are this board's numbers and a card's opener is `parent`, its state `state`; times from
// the command are Unix seconds; the drawer reads `state.chat`, which the editor fills from
// `entomatica chat read --json`, and posts `chatPost` { text, targets, priority }; a click elsewhere
// on the board closes the drawer too, and the keyboard stays where that click put it.
(function (root) {
  'use strict';

  const CB_TEXT_CAP = 8000, CB_MAX_TARGETS = 10;

  const isParentCard = (t) => !!t && !(t.parentId || t.parent);
  const isOpenCard = (t) => !!t && t.state !== 'done';
  const parentCards = (tasks) => (Array.isArray(tasks) ? tasks : []).filter((t) => isParentCard(t) && isOpenCard(t));

  function unreadInfo(msgs, seenId) {
    if (!Array.isArray(msgs) || !msgs.length) return { count: 0, priority: false };
    let tail;
    const idx = seenId ? msgs.findIndex((m) => m.id === seenId) : -1;
    if (idx >= 0) tail = msgs.slice(idx + 1);
    else tail = msgs.filter((m) => m.from !== 'user');
    return { count: tail.length, priority: tail.some((m) => m.priority) };
  }

  // The same rules the command enforces, so the Send button is only on when the command would take it.
  function checkPost(tasks, text, targets, priority) {
    const body = String(text || '').trim();
    if (!body) return 'Write a message first.';
    if (body.length > CB_TEXT_CAP) return `Message exceeds the ${CB_TEXT_CAP}-character limit.`;
    const ids = [...new Set((targets || []).map(String))];
    if (ids.length > CB_MAX_TARGETS) return `At most ${CB_MAX_TARGETS} target cards per chat message.`;
    if (priority && !ids.length) return 'Choose a parent card for a priority message.';
    const open = new Map(parentCards(tasks).map((t) => [String(t.id), t]));
    const all = new Map((tasks || []).map((t) => [String(t.id), t]));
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

  let cbExtraTargets = [], cbLastListSig = '', cbLastOpen = false, cbLastParentSig = '', cbFailedError = '';
  const cbParentCards = () => parentCards(state.tasks);
  const cbMessages = () => (Array.isArray(state.chat) ? state.chat : []);
  const cbTime = (at) => (typeof at === 'number' ? stamp(at * 1000) : stamp(at));
  const cbTitle = (t) => t.title || `Card ${t.id}`;

  const cbBadge = el('span', { className: 'cb-badge', hidden: true });
  const cbTopBtn = el('button', {
    type: 'button', className: 'b b-ghost cb-btn', title: 'Open the agent chat board to read or send messages between parent cards.', ariaLabel: 'Chat',
    onclick: () => cbToggleDrawer(),
  }, icon('chat'), el('span', { textContent: 'Chat' }), cbBadge);

  const cbCount = el('span', { className: 'cb-count' });
  const cbCloseBtn = button('Close', () => cbCloseDrawer(), 'Close the chat board.', 'b-ghost', 'x');
  const cbList = el('div', { className: 'cb-list', data: { scroll: 'cb-list' } });
  const cbEmpty = el('div', { className: 'cb-empty', textContent: 'No chat messages yet.' });
  const cbTargetSelect = el('select', { className: 'cb-select', ariaLabel: 'Target card', title: 'Choose which parent card receives your message.' });
  const cbAddSelect = el('select', { className: 'cb-select cb-add-select', ariaLabel: 'Add target card', title: 'Add another parent card to send this message to multiple cards at once.', hidden: true });
  const cbExtraWrap = el('div', { className: 'cb-extra', hidden: true });
  const cbPriorityBox = el('input', { type: 'checkbox' });
  const cbPriorityLabel = el('label', { className: 'cb-pri-toggle', title: 'Inject immediately into the chosen parent cards’ running sessions instead of leaving a passive note.' },
    cbPriorityBox, el('span', { textContent: 'Priority (inject)' }));
  const cbHint = el('div', { className: 'cb-hint', role: 'alert', hidden: true });
  const cbInput = el('textarea', { className: 'cb-input', rows: 2, maxLength: CB_TEXT_CAP, placeholder: 'Leave a message for agents...', title: 'Write a message for the selected parent card(s). Press Enter to send.' });
  const cbSendBtn = button('Send', () => cbSubmit(), 'Send this message to the chosen parent card(s) (Enter).', 'b-pri', 'send');
  const cbForm = el('form', { className: 'cb-form', onsubmit: (e) => { e.preventDefault(); cbSubmit(); } },
    el('div', { className: 'cb-controls' }, cbTargetSelect, cbPriorityLabel),
    cbExtraWrap,
    cbHint,
    el('div', { className: 'cb-compose-row' }, cbInput, cbSendBtn));

  const cbDrawer = el('aside', { className: 'cb-drawer', role: 'dialog', ariaLabel: 'Chat board', hidden: true },
    el('div', { className: 'cb-head' },
      el('div', { className: 'cb-head-left' }, el('strong', { textContent: 'Chat board' }), cbCount),
      cbCloseBtn),
    cbList,
    cbForm);

  function cbSelectedTargets() {
    const primary = cbTargetSelect.value;
    if (!primary) return [];
    const out = [primary];
    for (const id of cbExtraTargets) if (id && !out.includes(id)) out.push(id);
    return out;
  }

  function cbSyncFormState() {
    const parents = cbParentCards();
    const parentIds = new Set(parents.map((t) => String(t.id)));
    cbExtraTargets = cbExtraTargets.filter((id) => parentIds.has(id));
    const sig = `${cbPriorityBox.checked ? 1 : 0}|${parents.map((t) => `${t.id}:${t.title}`).join('\0')}`;
    if (sig !== cbLastParentSig) {
      cbLastParentSig = sig;
      const prev = cbTargetSelect.value;
      cbTargetSelect.replaceChildren(
        el('option', { value: '', textContent: 'All (board)', disabled: cbPriorityBox.checked }),
        ...parents.map((t) => el('option', { value: String(t.id), textContent: cbTitle(t) })));
      if (prev && parentIds.has(prev)) cbTargetSelect.value = prev;
      else if (!cbPriorityBox.checked) cbTargetSelect.value = '';
      else cbTargetSelect.value = parents[0] ? String(parents[0].id) : '';
    }
    const primary = cbTargetSelect.value;
    if (primary) {
      cbExtraTargets = cbExtraTargets.filter((id) => id !== primary).slice(0, CB_MAX_TARGETS - 1);
    }
    const remaining = parents.filter((t) => String(t.id) !== primary && !cbExtraTargets.includes(String(t.id)));
    const canAddMore = cbSelectedTargets().length < CB_MAX_TARGETS;
    const showExtra = !!primary && (cbExtraTargets.length > 0 || (remaining.length > 0 && canAddMore));
    cbExtraWrap.hidden = !showExtra;
    if (showExtra) {
      const byId = new Map(parents.map((t) => [String(t.id), cbTitle(t)]));
      const chips = cbExtraTargets.map((id) => el('span', { className: 'cb-target-chip' },
        el('span', { textContent: byId.get(id) || id }),
        el('button', {
          type: 'button', className: 'cb-chip-x', ariaLabel: `Remove ${byId.get(id) || id}`, textContent: '\u00d7',
          onclick: () => { cbExtraTargets = cbExtraTargets.filter((x) => x !== id); cbSyncFormState(); },
        })));
      cbAddSelect.hidden = !remaining.length || !canAddMore;
      if (remaining.length && canAddMore) {
        cbAddSelect.replaceChildren(
          el('option', { value: '', textContent: '+ Add target' }),
          ...remaining.map((t) => el('option', { value: String(t.id), textContent: cbTitle(t) })));
        cbAddSelect.value = '';
      }
      cbExtraWrap.replaceChildren(...chips, cbAddSelect);
    }
    const text = cbInput.value;
    const problem = text.trim() ? checkPost(state.tasks, text, cbSelectedTargets(), cbPriorityBox.checked) : '';
    const priMissing = cbPriorityBox.checked && !cbSelectedTargets().length;
    const shown = priMissing && !parents.length
      ? 'No open parent cards available for priority injection.'
      : (priMissing ? 'Choose a parent card for a priority message.' : (problem || cbFailedError));
    cbHint.hidden = !shown;
    setText(cbHint, shown);
    cbSendBtn.disabled = !!problem || priMissing || !text.trim();
  }

  cbTargetSelect.addEventListener('change', () => cbSyncFormState());
  cbAddSelect.addEventListener('change', () => {
    const id = cbAddSelect.value;
    if (id && !cbExtraTargets.includes(id) && cbSelectedTargets().length < CB_MAX_TARGETS) cbExtraTargets.push(id);
    cbAddSelect.value = '';
    cbSyncFormState();
  });
  cbPriorityBox.addEventListener('change', () => {
    if (cbPriorityBox.checked && !cbTargetSelect.value) {
      const sel = boardUi.sel != null ? String(boardUi.sel) : '';
      if (sel && cbParentCards().some((t) => String(t.id) === sel)) cbTargetSelect.value = sel;
    }
    cbLastParentSig = '';
    cbSyncFormState();
  });
  cbInput.addEventListener('input', () => { cbFailedError = ''; cbSyncFormState(); });
  cbInput.addEventListener('keydown', (e) => {
    if (e.key === 'Enter' && !e.shiftKey && !e.isComposing) { e.preventDefault(); cbSubmit(); }
  });

  function cbSubmit() {
    const text = cbInput.value.trim();
    const targets = cbSelectedTargets();
    const priority = cbPriorityBox.checked;
    if (checkPost(state.tasks, text, targets, priority)) return;
    cbFailedError = '';
    send('chatPost', { text, targets: targets.map(Number), priority });
    cbInput.value = '';
    cbExtraTargets = [];
    cbSyncFormState();
    cbInput.focus();
  }

  // The editor answers a refused post with { text, targets, priority, error }: show the error
  // without clobbering a new draft the user already started typing.
  function cbRestoreFailed(m) {
    if (!m) return;
    cbFailedError = typeof m.error === 'string' && m.error.trim() ? m.error.trim() : 'Could not send chat message.';
    if (cbInput.value.trim()) {
      cbSyncFormState();
      return;
    }
    if (typeof m.text === 'string') cbInput.value = m.text;
    cbPriorityBox.checked = !!m.priority;
    const targets = Array.isArray(m.targets) ? m.targets.map(String).filter(Boolean) : [];
    cbLastParentSig = '';
    cbSyncFormState();
    const parents = new Set(cbParentCards().map((t) => String(t.id)));
    const valid = targets.filter((id) => parents.has(id)).slice(0, CB_MAX_TARGETS);
    if (valid.length) { cbTargetSelect.value = valid[0]; cbExtraTargets = valid.slice(1); }
    else { cbExtraTargets = []; if (!m.priority) cbTargetSelect.value = ''; }
    cbSyncFormState();
    if (boardUi.chatOpen && !cbDrawer.hidden) cbInput.focus();
  }

  function cbOpenCardLink(id) {
    cbCloseDrawer();
    const n = Number(id);
    openCard(Number.isFinite(n) ? n : id);
  }

  function cbRenderMessages(msgs, jumpToBottom) {
    const sig = JSON.stringify(msgs.map((m) => [m.id, m.at, m.from, m.fromTitle, m.to, m.toTitles, m.priority, m.text]));
    if (sig === cbLastListSig) {
      if (jumpToBottom) cbList.scrollTop = cbList.scrollHeight;
      return;
    }
    const nearBottom = cbList.scrollHeight - cbList.clientHeight - cbList.scrollTop < 48;
    cbLastListSig = sig;
    setText(cbCount, msgs.length ? `${msgs.length}` : '');
    if (!msgs.length) { cbList.replaceChildren(cbEmpty); return; }
    const nodes = msgs.map((m) => {
      const sender = m.from === 'user'
        ? el('span', { className: 'cb-from', textContent: 'You' })
        : el('button', { type: 'button', className: 'cb-link', title: 'Open card', onclick: () => cbOpenCardLink(m.from) }, m.fromTitle || m.from);
      const targets = m.to === 'all' || !Array.isArray(m.to)
        ? [el('span', { className: 'cb-to-all', textContent: 'All' })]
        : m.to.flatMap((id, idx) => [
          idx ? ', ' : null,
          el('button', { type: 'button', className: 'cb-link', title: 'Open target card', onclick: () => cbOpenCardLink(id) }, (m.toTitles && m.toTitles[id]) || id),
        ].filter((x) => x !== null));
      return el('article', { className: m.priority ? 'cb-msg pri' : 'cb-msg' },
        el('div', { className: 'cb-msg-head' },
          sender,
          el('span', { className: 'cb-arrow', textContent: '\u2192' }),
          ...targets,
          m.priority ? el('span', { className: 'cb-pri-pill', textContent: 'Priority' }) : null,
          el('span', { className: 'cb-time', textContent: m.at ? cbTime(m.at) : '' })),
        el('div', { className: 'cb-text', textContent: m.text }));
    });
    cbList.replaceChildren(...nodes);
    if (jumpToBottom || nearBottom) cbList.scrollTop = cbList.scrollHeight;
  }

  function cbOpenDrawer() {
    const msgs = cbMessages();
    const lastId = msgs.length ? msgs[msgs.length - 1].id : boardUi.chatSeenId;
    setUi({ chatOpen: true, ...(lastId ? { chatSeenId: lastId } : {}) });
    requestAnimationFrame(() => { if (!cbDrawer.hidden) cbInput.focus(); });
  }
  function cbCloseDrawer({ away = false } = {}) {
    if (!boardUi.chatOpen) return;
    setUi({ chatOpen: false });
    if (isShown(cbTopBtn)) focusBack(cbTopBtn, away);
  }
  function cbToggleDrawer() {
    if (boardUi.chatOpen) cbCloseDrawer();
    else cbOpenDrawer();
  }

  function syncChatBoard() {
    const msgs = cbMessages();
    const open = !!boardUi.chatOpen;
    if (open && msgs.length) {
      const lastId = msgs[msgs.length - 1].id;
      if (boardUi.chatSeenId !== lastId) { boardUi.chatSeenId = lastId; saveBoardUi(); }
    }
    const unread = open ? { count: 0, priority: false } : unreadInfo(msgs, boardUi.chatSeenId);
    cbBadge.hidden = unread.count === 0;
    cbBadge.classList.toggle('pri', unread.priority);
    setText(cbBadge, unread.count > 99 ? '99+' : unread.count ? String(unread.count) : '');
    cbTopBtn.setAttribute('aria-expanded', String(open));
    cbDrawer.hidden = !open;
    if (open) { cbRenderMessages(msgs, !cbLastOpen); cbSyncFormState(); }
    cbLastOpen = open;
  }

  root.chatBoardTopControl = () => cbTopBtn;
  root.mountChatBoardOverlays = (host) => { if (cbDrawer.parentNode !== host) host.append(cbDrawer); };
  root.chatBoardPopup = () => (boardUi.chatOpen && !cbDrawer.hidden ? { el: cbDrawer, close: cbCloseDrawer } : null);
  root.syncChatBoard = syncChatBoard;
  root.cbRestoreFailed = cbRestoreFailed;
})(typeof globalThis !== 'undefined' ? globalThis : this);
