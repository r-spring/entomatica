// Entomatica board page, drafts: composer normalization, explicit sidebar <-> tab copy sync (F229),
// and pasted image/file attachment helpers (F127). UMD module (`BoardDrafts` / CommonJS).
// Adapted from r-spring/entomatical (development/entomatica at 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee,
// GNU GPL version 3 by its LICENSE file): media/board/{drafts,entomatica,form}.js.
// Changed: packaged as UMD for Entomatica composer fields (incl. ultracode, goalMode, swarmMode,
// agyOrchestrator); explicit on-request peer copy only.
(function (root) {
  'use strict';
  const PEER_COPY_TIMEOUT_MS = 8000, ATTACH_MAX_BYTES = 20 * 1024 * 1024, ATTACH_MAX_BATCH_BYTES = 50 * 1024 * 1024, ATTACH_MAX_FILES = 10, IMAGE_EXT_RE = /\.(png|jpe?g|gif|webp|bmp)$/i;
  const TEXT_KEYS = ['title', 'prompt', 'provider', 'model', 'effort', 'permission', 'ultracode', 'place', 'account', 'after', 'checks', 'parentId'];
  const BOOL_KEYS = ['worktree', 'start', 'own', 'goalMode', 'swarmMode'];
  const COPY_MESSAGES = {
    tooltip: 'Copy the prompt and run settings. The original draft stays in place.',
    copied: 'Draft copied. Check the run settings before submitting.',
    changed: 'Draft changed. Nothing was copied.',
    controlsMismatch: 'The other view uses different controls. Match them before copying.',
    timeout: "The other view didn't respond. Open both views and try again.",
  };

  function normalizeDraft(raw) {
    const src = raw && typeof raw === 'object' && !Array.isArray(raw) ? raw : {}, out = {};
    for (const k of TEXT_KEYS) out[k] = typeof src[k] === 'string' ? src[k] : '';
    for (const k of BOOL_KEYS) out[k] = src[k] === true;
    if (!out.place) out.place = 'terminal';
    out.agyOrchestrator = src.agyOrchestrator && typeof src.agyOrchestrator === 'object' ? src.agyOrchestrator : null;
    return out;
  }
  const isDraftEmpty = (draft) => { const d = normalizeDraft(draft); return !d.prompt.trim() && !d.title.trim() && !d.parentId && !d.after.trim() && !d.checks.trim(); };

  function createPeerDraftSync(opts) {
    const { send, getDraft, applyDraft, isIdle = () => true, controlsCompatible = () => true,
      copyKey = () => JSON.stringify(normalizeDraft(getDraft())), onUpdate = () => {}, timeoutMs = PEER_COPY_TIMEOUT_MS,
      makeRequestId = () => `d${Date.now().toString(36)}${Math.random().toString(36).slice(2, 6)}` } = opts;
    let peer = '', offersDraft = false, pending = null, notice = '';
    const mayReceive = () => isIdle() && isDraftEmpty(getDraft());
    const getUiState = () => ({ peer, buttonLabel: peer === 'editor' ? 'Copy editor draft' : 'Copy sidebar draft', buttonTooltip: COPY_MESSAGES.tooltip, buttonHidden: !peer || !mayReceive(), buttonDisabled: !!pending, notice, pending: !!pending });
    const emit = () => onUpdate(getUiState()), endCopy = (msg = '') => { clearTimeout(pending?.timer); pending = null; notice = msg; emit(); };

    function syncOffer() {
      const available = isIdle() && normalizeDraft(getDraft()).prompt.trim().length > 0;
      if (offersDraft !== available) { offersDraft = available; send('peerDraft', { action: 'offer', available }); }
      if (pending && (!mayReceive() || pending.key !== copyKey())) endCopy(COPY_MESSAGES.changed);
      else emit();
    }
    function requestCopy() {
      if (!mayReceive() || !peer || pending) return false;
      const requestId = makeRequestId(), timer = setTimeout(() => endCopy(COPY_MESSAGES.timeout), timeoutMs);
      timer?.unref?.(); notice = ''; pending = { requestId, key: copyKey(), timer };
      send('peerDraft', { action: 'request', requestId }); emit(); return true;
    }
    function handleMessage(msg) {
      if (!msg || typeof msg !== 'object') return;
      if (typeof msg.available === 'boolean') { peer = msg.available && (msg.from === 'editor' || msg.from === 'sidebar') ? msg.from : ''; return !peer && pending ? endCopy(COPY_MESSAGES.changed) : emit(); }
      if (typeof msg.request === 'string' && msg.request) { const d = normalizeDraft(getDraft()); return void send('peerDraft', { action: 'reply', requestId: msg.request, fields: isIdle() && d.prompt.trim() ? d : undefined }); }
      if (!pending || msg.requestId !== pending.requestId) return;
      const incoming = msg.fields && typeof msg.fields === 'object' ? normalizeDraft(msg.fields) : null;
      if (!mayReceive() || pending.key !== copyKey() || !incoming?.prompt.trim()) return endCopy(COPY_MESSAGES.changed);
      if (!controlsCompatible(incoming)) return endCopy(COPY_MESSAGES.controlsMismatch);
      endCopy(''); applyDraft(incoming); notice = COPY_MESSAGES.copied; emit();
    }
    return { syncOffer, requestCopy, handleMessage, getUiState, clearNotice: () => { notice = ''; emit(); }, dispose: () => { clearTimeout(pending?.timer); pending = null; } };
  }

  const isFileRefLine = (line, names) => {
    const s = line.replace(/^["']|["']$/g, '');
    if (!s) return false;
    const isFileUri = /^file:\/\/\//i.test(s);
    const isAbsPath = /^\//.test(s) || /^[a-zA-Z]:[\\/]/.test(s);
    if (!isFileUri && !isAbsPath) return false;
    let decoded = s;
    if (isFileUri) { try { decoded = decodeURIComponent(s); } catch { decoded = s; } }
    const base = decoded.split(/[\\/]/).pop();
    return Boolean(base && names.has(base));
  };
  const isFileUriList = (raw) => {
    const lines = String(raw || '').split(/\r?\n/).map((l) => l.trim()).filter((l) => l && !l.startsWith('#'));
    return lines.length > 0 && lines.every((l) => /^file:\/\/\//i.test(l));
  };
  const shouldHandlePasteFiles = (cd) => {
    const files = cd ? Array.from(cd.files || []).filter(Boolean) : [];
    if (!files.length) return [];
    const getData = typeof cd.getData === 'function' ? (t) => String(cd.getData(t) || '') : () => '';
    const plain = getData('text/plain');
    if (!plain) return files;
    const types = Array.from(cd.types || []);
    if (types.includes('x-special/gnome-copied-files')) return files;
    if (types.includes('text/uri-list')) {
      const uriList = getData('text/uri-list');
      if (!uriList || isFileUriList(uriList)) return files;
    }
    const lines = plain.split(/\r?\n/).map((l) => l.trim()).filter(Boolean);
    const names = new Set(files.map((f) => String(f.name || '')).filter(Boolean));
    return lines.length > 0 && lines.every((l) => isFileRefLine(l, names)) ? files : [];
  };
  const defaultReadBase64 = (file) => new Promise((resolve, reject) => {
    if (typeof FileReader !== 'function') return reject(new Error('FileReader unavailable'));
    const r = new FileReader();
    r.onload = () => { const u = String(r.result || ''), i = u.indexOf(','); resolve(i >= 0 ? u.slice(i + 1) : ''); };
    r.onerror = () => reject(r.error || new Error('Could not read file')); r.readAsDataURL(file);
  });
  async function preparePastedFiles(files, readBase64 = defaultReadBase64) {
    const list = Array.from(files || []).filter(Boolean), chosen = [], tooLarge = [], refused = [];
    let batchBytes = 0;
    for (let i = 0; i < list.length; i++) {
      const f = list[i], name = String(f.name || `pasted-${i + 1}.png`);
      if (typeof f.size !== 'number' || !Number.isFinite(f.size)) { refused.push(name); continue; }
      if (f.size > ATTACH_MAX_BYTES) { tooLarge.push(name); continue; }
      if (chosen.length >= ATTACH_MAX_FILES || batchBytes + f.size > ATTACH_MAX_BATCH_BYTES) { tooLarge.push(name); continue; }
      batchBytes += f.size;
      chosen.push({ f, name });
    }
    const read = await Promise.all(chosen.map(async ({ f, name }) => {
      try {
        const data = await readBase64(f);
        if (!data) { refused.push(name); return null; }
        return { name, data };
      } catch { refused.push(name); return null; }
    }));
    const out = { files: read.filter(Boolean), tooLarge };
    if (refused.length) out.refused = refused;
    return out;
  }
  const formatAttachmentLines = (paths) => (Array.isArray(paths) ? paths : []).filter((p) => typeof p === 'string' && p.trim() && !/[\r\n]/.test(p))
    .map((p) => { const t = p.trim(); return `[attached ${IMAGE_EXT_RE.test(t) ? 'image' : 'file'}: ${t}]`; }).join('\n');
  function insertAttachedAtCaret(currentValue, selectionEnd, attachmentText) {
    const value = String(currentValue || ''), insert = String(attachmentText || '').trim();
    if (!insert) return { value, caret: typeof selectionEnd === 'number' ? selectionEnd : value.length };
    const at = typeof selectionEnd === 'number' && selectionEnd >= 0 && selectionEnd <= value.length ? selectionEnd : value.length;
    const before = value.slice(0, at), after = value.slice(at).replace(/^\n/, ''), head = `${before}${before && !before.endsWith('\n') ? '\n' : ''}${insert}\n`;
    return { value: head + after, caret: head.length };
  }
  function wirePasteAttachment(box, { target = 'new', send, readBase64, wanted = () => true } = {}) {
    if (!box || typeof box.addEventListener !== 'function') return () => {};
    const onPaste = (e) => {
      const files = shouldHandlePasteFiles(e?.clipboardData); if (!files.length || !wanted()) return;
      e.preventDefault?.(); void preparePastedFiles(files, readBase64).then((payload) => { if (typeof send === 'function') send('attachData', { target, ...payload }); });
    };
    box.addEventListener('paste', onPaste);
    return () => box.removeEventListener?.('paste', onPaste);
  }

  const api = { PEER_COPY_TIMEOUT_MS, ATTACH_MAX_BYTES, ATTACH_MAX_BATCH_BYTES, ATTACH_MAX_FILES, COPY_MESSAGES, normalizeDraft, isDraftEmpty, createPeerDraftSync, shouldHandlePasteFiles, preparePastedFiles, formatAttachmentLines, insertAttachedAtCaret, wirePasteAttachment };
  if (typeof module === 'object' && module.exports) module.exports = api;
  else root.BoardDrafts = api;
})(typeof globalThis !== 'undefined' ? globalThis : this);
