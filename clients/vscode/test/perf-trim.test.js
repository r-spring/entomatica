'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');

const root = path.join(__dirname, '..');
const read = (...parts) => fs.readFileSync(path.join(root, ...parts), 'utf8');

test('manifest core + lazy covers every asset without overlap or gaps', () => {
  const manifest = require('../media/board/manifest.js');
  const fullStyles = new Set(manifest.styles);
  const fullScripts = new Set(manifest.scripts);
  const coreStyles = new Set(manifest.coreStyles);
  const coreScripts = new Set(manifest.coreScripts);
  const lazyStyles = new Set();
  const lazyScripts = new Set();
  for (const [group, entry] of Object.entries(manifest.lazy)) {
    for (const s of entry.styles || []) {
      assert.equal(coreStyles.has(s), false, `${group}: style ${s} is in both core and lazy`);
      assert.equal(lazyStyles.has(s), false, `${group}: duplicate lazy style ${s}`);
      lazyStyles.add(s);
    }
    for (const s of entry.scripts || []) {
      assert.equal(coreScripts.has(s), false, `${group}: script ${s} is in both core and lazy`);
      assert.equal(lazyScripts.has(s), false, `${group}: duplicate lazy script ${s}`);
      lazyScripts.add(s);
    }
  }
  assert.deepEqual(new Set([...coreStyles, ...lazyStyles]), fullStyles);
  assert.deepEqual(new Set([...coreScripts, ...lazyScripts]), fullScripts);
  const fullBytes = [...fullStyles, ...fullScripts].reduce((n, f) => n + fs.statSync(path.join(root, 'media', f)).size, 0);
  const eagerBytes = [...coreStyles, ...coreScripts].reduce((n, f) => n + fs.statSync(path.join(root, 'media', f)).size, 0);
  assert.ok(eagerBytes < fullBytes * 0.6, `expected eager bytes < 60% of full, got ${eagerBytes}/${fullBytes}`);
});

test('board hot paths avoid O(N^2) scans, full teardowns, and lazy-init drops', () => {
  assert.match(read('media', 'board', 'agents.js'), /renderKidsByParent\.get\(/);
  assert.match(read('media', 'board', 'looks', 'focus.js'), /patchOpenCard\(/);
  assert.match(read('media', 'board', 'looks', 'table.js'), /patchOpenCard\(/);
  assert.match(read('media', 'board', 'card.js'), /ensurePr\(\(p\) => p\.openCreate\(t\.n\)\)/);
  assert.match(read('media', 'board.js'), /pendingPlanPresets/);
  assert.match(read('media', 'board', 'shell.js'), /pendingPlanPresets/);
  assert.doesNotMatch(read('media', 'board.js'), /tickCount % 60 === 0 && usageOn\(\)[^\n]*queueRender\(\)/);
});

test('extension host keeps non-forcing wake, bounded caches, and avoids sync Atomics.wait', () => {
  const ext = read('extension.js');
  assert.match(ext, /type:\s*'wake'|send\('wake'\)|\{\s*type:\s*'wake'\s*\}/);
  assert.doesNotMatch(ext, /Atomics\.wait\(/);
  assert.match(ext, /this\.terminalStarts\.delete\(/);
  assert.match(ext, /this\.postThrottle\.clear\(/);
});

test('top-bar emblem is sized without waiting for lazy ws-kit CSS', () => {
  const extraCss = read('media', 'board', 'extra.css');
  const shellJs = read('media', 'board', 'shell.js');
  // .ea-bar carries .vs on the same element (<div class="vs ea-bar">), so the selector
  // must match .vs.ea-bar rather than nesting .ea-bar as a descendant of .vs.
  assert.match(extraCss, /\.vs\.ea-bar\s+\.ws-emblem\s*\{\s*width:\s*18px;\s*height:\s*18px;/);
  assert.match(shellJs, /svgEl\("svg",\s*\{\s*class:\s*"ws-emblem",\s*width:\s*"18",\s*height:\s*"18"/);
});

test('manifest scripts have no colliding top-level const/let/class declarations', () => {
  const manifest = require('../media/board/manifest.js');
  const seen = new Map();
  for (const rel of manifest.scripts) {
    const src = read('media', ...rel.split('/'));
    for (const line of src.split(/\r?\n/)) {
      const m = /^(?:const|let|class)\s+([A-Za-z_$][\w$]*)\b/.exec(line);
      if (!m) continue;
      const name = m[1];
      assert.equal(seen.has(name), false, `duplicate top-level ${name} in ${rel} and ${seen.get(name)}`);
      seen.set(name, rel);
    }
  }
});
