// Entomatica board page, drafts: composer draft persistence, sidebar <-> editor-tab explicit draft
// copy sync (F229), and pasted image / file attachment helpers (F127).
//
// Adapted from Robert's own Entomatical board (the reference snapshot in this repository, imported
// from r-spring/entomatical, branch development/entomatica, revision
// 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee, GNU GPL version 3 by its LICENSE file):
//   media/board/drafts.js     (draftSnapshot, draftFieldsEqual, debounced
//                                                    saveDrafts / flushPendingDrafts)
//   media/board/entomatica.js (eaPeerDraft, eaOfferDraft, eaCopyDraft:
//                                                    explicit on-request sidebar <-> tab copy)
//   media/board/form.js       (attachPasted, insertAttached, 20 MB cap,
//                                                    text/plain guard on clipboard paste)
// Changed: packaged as a UMD module (`BoardDrafts` in the browser, CommonJS export in Node) using
// Entomatica's task composer fields (`title`, `prompt`, `provider`, `model`, `effort`, `permission`,
// `ultracode`, `goalMode`, `swarmMode`, `agyOrchestrator`, `place`, `account`, `worktree`, `start`,
// `after`, `checks`, `parentId`, `own`).
// Draft contents never cross views automatically; copying happens only when the user clicks
// "Copy sidebar draft" or "Copy editor draft" in an empty, idle composer.
(function (root) {
  'use strict';

  const PEER_COPY_TIMEOUT_MS = 8000;
  const ATTACH_MAX_BYTES = 20 * 1024 * 1024;
  const IMAGE_EXT_RE = /\.(png|jpe?g|gif|webp|bmp)$/i;
  const DRAFT_TEXT_KEYS = ['title', 'prompt', 'provider', 'model', 'effort', 'permission', 'ultracode', 'place', 'account', 'after', 'checks', 'parentId'];
  const DRAFT_BOOL_KEYS = ['worktree', 'start', 'own', 'goalMode', 'swarmMode'];

  function normalizeDraft(raw) {
    const src = raw && typeof raw === 'object' && !Array.isArray(raw) ? raw : {};
    const out = {};
    for (const k of DRAFT_TEXT_KEYS) {
      out[k] = typeof src[k] === 'string' ? src[k] : '';
    }
    for (const k of DRAFT_BOOL_KEYS) {
      out[k] = src[k] === true;
    }
    if (!out.place) out.place = 'terminal';
    // The Orchestrator's Planner and Executor. The host checks them on the way, and the form's menus
    // take only what they offer.
    out.agyOrchestrator = src.agyOrchestrator && typeof src.agyOrchestrator === 'object' ? src.agyOrchestrator : null;
    return out;
  }

  function isDraftEmpty(draft) {
    const d = normalizeDraft(draft);
    return !d.prompt.trim() && !d.title.trim() && !d.parentId && !d.after.trim() && !d.checks.trim();
  }

  // ---- F229: Explicit sidebar <-> editor-tab draft sync ----------------------------------------

  const COPY_MESSAGES = {
    tooltip: 'Copy the prompt and run settings. The original draft stays in place.',
    copied: 'Draft copied. Check the run settings before submitting.',
    changed: 'Draft changed. Nothing was copied.',
    controlsMismatch: 'The other view uses different controls. Match them before copying.',
    timeout: "The other view didn't respond. Open both views and try again.",
  };

  /**
   * Coordinates explicit on-request draft copying between the sidebar board view and an editor-tab
   * board view. Draft contents only cross views in response to an explicit `requestCopy()` call;
   * typing or changing settings cancels a pending copy, and the original draft stays in place.
   */
  function createPeerDraftSync(opts) {
    const {
      send,
      isIdle = () => true,
      getDraft,
      applyDraft,
      controlsCompatible = () => true,
      copyKey = () => JSON.stringify(normalizeDraft(getDraft())),
      onUpdate = () => {},
      timeoutMs = PEER_COPY_TIMEOUT_MS,
      makeRequestId = () => `d${Date.now().toString(36)}${Math.random().toString(36).slice(2, 6)}`,
    } = opts;

    let peer = '';
    let offersDraft = false;
    let pending = null;
    let notice = '';

    function mayReceive() {
      return isIdle() && isDraftEmpty(getDraft());
    }

    function emitState() {
      onUpdate(getUiState());
    }

    function endCopy(message = '') {
      if (pending && pending.timer) clearTimeout(pending.timer);
      pending = null;
      notice = message;
      emitState();
    }

    function syncOffer() {
      const d = normalizeDraft(getDraft());
      const available = isIdle() && d.prompt.trim().length > 0;
      if (offersDraft !== available) {
        offersDraft = available;
        send('peerDraft', { action: 'offer', available });
      }
      if (pending && (!mayReceive() || pending.key !== copyKey())) {
        endCopy(COPY_MESSAGES.changed);
      } else {
        emitState();
      }
    }

    function requestCopy() {
      if (!mayReceive() || !peer || pending) return false;
      const requestId = makeRequestId();
      notice = '';
      const timer = setTimeout(() => endCopy(COPY_MESSAGES.timeout), timeoutMs);
      if (timer && typeof timer.unref === 'function') timer.unref();
      pending = { requestId, key: copyKey(), timer };
      send('peerDraft', { action: 'request', requestId });
      emitState();
      return true;
    }

    function handleMessage(msg) {
      if (!msg || typeof msg !== 'object') return;
      if (typeof msg.available === 'boolean') {
        peer = msg.available && (msg.from === 'editor' || msg.from === 'sidebar') ? msg.from : '';
        if (!peer && pending) {
          endCopy(COPY_MESSAGES.changed);
          return;
        }
        emitState();
        return;
      }
      if (typeof msg.request === 'string' && msg.request) {
        const d = normalizeDraft(getDraft());
        const fields = isIdle() && d.prompt.trim().length > 0 ? d : undefined;
        // Original draft stays in place; only ordinary new-task fields travel.
        send('peerDraft', { action: 'reply', requestId: msg.request, fields });
        return;
      }
      if (!pending || msg.requestId !== pending.requestId) return;
      const incoming = msg.fields && typeof msg.fields === 'object' ? normalizeDraft(msg.fields) : null;
      if (!mayReceive() || pending.key !== copyKey() || !incoming || !incoming.prompt.trim()) {
        endCopy(COPY_MESSAGES.changed);
        return;
      }
      if (!controlsCompatible(incoming)) {
        endCopy(COPY_MESSAGES.controlsMismatch);
        return;
      }
      endCopy('');
      applyDraft(incoming);
      notice = COPY_MESSAGES.copied;
      emitState();
    }

    function getUiState() {
      return {
        peer,
        buttonLabel: peer === 'editor' ? 'Copy editor draft' : 'Copy sidebar draft',
        buttonTooltip: COPY_MESSAGES.tooltip,
        buttonHidden: !peer || !mayReceive(),
        buttonDisabled: !!pending,
        notice,
        pending: !!pending,
      };
    }

    function dispose() {
      if (pending && pending.timer) clearTimeout(pending.timer);
      pending = null;
    }

    return {
      syncOffer,
      requestCopy,
      handleMessage,
      getUiState,
      clearNotice: () => { notice = ''; emitState(); },
      dispose,
    };
  }

  // ---- F127: Pasted image / file attachment helpers --------------------------------------------

  /**
   * Returns clipboard files ONLY when the clipboard holds files and NO plain text (screenshots,
   * copied images, copied files). Text pastes (even with an image preview alongside) keep native
   * text paste behaviour.
   */
  function shouldHandlePasteFiles(clipboardData) {
    if (!clipboardData) return [];
    const files = Array.from(clipboardData.files || []).filter(Boolean);
    if (!files.length) return [];
    const plain = typeof clipboardData.getData === 'function' ? clipboardData.getData('text/plain') : '';
    return plain ? [] : files;
  }

  function defaultReadBase64(file) {
    return new Promise((resolve) => {
      if (typeof FileReader !== 'function') return resolve('');
      const reader = new FileReader();
      reader.onload = () => {
        const url = String(reader.result || '');
        const comma = url.indexOf(',');
        resolve(comma >= 0 ? url.slice(comma + 1) : '');
      };
      reader.onerror = () => resolve('');
      reader.readAsDataURL(file);
    });
  }

  async function preparePastedFiles(files, readBase64 = defaultReadBase64) {
    const list = Array.from(files || []).filter(Boolean);
    const small = list.filter((f) => typeof f.size === 'number' && f.size <= ATTACH_MAX_BYTES);
    const tooLarge = list.filter((f) => typeof f.size === 'number' && f.size > ATTACH_MAX_BYTES).map((f) => String(f.name || 'image.png'));
    const encoded = await Promise.all(
      small.map(async (f, idx) => ({
        name: String(f.name || `pasted-${idx + 1}.png`),
        data: await readBase64(f),
      })),
    );
    return { files: encoded, tooLarge };
  }

  function formatAttachmentLines(paths) {
    return (Array.isArray(paths) ? paths : [])
      .filter((p) => typeof p === 'string' && p.trim() && !/[\r\n]/.test(p))
      .map((p) => {
        const trimmed = p.trim();
        const kind = IMAGE_EXT_RE.test(trimmed) ? 'image' : 'file';
        return `[attached ${kind}: ${trimmed}]`;
      })
      .join('\n');
  }

  /** Insert attachment line(s) at the caret on their own lines, never overwriting user text. */
  function insertAttachedAtCaret(currentValue, selectionEnd, attachmentText) {
    const value = String(currentValue || '');
    const insert = String(attachmentText || '').trim();
    if (!insert) return { value, caret: typeof selectionEnd === 'number' ? selectionEnd : value.length };
    const at = typeof selectionEnd === 'number' && selectionEnd >= 0 && selectionEnd <= value.length ? selectionEnd : value.length;
    const before = value.slice(0, at);
    const after = value.slice(at).replace(/^\n/, '');
    const head = `${before}${before && !before.endsWith('\n') ? '\n' : ''}${insert}\n`;
    return { value: head + after, caret: head.length };
  }

  function wirePasteAttachment(box, { target = 'new', send, readBase64, wanted = () => true } = {}) {
    if (!box || typeof box.addEventListener !== 'function') return () => {};
    const handler = (e) => {
      const files = shouldHandlePasteFiles(e && e.clipboardData);
      if (!files.length || !wanted()) return;
      if (typeof e.preventDefault === 'function') e.preventDefault();
      void preparePastedFiles(files, readBase64).then((payload) => {
        if (typeof send === 'function') send('attachData', { target, ...payload });
      });
    };
    box.addEventListener('paste', handler);
    return () => {
      if (typeof box.removeEventListener === 'function') box.removeEventListener('paste', handler);
    };
  }

  const api = {
    PEER_COPY_TIMEOUT_MS,
    ATTACH_MAX_BYTES,
    COPY_MESSAGES,
    normalizeDraft,
    isDraftEmpty,
    createPeerDraftSync,
    shouldHandlePasteFiles,
    preparePastedFiles,
    formatAttachmentLines,
    insertAttachedAtCaret,
    wirePasteAttachment,
  };

  if (typeof module === 'object' && module.exports) module.exports = api;
  else root.BoardDrafts = api;
})(typeof globalThis !== 'undefined' ? globalThis : this);
