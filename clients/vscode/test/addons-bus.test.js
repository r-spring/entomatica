'use strict';
// Unit & mock-IPC integration tests for AddonBusClient (`clients/vscode/addons-bus.js`).
const assert = require('node:assert/strict');
const { EventEmitter } = require('node:events');
const fs = require('node:fs');
const net = require('node:net');
const os = require('node:os');
const path = require('node:path');
const test = require('node:test');

const {
  AddonBusClient,
  PROTOCOL,
  UI_HOST_ID,
  socketAddress,
  readBusInfo,
  hasEnabledAddons,
  validateHttpUrl,
  sanitizeLocalWebUrl,
} = require('../addons-bus.js');

async function startMockBus(t, handler) {
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'ento-bus-test-'));
  t.after(() => fs.rmSync(tmp, { recursive: true, force: true }));

  const addonsDir = path.join(tmp, 'addons');
  const boardsDir = path.join(tmp, 'boards');
  fs.mkdirSync(addonsDir, { recursive: true });
  fs.mkdirSync(boardsDir, { recursive: true });

  const token = 'a'.repeat(64);
  const endpoint = process.platform === 'win32'
    ? `entomatica-test-bus-${process.pid}-${Date.now()}-${Math.random().toString(16).slice(2)}`
    : path.join(addonsDir, 'bus.sock');
  const listenAddr = socketAddress(endpoint);

  const connections = new Set();
  const received = [];

  const server = net.createServer((sock) => {
    connections.add(sock);
    sock.on('close', () => connections.delete(sock));
    let buf = '';
    sock.setEncoding('utf8');
    sock.on('data', (chunk) => {
      buf += chunk;
      for (;;) {
        const nl = buf.indexOf('\n');
        if (nl === -1) break;
        const line = buf.slice(0, nl).trim();
        buf = buf.slice(nl + 1);
        if (!line) continue;
        const msg = JSON.parse(line);
        received.push(msg);
        const reply = handler(msg, sock);
        if (reply) sock.write(JSON.stringify(reply) + '\n');
      }
    });
  });

  await new Promise((resolve, reject) => {
    server.once('error', reject);
    server.listen(listenAddr, resolve);
  });
  t.after(() => {
    for (const s of connections) { try { s.destroy(); } catch { /* ignore */ } }
    try { server.close(); } catch { /* ignore */ }
  });

  const busJson = { v: PROTOCOL, endpoint, pid: process.pid, token };
  fs.writeFileSync(path.join(addonsDir, 'bus.json'), JSON.stringify(busJson), { mode: 0o600 });

  const push = (frame) => {
    const raw = JSON.stringify(frame) + '\n';
    for (const s of connections) {
      if (!s.destroyed) s.write(raw);
    }
  };

  return { tmp, addonsDir, boardsDir, token, endpoint, server, connections, received, push };
}

function mkClientAndVscode(root) {
  const slotsHistory = [];
  const panelMessages = [];
  const posted = [];
  const shownTasks = [];
  const diffs = [];
  const openedDocs = [];
  const openedUrls = [];
  const modalAnswers = [];
  const logs = [];

  class Position {
    constructor(line, character) { this.line = line; this.character = character; }
  }
  class Range {
    constructor(start, end) { this.start = start; this.end = end; }
  }

  const vscode = {
    Position,
    Range,
    Uri: {
      file: (fsPath) => ({ scheme: 'file', fsPath }),
      parse: (raw) => ({ scheme: raw.split(':')[0], raw }),
    },
    workspace: {
      openTextDocument: async (uri) => ({ uri }),
    },
    window: {
      showTextDocument: async (doc, opts) => { openedDocs.push({ doc, opts }); },
      showInformationMessage: async (msg, opts, ...btns) => {
        const next = modalAnswers.shift();
        return typeof next === 'function' ? next(msg, opts, btns) : next;
      },
    },
    env: {
      openExternal: async (uri) => { openedUrls.push(uri); return true; },
    },
  };

  const tasks = new Map([
    [7, { id: 7, title: 'Fix bus', isolated: true }],
    [9, { id: 9, title: 'In repo', isolated: false }],
  ]);

  const client = {
    root: () => root,
    task: (id) => tasks.get(id),
    addonPlanProposals: [],
    panelLog: (_k, _t, line) => logs.push(line),
    post: (m) => posted.push(m),
    postAddonSlots: (slots) => { slotsHistory.push(slots); return slots; },
    postToAddonPanel: (id, panelId, msg) => { panelMessages.push({ id, panelId, msg }); return 1; },
    showTask: async (id) => { shownTasks.push(id); },
    reviewDiff: async (id, opts) => { diffs.push({ id, opts }); },
  };

  return {
    vscode, client, slotsHistory, panelMessages, posted, shownTasks, diffs, openedDocs, openedUrls, modalAnswers, logs,
  };
}

test('socketAddress, URL validation, and bus.json helpers work across platforms', () => {
  assert.equal(socketAddress('entomatica-bus.sock', 'win32'), '\\\\.\\pipe\\entomatica-bus.sock');
  assert.equal(socketAddress('\\\\.\\pipe\\already', 'win32'), '\\\\.\\pipe\\already');
  assert.equal(socketAddress('/tmp/entomatica/bus.sock', 'linux'), '/tmp/entomatica/bus.sock');

  assert.equal(validateHttpUrl('https://entomati.ca/docs'), 'https://entomati.ca/docs');
  assert.equal(validateHttpUrl('http://127.0.0.1:4242/view'), 'http://127.0.0.1:4242/view');
  assert.equal(validateHttpUrl('javascript:alert(1)'), null);
  assert.equal(validateHttpUrl('file:///etc/passwd'), null);
  assert.equal(validateHttpUrl('https://user:secret@example.com/'), null);

  assert.equal(sanitizeLocalWebUrl('http://127.0.0.1:8123/'), 'http://127.0.0.1:8123/');
  assert.equal(sanitizeLocalWebUrl('http://localhost:9000/ui'), 'http://localhost:9000/ui');
  assert.equal(sanitizeLocalWebUrl('https://evil.example.com/'), undefined);
});

test('AddonBusClient handshake, ui_dispatch (slots, panel, focus, open.url, advice, plan, status), and outbound RPCs', async (t) => {
  const bus = await startMockBus(t, (msg) => {
    if (msg.method === 'hello') {
      assert.equal(msg.params.protocol, 2);
      assert.equal(msg.params.addon_id, UI_HOST_ID);
      assert.equal(msg.params.role, 'ui_host');
      assert.equal(msg.params.token, bus.token);
      return {
        id: msg.id,
        result: { protocol: 2, nonce: msg.params.nonce, host_version: '0.35.0', role: 'ui_host', ui_host: true },
      };
    }
    if (msg.method === 'ui.host_event') {
      return { id: msg.id, result: { delivered: true, recipients: 1 } };
    }
    if (msg.method === 'control.status') {
      return { id: msg.id, result: { addons: [{ id: 'example.spatial-monitor', state: 'running', running: true, lag: 0 }] } };
    }
    if (msg.method === 'control.start_addon') {
      return { id: msg.id, result: { started: true, addon_id: msg.params.addon_id } };
    }
    if (msg.method === 'control.stop_addon') {
      return { id: msg.id, result: { stopped: true, addon_id: msg.params.addon_id } };
    }
    return { id: msg.id, result: {} };
  });

  const proj = path.join(bus.tmp, 'repo');
  const wt7 = path.join(proj, '.entomatica', 'worktrees', '7');
  fs.mkdirSync(path.join(wt7, 'src'), { recursive: true });
  fs.writeFileSync(path.join(wt7, 'src', 'app.ts'), 'const x: Array<string> = [];\n');
  const outsideFile = path.join(bus.tmp, 'notes.md');
  fs.writeFileSync(outsideFile, '# Notes\n');

  const boardId = '0123456789abcdef0123456789abcdef';
  fs.writeFileSync(path.join(bus.boardsDir, boardId), proj);

  const env = { ...process.env, ENTOMATICA_HOME: bus.tmp };
  assert.ok(readBusInfo({ env }));

  const h = mkClientAndVscode(proj);
  const clientBus = new AddonBusClient({
    client: h.client,
    vscode: h.vscode,
    env,
    backoffBaseMs: 25,
    backoffMaxMs: 100,
  });
  t.after(() => clientBus.dispose());

  assert.equal(await clientBus.connect({ autoStart: false }), true);
  assert.equal(clientBus.connected, true);

  // 1. ui.slot.update adds pill + card badge, clears on descriptor: null.
  bus.push({
    method: 'ui_dispatch',
    params: {
      op: 'ui.slot.update',
      addon_id: 'example.spatial-monitor',
      slot_id: 'top-pill',
      mount: 'bar.pill',
      descriptor: { kind: 'pill', text: 'Spatial · 2 live', badge: 2, tone: 'ok', action: { type: 'open_panel', panel_id: 'monitor' } },
    },
  });
  bus.push({
    method: 'ui_dispatch',
    params: {
      op: 'ui.slot.update',
      addon_id: 'example.spatial-monitor',
      slot_id: 'clash-badge',
      task_id: 7,
      descriptor: { kind: 'badge', text: 'Clash', tone: 'warn' },
    },
  });

  // 2. ui.panel.post forwards structured data (including `<...>` and `style`), drops prototype pollution.
  bus.push({
    method: 'ui_dispatch',
    params: {
      op: 'ui.panel.post',
      addon_id: 'example.spatial-monitor',
      panel_id: 'monitor',
      message: { v: 1, type: 'records', style: 'nexus', snippet: 'Array<string>' },
    },
  });
  bus.push(JSON.parse('{"method":"ui_dispatch","params":{"op":"ui.panel.post","addon_id":"example.spatial-monitor","panel_id":"monitor","message":{"__proto__":{"evil":true}}}}'));

  // 3. focus.session routes local task to showTask, closed Codex thread to openai-codex://.
  bus.push({
    method: 'ui_dispatch',
    params: { op: 'focus.session', addon_id: 'example.spatial-monitor', board_id: boardId, task_id: 7 },
  });
  bus.push({
    method: 'ui_dispatch',
    params: { op: 'focus.session', addon_id: 'example.spatial-monitor', provider: 'codex', session_id: 'thread-abc-123' },
  });

  // 4. focus.file: diff mode, open with line/col inside worktree, outside_worktree valid, and rejected traversal/UNC.
  bus.push({
    method: 'ui_dispatch',
    params: { op: 'focus.file', addon_id: 'example.spatial-monitor', board_id: boardId, task_id: 7, path: 'src/app.ts', mode: 'diff' },
  });
  bus.push({
    method: 'ui_dispatch',
    params: { op: 'focus.file', addon_id: 'example.spatial-monitor', board_id: boardId, task_id: 7, path: 'src/app.ts', mode: 'open', line: 12, column: 4 },
  });
  bus.push({
    method: 'ui_dispatch',
    params: { op: 'focus.file', addon_id: 'example.spatial-monitor', path: outsideFile, outside_worktree: true, line: 2 },
  });
  bus.push({
    method: 'ui_dispatch',
    params: { op: 'focus.file', addon_id: 'example.spatial-monitor', board_id: boardId, task_id: 7, path: '../../etc/passwd', mode: 'open' },
  });
  bus.push({
    method: 'ui_dispatch',
    params: { op: 'focus.file', addon_id: 'example.spatial-monitor', path: '\\\\server\\share\\x.txt', outside_worktree: true },
  });

  // 5. open.url: confirmed opens, cancelled does not, javascript: rejected.
  h.modalAnswers.push('Open', undefined);
  bus.push({ method: 'ui_dispatch', params: { op: 'open.url', addon_id: 'example.spatial-monitor', url: 'https://entomati.ca/guide' } });
  bus.push({ method: 'ui_dispatch', params: { op: 'open.url', addon_id: 'example.spatial-monitor', url: 'https://example.com/cancelled' } });
  bus.push({ method: 'ui_dispatch', params: { op: 'open.url', addon_id: 'example.spatial-monitor', url: 'javascript:alert(1)' } });

  // 6. advice.publish & plan.propose
  bus.push({
    method: 'ui_dispatch',
    params: {
      op: 'advice.publish',
      addon_id: 'ento.zon',
      board_id: boardId,
      target: 'composer',
      decision: { status: 'recommend', headline: 'Use medium effort', rows: [{ label: 'Score', value: '0.92' }] },
    },
  });
  bus.push({
    method: 'ui_dispatch',
    params: {
      op: 'plan.propose',
      addon_id: 'ento.zon',
      board_id: boardId,
      title: 'Draft Plan',
      plan_v2: { version: 2, steps: [{ id: 's1', title: 'Step 1' }] },
    },
  });

  // Wait for async dispatch handlers to settle.
  await new Promise((r) => setTimeout(r, 80));

  // Verify slots (bar.pill + card.badge + composer.advisor from advice.publish).
  const latestSlots = h.slotsHistory.at(-1);
  assert.equal(latestSlots.length, 3);
  assert.equal(latestSlots.find((s) => s.slotId === 'top-pill').mount, 'bar.pill');
  assert.equal(latestSlots.find((s) => s.slotId === 'clash-badge').taskId, '7');
  assert.equal(latestSlots.find((s) => s.slotId === 'advice').mount, 'composer.advisor');

  // Verify panel post accepted benign `<...>` & `style`, rejected `__proto__`.
  assert.equal(h.panelMessages.length, 1);
  assert.equal(h.panelMessages[0].msg.style, 'nexus');
  assert.equal(h.panelMessages[0].msg.snippet, 'Array<string>');

  // Verify focus.session.
  assert.deepEqual(h.shownTasks, [7]);
  assert.ok(h.openedUrls.some((u) => u.raw === 'openai-codex://route/local/thread-abc-123'));

  // Verify focus.file.
  assert.deepEqual(h.diffs, [{ id: 7, opts: { path: 'src/app.ts' } }]);
  assert.equal(h.openedDocs.length, 2);
  assert.equal(h.openedDocs[0].doc.uri.fsPath, path.join(wt7, 'src', 'app.ts'));
  assert.equal(h.openedDocs[0].opts.selection.start.line, 11);
  assert.equal(h.openedDocs[0].opts.selection.start.character, 3);
  assert.equal(h.openedDocs[1].doc.uri.fsPath, outsideFile);

  // Verify open.url opened ONLY the confirmed https URL.
  assert.ok(h.openedUrls.some((u) => u.raw === 'https://entomati.ca/guide'));
  assert.ok(!h.openedUrls.some((u) => u.raw.includes('cancelled')));
  assert.ok(!h.openedUrls.some((u) => u.raw.includes('javascript')));

  // Verify plan.propose stored draft-only proposal.
  assert.equal(h.client.addonPlanProposals.length, 1);
  assert.equal(h.client.addonPlanProposals[0].draftOnly, true);

  // Verify nested `params.status` (real Rust `bus.rs` wire shape) records live fields + clears stale slots on stop.
  bus.push({
    method: 'ui_dispatch',
    params: {
      op: 'addon.status',
      type: 'addon.status',
      addon_id: 'example.spatial-monitor',
      status: {
        id: 'example.spatial-monitor',
        state: 'running',
        running: true,
        connected: true,
        pid: 4242,
        lag: 1,
        web_url: 'http://127.0.0.1:43210/',
      },
    },
  });
  await new Promise((r) => setTimeout(r, 30));
  const liveNested = clientBus.getLiveStatus('example.spatial-monitor');
  assert.equal(liveNested.state, 'running');
  assert.equal(liveNested.running, true);
  assert.equal(liveNested.connected, true);
  assert.equal(liveNested.pid, 4242);
  assert.equal(liveNested.web_url, 'http://127.0.0.1:43210/');
  const postedStatus = h.posted.findLast((m) => m.type === 'addonStatus');
  assert.equal(postedStatus.status.state, 'running');
  assert.equal(postedStatus.status.web_url, 'http://127.0.0.1:43210/');

  // Clearing web_url via nested status + stopping clears stale slots for this add-on.
  bus.push({
    method: 'ui_dispatch',
    params: {
      op: 'addon.status',
      addon_id: 'example.spatial-monitor',
      status: { state: 'stopped', running: false, connected: false, web_url: null },
    },
  });
  await new Promise((r) => setTimeout(r, 30));
  assert.equal(clientBus.getLiveStatus('example.spatial-monitor').state, 'stopped');
  assert.equal(clientBus.getLiveStatus('example.spatial-monitor').web_url, undefined);
  assert.ok(!clientBus.getSlots().some((s) => s.addonId === 'example.spatial-monitor'));

  // Flat fallback shape also still works.
  bus.push({
    method: 'ui_dispatch',
    params: { op: 'surface.announced', addon_id: 'example.spatial-monitor', state: 'running', running: true, web_url: 'http://127.0.0.1:43211/' },
  });
  await new Promise((r) => setTimeout(r, 30));
  assert.equal(clientBus.getLiveStatus('example.spatial-monitor').web_url, 'http://127.0.0.1:43211/');

  // 7. Outbound ui.host_event + control RPCs.
  const evRes = await clientBus.sendHostEvent({
    addonId: 'example.spatial-monitor',
    source: 'panel',
    panelId: 'monitor',
    event: 'panel_opened',
    payload: { placement: 'floating' },
  });
  assert.deepEqual(evRes, { delivered: true, recipients: 1 });
  const sentHostEv = bus.received.find((m) => m.method === 'ui.host_event');
  assert.equal(sentHostEv.params.addon_id, 'example.spatial-monitor');
  assert.equal(sentHostEv.params.event, 'panel_opened');

  const stRes = await clientBus.controlStatus();
  assert.equal(stRes.addons[0].state, 'running');
  assert.deepEqual(await clientBus.startAddon('example.spatial-monitor'), { started: true, addon_id: 'example.spatial-monitor' });
  assert.deepEqual(await clientBus.stopAddon('example.spatial-monitor'), { stopped: true, addon_id: 'example.spatial-monitor' });
});

test('AddonBusClient reconnects after bus restart and auto-starts bus only when enabled add-ons exist', async (t) => {
  const bus = await startMockBus(t, (msg) => {
    if (msg.method === 'hello') {
      return { id: msg.id, result: { protocol: 2, nonce: msg.params.nonce, host_version: '0.35.0', ui_host: true } };
    }
    return { id: msg.id, result: {} };
  });

  const env = { ...process.env, ENTOMATICA_HOME: bus.tmp };
  const h = mkClientAndVscode(bus.tmp);
  const clientBus = new AddonBusClient({
    client: h.client,
    vscode: h.vscode,
    env,
    backoffBaseMs: 25,
    backoffMaxMs: 50,
  });
  t.after(() => clientBus.dispose());

  assert.equal(await clientBus.connect({ autoStart: false }), true);
  const hellosBefore = bus.received.filter((m) => m.method === 'hello').length;

  // Drop connection from server side -> client should reconnect automatically.
  for (const s of bus.connections) s.destroy();
  await new Promise((r) => setTimeout(r, 120));
  assert.equal(clientBus.connected, true);
  assert.ok(bus.received.filter((m) => m.method === 'hello').length > hellosBefore);

  // hasEnabledAddons + connectIfEnabled auto-start behavior.
  const emptyHome = fs.mkdtempSync(path.join(os.tmpdir(), 'ento-empty-home-'));
  t.after(() => fs.rmSync(emptyHome, { recursive: true, force: true }));
  fs.mkdirSync(path.join(emptyHome, 'addons'), { recursive: true });
  fs.writeFileSync(path.join(emptyHome, 'addons', 'registry.json'), JSON.stringify({
    v: 2,
    addons: { 'example.spatial-monitor': { id: 'example.spatial-monitor', enabled: false } },
  }));
  assert.equal(hasEnabledAddons({ env: { ENTOMATICA_HOME: emptyHome } }), false);

  const spawned = [];
  const fakeCp = {
    spawn: (cmd, args) => {
      spawned.push([cmd, args]);
      const c = new EventEmitter();
      c.unref = () => {};
      setImmediate(() => c.emit('close', 1));
      return c;
    },
  };
  const b1 = new AddonBusClient({
    client: h.client, vscode: h.vscode, cliPath: () => '/usr/bin/entomatica', cpMod: fakeCp,
    env: { ENTOMATICA_HOME: emptyHome }, autoStartWaitMs: 200, autoStartPollMs: 20,
  });
  t.after(() => b1.dispose());
  assert.equal(await b1.connectIfEnabled(), false);
  assert.equal(spawned.length, 0);

  // Flip enabled: true -> connectIfEnabled should spawn `addons bus`.
  fs.writeFileSync(path.join(emptyHome, 'addons', 'registry.json'), JSON.stringify({
    v: 2,
    addons: { 'example.spatial-monitor': { id: 'example.spatial-monitor', enabled: true } },
  }));
  assert.equal(hasEnabledAddons({ env: { ENTOMATICA_HOME: emptyHome } }), true);
  await b1.connectIfEnabled();
  assert.deepEqual(spawned, [['/usr/bin/entomatica', ['addons', 'bus']]]);
});
