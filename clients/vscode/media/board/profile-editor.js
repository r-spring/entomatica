// Entomatica board page: visual capability profile & template editor (F224).
//
// SOURCE: Adapted from `media/board/profile-editor.js` (r-spring/entomatical,
// branch `development/entomatica`, revision `1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee`, GNU GPL
// version 3 by its LICENSE file; see board/LICENSE).
// Changes: packaged as a UMD module (CommonJS export for Node tests, `BoardProfileEditor` plus
// classic globals in the board webview); uses Entomatica's `ea-dialog` frame and safe `el()` /
// `textContent` construction with zero `innerHTML`; edits per-provider MCP/skill/plugin allow and
// deny chips, built-in template presets, strict-mode toggle, and explicit verification badge (never
// auto-verifies); posts explicit `profileLoad`, `profileSave`, `profileDelete`, `profileVerify`,
// and `profileApply` host messages; a click outside closes the dialog while nothing in it is unsaved.
(function (root) {
  'use strict';

  const SCHEMA_VERSION = 1;
  const PROVIDERS = [
    ['claude', 'Claude'],
    ['codex', 'Codex'],
    ['grok', 'Grok'],
    ['antigravity', 'Antigravity'],
  ];
  const PROVIDER_IDS = PROVIDERS.map(([id]) => id);
  const KINDS = [
    ['mcp', 'MCP servers'],
    ['skills', 'Skills'],
    ['plugins', 'Plugins'],
  ];
  const KIND_IDS = KINDS.map(([id]) => id);
  const MODES = [
    ['allow', 'Allow'],
    ['deny', 'Deny'],
  ];

  const RESERVED_WIN_NAMES = new Set([
    'CON', 'PRN', 'AUX', 'NUL',
    'COM1', 'COM2', 'COM3', 'COM4', 'COM5', 'COM6', 'COM7', 'COM8', 'COM9',
    'LPT1', 'LPT2', 'LPT3', 'LPT4', 'LPT5', 'LPT6', 'LPT7', 'LPT8', 'LPT9',
  ]);
  const NAME_RE = /^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$/;
  const CAP_ID_RE = /^[\w.@:/-]{1,200}$/;
  const SECRET_PATTERNS = [
    'sk-', 'ghp_', 'gho_', 'github_pat_', 'xoxb-', 'xoxp-', 'xoxa-', 'xoxr-',
    'AKIA', 'AIza', 'eyJ',
  ];

  function emptyProviderCaps() {
    return {
      mcp_allow: [],
      mcp_deny: [],
      skills_allow: [],
      skills_deny: [],
      plugins_allow: [],
      plugins_deny: [],
    };
  }

  function allProviders(factory) {
    const out = {};
    for (const id of PROVIDER_IDS) out[id] = factory(id);
    return out;
  }

  const BUILTIN_TEMPLATES = Object.freeze([
    {
      name: 'strict-readonly',
      description: 'Strict read-only profile with zero MCP servers, skills, or plugins enabled.',
      strict: true,
      notes: 'Requires explicit user verification before start. Empty strict allowlists permit nothing.',
      providers: allProviders(() => ({ ...emptyProviderCaps(), mcp_deny: ['claude-in-chrome'] })),
    },
    {
      name: 'standard-dev',
      description: 'Standard development baseline inheriting provider defaults.',
      strict: false,
      notes: 'Non-strict baseline for interactive coding tasks.',
      providers: allProviders(() => emptyProviderCaps()),
    },
    {
      name: 'research-only',
      description: 'Strict research profile allowing only read-only docs/fetch MCP servers and research skills.',
      strict: true,
      notes: 'Verify explicitly before starting a strict research run.',
      providers: allProviders(() => ({
        ...emptyProviderCaps(),
        mcp_allow: ['docs', 'fetch'],
        mcp_deny: ['claude-in-chrome'],
        skills_allow: ['research'],
      })),
    },
    {
      name: 'orchestrator-delegable',
      description: 'Strict parent profile suitable for delegated child tasks.',
      strict: true,
      notes: 'Child tasks delegated under this profile must stay strict and keep a subset of these capabilities.',
      providers: allProviders(() => ({
        ...emptyProviderCaps(),
        mcp_allow: ['docs', 'fetch'],
        mcp_deny: ['claude-in-chrome'],
        skills_allow: ['research', 'review'],
      })),
    },
  ]);

  // As the engine's looks_like_secret (src/profiles.rs): a known prefix that begins a word and has ten
  // or more characters after it. "task-runner" is an ordinary name.
  function looksLikeSecret(text) {
    const s = String(text || '');
    return s.includes('-----BEGIN ') || SECRET_PATTERNS.some((prefix) => {
      for (let at = s.indexOf(prefix); at >= 0; at = s.indexOf(prefix, at + prefix.length)) {
        if (!/[\p{Alphabetic}\p{N}]$/u.test(s.slice(0, at)) && /^[\w.-]{10}/.test(s.slice(at + prefix.length))) return true;
      }
      return false;
    });
  }

  function hasControlChars(text, allowMultiline) {
    const s = String(text || '');
    for (let i = 0; i < s.length; i += 1) {
      const code = s.charCodeAt(i);
      if (code === 0x7f) return true;
      if (code < 0x20) {
        if (allowMultiline && (code === 0x09 || code === 0x0a || code === 0x0d)) continue;
        if (!allowMultiline && code === 0x09) continue;
        return true;
      }
    }
    return false;
  }

  function validateProfileName(raw) {
    const name = typeof raw === 'string' ? raw.trim() : '';
    if (!name) return 'Enter a profile name.';
    if (name.length > 64) return 'Profile name must be 64 characters or fewer.';
    if (name.includes('/') || name.includes('\\') || name.includes('..') || name.includes(':')) {
      return 'Profile name cannot contain path separators, "..", or ":".';
    }
    if (!NAME_RE.test(name)) {
      return 'Profile name must start with a letter or digit and use only letters, digits, ".", "_", or "-".';
    }
    const stem = name.split('.')[0].toUpperCase();
    if (RESERVED_WIN_NAMES.has(stem)) {
      return 'Profile name cannot use a reserved Windows device name.';
    }
    return '';
  }

  function validateCapabilityId(raw, opts = {}) {
    const strict = !!opts.strict;
    const isAllow = opts.mode === 'allow';
    const id = typeof raw === 'string' ? raw.trim() : '';
    if (!id) return 'Enter a capability identifier.';
    if (id.length > 200) return 'Capability identifier exceeds 200 characters.';
    if (/\s/.test(id) || hasControlChars(id, false)) {
      return 'Capability identifiers cannot contain spaces or control characters.';
    }
    if (looksLikeSecret(id)) {
      return 'Capability lists accept identifiers only, never secret tokens.';
    }
    if (id === '*') {
      if (strict && isAllow) {
        return 'Strict allowlists cannot use wildcard "*"; list exact capability identifiers.';
      }
      return '';
    }
    if (!CAP_ID_RE.test(id)) {
      return 'Capability identifiers may use letters, digits, and _ . @ : / -.';
    }
    return '';
  }

  function bucketKey(kind, mode) {
    return `${kind}_${mode}`;
  }

  function normalizeList(raw) {
    if (!Array.isArray(raw)) return [];
    const seen = new Set();
    const out = [];
    for (const entry of raw) {
      if (typeof entry !== 'string') continue;
      const trimmed = entry.trim();
      if (!trimmed || seen.has(trimmed)) continue;
      seen.add(trimmed);
      out.push(trimmed);
    }
    return out.sort((a, b) => a.localeCompare(b));
  }

  function normalizeProviderCaps(raw) {
    const src = raw && typeof raw === 'object' ? raw : {};
    const out = emptyProviderCaps();
    for (const kind of KIND_IDS) {
      for (const [mode] of MODES) {
        const key = bucketKey(kind, mode);
        out[key] = normalizeList(src[key]);
      }
    }
    // References the engine keeps with the lists (account:NAME, env:VAR). Not shown here, never dropped.
    const credentials = normalizeList(src.credentials);
    if (credentials.length) out.credentials = credentials;
    return out;
  }

  function cloneProviders(rawProviders) {
    const src = rawProviders && typeof rawProviders === 'object' ? rawProviders : {};
    const out = {};
    for (const provider of PROVIDER_IDS) {
      out[provider] = normalizeProviderCaps(src[provider]);
    }
    return out;
  }

  function createEmptyDraft(scope = 'personal') {
    return {
      isNew: true,
      dirty: true,
      originalName: '',
      scope: scope === 'board' ? 'board' : 'personal',
      name: '',
      description: '',
      strict: false,
      notes: '',
      providers: cloneProviders({}),
      digest: '',
      updatedAt: '',
    };
  }

  function draftFromProfile(profile, scope) {
    if (!profile || typeof profile !== 'object') return createEmptyDraft(scope);
    const resolvedScope = scope || profile.scope || 'personal';
    const named = profile.providers && typeof profile.providers === 'object' ? profile.providers : {};
    return {
      isNew: false,
      dirty: false,
      originalName: typeof profile.name === 'string' ? profile.name : '',
      scope: resolvedScope === 'board' ? 'board' : 'personal',
      name: typeof profile.name === 'string' ? profile.name : '',
      description: typeof profile.description === 'string' ? profile.description : '',
      strict: profile.strict === true,
      notes: typeof profile.notes === 'string' ? profile.notes : '',
      // Only the providers it names: a strict profile refuses to start any other.
      providers: Object.fromEntries(Object.entries(cloneProviders(named)).filter(([id]) => named[id])),
      digest: typeof profile.digest === 'string' ? profile.digest : '',
      updatedAt: typeof profile.updated_at === 'string' ? profile.updated_at : '',
    };
  }

  function draftFromTemplate(templateName, targetName, scope = 'personal', templates = BUILTIN_TEMPLATES) {
    const list = Array.isArray(templates) && templates.length ? templates : BUILTIN_TEMPLATES;
    const tpl = list.find((t) => t && t.name === templateName);
    if (!tpl) return null;
    // `profiles templates --json` keeps the template's own fields under `profile`.
    const own = tpl.profile && typeof tpl.profile === 'object' ? tpl.profile : tpl;
    const name = typeof targetName === 'string' && targetName.trim() ? targetName.trim() : `${tpl.name}-custom`;
    return {
      isNew: true,
      dirty: true,
      originalName: '',
      scope: scope === 'board' ? 'board' : 'personal',
      name,
      description: typeof own.description === 'string' ? own.description : '',
      strict: own.strict === true,
      notes: typeof own.notes === 'string' ? own.notes : '',
      providers: cloneProviders(own.providers),
      digest: '',
      updatedAt: '',
    };
  }

  function addCapabilityChip(draft, provider, kind, mode, rawValue) {
    if (!draft || !PROVIDER_IDS.includes(provider)) {
      return { ok: false, error: `Unknown provider "${provider}".` };
    }
    if (!KIND_IDS.includes(kind) || (mode !== 'allow' && mode !== 'deny')) {
      return { ok: false, error: 'Invalid capability list target.' };
    }
    const id = typeof rawValue === 'string' ? rawValue.trim() : '';
    const idErr = validateCapabilityId(id, { strict: draft.strict, mode });
    if (idErr) return { ok: false, error: idErr };

    const caps = draft.providers[provider] || (draft.providers[provider] = emptyProviderCaps());
    const key = bucketKey(kind, mode);
    const otherKey = bucketKey(kind, mode === 'allow' ? 'deny' : 'allow');
    const list = caps[key];
    if (list.includes(id)) {
      return { ok: false, error: `"${id}" is already in the ${mode} list.` };
    }
    if (id !== '*' && caps[otherKey].includes(id)) {
      return {
        ok: false,
        error: `"${id}" is already in the ${mode === 'allow' ? 'deny' : 'allow'} list; remove it there first.`,
      };
    }
    const nextList = [...list, id].sort((a, b) => a.localeCompare(b));
    const nextDraft = {
      ...draft,
      dirty: true,
      providers: {
        ...draft.providers,
        [provider]: {
          ...caps,
          [key]: nextList,
        },
      },
    };
    return { ok: true, draft: nextDraft };
  }

  function removeCapabilityChip(draft, provider, kind, mode, value) {
    if (!draft || !draft.providers || !draft.providers[provider]) return draft;
    const key = bucketKey(kind, mode);
    const caps = draft.providers[provider];
    const prev = caps[key] || [];
    const nextList = prev.filter((item) => item !== value);
    if (nextList.length === prev.length) return draft;
    return {
      ...draft,
      dirty: true,
      providers: {
        ...draft.providers,
        [provider]: {
          ...caps,
          [key]: nextList,
        },
      },
    };
  }

  // Toggling strict mode marks the draft dirty and NEVER auto-verifies.
  function setStrictMode(draft, strict) {
    const nextStrict = !!strict;
    if (!draft || draft.strict === nextStrict) return draft;
    return { ...draft, strict: nextStrict, dirty: true };
  }

  function validateProfileDraft(draft) {
    const errors = [];
    const fieldErrors = {};
    if (!draft || typeof draft !== 'object') {
      return { ok: false, errors: ['Missing profile draft.'], fieldErrors };
    }
    const nameErr = validateProfileName(draft.name);
    if (nameErr) {
      fieldErrors.name = nameErr;
      errors.push(nameErr);
    }
    if (draft.scope !== 'personal' && draft.scope !== 'board') {
      errors.push('Scope must be personal or board.');
    }
    if (hasControlChars(draft.description || '', false)) {
      errors.push('Description cannot contain control characters.');
    }
    if (hasControlChars(draft.notes || '', true)) {
      errors.push('Notes cannot contain control characters.');
    }
    if (looksLikeSecret(draft.description || '') || looksLikeSecret(draft.notes || '')) {
      errors.push('Description and notes must never contain secret tokens.');
    }
    const providers = draft.providers && typeof draft.providers === 'object' ? draft.providers : {};
    for (const provider of Object.keys(providers)) {
      if (!PROVIDER_IDS.includes(provider)) {
        errors.push(`Unknown provider "${provider}".`);
        continue;
      }
      const caps = providers[provider] || {};
      for (const kind of KIND_IDS) {
        const allow = Array.isArray(caps[bucketKey(kind, 'allow')]) ? caps[bucketKey(kind, 'allow')] : [];
        const deny = Array.isArray(caps[bucketKey(kind, 'deny')]) ? caps[bucketKey(kind, 'deny')] : [];
        const allowSet = new Set();
        for (const id of allow) {
          const e = validateCapabilityId(id, { strict: draft.strict, mode: 'allow' });
          if (e) errors.push(`${provider}.${kind}_allow (${id}): ${e}`);
          allowSet.add(String(id).trim());
        }
        for (const id of deny) {
          const e = validateCapabilityId(id, { strict: draft.strict, mode: 'deny' });
          if (e) errors.push(`${provider}.${kind}_deny (${id}): ${e}`);
          const trimmed = String(id).trim();
          if (trimmed !== '*' && allowSet.has(trimmed)) {
            errors.push(`${provider}.${kind}: "${trimmed}" cannot be in both allow and deny.`);
          }
        }
      }
    }
    return { ok: errors.length === 0, errors, fieldErrors };
  }

  function serializeProfilePayload(draft) {
    const providers = {};
    for (const provider of PROVIDER_IDS) {
      if (draft.providers?.[provider]) providers[provider] = normalizeProviderCaps(draft.providers[provider]);
    }
    return {
      schema_version: SCHEMA_VERSION,
      name: String(draft.name || '').trim(),
      description: String(draft.description || '').trim(),
      strict: draft.strict === true,
      providers,
      notes: String(draft.notes || '').trim(),
      updated_at: '',
    };
  }

  function countProviderChips(draft, provider) {
    const caps = draft?.providers?.[provider];
    if (!caps) return 0;
    let total = 0;
    for (const kind of KIND_IDS) {
      total += (caps[bucketKey(kind, 'allow')] || []).length;
      total += (caps[bucketKey(kind, 'deny')] || []).length;
    }
    return total;
  }

  /**
   * Computes verification badge status for the active provider.
   * Never auto-verifies: returns `verified` ONLY when the host supplied a matching attestation
   * for the saved digest and the draft has no unsaved edits.
   */
  function verificationStatus(draft, savedRecord, activeProvider) {
    if (!draft) {
      return {
        state: 'none',
        label: 'No profile selected',
        tone: 'muted',
        canVerify: false,
        detail: '',
      };
    }
    if (!draft.strict) {
      return {
        state: 'non-strict',
        label: 'Standard (non-strict)',
        tone: 'muted',
        canVerify: false,
        detail: 'Empty allowlists inherit provider defaults. Enable Strict mode to require explicit verification.',
      };
    }
    if (draft.isNew || draft.dirty || !savedRecord) {
      return {
        state: 'needs-save',
        label: 'Strict · Unverified (save first)',
        tone: 'warn',
        canVerify: false,
        detail: 'Save this profile before explicitly verifying it. Strict profiles never auto-verify.',
      };
    }
    const provider = PROVIDER_IDS.includes(activeProvider) ? activeProvider : 'claude';
    const digest = savedRecord.digest || draft.digest || '';
    const att = savedRecord.attestations && savedRecord.attestations[provider];
    const verifiedList = Array.isArray(savedRecord.verified_providers) ? savedRecord.verified_providers : [];
    const staleList = Array.isArray(savedRecord.stale_providers) ? savedRecord.stale_providers : [];

    const attMatches = !!(
      att
      && att.verified === true
      && (!digest || !att.digest || att.digest === digest)
    );
    const listVerified = !att && verifiedList.includes(provider) && !staleList.includes(provider);
    if (attMatches || listVerified) {
      const when = att?.verified_at ? ` (${att.verified_at})` : '';
      return {
        state: 'verified',
        label: `Strict · Verified for ${provider}`,
        tone: 'ok',
        canVerify: true,
        detail: `Explicit user verification matches the current digest${when}.`,
      };
    }
    if ((att && att.stale === true) || staleList.includes(provider) || (att && digest && att.digest && att.digest !== digest)) {
      return {
        state: 'stale',
        label: `Strict · Verification stale (${provider})`,
        tone: 'err',
        canVerify: true,
        detail: 'The profile changed after verification. Click Verify to re-attest the current digest.',
      };
    }
    return {
      state: 'unverified',
      label: `Strict · Unverified (${provider})`,
      tone: 'warn',
      canVerify: true,
      detail: 'Start is refused until you explicitly click Verify for this provider.',
    };
  }

  // ---- Safe DOM Editor Controller ---------------------------------------------------------------

  function createProfileEditorController(deps) {
    const {
      el,
      button,
      iconButton,
      field,
      fillSelect,
      openDialog,
      send,
      makeRequestId = () => `pe-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 7)}`,
    } = deps;

    let editorState = {
      profiles: [],
      templates: BUILTIN_TEMPLATES,
      scopes: { personal: true, board: true },
      errors: [],
    };
    let selectedKey = '';
    let activeProvider = 'claude';
    let draft = createEmptyDraft('personal');
    // A new profile as it was opened. Each edit makes another draft, so this one holds nothing to lose.
    let untouched = draft;
    let targetTaskId = null;
    let busy = false;
    let pendingReq = null;

    const sidebarEl = el('nav', { className: 'pe-sidebar', ariaLabel: 'Capability profiles and templates' });

    const nameInput = el('input', { id: 'pe-name', type: 'text', placeholder: 'e.g. research-strict', required: true });
    const nameError = el('span', { id: 'pe-name-error', className: 'pe-field-err', role: 'alert', hidden: true });
    nameInput.setAttribute('aria-describedby', nameError.id);
    const scopeSelect = el('select', { id: 'pe-scope', ariaLabel: 'Profile scope' });
    const descInput = el('input', { id: 'pe-desc', type: 'text', placeholder: 'Short description' });
    const notesInput = el('input', { id: 'pe-notes', type: 'text', placeholder: 'Notes (never secrets)' });
    const metaGrid = el(
      'div',
      { className: 'pe-meta-grid' },
      field('Profile name', nameInput, nameError),
      field('Scope', scopeSelect),
      field('Description', descInput),
      field('Notes', notesInput),
    );

    const strictBox = el('input', { id: 'pe-strict', type: 'checkbox' });
    const strictBadge = el('span', { className: 'pe-badge is-muted', role: 'status' });
    const strictDetail = el('span', { className: 'pe-strict-detail' });
    const digestEl = el('code', { className: 'pe-digest', hidden: true });
    const strictBar = el(
      'div',
      { className: 'pe-strict-bar' },
      el('label', { className: 'pe-strict-toggle' }, strictBox, el('span', { textContent: 'Strict mode' })),
      strictBadge,
      digestEl,
      strictDetail,
    );

    const tabsEl = el('div', { className: 'pe-tabs', ariaLabel: 'Providers', attr: { role: 'tablist' } });
    const listsEl = el('div', { className: 'pe-lists' });
    const mainEl = el('div', { className: 'pe-main' }, metaGrid, strictBar, tabsEl, listsEl);

    const statusEl = el('p', { className: 'pe-status', role: 'status' });
    const errorEl = el('p', { className: 'pe-error', role: 'alert', hidden: true });
    const deleteBtn = Object.assign(button('Delete', () => requestDelete(), 'Delete saved profile', 'b-danger'), { type: 'button', hidden: true });
    const verifyBtn = Object.assign(button('Verify', () => requestVerify(), 'Explicitly record verification attestation for this strict profile', 'b-sec'), { type: 'button', hidden: true });
    const applyBtn = Object.assign(button('Apply to task', () => requestApply(), 'Apply saved profile to task', 'b-sec'), { type: 'button', hidden: true });
    const closeBtn = Object.assign(button('Close', () => close(), '', 'b-ghost'), { type: 'button' });
    const saveBtn = el('button', { className: 'b b-pri', type: 'submit', textContent: 'Save profile' });

    const fieldsetEl = el('fieldset', { className: 'pe-fieldset' }, el('div', { className: 'pe-layout' }, sidebarEl, mainEl));
    const footerEl = el(
      'footer',
      { className: 'pe-footer' },
      el('div', { className: 'pe-messages' }, statusEl, errorEl),
      el('div', { className: 'pe-actions' }, deleteBtn, verifyBtn, applyBtn, closeBtn, saveBtn),
    );
    const formEl = el(
      'form',
      {
        className: 'pe-form',
        noValidate: true,
        onsubmit: (e) => {
          if (e && typeof e.preventDefault === 'function') e.preventDefault();
          requestSave();
        },
      },
      fieldsetEl,
      footerEl,
    );

    const closeHeaderBtn = typeof iconButton === 'function'
      ? iconButton('Close', 'x', () => close())
      : Object.assign(button('Close', () => close(), '', 'b-ghost'), { type: 'button' });
    const dialog = el(
      'dialog',
      { className: 'vs ea-dialog profile-editor', ariaLabel: 'Capability profiles' },
      el('header', { className: 'row' }, el('h3', { textContent: 'Capability profiles' }), el('span', { className: 'sp' }), closeHeaderBtn),
      formEl,
    );

    function findSavedRecord(name, scope) {
      const profiles = Array.isArray(editorState.profiles) ? editorState.profiles : [];
      return profiles.find((p) => p && p.name === name && (!scope || p.scope === scope))
        || profiles.find((p) => p && p.name === name)
        || null;
    }

    function setError(message = '') {
      errorEl.textContent = message;
      errorEl.hidden = !message;
    }

    function setNameError(message = '') {
      nameError.textContent = message;
      nameError.hidden = !message;
      nameInput.setAttribute('aria-invalid', String(!!message));
    }

    function syncScopeSelect() {
      const scopes = editorState.scopes || { personal: true, board: true };
      const options = [];
      if (scopes.personal || draft.scope === 'personal') options.push(['personal', 'Personal']);
      if (scopes.board || draft.scope === 'board') options.push(['board', 'Board override']);
      fillSelect(scopeSelect, options);
      const chosen = options.some(([v]) => v === draft.scope) ? draft.scope : (options[0]?.[0] || 'personal');
      draft.scope = chosen;
      scopeSelect.value = chosen;
      scopeSelect.disabled = !draft.isNew || options.length <= 1;
    }

    function syncActionButtons() {
      fieldsetEl.disabled = busy;
      saveBtn.disabled = busy;
      const saved = !draft.isNew ? findSavedRecord(draft.originalName || draft.name, draft.scope) : null;
      const vStatus = verificationStatus(draft, saved, activeProvider);
      strictBadge.className = `pe-badge is-${vStatus.tone}`;
      strictBadge.textContent = vStatus.label;
      strictDetail.textContent = vStatus.detail;
      const digest = saved?.digest || draft.digest || '';
      digestEl.hidden = !digest || draft.dirty;
      digestEl.textContent = digest ? digest.slice(0, 12) : '';

      deleteBtn.hidden = draft.isNew;
      deleteBtn.disabled = busy || draft.isNew;
      verifyBtn.hidden = !draft.strict;
      verifyBtn.disabled = busy || !vStatus.canVerify;
      applyBtn.hidden = !targetTaskId || draft.isNew;
      applyBtn.disabled = busy || draft.isNew || draft.dirty;
      closeBtn.disabled = busy && !!pendingReq && pendingReq.action !== 'load';
      // A click outside closes it when Close would and there is nothing here to lose (core.js, openDialog).
      dialog.setAttribute('closedby', closeBtn.disabled || (draft.dirty && draft !== untouched) ? 'closerequest' : 'any');
    }

    function selectSavedProfile(name, scope) {
      const rec = findSavedRecord(name, scope);
      if (!rec) return;
      // Its row in the list says nothing of what it allows. Drawn from that alone it would look empty,
      // and Save would then make it so.
      if (!rec.profile || typeof rec.profile !== 'object') {
        selectNewProfile();
        setError(`The profile "${rec.name}" could not be read, so it is not opened here.`);
        return;
      }
      selectedKey = `${rec.scope}:${rec.name}`;
      draft = draftFromProfile(rec.profile, rec.scope);
      if (rec.digest) draft.digest = rec.digest;
      syncInputsFromDraft();
      setNameError('');
      setError('');
      renderAll();
    }

    function selectNewProfile() {
      const scopes = editorState.scopes || { personal: true, board: true };
      selectedKey = '__new__';
      draft = untouched = createEmptyDraft(scopes.personal ? 'personal' : 'board');
      syncInputsFromDraft();
      setNameError('');
      setError('');
      statusEl.textContent = '';
      renderAll();
    }

    function applyTemplatePreset(templateName) {
      const templates = Array.isArray(editorState.templates) && editorState.templates.length
        ? editorState.templates
        : BUILTIN_TEMPLATES;
      const scopes = editorState.scopes || { personal: true, board: true };
      const next = draftFromTemplate(templateName, `${templateName}-custom`, scopes.personal ? 'personal' : 'board', templates);
      if (!next) return;
      selectedKey = `tpl:${templateName}`;
      draft = next;
      syncInputsFromDraft();
      setNameError('');
      setError('');
      statusEl.textContent = `Loaded preset "${templateName}". Save before using or verifying.`;
      renderAll();
    }

    function syncInputsFromDraft() {
      nameInput.value = draft.name;
      nameInput.readOnly = !draft.isNew;
      descInput.value = draft.description;
      notesInput.value = draft.notes;
      strictBox.checked = draft.strict;
    }

    function renderSidebar() {
      const profiles = Array.isArray(editorState.profiles) ? editorState.profiles : [];
      const templates = Array.isArray(editorState.templates) && editorState.templates.length
        ? editorState.templates
        : BUILTIN_TEMPLATES;
      const boardList = profiles.filter((p) => p && p.scope === 'board');
      const personalList = profiles.filter((p) => p && p.scope !== 'board');

      const newBtn = Object.assign(button('+ New profile', () => selectNewProfile(), 'Create a blank capability profile', 'b-sec'), {
        type: 'button',
        className: `b b-sec pe-new-btn${selectedKey === '__new__' ? ' on' : ''}`,
      });

      const makeProfileBtn = (p) => {
        const key = `${p.scope}:${p.name}`;
        const vCount = Array.isArray(p.verified_providers) ? p.verified_providers.length : 0;
        const badgeText = !p.strict ? '' : vCount > 0 ? 'verified' : 'unverified';
        const badgeTone = !p.strict ? '' : vCount > 0 ? 'is-ok' : 'is-warn';
        return el(
          'button',
          {
            type: 'button',
            className: `pe-tpl-btn${selectedKey === key ? ' on' : ''}`,
            title: p.description || p.name,
            attr: selectedKey === key ? { 'aria-current': 'true' } : undefined,
            onclick: () => selectSavedProfile(p.name, p.scope),
          },
          el('span', { className: 'pe-tpl-name', textContent: p.name }),
          badgeText ? el('span', { className: `pe-mini-badge ${badgeTone}`, textContent: badgeText }) : null,
        );
      };

      const makeTemplateBtn = (t) => {
        const key = `tpl:${t.name}`;
        return el(
          'button',
          {
            type: 'button',
            className: `pe-tpl-btn${selectedKey === key ? ' on' : ''}`,
            title: t.description || t.name,
            onclick: () => applyTemplatePreset(t.name),
          },
          el('span', { className: 'pe-tpl-name', textContent: t.name }),
          t.strict ? el('span', { className: 'pe-mini-badge is-muted', textContent: 'strict' }) : null,
        );
      };

      const group = (label, nodes, emptyText = 'None saved') => el(
        'div',
        { className: 'pe-group' },
        el('div', { className: 'pe-group-label', textContent: label }),
        ...(nodes.length ? nodes : [el('p', { className: 'pe-group-empty', textContent: emptyText })]),
      );

      sidebarEl.replaceChildren(
        newBtn,
        group('Templates', templates.map(makeTemplateBtn), 'None'),
        group('Board overrides', boardList.map(makeProfileBtn)),
        group('Personal profiles', personalList.map(makeProfileBtn)),
      );
    }

    function renderTabs() {
      tabsEl.replaceChildren(...PROVIDERS.map(([id, label]) => el(
        'button',
        {
          type: 'button',
          className: 'pe-tab',
          data: { provider: id },
          attr: { role: 'tab', 'aria-selected': String(activeProvider === id) },
          onclick: () => {
            activeProvider = id;
            renderTabs();
            renderLists();
            syncActionButtons();
          },
        },
        el('span', { className: 'pe-tab-dot', attr: { 'aria-hidden': 'true' } }),
        el('span', { textContent: label }),
        el('span', { className: 'pe-tab-count', textContent: String(countProviderChips(draft, id)) }),
      )));
    }

    function renderChipColumn(kind, mode, modeLabel) {
      const caps = draft.providers[activeProvider] || emptyProviderCaps();
      const items = caps[bucketKey(kind, mode)] || [];
      const input = el('input', {
        type: 'text',
        className: 'pe-chip-input',
        placeholder: mode === 'allow' ? `Add ${kind} to allow…` : `Add ${kind} to deny…`,
        ariaLabel: `${activeProvider} ${kind} ${mode}`,
      });
      const tryAdd = () => {
        if (busy) return;
        const res = addCapabilityChip(draft, activeProvider, kind, mode, input.value);
        if (!res.ok) {
          setError(res.error);
          return;
        }
        draft = res.draft;
        setError('');
        renderTabs();
        renderLists();
        syncActionButtons();
      };
      input.onkeydown = (e) => {
        if (e && e.key === 'Enter') {
          if (typeof e.preventDefault === 'function') e.preventDefault();
          tryAdd();
        }
      };
      const addBtn = Object.assign(button('Add', tryAdd, `Add ${kind} ${mode} entry`, 'b-sec'), {
        type: 'button',
        className: 'b b-sec pe-chip-add-btn',
      });

      const chipNodes = items.length
        ? items.map((id) => el(
          'span',
          { className: `pe-chip is-${mode}`, title: `${modeLabel}: ${id}` },
          el('span', { className: 'pe-chip-text', textContent: id }),
          el('button', {
            type: 'button',
            className: 'pe-chip-x',
            ariaLabel: `Remove ${id} from ${kind} ${mode}`,
            textContent: '\u00d7',
            onclick: () => {
              if (busy) return;
              draft = removeCapabilityChip(draft, activeProvider, kind, mode, id);
              renderTabs();
              renderLists();
              syncActionButtons();
            },
          }),
        ))
        : [el('span', { className: 'pe-chip-empty', textContent: mode === 'allow' && draft.strict ? 'None allowed (strict)' : 'None' })];

      return el(
        'div',
        { className: `pe-chip-col is-${mode}` },
        el('div', { className: 'pe-chip-col-head' }, el('span', { textContent: modeLabel }), el('span', { className: 'pe-section-count', textContent: String(items.length) })),
        el('div', { className: 'pe-chips' }, ...chipNodes),
        el('div', { className: 'pe-chip-add' }, input, addBtn),
      );
    }

    function renderLists() {
      const sections = KINDS.map(([kind, heading]) => el(
        'section',
        { className: 'pe-section' },
        el('div', { className: 'pe-section-head' }, el('span', { className: 'pe-section-title', textContent: heading })),
        el(
          'div',
          { className: 'pe-chip-grid' },
          renderChipColumn(kind, 'allow', 'Allow'),
          renderChipColumn(kind, 'deny', 'Deny'),
        ),
      ));
      listsEl.replaceChildren(...sections);
    }

    function renderAll() {
      syncScopeSelect();
      renderSidebar();
      renderTabs();
      renderLists();
      syncActionButtons();
    }

    nameInput.oninput = () => {
      draft = { ...draft, name: nameInput.value, dirty: true };
      const err = validateProfileName(draft.name);
      if (!err) setNameError('');
      syncActionButtons();
    };
    descInput.oninput = () => {
      draft = { ...draft, description: descInput.value, dirty: true };
      syncActionButtons();
    };
    notesInput.oninput = () => {
      draft = { ...draft, notes: notesInput.value, dirty: true };
      syncActionButtons();
    };
    scopeSelect.onchange = () => {
      if (draft.isNew) {
        draft = { ...draft, scope: scopeSelect.value === 'board' ? 'board' : 'personal', dirty: true };
        syncActionButtons();
      }
    };
    strictBox.onchange = () => {
      draft = setStrictMode(draft, strictBox.checked);
      renderLists();
      syncActionButtons();
    };

    function requestSave() {
      if (busy) return;
      const check = validateProfileDraft(draft);
      if (!check.ok) {
        setNameError(check.fieldErrors.name || '');
        setError(check.errors.join(' '));
        return;
      }
      // The command replaces a profile of the same name without asking, and where file names ignore
      // case it does so for another case too. A board override can hide a personal profile of its name.
      const wanted = draft.name.trim().toLowerCase();
      const taken = draft.isNew && editorState.profiles.find((p) => p && String(p.name).toLowerCase() === wanted
        && (p.scope === draft.scope || (draft.scope === 'personal' && p.overrides_personal)));
      if (taken) {
        setNameError(`A ${draft.scope} profile named "${taken.name}" exists. Choose another name, or open that one to change it.`);
        setError('');
        return;
      }
      setNameError('');
      setError('');
      const requestId = makeRequestId();
      pendingReq = { action: 'save', requestId };
      busy = true;
      statusEl.textContent = 'Saving capability profile…';
      syncActionButtons();
      send('profileSave', {
        requestId,
        scope: draft.scope,
        profile: serializeProfilePayload(draft),
      });
    }

    function requestVerify() {
      if (busy || !draft.strict || draft.isNew || draft.dirty) return;
      setError('');
      const requestId = makeRequestId();
      pendingReq = { action: 'verify', requestId };
      busy = true;
      statusEl.textContent = `Recording verification for ${activeProvider}…`;
      syncActionButtons();
      send('profileVerify', {
        requestId,
        name: draft.originalName || draft.name.trim(),
        provider: activeProvider,
      });
    }

    function requestDelete() {
      if (busy || draft.isNew) return;
      setError('');
      const requestId = makeRequestId();
      pendingReq = { action: 'delete', requestId };
      busy = true;
      statusEl.textContent = 'Deleting capability profile…';
      syncActionButtons();
      send('profileDelete', {
        requestId,
        name: draft.originalName || draft.name.trim(),
        scope: draft.scope,
      });
    }

    function requestApply() {
      if (busy || !targetTaskId || draft.isNew || draft.dirty) return;
      setError('');
      const requestId = makeRequestId();
      pendingReq = { action: 'apply', requestId };
      busy = true;
      statusEl.textContent = `Applying profile to task #${targetTaskId}…`;
      syncActionButtons();
      send('profileApply', {
        requestId,
        taskId: targetTaskId,
        name: draft.originalName || draft.name.trim(),
      });
    }

    function close() {
      if (closeBtn.disabled) return;
      if (dialog.open && typeof dialog.close === 'function') dialog.close();
      pendingReq = null;
      busy = false;
    }

    function open(opts = {}) {
      const initialName = typeof opts === 'string' ? opts : (opts?.name || '');
      targetTaskId = typeof opts === 'object' && opts?.taskId ? opts.taskId : null;
      if (typeof opts === 'object' && PROVIDER_IDS.includes(opts?.provider)) {
        activeProvider = opts.provider;
      }
      setNameError('');
      setError('');
      statusEl.textContent = 'Loading capability profiles…';
      if (typeof openDialog === 'function') openDialog(dialog);
      const requestId = makeRequestId();
      pendingReq = { action: 'load', requestId, initialName };
      busy = true;
      renderAll();
      send('profileLoad', { requestId });
    }

    function onResult(result) {
      if (!result || typeof result !== 'object') return;
      if (pendingReq && result.requestId && result.requestId !== pendingReq.requestId) return;
      const action = result.action || pendingReq?.action || '';
      const initialName = pendingReq?.initialName || '';
      pendingReq = null;
      busy = false;

      if (result.cancelled) {
        statusEl.textContent = action === 'delete' ? 'Delete cancelled.' : '';
        syncActionButtons();
        return;
      }
      if (result.error) {
        statusEl.textContent = '';
        setError(String(result.error));
        syncActionButtons();
        return;
      }
      if (result.state && typeof result.state === 'object') {
        editorState = {
          profiles: Array.isArray(result.state.profiles) ? result.state.profiles : [],
          templates: Array.isArray(result.state.templates) && result.state.templates.length
            ? result.state.templates
            : BUILTIN_TEMPLATES,
          scopes: result.state.scopes || { personal: true, board: true },
          errors: Array.isArray(result.state.errors) ? result.state.errors : [],
        };
      }

      if (action === 'load') {
        statusEl.textContent = '';
        if (initialName && findSavedRecord(initialName)) {
          selectSavedProfile(initialName);
        } else if (editorState.profiles.length) {
          selectSavedProfile(editorState.profiles[0].name, editorState.profiles[0].scope);
        } else {
          selectNewProfile();
        }
        if (editorState.errors.length) setError(editorState.errors.join(' '));
      } else if (action === 'save') {
        statusEl.textContent = draft.strict
          ? 'Profile saved. Click Verify explicitly before starting a strict session.'
          : 'Profile saved.';
        const savedName = result.saved?.name || draft.name.trim();
        const savedScope = result.saved?.scope || draft.scope;
        if (findSavedRecord(savedName, savedScope)) {
          selectSavedProfile(savedName, savedScope);
        } else {
          draft = { ...draft, isNew: false, dirty: false, originalName: savedName, digest: result.saved?.digest || draft.digest };
          renderAll();
        }
      } else if (action === 'verify') {
        statusEl.textContent = `Verification recorded for ${result.provider || activeProvider}.`;
        const name = result.profile || draft.originalName || draft.name.trim();
        if (findSavedRecord(name, draft.scope)) selectSavedProfile(name, draft.scope);
        else renderAll();
      } else if (action === 'delete') {
        statusEl.textContent = 'Profile deleted.';
        if (editorState.profiles.length) {
          selectSavedProfile(editorState.profiles[0].name, editorState.profiles[0].scope);
        } else {
          selectNewProfile();
        }
      } else if (action === 'apply') {
        statusEl.textContent = `Applied profile to task #${result.taskId || targetTaskId}.`;
        renderAll();
      } else {
        renderAll();
      }
    }

    function receive(msg) {
      if (!msg || typeof msg !== 'object') return false;
      if (msg.type === 'profileEditorResult') {
        onResult(msg);
        return true;
      }
      return false;
    }

    return {
      dialog,
      open,
      close,
      onResult,
      receive,
      getDraft: () => draft,
      setDraftForTest: (next) => { draft = next; syncInputsFromDraft(); renderAll(); },
      selectSavedProfile,
      selectNewProfile,
      applyTemplatePreset,
      requestSave,
      requestVerify,
      requestDelete,
      requestApply,
      elements: {
        nameInput,
        nameError,
        scopeSelect,
        descInput,
        notesInput,
        strictBox,
        strictBadge,
        saveBtn,
        verifyBtn,
        deleteBtn,
        applyBtn,
        closeBtn,
        statusEl,
        errorEl,
      },
    };
  }

  const api = {
    SCHEMA_VERSION,
    PROVIDERS,
    PROVIDER_IDS,
    KINDS,
    MODES,
    BUILTIN_TEMPLATES,
    emptyProviderCaps,
    looksLikeSecret,
    validateProfileName,
    validateCapabilityId,
    validateProfileDraft,
    createEmptyDraft,
    draftFromProfile,
    draftFromTemplate,
    addCapabilityChip,
    removeCapabilityChip,
    setStrictMode,
    serializeProfilePayload,
    countProviderChips,
    verificationStatus,
    createProfileEditorController,
  };

  if (typeof module === 'object' && module.exports) {
    module.exports = api;
    return;
  }

  root.BoardProfileEditor = api;
  if (
    typeof document !== 'undefined'
    && typeof el === 'function'
    && typeof button === 'function'
    && typeof field === 'function'
    && typeof fillSelect === 'function'
    && typeof openDialog === 'function'
    && typeof send === 'function'
  ) {
    const ctrl = createProfileEditorController({
      el,
      button,
      iconButton: typeof iconButton === 'function' ? iconButton : undefined,
      field,
      fillSelect,
      openDialog,
      send,
    });
    root.BoardProfileEditor.controller = ctrl;
    root.BoardProfileEditor.open = ctrl.open;
    root.BoardProfileEditor.receive = ctrl.receive;
    root.openProfileEditor = (opts) => ctrl.open(opts);
  }
})(typeof globalThis !== 'undefined' ? globalThis : this);
