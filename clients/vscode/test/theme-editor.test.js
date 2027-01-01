'use strict';
// The theme editor's tab in the editor: what it is given, what it keeps, and the theme it saves (theme-editor.js).
const assert = require('node:assert/strict');
const path = require('node:path');
const { test } = require('node:test');
const { createThemeEditor, readSources } = require('../theme-editor.js');
const { build } = require('../media/theme-editor/canvas.js');

function opened({ look = { layout: 'lanes' }, kept } = {}) {
  const panels = [], memo = new Map(kept ? [['themeDraft', kept]] : []), saved = [], errors = [];
  const uri = (fsPath) => ({ fsPath, toString: () => 'webview:' + fsPath.replaceAll('\\', '/') });
  const vscode = { ViewColumn: { Active: -1 }, Uri: { joinPath: (u, ...more) => uri(path.join(u.fsPath, ...more)) }, window: { createWebviewPanel(type, title, column, options) {
    const p = { type, title, options, told: [], shown: 0, reveal() { p.shown++; }, onDidDispose(fn) { p.closed = fn; }, dispose() { p.closed(); }, webview: { cspSource: 'csp:', html: '', asWebviewUri: (u) => u, postMessage: (m) => p.told.push(m), onDidReceiveMessage(fn) { p.say = fn; } } };
    panels.push(p); return p;
  } } };
  const client = { look, context: { globalState: { get: (k) => memo.get(k), update: async (k, v) => { if (v === undefined) memo.delete(k); else memo.set(k, v); } } }, media: () => uri(path.join(__dirname, '..', 'media')),
    readLook: async () => client.look, saveLook: async (l) => { saved.push(l); if (!l.refuse) client.look = l; }, err: (e) => errors.push(e), exportTheme() {}, importTheme() {} };
  const editor = createThemeEditor({ vscode, client });
  editor.open();
  return { editor, panels, panel: panels[0], memo, saved, client, errors };
}
const until = async (what, ok) => { for (let i = 0; i < 200; i++) { if (ok()) return; await new Promise((r) => setTimeout(r, 10)); } assert.fail('not in time: ' + what); };

test('the theme editor opens one tab, and gives it the look, the board’s files and the theme left half made', async () => {
  const draft = { id: '', name: 'Half made', properties: {}, design: { elements: {}, place: {} } }, s = opened({ kept: draft });
  s.editor.open();
  assert.deepEqual([s.panels.length, s.panel.shown, s.panel.title], [1, 1, 'Entomatica Theme Editor']);
  assert.match(s.panel.webview.html, /default-src 'none'; style-src csp: 'nonce-[^']+'; script-src 'nonce-[^']+';/);
  s.panel.say({ type: 'ready' });
  await until('it starts', () => s.panel.told.length);
  const [start] = s.panel.told;
  assert.deepEqual([start.type, start.look, start.draft], ['start', { layout: 'lanes' }, draft]);
  const names = start.sources.scripts.map(([name]) => name);
  assert.deepEqual([names[0], names.at(-1)], ['theme-editor/sample.js', 'theme-editor/bridge.js']);
  assert.ok(names.includes('board.js') && start.sources.styles.length > 20 && JSON.parse(start.sources.parts).parts.length);
});

test('beginner themes keep text, providers, status and actions legible across normal and selected surfaces', async () => {
  const { templates } = await readSources(path.join(__dirname, '..', 'media'));
  const luminance = (hex) => hex.slice(1).match(/../g).reduce((y, byte, i) => {
    const c = parseInt(byte, 16) / 255;
    return y + [0.2126, 0.7152, 0.0722][i] * (c <= 0.04045 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4);
  }, 0);
  for (const { text } of templates) {
    const { name, properties: p } = JSON.parse(text);
    const contrast = (fg, bg, min = 4.5) => {
      const a = luminance(p[fg]), b = luminance(p[bg]), ratio = (Math.max(a, b) + 0.05) / (Math.min(a, b) + 0.05);
      assert.ok(ratio >= min, `${name} ${fg} on ${bg} is ${ratio.toFixed(2)} to 1`);
    };
    for (const bg of ['boardBackground', 'columnBackground', 'cardBackground', 'inputBackground', 'popupBackground', 'hoverBackground', 'selectionBackground']) {
      for (const fg of ['text', 'mutedText', 'titleText', 'link', 'error', 'needsYou', 'review', 'running', 'queued', 'done', 'claude', 'codex', 'grok', 'antigravity']) contrast(fg, bg);
      contrast('focus', bg, 3);
    }
    contrast('accentText', 'accent');
    contrast('accentText', 'accentHover');
  }
});

test('a theme is saved through the board’s own look, and a look that was refused is told back', async () => {
  const s = opened();
  await s.panel.say({ type: 'look', look: { palette: 'theme:a' } });
  assert.deepEqual([s.saved, s.panel.told.at(-1)], [[{ palette: 'theme:a' }], { type: 'look', look: { palette: 'theme:a' } }]);
  await s.panel.say({ type: 'look', look: { refuse: true } });
  assert.deepEqual(s.panel.told.at(-1).look, { palette: 'theme:a' });
  await s.panel.say({ type: 'themeDraft', draft: { name: 'x' } });
  assert.deepEqual(s.memo.get('themeDraft'), { name: 'x' });
  await s.panel.say({ type: 'themeDraft', draft: null });
  assert.equal(s.memo.has('themeDraft'), false);
  // It starts, stops and types into nothing: what it does not know is left alone.
  await s.panel.say({ type: 'start', id: 1 });
  assert.deepEqual([s.saved.length, s.errors], [2, []]);
  s.panel.dispose(); s.editor.open();
  assert.equal(s.panels.length, 2, 'a closed one is opened anew');
});

test('nothing in a file of the board can end the element it is put in', () => {
  const html = build({ styles: [['a.css', 'a{} </style><b>']], scripts: [['a.js', 'x = "</script><!-- <b>"']], parts: '{"x":"</script>"}', nonce: 'n', bodyClass: 'vscode-light" onload="x' });
  assert.equal(html.match(/<\/script/g).length, 2);
  assert.equal(html.match(/<\/style/g).length, 1);
  assert.doesNotMatch(html, /<!--|" onload/);
  assert.equal(html.match(/nonce="n"/g).length, 3);
});
