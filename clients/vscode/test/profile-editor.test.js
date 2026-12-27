'use strict';
// Focused unit tests for F224 visual capability profile & template editor
// (`clients/vscode/media/board/profile-editor.js`).
// Zero VS Code windows, zero network calls, zero innerHTML usage.

const { test } = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');

const pe = require('../media/board/profile-editor.js');

// Minimal DOM stand-in for driving createProfileEditorController in Node without JSDOM.
class FakeEl {
  constructor(tag) {
    this.tagName = tag.toUpperCase();
    this.children = [];
    this.attributes = new Map();
    this.dataset = {};
    this.className = '';
    this.textContent = '';
    this.value = '';
    this.checked = false;
    this.disabled = false;
    this.hidden = false;
    this.readOnly = false;
    this.open = false;
  }
  setAttribute(k, v) { this.attributes.set(k, String(v)); }
  getAttribute(k) { return this.attributes.get(k); }
  append(...nodes) {
    for (const n of nodes) if (n != null && n !== false) this.children.push(n);
  }
  replaceChildren(...nodes) {
    this.children = [];
    this.append(...nodes);
  }
  showModal() { this.open = true; }
  close() { this.open = false; }
  focus() {}
}

function makeFakeDomDeps(sent) {
  function el(tag, props = {}, ...kids) {
    const { data, attr, ...rest } = props || {};
    const node = Object.assign(new FakeEl(tag), rest);
    if (data) Object.assign(node.dataset, data);
    if (attr) for (const [k, v] of Object.entries(attr)) if (v != null && v !== false) node.setAttribute(k, v);
    const flat = kids.flat(Infinity).filter((k) => k != null && k !== false);
    if (flat.length) node.append(...flat);
    return node;
  }
  const button = (label, onclick, title, kind) => el('button', { type: 'button', textContent: label, onclick, title: title || '', className: kind ? `b ${kind}` : 'b' });
  const iconButton = (label, _icon, onclick) => el('button', { type: 'button', ariaLabel: label, onclick });
  const field = (label, ...controls) => el('div', { className: 'fld' }, label ? el('label', { textContent: label }) : null, ...controls);
  const fillSelect = (box, items) => {
    box.replaceChildren(...items.map(([value, textContent]) => el('option', { value, textContent })));
    return box;
  };
  let seq = 0;
  return {
    el,
    button,
    iconButton,
    field,
    fillSelect,
    openDialog: (dlg) => dlg.showModal(),
    send: (type, payload) => sent.push({ type, payload }),
    makeRequestId: () => `req-${++seq}`,
  };
}

test('source hygiene: profile-editor.js never uses innerHTML or outerHTML and drops dead aliases', () => {
  const src = fs.readFileSync(path.join(__dirname, '..', 'media', 'board', 'profile-editor.js'), 'utf8');
  assert.equal(/\.\s*(innerHTML|outerHTML)\b/.test(src), false, 'found unsafe innerHTML/outerHTML usage');
  assert.equal(/insertAdjacentHTML/.test(src), false, 'found unsafe insertAdjacentHTML usage');
  assert.equal(/applyProfileEditorResult/.test(src), false, 'dead applyProfileEditorResult alias should be removed');
  assert.equal(/profileEditorState/.test(src), false, 'dead profileEditorState branch should be removed');
});

test('pure validation: rejects path traversal, reserved names, secret tokens, and strict wildcards', () => {
  for (const bad of ['', '../evil', 'a/b', 'a\\b', '.hidden', 'CON', 'LPT1.json', 'has space', 'bad:name']) {
    assert.notEqual(pe.validateProfileName(bad), '', `expected rejection for ${JSON.stringify(bad)}`);
  }
  assert.equal(pe.validateProfileName('research-strict_1.0'), '');

  assert.notEqual(pe.validateCapabilityId('sk-ant-1234567890', { strict: true, mode: 'allow' }), '');
  assert.notEqual(pe.validateCapabilityId('*', { strict: true, mode: 'allow' }), '');
  assert.equal(pe.validateCapabilityId('*', { strict: false, mode: 'allow' }), '');
  assert.equal(pe.validateCapabilityId('*', { strict: true, mode: 'deny' }), '');
  assert.equal(pe.validateCapabilityId('context7', { strict: true, mode: 'allow' }), '');
});

test('pure draft & chip helpers: templates, allow/deny chips, and never auto-verifying strict mode', () => {
  assert.deepEqual(
    pe.BUILTIN_TEMPLATES.map((t) => t.name),
    ['strict-readonly', 'standard-dev', 'research-only', 'orchestrator-delegable'],
  );

  let draft = pe.draftFromTemplate('research-only', 'my-research', 'personal');
  assert.equal(draft.strict, true);
  assert.equal(draft.isNew, true);
  assert.equal(draft.dirty, true);
  assert.deepEqual(draft.providers.claude.mcp_allow, ['docs', 'fetch']);

  // Adding a duplicate or contradictory chip is rejected.
  assert.equal(pe.addCapabilityChip(draft, 'claude', 'mcp', 'allow', 'docs').ok, false);
  assert.equal(pe.addCapabilityChip(draft, 'claude', 'mcp', 'deny', 'docs').ok, false);
  assert.equal(pe.addCapabilityChip(draft, 'claude', 'mcp', 'allow', '*').ok, false);

  // Adding and removing a valid skill chip updates sorted list and marks dirty.
  const added = pe.addCapabilityChip(draft, 'claude', 'skills', 'allow', 'audit');
  assert.equal(added.ok, true);
  draft = added.draft;
  assert.deepEqual(draft.providers.claude.skills_allow, ['audit', 'research']);

  draft = pe.removeCapabilityChip(draft, 'claude', 'skills', 'allow', 'audit');
  assert.deepEqual(draft.providers.claude.skills_allow, ['research']);

  // Unsaved strict profile cannot be verified yet.
  const unsavedStatus = pe.verificationStatus(draft, null, 'claude');
  assert.equal(unsavedStatus.state, 'needs-save');
  assert.equal(unsavedStatus.canVerify, false);

  // Saved strict profile without attestation is unverified (never auto-verified!).
  const saved = {
    name: 'my-research',
    scope: 'personal',
    strict: true,
    digest: 'a'.repeat(64),
    verified_providers: [],
    stale_providers: [],
    attestations: {},
  };
  const cleanDraft = pe.draftFromProfile({ ...pe.serializeProfilePayload(draft), digest: saved.digest }, 'personal');
  const unverified = pe.verificationStatus(cleanDraft, saved, 'claude');
  assert.equal(unverified.state, 'unverified');
  assert.equal(unverified.canVerify, true);

  // Matching host attestation marks verified; digest mismatch marks stale.
  const attested = {
    ...saved,
    verified_providers: ['claude'],
    attestations: { claude: { verified: true, digest: 'a'.repeat(64), verified_at: '2026-12-21T06:00:00Z' } },
  };
  assert.equal(pe.verificationStatus(cleanDraft, attested, 'claude').state, 'verified');

  const stale = {
    ...saved,
    stale_providers: ['claude'],
    attestations: { claude: { verified: false, stale: true, digest: 'b'.repeat(64) } },
  };
  assert.equal(pe.verificationStatus(cleanDraft, stale, 'claude').state, 'stale');

  // Toggling strict off and back on marks dirty and never preserves verified state.
  const toggled = pe.setStrictMode(pe.setStrictMode(cleanDraft, false), true);
  assert.equal(toggled.dirty, true);
  assert.equal(pe.verificationStatus(toggled, attested, 'claude').state, 'needs-save');
});

test('DOM editor controller posts explicit profileLoad/Save/Verify/Apply/Delete messages and never auto-verifies', () => {
  const sent = [];
  const ctrl = pe.createProfileEditorController(makeFakeDomDeps(sent));

  ctrl.open({ taskId: 42, provider: 'claude' });
  assert.equal(ctrl.dialog.open, true);
  assert.deepEqual(sent[0], { type: 'profileLoad', payload: { requestId: 'req-1' } });

  ctrl.receive({
    type: 'profileEditorResult',
    action: 'load',
    requestId: 'req-1',
    state: { profiles: [], templates: pe.BUILTIN_TEMPLATES, scopes: { personal: true, board: true } },
  });

  // Load strict template preset and attempt Save.
  ctrl.applyTemplatePreset('strict-readonly');
  assert.equal(ctrl.getDraft().strict, true);
  // Verify button MUST be disabled before save.
  assert.equal(ctrl.elements.verifyBtn.disabled, true);
  ctrl.requestVerify();
  assert.equal(sent.length, 1, 'verify must not post while draft is unsaved');

  ctrl.requestSave();
  assert.equal(sent.length, 2);
  assert.equal(sent[1].type, 'profileSave');
  assert.equal(sent[1].payload.scope, 'personal');
  assert.equal(sent[1].payload.profile.name, 'strict-readonly-custom');
  assert.equal(sent[1].payload.profile.strict, true);

  // Host confirms save (still unverified — never auto-verified!).
  const digest = 'c'.repeat(64);
  const savedSummary = {
    name: 'strict-readonly-custom',
    scope: 'personal',
    strict: true,
    digest,
    verified_providers: [],
    stale_providers: [],
    attestations: {},
    profile: sent[1].payload.profile,
  };
  ctrl.receive({
    type: 'profileEditorResult',
    action: 'save',
    requestId: 'req-2',
    saved: { name: 'strict-readonly-custom', scope: 'personal', digest },
    state: { profiles: [savedSummary], templates: pe.BUILTIN_TEMPLATES, scopes: { personal: true, board: true } },
  });
  assert.match(ctrl.elements.strictBadge.textContent, /Unverified/);
  assert.equal(ctrl.elements.verifyBtn.disabled, false);

  // Explicit click on Verify posts profileVerify.
  ctrl.requestVerify();
  assert.equal(sent[2].type, 'profileVerify');
  assert.deepEqual(sent[2].payload, {
    requestId: 'req-3',
    name: 'strict-readonly-custom',
    provider: 'claude',
  });

  ctrl.receive({
    type: 'profileEditorResult',
    action: 'verify',
    requestId: 'req-3',
    profile: 'strict-readonly-custom',
    provider: 'claude',
    state: {
      profiles: [{
        ...savedSummary,
        verified_providers: ['claude'],
        attestations: { claude: { verified: true, digest, verified_at: '2026-12-21T06:05:00Z' } },
      }],
      templates: pe.BUILTIN_TEMPLATES,
      scopes: { personal: true, board: true },
    },
  });
  assert.match(ctrl.elements.strictBadge.textContent, /Verified for claude/);

  // Explicit Apply to task posts profileApply.
  ctrl.requestApply();
  assert.equal(sent[3].type, 'profileApply');
  assert.deepEqual(sent[3].payload, {
    requestId: 'req-4',
    taskId: 42,
    name: 'strict-readonly-custom',
  });
  ctrl.receive({ type: 'profileEditorResult', action: 'apply', requestId: 'req-4', taskId: 42 });

  // Explicit Delete posts profileDelete.
  ctrl.requestDelete();
  assert.equal(sent[4].type, 'profileDelete');
  assert.deepEqual(sent[4].payload, {
    requestId: 'req-5',
    name: 'strict-readonly-custom',
    scope: 'personal',
  });
  assert.equal(ctrl.elements.saveBtn.disabled, true);
  assert.equal(ctrl.elements.closeBtn.disabled, true);

  // Cancelling the Delete modal unlocks busy/pendingReq/buttons without flashing an error.
  ctrl.receive({ type: 'profileEditorResult', action: 'delete', requestId: 'req-5', cancelled: true });
  assert.equal(ctrl.elements.saveBtn.disabled, false);
  assert.equal(ctrl.elements.closeBtn.disabled, false);
  assert.equal(ctrl.elements.deleteBtn.disabled, false);
  assert.equal(ctrl.elements.errorEl.hidden, true);
  assert.equal(ctrl.elements.statusEl.textContent, 'Delete cancelled.');

  // Dead profileEditorState message alias is no longer accepted.
  assert.equal(ctrl.receive({ type: 'profileEditorState', state: {} }), false);
});

test('a click outside closes the editor only while there is nothing in it to lose', () => {
  const ctrl = pe.createProfileEditorController(makeFakeDomDeps([]));
  const state = { profiles: [], templates: pe.BUILTIN_TEMPLATES, scopes: { personal: true, board: true } };
  const answer = (action, requestId, more = {}) => ctrl.receive({ type: 'profileEditorResult', action, requestId, state: { ...state, ...more } });
  const outside = () => ctrl.dialog.getAttribute('closedby');

  ctrl.open();
  assert.equal(outside(), 'any', 'while it loads, as Close does');
  answer('load', 'req-1');
  assert.equal(outside(), 'any', 'a new profile nobody has touched');
  ctrl.elements.nameInput.value = 'mine';
  ctrl.elements.nameInput.oninput();
  assert.equal(outside(), 'closerequest', 'a name is typed');
  ctrl.requestSave();
  assert.equal(outside(), 'none', 'it is being saved, and what comes of it is told here');
  answer('save', 'req-2', { profiles: [{ name: 'mine', scope: 'personal', profile: { name: 'mine' } }] });
  assert.equal(outside(), 'any', 'it is saved');
});

// What the command prints (src/profiles.rs): a `list` row, joined by the editor with what `show`
// says of it, and a `templates` row, which keeps the lists under `profile`.
const savedRow = (name, more = {}) => ({
  name, scope: 'personal', strict: true, description: 'Only docs', digest: 'd'.repeat(64), providers: ['claude'], verified_providers: [], stale_providers: [],
  updated_at: '2026-12-25T16:57:58Z', overrides_personal: false, attestations: {},
  profile: { schema_version: 1, name, description: 'Only docs', strict: true, notes: 'Keep it narrow', updated_at: '2026-12-25T16:57:58Z',
    providers: { claude: { mcp_allow: ['docs'], mcp_deny: ['claude-in-chrome'], skills_allow: ['review'], skills_deny: [], plugins_allow: [], plugins_deny: [], credentials: ['env:DOCS_TOKEN'] } } },
  ...more,
});
function openedWith(profiles, state = {}) {
  const sent = [];
  const ctrl = pe.createProfileEditorController(makeFakeDomDeps(sent));
  ctrl.open();
  ctrl.receive({ type: 'profileEditorResult', action: 'load', requestId: 'req-1', state: { profiles, templates: [], scopes: { personal: true, board: true }, errors: [], ...state } });
  return { ctrl, sent };
}

test('a saved profile that is opened, given another description and saved keeps everything else', () => {
  const { ctrl, sent } = openedWith([savedRow('claude-only')]);
  assert.equal(ctrl.elements.notesInput.value, 'Keep it narrow');
  ctrl.elements.descInput.value = 'Docs only';
  ctrl.elements.descInput.oninput();
  ctrl.requestSave();
  assert.deepEqual(sent.at(-1).payload.profile, { ...savedRow('claude-only').profile, description: 'Docs only', updated_at: '' });
});

test('a saved profile whose contents did not come is not drawn empty, where Save would empty it', () => {
  const { ctrl, sent } = openedWith([savedRow('claude-only', { profile: undefined })]);
  assert.equal(ctrl.getDraft().isNew, true);
  assert.match(ctrl.elements.errorEl.textContent, /claude-only/);
  assert.equal(ctrl.elements.saveBtn.disabled, false);
  ctrl.requestSave();
  assert.equal(sent.length, 1, 'nothing is saved');
});

test('a template from the command brings its lists and notes', () => {
  const providers = Object.fromEntries(pe.PROVIDER_IDS.map((id) => [id, { mcp_allow: ['docs', 'fetch'], mcp_deny: ['claude-in-chrome'], skills_allow: ['research'], skills_deny: [], plugins_allow: [], plugins_deny: [] }]));
  const { ctrl } = openedWith([], { templates: [{ name: 'research-only', scope: 'template', strict: true, description: 'Research', digest: 'e'.repeat(64),
    profile: { schema_version: 1, name: 'research-only', description: 'Research', strict: true, providers, notes: 'Verify first', updated_at: '' } }] });
  ctrl.applyTemplatePreset('research-only');
  assert.deepEqual(ctrl.getDraft().providers, providers);
  assert.equal(ctrl.getDraft().notes, 'Verify first');
});

test('a new profile is never saved over one that has its name', () => {
  for (const [row, name, scope] of [
    [savedRow('docs'), 'docs', 'personal'],
    [savedRow('docs'), 'Docs', 'personal'],
    [savedRow('docs', { scope: 'board' }), 'docs', 'board'],
    [savedRow('docs', { scope: 'board', overrides_personal: true }), 'docs', 'personal'],
  ]) {
    const { ctrl, sent } = openedWith([row]);
    ctrl.selectNewProfile();
    ctrl.elements.scopeSelect.value = scope;
    ctrl.elements.scopeSelect.onchange();
    ctrl.elements.nameInput.value = name;
    ctrl.elements.nameInput.oninput();
    ctrl.requestSave();
    assert.equal(sent.length, 1, `${name} (${scope}) was sent`);
    assert.match(ctrl.elements.nameError.textContent, /exists/);
    ctrl.elements.nameInput.value = 'other';
    ctrl.elements.nameInput.oninput();
    ctrl.requestSave();
    assert.equal(sent.at(-1).type, 'profileSave');
  }
});

test('a word is a secret only where the engine says so', () => {
  for (const [text, secret] of [['task-runner', false], ['desk-research-notes', false], ['sk-ant-12345', false], ['sk-ant-1234567890', true],
    ['key:ghp_0123456789', true], ['Aghp_0123456789', false], ['-----BEGIN KEY', true]]) {
    assert.equal(pe.looksLikeSecret(text), secret, text);
  }
});

test('a list the command could not read is said, not shown as no profiles', () => {
  const { ctrl } = openedWith([], { errors: ['parsing Docs.json'] });
  assert.match(ctrl.elements.errorEl.textContent, /parsing Docs\.json/);
});

test('Verify is only for an agent the profile names, and the list says verified only when all of them are', () => {
  const row = (name, providers, verified, stale = []) => savedRow(name, { providers, verified_providers: verified, stale_providers: stale });
  const { ctrl } = openedWith([savedRow('claude-only'), row('part', ['claude', 'codex'], ['claude']), row('all', ['claude', 'codex'], ['claude', 'codex']), row('old', ['claude', 'codex'], ['claude'], ['codex'])]);
  const all = [], walk = (n) => { all.push(n); for (const c of n.children || []) walk(c); };
  walk(ctrl.dialog);
  const badge = (name) => all.find((n) => /pe-tpl-btn/.test(n.className) && n.children[0].textContent === name).children[1];
  assert.deepEqual(['claude-only', 'part', 'all', 'old'].map((name) => badge(name).textContent), ['unverified', '1 of 2 verified', 'verified', 'changed']);
  assert.equal(ctrl.elements.verifyBtn.disabled, false);
  all.find((n) => n.dataset?.provider === 'codex').onclick();
  assert.equal(ctrl.elements.verifyBtn.disabled, true);
  assert.match(ctrl.elements.strictBadge.textContent, /Nothing for codex/);
});

test('a personal profile saved behind a board override stays the personal one, and deleting says so', () => {
  const { ctrl, sent } = openedWith([savedRow('docs', { scope: 'board' })]);
  ctrl.selectNewProfile();
  ctrl.elements.nameInput.value = 'docs';
  ctrl.elements.nameInput.oninput();
  ctrl.requestSave();
  const state = (profiles) => ({ profiles, templates: [], scopes: { personal: true, board: true }, errors: [] });
  ctrl.receive({ type: 'profileEditorResult', action: 'save', requestId: 'req-2', saved: { name: 'docs' }, state: state([savedRow('docs', { scope: 'board', overrides_personal: true })]) });
  assert.equal(ctrl.getDraft().scope, 'personal');
  assert.equal(ctrl.elements.nameInput.readOnly, true);
  assert.equal(ctrl.elements.applyBtn.disabled, true, 'the name means the override here');
  assert.match(ctrl.elements.statusEl.textContent, /board override "docs"/);
  ctrl.requestDelete();
  assert.equal(sent.at(-1).payload.scope, 'personal');
  ctrl.receive({ type: 'profileEditorResult', action: 'delete', requestId: 'req-3', state: state([]) });
  assert.equal(ctrl.elements.statusEl.textContent, 'Profile deleted.');
});

test('Escape while it loads leaves nothing waiting, and it opens again without the last draft', () => {
  const { ctrl, sent } = openedWith([]);
  ctrl.elements.nameInput.value = 'half';
  ctrl.elements.nameInput.oninput();
  ctrl.dialog.open = false;
  ctrl.dialog.onclose();
  ctrl.open();
  assert.equal(ctrl.getDraft().name, '');
  ctrl.dialog.open = false;
  ctrl.dialog.onclose();
  ctrl.open();
  assert.equal(sent.at(-1).type, 'profileLoad');
  ctrl.receive({ type: 'profileEditorResult', action: 'load', requestId: sent.at(-1).payload.requestId, error: 'Entomatica is off in this folder.' });
  assert.equal(ctrl.elements.closeBtn.disabled, false);
  assert.match(ctrl.elements.errorEl.textContent, /is off/);
});
