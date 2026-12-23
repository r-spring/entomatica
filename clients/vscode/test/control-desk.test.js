'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('fs');
const path = require('path');
const ControlDesk = require('../media/board/looks/control.js');

const here = (...p) => path.join(__dirname, '..', ...p);

test('Control Desk: source hygiene and manifest registration', () => {
  const js = fs.readFileSync(here('media/board/looks/control.js'), 'utf8');
  assert.doesNotMatch(js, /innerHTML|outerHTML/i, 'never injects raw HTML');
  const manifest = require('../media/board/manifest.js');
  assert.ok(manifest.styles.includes('board/looks/control.css'));
  assert.ok(manifest.scripts.includes('board/looks/control.js'));
});

test('Control Desk: effort levels (1-5) and permission posture mapping', () => {
  assert.deepEqual(
    ['low', 'medium', 'high', 'xhigh', 'max', '', 'unknown'].map(ControlDesk.effortLevel),
    [1, 2, 3, 4, 5, 0, 0],
  );
  assert.deepEqual(
    ['plan', 'ask', 'edits', 'auto', 'bypass', '', 'weird'].map(ControlDesk.permPosture),
    ['plan', 'ask', 'edits', 'auto', 'bypass', 'default', 'default'],
  );
});

test('Control Desk: run recipes default, sanitize, deduplicate, and strip Antigravity accounts', () => {
  const defaults = ControlDesk.resolveRecipes({});
  assert.equal(defaults.length, 5);
  assert.equal(defaults[0].id, 'scout');

  const custom = ControlDesk.resolveRecipes({
    recipes: [
      { id: 'r1', name: 'Deep Agy', provider: 'antigravity', model: 'gemini-4-neon', effort: 'xhigh', permission: 'bypass', place: 'panel', account: 'should-clear' },
      { id: 'r1', name: 'Duplicate id skipped', provider: 'claude' },
      { name: '   ', provider: 'claude' },
      { id: 'r2', name: 'Bad fields', provider: 'nope', effort: 'ultra', permission: 'root', place: 'moon' },
    ],
  });
  assert.equal(custom.length, 2);
  assert.equal(custom[0].account, '', 'Antigravity recipes never carry an account');
  assert.equal(custom[0].effort, 'xhigh');
  assert.equal(custom[0].permission, 'bypass');
  assert.deepEqual([custom[1].provider, custom[1].effort, custom[1].permission, custom[1].place], ['', '', '', '']);
});

test('Control Desk: drag-to-dispatch clears stale model/effort on provider switch and clears account for Antigravity', () => {
  assert.deepEqual(
    ControlDesk.dispatchChanges({ id: '1', provider: 'claude', model: 'opus', effort: 'high' }, 'codex', 'work'),
    { provider: 'codex', model: '', effort: '', account: 'work' },
  );
  assert.deepEqual(
    ControlDesk.dispatchChanges({ id: '1', provider: 'claude', model: 'opus', effort: 'high' }, 'claude', 'work'),
    { provider: 'claude', account: 'work' },
  );
  assert.deepEqual(
    ControlDesk.dispatchChanges({ id: '1', provider: 'claude' }, 'antigravity', 'ignored'),
    { provider: 'antigravity', model: '', effort: '', account: '' },
  );
  assert.equal(ControlDesk.dispatchChanges({ id: '1' }, 'invalid', ''), null);
});

test('Control Desk: mission pods group parent + cross-provider descendants and decision bar filters urgent cards', () => {
  const tasks = [
    { id: '1', parentId: null, provider: 'claude', status: 'running', state: 'running', flag: '' },
    { id: '2', parentId: '1', provider: 'codex', status: 'needs-input', state: 'running', flag: '' },
    { id: '3', parentId: '2', provider: 'antigravity', status: 'done', state: 'done', flag: '' },
    { id: '4', parentId: null, provider: 'grok', status: 'failed', state: 'failed', flag: 'limited' },
    { id: '5', parentId: null, provider: 'claude', status: 'queued', state: 'queued', flag: '' },
  ];
  const pods = ControlDesk.buildPods(tasks);
  assert.equal(pods.length, 3);
  assert.equal(pods[0].root.id, '1');
  assert.deepEqual(pods[0].kids.map((k) => k.id), ['2', '3']);
  assert.deepEqual(pods[1].kids, []);

  const urgent = ControlDesk.decisionCards(tasks);
  assert.deepEqual(urgent.map((t) => t.id), ['2', '4']);
});

test('Control Desk: default shared layout in shell.js and extension.js', () => {
  const shell = fs.readFileSync(here('media/board/shell.js'), 'utf8');
  assert.match(shell, /const sharedLook = \(\) => activeLook\(state\.look\?\.layout\) \|\| "control";/);
  assert.match(shell, /const CLASSIC_LOOKS = \["control",/);

  const ext = fs.readFileSync(here('extension.js'), 'utf8');
  assert.match(ext, /const LAYOUTS = \[\s*\['control', 'Control Desk'/);
  assert.match(ext, /typeof this\.look\.layout === 'string' \? this\.look\.layout : 'control';/);
  assert.match(ext, /layouts\.some\(\(\[value\]\) => value === raw\) \? raw : 'control';/);
});
