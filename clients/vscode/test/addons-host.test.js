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
    if (sub === 'stop') return { id, stopped: true, was_running: true, forced: false };
    if (sub === 'purge-data') return { id, purged: true };
    if (sub === 'uninstall') return { id, uninstalled: true, data_purged: true };
    return null;
  });

  // 1. enable without explicit caps fetches requires from status and passes --board <boardId> for "This board only".
  await addons.manage(h.client, h.vscode, () => '/usr/bin/entomatica', { action: 'enable', id }, h.webview);
  assert.deepEqual(h.calls.at(-1), ['addons', 'enable', id, '--grant', 'telemetry.lifecycle', '--grant', 'ui.panel', '--board', boardId]);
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
  assert.match(panel.webview.html, new RegExp(`src="webview:${realUi.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')}/\\.\\.helper\\.js"`));
  assert.match(panel.webview.html, new RegExp(`href="webview:${realMedia.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')}/app\\.css"`));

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
    replaceKids: (n, ...kids) => { n.children = kids.filter(Boolean); },
    send: (type, payload) => sent.push([type, payload]),
    commandAtLeast: () => true,
  };
  vm.runInNewContext(settingsSrc, ctx);
  const blocks = ctx.addonControls();
  const listEl = blocks.at(-1);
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
