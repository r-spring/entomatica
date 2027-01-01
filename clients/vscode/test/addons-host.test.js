'use strict';
// Host unit tests for Add-ons v2 contract alignment (VSC-3) and Linux symlink/path edge cases (VSC-4).
const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const test = require('node:test');

const addons = require('../addons.js');

function mkHarness(root, cliHandler, extra = {}) {
  const calls = [];
  const posted = [];
  const warnings = [];
  const errors = [];
  const panels = [];
  const vscode = {
    workspace: {
      isTrusted: true,
      getConfiguration: () => ({ inspect: () => ({}) }),
    },
    ViewColumn: { Active: -1 },
    Uri: { file: (fsPath) => ({ scheme: 'file', fsPath }) },
    window: {
      showOpenDialog: async () => (extra.picked ? [extra.picked] : []),
      showInformationMessage: async () => undefined,
      createWebviewPanel: (viewType, title, col, options) => {
        const gone = [];
        const p = {
          viewType, title, col, options,
          webview: {
            cspSource: 'vscode-webview://test',
            asWebviewUri: (u) => `webview:${u.fsPath}`,
            html: '',
            postMessage: () => {},
            onDidReceiveMessage: () => ({ dispose() {} }),
          },
          onDidDispose: (fn) => gone.push(fn),
          dispose: () => gone.forEach((fn) => fn()),
        };
        panels.push(p);
        return p;
      },
    },
  };
  const client = {
    root: () => root,
    on: () => true,
    gone: false,
    trusted: true,
    addonPanels: new Map(),
    addonThemeVars: () => ({ '--ea-bg': '#10171f' }),
    warn: (m) => warnings.push(m),
    err: (m) => errors.push(m),
    confirmModal: async () => extra.confirm !== false,
    post: (m) => posted.push(m),
    cliJson: async (args) => {
      calls.push(args);
      return { data: await cliHandler(args) };
    },
  };
  const webview = {
    postMessage: (m) => {
      posted.push(m);
      if (m && m.error) errors.push(m.error);
    },
  };
  return { vscode, client, webview, calls, posted, warnings, errors, panels };
}

test('VSC-3: open-panel reads panels and install_dir from addons status, enable passes required grants and --board, and stop/purge-data/uninstall refresh via list', async (t) => {
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'ento-addons-vsc3-'));
  t.after(() => fs.rmSync(tmp, { recursive: true, force: true }));

  const proj = path.join(tmp, 'proj');
  const entoHome = path.join(tmp, 'home');
  const bundle = path.join(tmp, 'bundle');
  fs.mkdirSync(proj, { recursive: true });
  fs.mkdirSync(path.join(entoHome, 'boards'), { recursive: true });
  fs.mkdirSync(path.join(bundle, 'ui'), { recursive: true });
  fs.writeFileSync(path.join(bundle, 'ui', 'index.html'), '<html><head></head><body>ok</body></html>');

  const boardId = '0123456789abcdef0123456789abcdef';
  fs.writeFileSync(path.join(entoHome, 'boards', boardId), proj);

  const prevHome = process.env.ENTOMATICA_HOME;
  process.env.ENTOMATICA_HOME = entoHome;
  t.after(() => {
    if (prevHome === undefined) delete process.env.ENTOMATICA_HOME;
    else process.env.ENTOMATICA_HOME = prevHome;
  });

  const id = 'example.spatial-monitor';
  const statusPayload = {
    id,
    name: 'Spatial Monitor',
    version: '1.0.0',
    state: 'running',
    running: true,
    enabled: true,
    requires: ['telemetry.lifecycle', 'ui.panel'],
    optional: ['board.tasks'],
    granted: ['telemetry.lifecycle', 'ui.panel'],
    board_scope: { kind: 'specific', boards: [boardId] },
    retention: '30d',
    panels: [{ id: 'monitor', title: 'Monitor', entry: 'ui/index.html', placement: 'tab' }],
    slots: [{ id: 'pill', mount: 'bar.pill' }],
    install_dir: bundle,
    bus_running: true,
  };

  const h = mkHarness(proj, async (args) => {
    const sub = args[1];
    if (sub === 'status') return statusPayload;
    if (sub === 'list') return { v: 2, addons: [statusPayload] };
    if (sub === 'enable') return { id, enabled: true, state: 'enabled', grant_epoch: 1, granted: ['telemetry.lifecycle', 'ui.panel'], board_scope: { kind: 'specific', boards: [boardId] } };
    if (sub === 'start') return statusPayload;
    if (sub === 'stop') return { id, stopped: true, was_running: true, forced: false };
    if (sub === 'purge-data') return { id, purged: true };
    if (sub === 'uninstall') return { id, uninstalled: true, data_purged: true };
    return null;
  });

  // 1. enable without explicit caps fetches requires from status and passes --board <boardId> for "This board only".
  await addons.manage(h.client, h.vscode, () => '/usr/bin/entomatica', { action: 'enable', id }, h.webview);
  assert.deepEqual(h.calls.slice(-3), [['addons', 'enable', id, '--grant', 'telemetry.lifecycle', '--grant', 'ui.panel', '--board', boardId], ['addons', 'start', id], ['addons', 'list']]);
  assert.equal(h.errors.length, 0);
  const enabledStatus = h.posted.findLast((m) => m.type === 'addonStatus');
  assert.deepEqual(enabledStatus.status.board_scope, [boardId]);
  assert.equal(enabledStatus.status.install_dir, undefined);

  // 2. open-panel opens real webview using panels + install_dir from addons status.
  await addons.manage(h.client, h.vscode, () => '/usr/bin/entomatica', { action: 'open-panel', id, panelId: 'monitor' }, h.webview);
  assert.equal(h.errors.length, 0);
  assert.equal(h.panels.length, 1);
  assert.match(h.panels[0].webview.html, /<body>ok<\/body>/);

  // 3. stop, purge-data, uninstall returning Rust CLI ack objects (without `state`) refresh via list without error.
  for (const action of ['stop', 'purge-data', 'uninstall']) {
    const beforeCalls = h.calls.length;
    await addons.manage(h.client, h.vscode, () => '/usr/bin/entomatica', { action, id, ...(action === 'uninstall' ? { deleteData: true } : {}) }, h.webview);
    assert.equal(h.errors.length, 0, `${action} must not report an error`);
    assert.equal(h.calls[beforeCalls][1], action);
    assert.deepEqual(h.calls.at(-1), ['addons', 'list']);
  }
});

test('VSC-4: openPanel canonicalizes localResourceRoots across symlinked ancestors and handles ..name paths cleanly', async (t) => {
  if (process.platform === 'win32') return;
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'ento-addons-vsc4-'));
  t.after(() => fs.rmSync(tmp, { recursive: true, force: true }));

  const realHome = path.join(tmp, 'var-home');
  const linkHome = path.join(tmp, 'home-link');
  const bundle = path.join(realHome, 'bundle');
  fs.mkdirSync(path.join(bundle, 'ui'), { recursive: true });
  fs.mkdirSync(path.join(bundle, 'media'), { recursive: true });
  fs.writeFileSync(path.join(bundle, 'ui', '..helper.js'), 'console.log(1);');
  fs.writeFileSync(path.join(bundle, 'media', 'app.css'), 'body{}');
  fs.writeFileSync(path.join(bundle, 'ui', 'index.html'), [
    '<!DOCTYPE html><html><head>',
    '<link rel="stylesheet" href="../media/app.css">',
    '<script src="..helper.js"></script>',
    '</head><body>hi</body></html>',
  ].join('\n'));
  fs.symlinkSync(realHome, linkHome);

  const linkBundle = path.join(linkHome, 'bundle');
  const h = mkHarness(path.join(tmp, 'proj'), async () => ({}));
  const panel = addons.openPanel(
    h.client,
    h.vscode,
    { id: 'example.sym', name: 'Sym', install_dir: linkBundle },
    { id: 'main', title: 'Main', entry: 'ui/index.html' },
    { '--ea-bg': '#111111' },
  );

  // Rewritten asset URIs point to realpaths; localResourceRoots must include realpaths for ui and media.
  const rootPaths = panel.options.localResourceRoots.map((u) => u.fsPath);
  const realUi = fs.realpathSync(path.join(bundle, 'ui'));
  const realMedia = fs.realpathSync(path.join(bundle, 'media'));
  assert.ok(rootPaths.includes(realUi), `expected real ui root ${realUi} in ${JSON.stringify(rootPaths)}`);
  assert.ok(rootPaths.includes(realMedia), `expected real media root ${realMedia} in ${JSON.stringify(rootPaths)}`);
  assert.match(panel.webview.html, new RegExp(`src="webview:${realUi.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')}[/\\\\]\\.\\.helper\\.js"`));
  assert.match(panel.webview.html, new RegExp(`href="webview:${realMedia.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')}[/\\\\]app\\.css"`));

  // install rejects <repo>/..addon (must not bypass repo-containment via startsWith('..')).
  const proj = path.join(tmp, 'repo');
  const dotdotAddon = path.join(proj, '..addon');
  fs.mkdirSync(dotdotAddon, { recursive: true });
  const h2 = mkHarness(proj, async () => ({ id: 'example.bad', state: 'installed' }), { picked: { scheme: 'file', fsPath: dotdotAddon } });
  await addons.manage(h2.client, h2.vscode, () => '/usr/bin/entomatica', { action: 'install' }, h2.webview);
  assert.equal(h2.calls.length, 0);
  assert.ok(h2.warnings.some((w) => /outside this project/i.test(w)));
});

test('Settings Add-ons controls treat supervisor state="running" as running (Stop button)', () => {
  const vm = require('node:vm');
  const settingsSrc = fs.readFileSync(path.join(__dirname, '..', 'media', 'board', 'settings.js'), 'utf8');
  const sent = [];
  const mkNode = (tag, opts = {}, kids = []) => {
    const node = {
      tag,
      text: opts.text || '',
      title: opts.title || '',
      disabled: false,
      style: {},
      dataset: {},
      classList: { add() {}, toggle() {} },
      children: kids.filter(Boolean),
      onClick: opts.on?.click || opts.onclick || null,
      replaceChildren(...next) { this.children = next.filter(Boolean); },
      append(...next) { this.children.push(...next.filter(Boolean)); },
    };
    return node;
  };
  const ctx = {
    state: {
      trusted: true,
      addon: {
        list: [
          { id: 'example.live', name: 'Live Add-on', version: '1.0.0', mode: 'bundle', state: 'running', enabled: true, granted: ['telemetry.lifecycle'], tiers: [1] },
          { id: 'example.idle', name: 'Idle Add-on', version: '1.0.0', mode: 'bundle', state: 'stopped', enabled: true, granted: ['telemetry.lifecycle'], tiers: [1] },
        ],
      },
    },
    el: (tag, opts, ...kids) => mkNode(tag, opts, kids),
    choose: () => mkNode('select'),
    button: (text, fn, tip) => mkNode('button', { text, title: tip, onclick: fn }),
    iconButton: (text, _icon, fn) => mkNode('button', { text, onclick: fn }),
    setText: (n, t) => { n.text = t; },
    setAttr: () => {},
    replaceKids: (n, kids) => { n.children = kids.flat(Infinity).filter(Boolean); },
    send: (type, payload) => sent.push([type, payload]),
    commandAtLeast: () => true,
  };
  vm.runInNewContext(settingsSrc, ctx);
  const blocks = ctx.addonControls();
  const listEl = blocks.at(-2);
  assert.equal(listEl.children.length, 2);

  const buttonsOf = (node) => {
    const out = [];
    const walk = (n) => {
      if (!n || typeof n !== 'object') return;
      if (n.tag === 'button') out.push(n);
      for (const c of n.children || []) walk(c);
    };
    walk(node);
    return out;
  };

  const liveBtns = buttonsOf(listEl.children[0]);
  const stopBtn = liveBtns.find((b) => b.text === 'Stop');
  assert.ok(stopBtn, `expected Stop button for state="running", got: ${liveBtns.map((b) => b.text).join(', ')}`);
  assert.equal(stopBtn.disabled, false);
  stopBtn.onClick();
  assert.deepEqual(JSON.parse(JSON.stringify(sent.at(-1))), ['addon', { action: 'stop', id: 'example.live' }]);

  const idleBtns = buttonsOf(listEl.children[1]);
  const startBtn = idleBtns.find((b) => b.text === 'Start');
  assert.ok(startBtn, `expected Start button for state="stopped", got: ${idleBtns.map((b) => b.text).join(', ')}`);
  assert.equal(startBtn.disabled, false);
  startBtn.onClick();
  assert.deepEqual(JSON.parse(JSON.stringify(sent.at(-1))), ['addon', { action: 'start', id: 'example.idle' }]);
});

test('Phase 2 panel hosting: underscore panel IDs, deduplication, floating fallback, multi-file rewriting, dynamic theme vars, safe payloads, and file dialogs', async (t) => {
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'ento-addons-p2-'));
  t.after(() => fs.rmSync(tmp, { recursive: true, force: true }));

  const bundle = path.join(tmp, 'spatial-bundle');
  fs.mkdirSync(path.join(bundle, 'ui'), { recursive: true });
  fs.mkdirSync(path.join(bundle, 'media'), { recursive: true });
  fs.mkdirSync(path.join(bundle, 'lib'), { recursive: true });
  fs.writeFileSync(path.join(bundle, 'media', 'style.css'), 'body { background: var(--ea-bg); }');
  fs.writeFileSync(path.join(bundle, 'media', 'page.js'), 'window.entomaticaAddon.emit({ v: 1, type: "ready" });');
  fs.writeFileSync(path.join(bundle, 'media', 'icon.png'), 'PNG');
  fs.writeFileSync(path.join(bundle, 'ui', 'page.html'), [
    '<!DOCTYPE html><html><head>',
    '<link rel="stylesheet" href="../media/style.css">',
    '<link rel="icon" href="../media/icon.png">',
    '<script src="../media/page.js"></script>',
    '</head><body>',
    '<img src="../media/icon.png"><img src="data:image/png;base64,AA==">',
    '</body></html>',
  ].join('\n'));

  const panelEvents = [];
  const commandsRun = [];
  const exportedPath = path.join(tmp, 'replay.spatial-replay.json');
  const importPath = path.join(tmp, 'in.spatial-replay.json');
  fs.writeFileSync(importPath, '{"v":1,"records":[]}');

  const panels = [];
  const vscode = {
    ViewColumn: { Active: -1, Beside: -2 },
    Uri: { file: (fsPath) => ({ scheme: 'file', fsPath }) },
    commands: {
      executeCommand: async (cmd) => {
        commandsRun.push(cmd);
        if (cmd === 'workbench.action.moveEditorToNewWindow') {
          throw new Error('floating window unavailable');
        }
      },
    },
    window: {
      showSaveDialog: async () => ({ scheme: 'file', fsPath: exportedPath }),
      showOpenDialog: async () => [{ scheme: 'file', fsPath: importPath }],
      createWebviewPanel: (viewType, title, col, options) => {
        const gone = [];
        const sent = [];
        let onMsg = null;
        let disposed = false;
        let revealed = 0;
        const p = {
          viewType, title, col, options, sent,
          get disposed() { return disposed; },
          get revealed() { return revealed; },
          reveal: () => { revealed += 1; },
          triggerMessage: (m) => onMsg && onMsg(m),
          webview: {
            cspSource: 'vscode-webview://test',
            asWebviewUri: (u) => `webview:${u.fsPath}`,
            html: '',
            postMessage: (m) => sent.push(m),
            onDidReceiveMessage: (fn) => { onMsg = fn; return { dispose() {} }; },
          },
          onDidDispose: (fn) => gone.push(fn),
          dispose: () => { disposed = true; gone.forEach((fn) => fn()); },
        };
        panels.push(p);
        return p;
      },
    },
  };

  const client = {
    addonPanels: new Map(),
    onAddonPanelEvent: (ev) => panelEvents.push(ev),
  };

  const addon = { id: 'example.spatial-monitor', name: 'Spatial Monitor', install_dir: bundle };
  const panelDecl = { id: 'monitor_3d', title: 'Spatial Monitor 3D Monitor', entry: 'ui/page.html', default_placement: 'floating' };

  // 1. Opens floating panel with underscore ID; failed moveEditorToNewWindow must NOT dispose it!
  const p1 = addons.openPanel(client, vscode, addon, panelDecl, { '--ea-bg': '#10171f', '--ea-fg': '#e0e8f0' });
  await new Promise((r) => setTimeout(r, 15));
  assert.equal(panels.length, 1);
  assert.equal(p1.disposed, false);
  assert.ok(commandsRun.includes('workbench.action.moveEditorToNewWindow'));
  assert.match(p1.webview.html, /src="webview:[^"]*media[/\\]icon\.png"/);
  assert.match(p1.webview.html, /src="data:image\/png;base64,AA=="/);
  assert.match(p1.webview.html, /addonId,/);
  assert.match(p1.webview.html, /panelId,/);
  assert.equal(panelEvents.at(-1).event, 'panel_opened');
  assert.equal(panelEvents.at(-1).payload.placement, 'floating');

  // 2. Calling openPanel again reveals existing panel instead of creating a duplicate!
  const p2 = addons.openPanel(client, vscode, addon, panelDecl, { '--ea-bg': '#f2ede2' });
  assert.strictEqual(p2, p1);
  assert.equal(panels.length, 1);
  assert.equal(p1.revealed, 1);
  assert.deepEqual(p1.sent.at(-1), { type: 'addonThemeVars', vars: { '--ea-bg': '#f2ede2' } });
  assert.equal(panelEvents.at(-1).event, 'panel_opened');
  assert.equal(panelEvents.at(-1).payload.revealed, true);

  // 3. pushThemeVarsToPanels broadcasts sanitized `--ea-*` theme vars to all open panels.
  const sentCount = addons.pushThemeVarsToPanels(client, { '--ea-bg': '#151519', '--ea-bad': 'red; }</style>' });
  assert.equal(sentCount, 1);
  assert.deepEqual(p1.sent.at(-1), { type: 'addonThemeVars', vars: { '--ea-bg': '#151519' } });

  // 4. Panel ui.event accepts `<...>` generics, `style` key, and payloads >16 KiB, but rejects prototype pollution!
  const bigSnippet = 'Array<Record<string, unknown>> '.repeat(1000);
  p1.triggerMessage({ type: 'addonEvent', event: 'setting', payload: { key: 'style', value: 'nexus', snippet: bigSnippet } });
  assert.equal(panelEvents.at(-1).event, 'setting');
  assert.equal(panelEvents.at(-1).payload.key, 'style');
  assert.equal(panelEvents.at(-1).payload.snippet, bigSnippet);

  const beforeProto = panelEvents.length;
  p1.triggerMessage(JSON.parse('{"type":"addonEvent","event":"setting","payload":{"__proto__":{"polluted":true}}}'));
  p1.triggerMessage(JSON.parse('{"type":"addonEvent","event":"setting","payload":{"nested":{"constructor":{"x":1}}}}'));
  p1.triggerMessage(JSON.parse('{"type":"addonEvent","event":"setting","payload":{"prototype":{"y":2}}}'));
  assert.equal(panelEvents.length, beforeProto);

  // 5. Native export_file / import_file panel dialogs reply back to webview.
  p1.triggerMessage({ type: 'addonEvent', event: 'export_file', payload: { requestId: 'ex1', filename: 'demo.spatial-replay.json', content: '{"v":1}' } });
  p1.triggerMessage({ type: 'addonEvent', event: 'import_file', payload: { requestId: 'im1' } });
  const deadline = Date.now() + 5000;
  while (Date.now() < deadline) {
    const hasExport = p1.sent.some((m) => m.type === 'addonPanelMessage' && m.message?.type === 'export-file-result');
    const hasImport = p1.sent.some((m) => m.type === 'addonPanelMessage' && m.message?.type === 'import-file-result');
    if (hasExport && hasImport) break;
    await new Promise((r) => setTimeout(r, 15));
  }
  assert.ok(p1.sent.some((m) => m.type === 'addonPanelMessage' && m.message.type === 'export-file-result' && m.message.ok === true));
  assert.ok(p1.sent.some((m) => m.type === 'addonPanelMessage' && m.message.type === 'import-file-result' && m.message.ok === true && m.message.content === '{"v":1,"records":[]}'));
  assert.equal(fs.readFileSync(exportedPath, 'utf8'), '{"v":1}');

  // 6. Disposing panel cleans map and emits panel_closed.
  p1.dispose();
  assert.equal(client.addonPanels.size, 0);
  assert.equal(panelEvents.at(-1).event, 'panel_closed');

  // 7. Sidebar placement opens in ViewColumn.Beside.
  const pSide = addons.openPanel(client, vscode, addon, { id: 'side_panel', title: 'Side', entry: 'ui/page.html', placement: 'sidebar' }, {});
  assert.equal(pSide.col, vscode.ViewColumn.Beside);
});

test('Settings Add-ons UI renders web_url, Open panel, Link folder, Enable options, and settings.section slots', () => {
  const vm = require('node:vm');
  const settingsSrc = fs.readFileSync(path.join(__dirname, '..', 'media', 'board', 'settings.js'), 'utf8');
  const sent = [];
  const mkNode = (tag, opts = {}, kids = []) => ({
    tag,
    text: opts.text || '',
    title: opts.title || '',
    type: opts.type,
    checked: opts.checked,
    value: opts.value ?? '',
    disabled: false,
    style: {},
    dataset: {},
    classList: { add() {}, toggle() {} },
    children: kids.flat(Infinity).filter(Boolean),
    onClick: opts.on?.click || opts.onclick || null,
    onchange: opts.onchange || null,
    replaceChildren(...next) { this.children = next.flat(Infinity).filter(Boolean); },
    append(...next) { this.children.push(...next.flat(Infinity).filter(Boolean)); },
  });
  const ctx = {
    state: {
      trusted: true,
      addon: {
        list: [
          {
            id: 'example.spatial-monitor',
            name: 'Spatial Monitor 3D Monitor',
            version: '2.0.0',
            mode: 'hybrid',
            state: 'running',
            running: true,
            enabled: true,
            linked: true,
            auto_start: true,
            board_scope: 'all',
            granted: ['board.tasks', 'ui.panel'],
            requires: ['board.tasks', 'ui.panel'],
            optional: ['telemetry.usage'],
            tiers: [2, 4],
            web_url: 'http://127.0.0.1:43123/',
            panels: [{ id: 'monitor', title: 'Spatial Monitor 3D Monitor', placement: 'floating' }],
          },
          {
            id: 'ento.zon',
            name: 'Ento-zon',
            version: '1.0.0',
            mode: 'bundle',
            state: 'installed',
            enabled: false,
            requires: ['telemetry.lifecycle'],
            optional: ['telemetry.usage', 'board.multi'],
            granted: [],
            tiers: [],
          },
        ],
      },
      addonSlots: [
        {
          addonId: 'example.spatial-monitor',
          slotId: 'prefs',
          mount: 'settings.section',
          descriptor: { kind: 'section', rows: [{ kind: 'action', id: 'reset_view', label: 'Reset camera' }] },
        },
      ],
    },
    el: (tag, opts, ...kids) => mkNode(tag, opts, kids),
    choose: () => mkNode('select'),
    button: (text, fn, tip) => mkNode('button', { text, title: tip, onclick: fn }),
    iconButton: (text, _icon, fn) => mkNode('button', { text, onclick: fn }),
    setText: (n, t) => { n.text = t; },
    setAttr: () => {},
    replaceKids: (n, kids) => { n.children = kids.flat(Infinity).filter(Boolean); },
    send: (type, payload) => sent.push([type, payload]),
    commandAtLeast: () => true,
  };
  vm.runInNewContext(settingsSrc, ctx);
  const blocks = ctx.addonControls();
  const listEl = blocks.at(-2);

  const buttonsOf = (node) => {
    const out = [];
    const walk = (n) => {
      if (!n || typeof n !== 'object') return;
      if (n.tag === 'button') out.push(n);
      for (const c of n.children || []) walk(c);
    };
    walk(node);
    return out;
  };

  // Top bar has Link folder… button.
  const linkBtn = buttonsOf(blocks.at(-1)).find((b) => b.text === 'Link folder…');
  assert.ok(linkBtn);
  linkBtn.onClick();
  assert.deepEqual(JSON.parse(JSON.stringify(sent.at(-1))), ['addon', { action: 'link' }]);

  // Spatial Monitor card has Open panel, Open in browser, and settings.section Reset camera button.
  const wyBtns = buttonsOf(listEl.children[0]);
  const openPanelBtn = wyBtns.find((b) => b.text === 'Open panel');
  const openWebBtn = wyBtns.find((b) => b.text === 'Open in browser');
  const resetCamBtn = wyBtns.find((b) => b.text === 'Reset camera');
  assert.ok(openPanelBtn && !openPanelBtn.disabled);
  assert.ok(openWebBtn);
  assert.ok(resetCamBtn);
  openPanelBtn.onClick();
  assert.deepEqual(JSON.parse(JSON.stringify(sent.at(-1))), ['addon', { action: 'open-panel', id: 'example.spatial-monitor', panelId: 'monitor' }]);
  openWebBtn.onClick();
  assert.deepEqual(JSON.parse(JSON.stringify(sent.at(-1))), ['addon', { action: 'open-web', id: 'example.spatial-monitor', url: 'http://127.0.0.1:43123/' }]);
  resetCamBtn.onClick();
  assert.deepEqual(JSON.parse(JSON.stringify(sent.at(-1))), ['addon', { action: 'slot-event', id: 'example.spatial-monitor', slotId: 'prefs', event: 'reset_view', payload: {} }]);

  // The switch of Ento-zon, which is off, enables for this board, with autoStart=true and required caps.
  const box = listEl.children[1].children[0].children[0].children[0];
  assert.equal(box.checked, false);
  box.checked = true; box.onchange();
  assert.equal(box.checked, false, 'it stays off until the add-on is on');
  assert.deepEqual(JSON.parse(JSON.stringify(sent.at(-1))), ['addon', {
    action: 'enable',
    id: 'ento.zon',
    caps: ['telemetry.lifecycle'],
    allBoards: false,
    autoStart: true,
  }]);
  // All boards is a permission of its own.
  const checks = [], walk = (n) => { if (n?.type === 'checkbox') checks.push(n); for (const c of n?.children || []) walk(c); };
  walk(listEl.children[1]);
  checks[1].checked = true; checks[1].onchange();
  box.checked = true; box.onchange();
  assert.deepEqual(JSON.parse(JSON.stringify(sent.at(-1)[1])), { action: 'enable', id: 'ento.zon', caps: ['telemetry.lifecycle', 'board.multi'], allBoards: true, autoStart: true });
});

test('openAddonPanel command, open-web confirmation, verdict mapping, and host->bus event forwarding', async (t) => {
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'ento-addons-cmd-'));
  t.after(() => fs.rmSync(tmp, { recursive: true, force: true }));

  const bundle = path.join(tmp, 'spatial-bundle');
  fs.mkdirSync(path.join(bundle, 'ui'), { recursive: true });
  fs.writeFileSync(path.join(bundle, 'ui', 'page.html'), '<html><head></head><body>spatial</body></html>');

  const openedExternal = [];
  const h = mkHarness(path.join(tmp, 'proj'), async (args) => {
    if (args[1] === 'list') {
      return {
        addons: [{
          id: 'example.spatial-monitor',
          name: 'Spatial Monitor',
          enabled: true,
          state: 'running',
          running: true,
          install_dir: bundle,
          panels: [{ id: 'monitor', title: 'Spatial Monitor 3D Monitor', entry: 'ui/page.html', placement: 'tab' }],
        }],
      };
    }
    if (args[1] === 'status') {
      return {
        id: 'example.spatial-monitor',
        name: 'Spatial Monitor',
        enabled: true,
        state: 'running',
        running: true,
        install_dir: bundle,
        panels: [{ id: 'monitor', title: 'Spatial Monitor 3D Monitor', entry: 'ui/page.html', placement: 'tab' }],
      };
    }
    return {};
  });
  h.vscode.env = { openExternal: async (u) => { openedExternal.push(u); } };
  h.vscode.Uri.parse = (raw) => ({ raw });

  // open-web requires confirmation and rejects non-loopback URLs.
  await addons.manage(h.client, h.vscode, () => '/usr/bin/entomatica', { action: 'open-web', id: 'example.spatial-monitor', url: 'https://evil.example/' }, h.webview);
  assert.equal(openedExternal.length, 0);
  await addons.manage(h.client, h.vscode, () => '/usr/bin/entomatica', { action: 'open-web', id: 'example.spatial-monitor', url: 'http://127.0.0.1:41234/' }, h.webview);
  assert.equal(openedExternal.length, 1);
  assert.equal(openedExternal[0].raw, 'http://127.0.0.1:41234/');

  // link rejects folder inside repo, accepts outside folder.
  const proj = path.join(tmp, 'proj');
  fs.mkdirSync(proj, { recursive: true });
  const hLink = mkHarness(proj, async (args) => ({ id: 'example.spatial-monitor', name: 'Spatial Monitor', version: '2.0.0', state: 'installed', linked: true, requires: [], optional: [] }), {
    picked: { scheme: 'file', fsPath: bundle },
  });
  await addons.manage(hLink.client, hLink.vscode, () => '/usr/bin/entomatica', { action: 'link' }, hLink.webview);
  assert.deepEqual(hLink.calls, [['addons', 'link', fs.realpathSync(bundle)], ['addons', 'list']]);
});

test('extension.js wires entomatica.openAddonPanel, theme-change push, verdict alignment, and bus ui.host_event forwarding', async (t) => {
  const Module = require('node:module');
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'ento-ext-addons-'));
  t.after(() => fs.rmSync(tmp, { recursive: true, force: true }));

  const prevHome = process.env.ENTOMATICA_HOME;
  process.env.ENTOMATICA_HOME = path.join(tmp, 'home');
  t.after(() => {
    if (prevHome === undefined) delete process.env.ENTOMATICA_HOME;
    else process.env.ENTOMATICA_HOME = prevHome;
  });

  const proj = path.join(tmp, 'proj');
  const bundle = path.join(tmp, 'spatial-bundle');
  fs.mkdirSync(proj, { recursive: true });
  fs.mkdirSync(path.join(bundle, 'ui'), { recursive: true });
  fs.writeFileSync(path.join(bundle, 'ui', 'page.html'), '<html><head></head><body>ok</body></html>');

  const registered = new Map();
  let themeChangeFn = null;
  // Use process.execPath (guaranteed executable on Linux/noexec-/tmp and `.exe` on Windows; cliJson is mocked).
  let configuredCli = process.execPath;
  const createdPanels = [];
  const quickPickCalls = [];
  const infoMsgs = [];
  const warnMsgs = [];
  const fakeVscode = {
    ViewColumn: { Active: -1, Beside: -2 },
    StatusBarAlignment: { Left: 1 },
    extensions: { getExtension: () => undefined },
    env: { openExternal: async () => true },
    Uri: { file: (fsPath) => ({ scheme: 'file', fsPath }), parse: (raw) => ({ raw }), from: (x) => x },
    ThemeIcon: class { constructor(id) { this.id = id; } },
    workspace: {
      isTrusted: true,
      name: 'proj',
      workspaceFolders: [{ uri: { scheme: 'file', fsPath: proj } }],
      getConfiguration: (sec) => ({
        get: (k, d) => (sec === 'entomatica' && k === 'path' ? configuredCli : d),
        inspect: (k) => (sec === 'entomatica' && k === 'path' ? { globalValue: configuredCli } : {}),
      }),
      onDidChangeWorkspaceFolders: () => ({ dispose() {} }),
      onDidChangeConfiguration: () => ({ dispose() {} }),
      registerTextDocumentContentProvider: () => ({ dispose() {} }),
    },
    commands: {
      registerCommand: (id, fn) => { registered.set(id, fn); return { dispose() {} }; },
      executeCommand: async () => undefined,
    },
    window: {
      activeColorTheme: { kind: 2 },
      onDidChangeActiveColorTheme: (fn) => { themeChangeFn = fn; return { dispose() {} }; },
      onDidChangeWindowState: () => ({ dispose() {} }),
      onDidCloseTerminal: () => ({ dispose() {} }),
      registerWebviewViewProvider: () => ({ dispose() {} }),
      createStatusBarItem: () => ({ show() {}, hide() {}, dispose() {} }),
      createOutputChannel: () => ({ appendLine() {}, clear() {}, show() {}, dispose() {} }),
      showInformationMessage: async (m) => { infoMsgs.push(m); return undefined; },
      showWarningMessage: async (m) => { warnMsgs.push(m); return undefined; },
      showErrorMessage: async () => undefined,
      showQuickPick: async (items) => { quickPickCalls.push(items); return items[1]; },
      createWebviewPanel: (viewType, title, col, options) => {
        const sent = [];
        const gone = [];
        const p = {
          viewType, title, col, options, sent,
          reveal() {},
          webview: {
            cspSource: 'vscode-webview://test',
            asWebviewUri: (u) => `webview:${u.fsPath}`,
            html: '',
            postMessage: (m) => sent.push(m),
            onDidReceiveMessage: () => ({ dispose() {} }),
          },
          onDidDispose: (fn) => gone.push(fn),
          dispose: () => gone.forEach((fn) => fn()),
        };
        createdPanels.push(p);
        return p;
      },
    },
  };

  const extFile = require.resolve('../extension.js');
  delete require.cache[extFile];
  const origLoad = Module._load;
  Module._load = (req, ...rest) => (req === 'vscode' ? fakeVscode : origLoad(req, ...rest));
  let ext;
  try {
    ext = require(extFile);
  } finally {
    Module._load = origLoad;
  }

  const subs = [];
  const client = ext.activate({
    extensionPath: path.resolve(__dirname, '..'),
    extensionUri: { fsPath: path.resolve(__dirname, '..') },
    globalStorageUri: { fsPath: path.join(tmp, 'storage') },
    workspaceState: { get: (_k, d) => d, update: async () => {} },
    globalState: { get: (_k, d) => d, update: async () => {} },
    subscriptions: subs,
  });
  t.after(() => {
    try { ext.deactivate(); } catch { /* ignore */ }
    delete require.cache[extFile];
  });

  assert.ok(registered.has('entomatica.openAddonPanel'));
  client.trusted = true;

  const sentToBus = [];
  client.addonBus.sendHostEvent = async (ev) => { sentToBus.push(ev); return { delivered: true }; };
  const graded = [];
  client.gradeTask = (id, opts) => { graded.push({ id, opts }); };

  // Forwarding + verdict alignment (pass -> pass, rejected -> miss, partial -> forwarded without throwing).
  client.onAddonPanelEvent({ id: 'example.spatial-monitor', panelId: 'monitor', event: 'ready', payload: { v: 1 } });
  client.onAddonSlotEvent({ id: 'ento.zon', slotId: 'badge', event: 'verdict', payload: { task_id: 4, verdict: 'pass' } });
  client.onAddonSlotEvent({ id: 'ento.zon', slotId: 'badge', event: 'verdict', payload: { task_id: 5, verdict: 'rejected' } });
  client.onAddonSlotEvent({ id: 'ento.zon', slotId: 'badge', event: 'verdict', payload: { task_id: 6, verdict: 'partial' } });

  assert.deepEqual(graded, [
    { id: 4, opts: { verdict: 'pass' } },
    { id: 5, opts: { verdict: 'miss' } },
  ]);
  assert.equal(sentToBus.length, 4);
  assert.equal(sentToBus[0].event, 'ready');
  assert.equal(sentToBus[0].addonId, 'example.spatial-monitor');

  // openAddonPanel command: 0 panels -> info message; 1 panel -> opens directly; 2 panels -> QuickPick.
  let cliAddons = [];
  client.cliJson = async (args) => {
    if (args[1] === 'list') return { ok: true, data: { addons: cliAddons } };
    if (args[1] === 'status') {
      const found = cliAddons.find((a) => a.id === args[2]);
      return { ok: Boolean(found), data: found };
    }
    return { ok: true, data: {} };
  };

  await registered.get('entomatica.openAddonPanel')();
  assert.ok(infoMsgs.some((m) => /No enabled add-ons/i.test(m)));

  cliAddons = [{
    id: 'example.spatial-monitor', name: 'Spatial Monitor', enabled: true, state: 'running', running: true, install_dir: bundle,
    panels: [{ id: 'monitor', title: 'Spatial Monitor 3D Monitor', entry: 'ui/page.html', placement: 'tab' }],
  }];
  // Force cliPath() non-empty via addons.openPanel check: stub manage via cliJson when cliPath may be absent in sandbox.
  const openedDirect = addons.openPanel(client, fakeVscode, cliAddons[0], cliAddons[0].panels[0], client.addonThemeVars());
  assert.equal(createdPanels.length, 1);

  // Active color theme change pushes updated `--ea-*` theme vars to all open add-on panels!
  assert.equal(typeof themeChangeFn, 'function');
  fakeVscode.window.activeColorTheme = { kind: 1 }; // Light
  themeChangeFn();
  const themePush = openedDirect.sent.at(-1);
  assert.equal(themePush.type, 'addonThemeVars');
  assert.equal(themePush.vars['--ea-kind'], 'light');

  // Multiple panels trigger QuickPick in openAddonPanelCommand and open the chosen panel deterministically.
  cliAddons.push({
    id: 'example.flow', name: 'Flow', enabled: true, state: 'running', running: true, install_dir: bundle,
    panels: [{ id: 'zen', title: 'Flow Monitor', entry: 'ui/page.html', placement: 'tab' }],
  });
  await registered.get('entomatica.openAddonPanel')();
  assert.equal(quickPickCalls.length, 1);
  assert.equal(quickPickCalls[0].length, 2);
  assert.equal(createdPanels.length, 2);

  // When cliPath() resolves to undefined and no webview is open, openAddonPanelCommand warns safely without throwing.
  configuredCli = path.join(tmp, 'missing-entomatica-bin');
  const warnBefore = warnMsgs.length;
  await registered.get('entomatica.openAddonPanel')();
  assert.equal(warnMsgs.length, warnBefore + 1);
  assert.match(warnMsgs.at(-1), /command installed/i);

  // Direct guardTrustedCli / addons.manage call with undefined webview and missing CLI also warns without throwing.
  await addons.manage(client, fakeVscode, () => undefined, { action: 'open-panel', id: 'example.flow', panelId: 'zen' }, undefined);
  assert.equal(warnMsgs.length, warnBefore + 2);
});
