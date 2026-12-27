// Entomatica board page: visual capability profile & template editor (F224).
// SOURCE: Adapted from `media/board/profile-editor.js` (r-spring/entomatical,
// branch `development/entomatica`, revision `1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee`, GNU GPL
// version 3 by its LICENSE file; see board/LICENSE).
// Changes: UMD module; zero innerHTML; in-place chip-list & tab updates preserving focused inputs;
// unified RPC request tracker; explicit verification badge (never auto-verifies).
(function (root) {
  'use strict';
  const SCHEMA_VERSION = 1;
  const PROVIDERS = [['claude', 'Claude'], ['codex', 'Codex'], ['grok', 'Grok'], ['antigravity', 'Antigravity']];
  const PROVIDER_IDS = PROVIDERS.map(([id]) => id);
  const KINDS = [['mcp', 'MCP servers'], ['skills', 'Skills'], ['plugins', 'Plugins']], KIND_IDS = KINDS.map(([id]) => id);
  const MODES = [['allow', 'Allow'], ['deny', 'Deny']];
  const RESERVED_WIN_NAMES = new Set(['CON', 'PRN', 'AUX', 'NUL', ...Array.from({ length: 9 }, (_, i) => `COM${i + 1}`), ...Array.from({ length: 9 }, (_, i) => `LPT${i + 1}`)]);
  const NAME_RE = /^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$/, CAP_ID_RE = /^[\w.@:/-]{1,200}$/;
  const SECRET_PATTERNS = ['sk-', 'ghp_', 'gho_', 'github_pat_', 'xoxb-', 'xoxp-', 'xoxa-', 'xoxr-', 'AKIA', 'AIza', 'eyJ'];
  const bucketKey = (kind, mode) => `${kind}_${mode}`;
  const emptyProviderCaps = () => ({ mcp_allow: [], mcp_deny: [], skills_allow: [], skills_deny: [], plugins_allow: [], plugins_deny: [] });
  const allProviders = (fn) => Object.fromEntries(PROVIDER_IDS.map((id) => [id, fn(id)]));
  const mkTpl = (name, strict, description, notes, extra = {}) => ({ name, strict, description, notes, providers: allProviders(() => ({ ...emptyProviderCaps(), ...extra })) });
  const BUILTIN_TEMPLATES = Object.freeze([
    mkTpl('strict-readonly', true, 'Strict read-only profile with zero MCP servers, skills, or plugins enabled.', 'Requires explicit user verification before start. Empty strict allowlists permit nothing.', { mcp_deny: ['claude-in-chrome'] }),
    mkTpl('standard-dev', false, 'Standard development baseline inheriting provider defaults.', 'Non-strict baseline for interactive coding tasks.'),
    mkTpl('research-only', true, 'Strict research profile allowing only read-only docs/fetch MCP servers and research skills.', 'Verify explicitly before starting a strict research run.', { mcp_allow: ['docs', 'fetch'], mcp_deny: ['claude-in-chrome'], skills_allow: ['research'] }),
    mkTpl('orchestrator-delegable', true, 'Strict parent profile suitable for delegated child tasks.', 'Child tasks delegated under this profile must stay strict and keep a subset of these capabilities.', { mcp_allow: ['docs', 'fetch'], mcp_deny: ['claude-in-chrome'], skills_allow: ['research', 'review'] }),
  ]);

  function looksLikeSecret(text) {
    const s = String(text || '');
    return s.includes('-----BEGIN ') || SECRET_PATTERNS.some((prefix) => {
      for (let at = s.indexOf(prefix); at >= 0; at = s.indexOf(prefix, at + prefix.length)) {
        if (!/[\p{Alphabetic}\p{N}]$/u.test(s.slice(0, at)) && /^[\w.-]{10}/.test(s.slice(at + prefix.length))) return true;
      }
      return false;
    });
  }
  const hasControlChars = (text, multi) => (multi ? /[\x00-\x08\x0b\x0c\x0e-\x1f\x7f]/ : /[\x00-\x08\x0a-\x1f\x7f]/).test(String(text || ''));
  function validateProfileName(raw) {
    const name = typeof raw === 'string' ? raw.trim() : '';
    if (!name) return 'Enter a profile name.';
    if (name.length > 64) return 'Profile name must be 64 characters or fewer.';
    if (/[\\/:]|\.\./.test(name)) return 'Profile name cannot contain path separators, "..", or ":".';
    if (!NAME_RE.test(name)) return 'Profile name must start with a letter or digit and use only letters, digits, ".", "_", or "-".';
    return RESERVED_WIN_NAMES.has(name.split('.')[0].toUpperCase()) ? 'Profile name cannot use a reserved Windows device name.' : '';
  }
  function validateCapabilityId(raw, opts = {}) {
    const id = typeof raw === 'string' ? raw.trim() : '';
    if (!id) return 'Enter a capability identifier.';
    if (id.length > 200) return 'Capability identifier exceeds 200 characters.';
    if (/\s/.test(id) || hasControlChars(id, false)) return 'Capability identifiers cannot contain spaces or control characters.';
    if (looksLikeSecret(id)) return 'Capability lists accept identifiers only, never secret tokens.';
    if (id === '*') return opts.strict && opts.mode === 'allow' ? 'Strict allowlists cannot use wildcard "*"; list exact capability identifiers.' : '';
    return CAP_ID_RE.test(id) ? '' : 'Capability identifiers may use letters, digits, and _ . @ : / -.';
  }
  function normalizeList(raw) {
    if (!Array.isArray(raw)) return [];
    const seen = new Set(), out = [];
    for (const e of raw) { const t = typeof e === 'string' ? e.trim() : ''; if (t && !seen.has(t)) { seen.add(t); out.push(t); } }
    return out.sort((a, b) => a.localeCompare(b));
  }
  function normalizeProviderCaps(raw) {
    const src = raw && typeof raw === 'object' ? raw : {}, out = emptyProviderCaps();
    for (const kind of KIND_IDS) for (const [mode] of MODES) out[bucketKey(kind, mode)] = normalizeList(src[bucketKey(kind, mode)]);
    const credentials = normalizeList(src.credentials);
    if (credentials.length) out.credentials = credentials;
    return out;
  }
  const cloneProviders = (raw) => allProviders((id) => normalizeProviderCaps(raw && typeof raw === 'object' ? raw[id] : null));
  const normScope = (s) => (s === 'board' ? 'board' : 'personal'), str = (v) => (typeof v === 'string' ? v : '');
  const createEmptyDraft = (scope = 'personal') => ({ isNew: true, dirty: true, originalName: '', scope: normScope(scope), name: '', description: '', strict: false, notes: '', providers: cloneProviders({}), digest: '', updatedAt: '' });
  function draftFromProfile(profile, scope) {
    if (!profile || typeof profile !== 'object') return createEmptyDraft(scope);
    const named = profile.providers && typeof profile.providers === 'object' ? profile.providers : {};
    return { isNew: false, dirty: false, originalName: str(profile.name), scope: normScope(scope || profile.scope), name: str(profile.name), description: str(profile.description),
      strict: profile.strict === true, notes: str(profile.notes), providers: Object.fromEntries(Object.entries(cloneProviders(named)).filter(([id]) => named[id])), digest: str(profile.digest), updatedAt: str(profile.updated_at) };
  }
  function draftFromTemplate(templateName, targetName, scope = 'personal', templates = BUILTIN_TEMPLATES) {
    const tpl = (Array.isArray(templates) && templates.length ? templates : BUILTIN_TEMPLATES).find((t) => t && t.name === templateName);
    if (!tpl) return null;
    const own = tpl.profile && typeof tpl.profile === 'object' ? tpl.profile : tpl;
    return { isNew: true, dirty: true, originalName: '', scope: normScope(scope), name: typeof targetName === 'string' && targetName.trim() ? targetName.trim() : `${tpl.name}-custom`,
      description: str(own.description), strict: own.strict === true, notes: str(own.notes), providers: cloneProviders(own.providers), digest: '', updatedAt: '' };
  }
  function addCapabilityChip(draft, provider, kind, mode, rawValue) {
    if (!draft || !PROVIDER_IDS.includes(provider)) return { ok: false, error: `Unknown provider "${provider}".` };
    if (!KIND_IDS.includes(kind) || (mode !== 'allow' && mode !== 'deny')) return { ok: false, error: 'Invalid capability list target.' };
    const id = typeof rawValue === 'string' ? rawValue.trim() : '', err = validateCapabilityId(id, { strict: draft.strict, mode });
    if (err) return { ok: false, error: err };
    const caps = draft.providers[provider] || emptyProviderCaps();
    const key = bucketKey(kind, mode), otherMode = mode === 'allow' ? 'deny' : 'allow';
    if (caps[key].includes(id)) return { ok: false, error: `"${id}" is already in the ${mode} list.` };
    if (id !== '*' && caps[bucketKey(kind, otherMode)].includes(id)) return { ok: false, error: `"${id}" is already in the ${otherMode} list; remove it there first.` };
    return { ok: true, draft: { ...draft, dirty: true, providers: { ...draft.providers, [provider]: { ...caps, [key]: [...caps[key], id].sort((a, b) => a.localeCompare(b)) } } } };
  }
  function removeCapabilityChip(draft, provider, kind, mode, value) {
    const caps = draft?.providers?.[provider];
    if (!caps) return draft;
    const key = bucketKey(kind, mode), prev = caps[key] || [], next = prev.filter((x) => x !== value);
    return next.length === prev.length ? draft : { ...draft, dirty: true, providers: { ...draft.providers, [provider]: { ...caps, [key]: next } } };
  }
  const setStrictMode = (draft, strict) => (!draft || draft.strict === !!strict ? draft : { ...draft, strict: !!strict, dirty: true });
  function validateProfileDraft(draft) {
    const errors = [], fieldErrors = {};
    if (!draft || typeof draft !== 'object') return { ok: false, errors: ['Missing profile draft.'], fieldErrors };
    const nameErr = validateProfileName(draft.name);
    if (nameErr) { fieldErrors.name = nameErr; errors.push(nameErr); }
    if (draft.scope !== 'personal' && draft.scope !== 'board') errors.push('Scope must be personal or board.');
    if (hasControlChars(draft.description, false)) errors.push('Description cannot contain control characters.');
    if (hasControlChars(draft.notes, true)) errors.push('Notes cannot contain control characters.');
    if (looksLikeSecret(draft.description) || looksLikeSecret(draft.notes)) errors.push('Description and notes must never contain secret tokens.');
    for (const [provider, caps] of Object.entries(draft.providers && typeof draft.providers === 'object' ? draft.providers : {})) {
      if (!PROVIDER_IDS.includes(provider)) { errors.push(`Unknown provider "${provider}".`); continue; }
      for (const kind of KIND_IDS) {
        const allow = Array.isArray(caps?.[bucketKey(kind, 'allow')]) ? caps[bucketKey(kind, 'allow')] : [];
        const deny = Array.isArray(caps?.[bucketKey(kind, 'deny')]) ? caps[bucketKey(kind, 'deny')] : [];
        const allowSet = new Set();
        for (const id of allow) { const e = validateCapabilityId(id, { strict: draft.strict, mode: 'allow' }); if (e) errors.push(`${provider}.${kind}_allow (${id}): ${e}`); allowSet.add(String(id).trim()); }
        for (const id of deny) {
          const e = validateCapabilityId(id, { strict: draft.strict, mode: 'deny' }); if (e) errors.push(`${provider}.${kind}_deny (${id}): ${e}`);
          if (String(id).trim() !== '*' && allowSet.has(String(id).trim())) errors.push(`${provider}.${kind}: "${String(id).trim()}" cannot be in both allow and deny.`);
        }
      }
      if (Array.isArray(caps?.credentials)) {
        for (const id of caps.credentials) { const e = validateCapabilityId(id, { strict: draft.strict, mode: 'allow' }); if (e) errors.push(`${provider}.credentials (${id}): ${e}`); }
      }
    }
    return { ok: !errors.length, errors, fieldErrors };
  }
  function serializeProfilePayload(draft) {
    const providers = {};
    for (const p of PROVIDER_IDS) if (draft.providers?.[p]) providers[p] = normalizeProviderCaps(draft.providers[p]);
    return { schema_version: SCHEMA_VERSION, name: String(draft.name || '').trim(), description: String(draft.description || '').trim(), strict: draft.strict === true, providers, notes: String(draft.notes || '').trim(), updated_at: '' };
  }
  const countProviderChips = (draft, provider) => {
    const caps = draft?.providers?.[provider];
    return caps ? KIND_IDS.reduce((n, k) => n + (caps[bucketKey(k, 'allow')] || []).length + (caps[bucketKey(k, 'deny')] || []).length, 0) : 0;
  };
  function verificationStatus(draft, savedRecord, activeProvider) {
    if (!draft) return { state: 'none', label: 'No profile selected', tone: 'muted', canVerify: false, detail: '' };
    if (!draft.strict) return { state: 'non-strict', label: 'Standard (non-strict)', tone: 'muted', canVerify: false, detail: 'Empty allowlists inherit provider defaults. Enable Strict mode to require explicit verification.' };
    if (draft.isNew || draft.dirty || !savedRecord) return { state: 'needs-save', label: 'Strict · Unverified (save first)', tone: 'warn', canVerify: false, detail: 'Save this profile before explicitly verifying it. Strict profiles never auto-verify.' };
    const provider = PROVIDER_IDS.includes(activeProvider) ? activeProvider : 'claude';
    if (!draft.providers?.[provider]) return { state: 'missing', label: `Strict · Nothing for ${provider}`, tone: 'warn', canVerify: false, detail: 'This profile has nothing for this agent, so a start with it is refused. Add an entry below and save to include it.' };
    const digest = savedRecord.digest || draft.digest || '', att = savedRecord.attestations?.[provider];
    const verifiedList = Array.isArray(savedRecord.verified_providers) ? savedRecord.verified_providers : [];
    const staleList = Array.isArray(savedRecord.stale_providers) ? savedRecord.stale_providers : [];
    if ((att?.verified === true && (!digest || !att.digest || att.digest === digest)) || (!att && verifiedList.includes(provider) && !staleList.includes(provider))) {
      return { state: 'verified', label: `Strict · Verified for ${provider}`, tone: 'ok', canVerify: true, detail: `Explicit user verification matches the current digest${att?.verified_at ? ` (${att.verified_at})` : ''}.` };
    }
    if (att?.stale === true || staleList.includes(provider) || (att && digest && att.digest && att.digest !== digest)) {
      return { state: 'stale', label: `Strict · Verification stale (${provider})`, tone: 'err', canVerify: true, detail: 'The profile changed after verification. Click Verify to re-attest the current digest.' };
    }
    return { state: 'unverified', label: `Strict · Unverified (${provider})`, tone: 'warn', canVerify: true, detail: 'Start is refused until you explicitly click Verify for this provider.' };
  }

  function savedBadge(p) {
    if (!p.strict) return ['', ''];
    const count = (list) => (Array.isArray(list) ? list.length : 0), ok = count(p.verified_providers), all = count(p.providers);
    if (count(p.stale_providers)) return ['changed', 'is-warn'];
    return !ok ? ['unverified', 'is-warn'] : ok < all ? [`${ok} of ${all} verified`, 'is-warn'] : ['verified', 'is-ok'];
  }

  function createProfileEditorController(deps) {
    const { el, button, iconButton, field, fillSelect, openDialog, send, dialogBox: mkDialog, rpcGate: mkRpcGate,
      makeRequestId = () => `pe-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 7)}` } = deps;
    let editorState = { profiles: [], templates: BUILTIN_TEMPLATES, scopes: { personal: true, board: true }, errors: [] };
    let selectedKey = '', activeProvider = 'claude', draft = createEmptyDraft('personal'), untouched = draft;
    let targetTaskId = null, busy = false, pendingReq = null, pendingDiscardKey = '';
    const rpc = typeof mkRpcGate === 'function' ? mkRpcGate(send) : null;

    const sidebarEl = el('nav', { className: 'pe-sidebar', ariaLabel: 'Capability profiles and templates' });
    const nameInput = el('input', { id: 'pe-name', type: 'text', placeholder: 'e.g. research-strict', required: true });
    const nameError = el('span', { id: 'pe-name-error', className: 'pe-field-err', role: 'alert', hidden: true });
    nameInput.setAttribute('aria-describedby', nameError.id);
    const scopeSelect = el('select', { id: 'pe-scope', ariaLabel: 'Profile scope' });
    const descInput = el('input', { id: 'pe-desc', type: 'text', placeholder: 'Short description' });
    const notesInput = el('textarea', { id: 'pe-notes', rows: 2, placeholder: 'Notes (never secrets)' });
    const strictBox = el('input', { id: 'pe-strict', type: 'checkbox' }), strictBadge = el('span', { className: 'pe-badge is-muted', role: 'status' });
    const strictDetail = el('span', { className: 'pe-strict-detail' }), digestEl = el('code', { className: 'pe-digest', hidden: true });
    const btn = (l, fn, tip, kind, hidden = false) => Object.assign(button(l, fn, tip, kind), { type: 'button', hidden });
    const statusEl = el('p', { className: 'pe-status', role: 'status' }), errorEl = el('p', { className: 'pe-error', role: 'alert', hidden: true });
    const deleteBtn = btn('Delete', () => requestDelete(), 'Delete saved profile', 'b-danger', true);
    const verifyBtn = btn('Verify', () => requestVerify(), 'Explicitly record verification attestation for this strict profile', 'b-sec', true);
    const applyBtn = btn('Apply to task', () => requestApply(), 'Apply saved profile to task', 'b-sec', true);
    const closeBtn = btn('Close', () => close(), '', 'b-ghost'), saveBtn = el('button', { className: 'b b-pri', type: 'submit', textContent: 'Save profile' });

    const tabMap = new Map();
    const pickProvider = (id, focus = false) => { activeProvider = id; syncTabs(); syncAllChipCols(); syncActionButtons(); if (focus) tabMap.get(id)?.btn.focus?.(); };
    const tabsEl = el('div', { className: 'pe-tabs', ariaLabel: 'Providers', attr: { role: 'tablist' } },
      ...PROVIDERS.map(([id, label], idx) => {
        const countEl = el('span', { className: 'pe-tab-count', textContent: '0' });
        const b = el('button', {
          type: 'button', className: 'pe-tab', data: { provider: id }, attr: { role: 'tab', 'aria-selected': String(activeProvider === id) },
          onclick: () => pickProvider(id, false),
          onkeydown: (e) => {
            const next = e?.key === 'ArrowRight' ? (idx + 1) % PROVIDERS.length : e?.key === 'ArrowLeft' ? (idx + PROVIDERS.length - 1) % PROVIDERS.length : e?.key === 'Home' ? 0 : e?.key === 'End' ? PROVIDERS.length - 1 : -1;
            if (next >= 0) { e.preventDefault?.(); pickProvider(PROVIDERS[next][0], true); }
          },
        }, el('span', { className: 'pe-tab-dot', attr: { 'aria-hidden': 'true' } }), el('span', { textContent: label }), countEl);
        tabMap.set(id, { btn: b, countEl }); return b;
      }));

    // Persistent 6 chip columns: in-place updates never tear down focused inputs or wipe sibling text.
    const chipCols = new Map();
    function syncChipCol(kind, mode) {
      const col = chipCols.get(`${kind}:${mode}`), modeLabel = mode === 'allow' ? 'Allow' : 'Deny';
      const items = (draft.providers[activeProvider] || emptyProviderCaps())[bucketKey(kind, mode)] || [];
      col.countEl.textContent = String(items.length);
      col.input.ariaLabel = `${activeProvider} ${kind} ${mode}`; col.input.setAttribute('aria-label', `${activeProvider} ${kind} ${mode}`);
      col.chipsEl.replaceChildren(...(items.length ? items.map((id) => el('span', { className: `pe-chip is-${mode}`, title: `${modeLabel}: ${id}` },
        el('span', { className: 'pe-chip-text', textContent: id }),
        el('button', { type: 'button', className: 'pe-chip-x', ariaLabel: `Remove ${id} from ${kind} ${mode}`, textContent: '\u00d7',
          onclick: () => {
            if (busy) return;
            const at = items.indexOf(id), left = items.length - 1;
            draft = removeCapabilityChip(draft, activeProvider, kind, mode, id); syncTabs(); syncChipCol(kind, mode); syncActionButtons();
            (left ? col.chipsEl.children[Math.min(at, left - 1)]?.children[1] : col.input)?.focus?.();
          } })))
        : [el('span', { className: 'pe-chip-empty', textContent: mode === 'allow' && draft.strict ? 'None allowed (strict)' : 'None' })]));
    }
    const syncAllChipCols = (clear = false) => { for (const k of KIND_IDS) for (const [m] of MODES) { if (clear) chipCols.get(`${k}:${m}`).input.value = ''; syncChipCol(k, m); } };
    const makeChipCol = (kind, mode, modeLabel) => {
      const countEl = el('span', { className: 'pe-section-count', textContent: '0' }), chipsEl = el('div', { className: 'pe-chips' });
      const input = el('input', { type: 'text', className: 'pe-chip-input', placeholder: mode === 'allow' ? `Add ${kind} to allow\u2026` : `Add ${kind} to deny\u2026`, ariaLabel: `${activeProvider} ${kind} ${mode}` });
      const tryAdd = () => {
        if (busy) return;
        const res = addCapabilityChip(draft, activeProvider, kind, mode, input.value);
        if (!res.ok) { setError(res.error); return; }
        draft = res.draft; input.value = ''; setError(''); syncTabs(); syncChipCol(kind, mode); syncActionButtons(); input.focus?.();
      };
      input.onkeydown = (e) => { if (e?.key === 'Enter') { e.preventDefault?.(); tryAdd(); } };
      chipCols.set(`${kind}:${mode}`, { countEl, chipsEl, input });
      return el('div', { className: `pe-chip-col is-${mode}` }, el('div', { className: 'pe-chip-col-head' }, el('span', { textContent: modeLabel }), countEl), chipsEl,
        el('div', { className: 'pe-chip-add' }, input, Object.assign(button('Add', tryAdd, `Add ${kind} ${mode} entry`, 'b-sec'), { type: 'button', className: 'b b-sec pe-chip-add-btn' })));
    };

    const listsEl = el('div', { className: 'pe-lists' }, ...KINDS.map(([k, h]) => el('section', { className: 'pe-section' },
      el('div', { className: 'pe-section-head' }, el('span', { className: 'pe-section-title', textContent: h })),
      el('div', { className: 'pe-chip-grid' }, makeChipCol(k, 'allow', 'Allow'), makeChipCol(k, 'deny', 'Deny')))));
    const fieldsetEl = el('fieldset', { className: 'pe-fieldset' }, el('div', { className: 'pe-layout' }, sidebarEl,
      el('div', { className: 'pe-main' },
        el('div', { className: 'pe-meta-grid' }, field('Profile name', nameInput, nameError), field('Scope', scopeSelect), field('Description', descInput), field('Notes', notesInput)),
        el('div', { className: 'pe-strict-bar' }, el('label', { className: 'pe-strict-toggle' }, strictBox, el('span', { textContent: 'Strict mode' })), strictBadge, digestEl, strictDetail),
        tabsEl, listsEl)));
    const formEl = el('form', { className: 'pe-form', noValidate: true, onsubmit: (e) => { e?.preventDefault?.(); requestSave(); } }, fieldsetEl,
      el('footer', { className: 'pe-footer' }, el('div', { className: 'pe-messages' }, statusEl, errorEl), el('div', { className: 'pe-actions' }, deleteBtn, verifyBtn, applyBtn, closeBtn, saveBtn)));
    let dialog, headerClose;
    if (typeof mkDialog === 'function') { const box = mkDialog('profile-editor', 'Capability profiles', [formEl]); headerClose = box.closeBtn; headerClose.onclick = () => close(); dialog = box.dlg; }
    else dialog = el('dialog', { className: 'vs ea-dialog profile-editor', ariaLabel: 'Capability profiles' },
      el('header', { className: 'row' }, el('h3', { textContent: 'Capability profiles' }), el('span', { className: 'sp' }), headerClose = typeof iconButton === 'function' ? iconButton('Close', 'x', () => close()) : btn('Close', () => close(), '', 'b-ghost')), formEl);
    // Escape and a click outside close it without the buttons.
    dialog.onclose = () => { if (!dialog.open) { rpc?.reset(); pendingReq = null; busy = false; } };

    const findSavedRecord = (name, scope) => (editorState.profiles || []).find((p) => p && p.name === name && (!scope || p.scope === scope)) || null;
    const setError = (m = '') => { errorEl.textContent = m; errorEl.hidden = !m; };
    const setNameError = (m = '') => { nameError.textContent = m; nameError.hidden = !m; nameInput.setAttribute('aria-invalid', String(!!m)); };
    const syncTabs = () => { for (const [id] of PROVIDERS) { const t = tabMap.get(id), on = activeProvider === id; t.btn.setAttribute('aria-selected', String(on)); t.btn.tabIndex = on ? 0 : -1; t.countEl.textContent = String(countProviderChips(draft, id)); } };
    function syncScopeSelect() {
      const s = editorState.scopes || { personal: true, board: true }, opts = [...(s.personal || draft.scope === 'personal' ? [['personal', 'Personal']] : []), ...(s.board || draft.scope === 'board' ? [['board', 'Board override']] : [])];
      fillSelect(scopeSelect, opts);
      draft.scope = opts.some(([v]) => v === draft.scope) ? draft.scope : (opts[0]?.[0] || 'personal');
      scopeSelect.value = draft.scope; scopeSelect.disabled = !draft.isNew || opts.length <= 1;
    }
    function syncActionButtons() {
      fieldsetEl.disabled = saveBtn.disabled = busy;
      const saved = !draft.isNew ? findSavedRecord(draft.originalName || draft.name, draft.scope) : null, vs = verificationStatus(draft, saved, activeProvider);
      strictBadge.className = `pe-badge is-${vs.tone}`; strictBadge.textContent = vs.label; strictDetail.textContent = vs.detail;
      const digest = saved?.digest || draft.digest || '';
      digestEl.hidden = !digest || draft.dirty; digestEl.textContent = digest ? digest.slice(0, 12) : '';
      deleteBtn.hidden = draft.isNew; deleteBtn.disabled = busy || draft.isNew;
      verifyBtn.hidden = !draft.strict; verifyBtn.disabled = busy || !vs.canVerify;
      applyBtn.hidden = !targetTaskId || draft.isNew; applyBtn.disabled = busy || draft.dirty || !saved;
      closeBtn.disabled = headerClose.disabled = busy && !!pendingReq && pendingReq.action !== 'load';
      dialog.setAttribute('closedby', closeBtn.disabled ? 'none' : draft.dirty && draft !== untouched ? 'closerequest' : 'any');
    }
    const syncInputsFromDraft = () => { nameInput.value = draft.name; nameInput.readOnly = !draft.isNew; descInput.value = draft.description; notesInput.value = draft.notes; strictBox.checked = draft.strict; };
    function renderSidebar() {
      const profiles = Array.isArray(editorState.profiles) ? editorState.profiles : [];
      const templates = Array.isArray(editorState.templates) && editorState.templates.length ? editorState.templates : BUILTIN_TEMPLATES;
      const itemBtn = (key, name, tip, badge, tone, onClick, cur) => el('button', { type: 'button', className: `pe-tpl-btn${selectedKey === key ? ' on' : ''}`, title: tip || name, attr: cur && selectedKey === key ? { 'aria-current': 'true' } : undefined, onclick: onClick },
        el('span', { className: 'pe-tpl-name', textContent: name }), badge ? el('span', { className: `pe-mini-badge ${tone}`, textContent: badge }) : null);
      const group = (label, nodes, empty = 'None saved') => el('div', { className: 'pe-group' }, el('div', { className: 'pe-group-label', textContent: label }), ...(nodes.length ? nodes : [el('p', { className: 'pe-group-empty', textContent: empty })]));
      const profBtns = (list) => list.map((p) => { const [badge, tone] = savedBadge(p); return itemBtn(`${p.scope}:${p.name}`, p.name, p.description, badge, tone, () => selectSavedProfile(p.name, p.scope), true); });
      sidebarEl.replaceChildren(
        Object.assign(button('+ New profile', () => selectNewProfile(), 'Create a blank capability profile', 'b-sec'), { type: 'button', className: `b b-sec pe-new-btn${selectedKey === '__new__' ? ' on' : ''}` }),
        group('Templates', templates.map((t) => itemBtn(`tpl:${t.name}`, t.name, t.description, t.strict ? 'strict' : '', 'is-muted', () => applyTemplatePreset(t.name), false)), 'None'),
        group('Board overrides', profBtns(profiles.filter((p) => p?.scope === 'board'))),
        group('Personal profiles', profBtns(profiles.filter((p) => p && p.scope !== 'board'))));
    }
    const renderAll = (clear = false) => { syncScopeSelect(); renderSidebar(); syncTabs(); syncAllChipCols(clear); syncActionButtons(); };
    const loadForm = (key, next, statusMsg) => { pendingDiscardKey = ''; selectedKey = key; draft = next; syncInputsFromDraft(); setNameError(''); setError(''); if (statusMsg !== undefined) statusEl.textContent = statusMsg; renderAll(true); };
    const allowDiscard = (key) => {
      if (busy || !draft.dirty || draft === untouched || pendingDiscardKey === key) return true;
      pendingDiscardKey = key;
      statusEl.textContent = 'Unsaved changes. Click again to discard them, or Save profile.';
      return false;
    };
    function selectSavedProfile(name, scope) {
      const rec = findSavedRecord(name, scope);
      if (!rec) return;
      const key = `${rec.scope}:${rec.name}`;
      if (!allowDiscard(key)) return;
      if (!rec.profile || typeof rec.profile !== 'object') { selectNewProfile(); setError(`The profile "${rec.name}" could not be read, so it is not opened here.`); return; }
      const d = draftFromProfile(rec.profile, rec.scope); if (rec.digest) d.digest = rec.digest;
      loadForm(key, d);
    }
    const selectNewProfile = () => { if (!allowDiscard('__new__')) return; const s = editorState.scopes || { personal: true, board: true }; untouched = createEmptyDraft(s.personal ? 'personal' : 'board'); loadForm('__new__', untouched, ''); };
    function applyTemplatePreset(templateName) {
      const key = `tpl:${templateName}`;
      if (!allowDiscard(key)) return;
      const templates = Array.isArray(editorState.templates) && editorState.templates.length ? editorState.templates : BUILTIN_TEMPLATES;
      const s = editorState.scopes || { personal: true, board: true }, next = draftFromTemplate(templateName, `${templateName}-custom`, s.personal ? 'personal' : 'board', templates);
      if (next) loadForm(key, (untouched = next), `Loaded preset "${templateName}". Save before using or verifying.`);
    }

    nameInput.oninput = () => { pendingDiscardKey = ''; draft = { ...draft, name: nameInput.value, dirty: true }; if (!validateProfileName(draft.name)) setNameError(''); syncActionButtons(); };
    descInput.oninput = () => { pendingDiscardKey = ''; draft = { ...draft, description: descInput.value, dirty: true }; syncActionButtons(); };
    notesInput.oninput = () => { pendingDiscardKey = ''; draft = { ...draft, notes: notesInput.value, dirty: true }; syncActionButtons(); };
    scopeSelect.onchange = () => { if (draft.isNew) { pendingDiscardKey = ''; draft = { ...draft, scope: normScope(scopeSelect.value), dirty: true }; syncActionButtons(); } };
    strictBox.onchange = () => { pendingDiscardKey = ''; draft = setStrictMode(draft, strictBox.checked); syncAllChipCols(false); syncActionButtons(); };

    function startRpc(action, type, msg, payload, meta = {}) {
      if (rpc) {
        rpc.reset();
        const requestId = rpc.start(action, type, payload);
        pendingReq = { action, requestId, ...meta }; busy = true; statusEl.textContent = msg;
        if (action === 'load') renderAll(false); else syncActionButtons();
        return;
      }
      const requestId = makeRequestId();
      pendingReq = { action, requestId, ...meta }; busy = true; statusEl.textContent = msg;
      if (action === 'load') renderAll(false); else syncActionButtons();
      send(type, { requestId, ...payload });
    }
    function requestSave() {
      if (busy) return;
      const check = validateProfileDraft(draft);
      if (!check.ok) { setNameError(check.fieldErrors.name || ''); setError(check.errors.join(' ')); return; }
      const wanted = draft.name.trim().toLowerCase();
      const taken = draft.isNew && editorState.profiles.find((p) => p && String(p.name).toLowerCase() === wanted && (p.scope === draft.scope || (draft.scope === 'personal' && p.overrides_personal)));
      if (taken) { setNameError(`A ${draft.scope} profile named "${taken.name}" exists. Choose another name, or open that one to change it.`); setError(''); return; }
      setNameError(''); setError('');
      startRpc('save', 'profileSave', 'Saving capability profile\u2026', { scope: draft.scope, profile: serializeProfilePayload(draft) });
    }
    const requestVerify = () => { if (!busy && draft.strict && !draft.isNew && !draft.dirty) { setError(''); startRpc('verify', 'profileVerify', `Recording verification for ${activeProvider}\u2026`, { name: draft.originalName || draft.name.trim(), provider: activeProvider }); } };
    const requestDelete = () => { if (!busy && !draft.isNew) { setError(''); startRpc('delete', 'profileDelete', 'Deleting capability profile\u2026', { name: draft.originalName || draft.name.trim(), scope: draft.scope }); } };
    const requestApply = () => { if (!busy && targetTaskId && !draft.isNew && !draft.dirty) { setError(''); startRpc('apply', 'profileApply', `Applying profile to task #${targetTaskId}\u2026`, { taskId: targetTaskId, name: draft.originalName || draft.name.trim() }); } };
    function close() { if (!closeBtn.disabled) { if (dialog.open && typeof dialog.close === 'function') dialog.close(); rpc?.reset(); pendingReq = null; busy = false; } }
    function open(opts = {}) {
      const initialName = typeof opts === 'string' ? opts : (opts?.name || '');
      targetTaskId = typeof opts === 'object' && opts?.taskId ? opts.taskId : null;
      if (typeof opts === 'object' && PROVIDER_IDS.includes(opts?.provider)) activeProvider = opts.provider;
      if (dialog.open && (busy || (draft.dirty && draft !== untouched))) return syncActionButtons();
      if (typeof openDialog === 'function') openDialog(dialog);
      loadForm('', (untouched = createEmptyDraft('personal')), '');
      startRpc('load', 'profileLoad', 'Loading capability profiles\u2026', {}, { initialName });
    }
    function onResult(result) {
      if (!result || typeof result !== 'object' || !pendingReq || !result.requestId || result.requestId !== pendingReq.requestId) return;
      if (rpc && !rpc.match(result)) return;
      const action = result.action || pendingReq?.action || '', initialName = pendingReq?.initialName || '';
      pendingReq = null; busy = false;
      if (result.cancelled) { statusEl.textContent = action === 'delete' ? 'Delete cancelled.' : ''; syncActionButtons(); return; }
      if (result.error) { statusEl.textContent = ''; setError(String(result.error)); syncActionButtons(); return; }
      if (result.state && typeof result.state === 'object') {
        editorState = { profiles: Array.isArray(result.state.profiles) ? result.state.profiles : [], templates: Array.isArray(result.state.templates) && result.state.templates.length ? result.state.templates : BUILTIN_TEMPLATES,
          scopes: result.state.scopes || { personal: true, board: true }, errors: Array.isArray(result.state.errors) ? result.state.errors : [] };
      }
      const selectFirst = () => {
        pendingDiscardKey = '';
        draft = untouched;
        return editorState.profiles.length ? selectSavedProfile(editorState.profiles[0].name, editorState.profiles[0].scope) : selectNewProfile();
      };
      if (action === 'load') { statusEl.textContent = ''; if (initialName && findSavedRecord(initialName)) { draft = untouched; selectSavedProfile(initialName); } else selectFirst(); if (editorState.errors.length) setError(editorState.errors.join(' ')); }
      else if (action === 'save') {
        statusEl.textContent = draft.strict ? 'Profile saved. Click Verify explicitly before starting a strict session.' : 'Profile saved.';
        const n = result.saved?.name || draft.name.trim(), sc = result.saved?.scope || draft.scope;
        draft = { ...draft, dirty: false };
        if (findSavedRecord(n, sc)) selectSavedProfile(n, sc);
        else {
          selectedKey = `${sc}:${n}`; draft = { ...draft, isNew: false, dirty: false, originalName: n, digest: result.saved?.digest || draft.digest };
          syncInputsFromDraft(); renderAll(false);
          if (sc === 'personal' && findSavedRecord(n, 'board')) statusEl.textContent = `Profile saved. In this project the board override "${n}" is used in its place.`;
        }
      } else if (action === 'verify') {
        statusEl.textContent = `Verification recorded for ${result.provider || activeProvider}.`;
        const n = result.profile || draft.originalName || draft.name.trim();
        if (findSavedRecord(n, draft.scope)) selectSavedProfile(n, draft.scope); else renderAll(false);
      } else if (action === 'delete') { selectFirst(); statusEl.textContent = 'Profile deleted.'; }
      else if (action === 'apply') { statusEl.textContent = `Applied profile to task #${result.taskId || targetTaskId}.`; renderAll(false); }
      else renderAll(false);
    }
    const receive = (m) => (m && typeof m === 'object' && m.type === 'profileEditorResult' ? (onResult(m), true) : false);
    return {
      dialog, open, close, onResult, receive, getDraft: () => draft, setDraftForTest: (next) => { draft = next; syncInputsFromDraft(); renderAll(true); },
      selectSavedProfile, selectNewProfile, applyTemplatePreset, requestSave, requestVerify, requestDelete, requestApply,
      elements: { nameInput, nameError, scopeSelect, descInput, notesInput, strictBox, strictBadge, saveBtn, verifyBtn, deleteBtn, applyBtn, closeBtn, statusEl, errorEl },
    };
  }

  const api = { SCHEMA_VERSION, PROVIDERS, PROVIDER_IDS, KINDS, MODES, BUILTIN_TEMPLATES, emptyProviderCaps, looksLikeSecret, validateProfileName, validateCapabilityId, validateProfileDraft, createEmptyDraft, draftFromProfile, draftFromTemplate, addCapabilityChip, removeCapabilityChip, setStrictMode, serializeProfilePayload, countProviderChips, verificationStatus, createProfileEditorController };
  if (typeof module === 'object' && module.exports) { module.exports = api; return; }
  root.BoardProfileEditor = api;
  if (typeof document !== 'undefined' && typeof el === 'function' && typeof button === 'function' && typeof field === 'function' && typeof fillSelect === 'function' && typeof openDialog === 'function' && typeof send === 'function') {
    let ctrl = null;
    const ensureCtrl = () => {
      if (!ctrl) ctrl = createProfileEditorController({ el, button, iconButton: typeof iconButton === 'function' ? iconButton : undefined, field, fillSelect, openDialog, send, dialogBox: typeof dialogBox === 'function' ? dialogBox : undefined, rpcGate: typeof rpcGate === 'function' ? rpcGate : undefined });
      return ctrl;
    };
    Object.defineProperty(root.BoardProfileEditor, 'controller', { enumerable: true, get: () => ctrl });
    Object.assign(root.BoardProfileEditor, {
      open: (opts) => ensureCtrl().open(opts),
      receive: (m) => (ctrl ? ctrl.receive(m) : m?.type === 'profileEditorResult'),
    });
    root.openProfileEditor = (opts) => root.BoardProfileEditor.open(opts);
  }
})(typeof globalThis !== 'undefined' ? globalThis : this);
