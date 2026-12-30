'use strict';
// Live `entomatica.ui_host` IPC bridge to the Entomatica Add-on Bus v2.
// Connects over Unix domain socket (Linux/macOS) or named pipe (Windows) using strict NDJSON,
// dispatches live `ui_dispatch` notifications into VS Code, and forwards panel/slot `ui.host_event`
// user interactions and `control.*` supervisor RPCs back to the bus.
// Zero external dependencies (Node built-ins only). Licensed GPL-3.0-only.

const cp = require('node:child_process');
const crypto = require('node:crypto');
const fs = require('node:fs');
const net = require('node:net');
const os = require('node:os');
const path = require('node:path');
const { cliEnv, inside, isObj, isPosInt, isUncPath, parseJson, pipeJsonLines, samePath, setTimer } = require('./host-util');

const PROTOCOL = 2;
const UI_HOST_ID = 'entomatica.ui_host';
const MAX_BUS_FRAME_BYTES = 262_144;
const DEFAULT_HELLO_TIMEOUT_MS = 5_000;
const DEFAULT_RPC_TIMEOUT_MS = 15_000;
const DEFAULT_BACKOFF_BASE_MS = 500;
const DEFAULT_BACKOFF_MAX_MS = 15_000;
const AUTO_START_WAIT_MS = 4_000;
const AUTO_START_POLL_MS = 150;
const SAFE_SESSION_ID_RE = /^[a-zA-Z0-9._:-]{1,128}$/;
const BOARD_ID_RE = /^[0-9a-f]{32}$/;
const VALID_ADDON_ID_RE = /^[a-z][a-z0-9-]*(?:\.[a-z][a-z0-9-]*)+$/;
const LOCAL_WEB_URL_RE = /^http:\/\/(?:127\.0\.0\.1|localhost):\d{1,5}(?:\/[^\x00-\x1f\x7f\s]*)?$/i;

const KIND_TO_MOUNT = Object.freeze({
  pill: 'bar.pill',
  badge: 'card.badge',
  advisor: 'composer.advisor',
  button: 'composer.action',
  section: 'settings.section',
});

const STOPPED_STATES = new Set(['stopped', 'faulted', 'disabled', 'revoked', 'uninstalled', 'installed']);

function addonsHomeDir(env = process.env, homedirFn = os.homedir) {
  const envHome = env && typeof env.ENTOMATICA_HOME === 'string' ? env.ENTOMATICA_HOME.trim() : '';
  if (envHome) return path.isAbsolute(envHome) ? envHome : '';
  try {
    const home = homedirFn();
    return home ? path.join(home, '.entomatica') : '';
  } catch {
    return '';
  }
}

function busFilePath(env = process.env, homedirFn = os.homedir) {
  const home = addonsHomeDir(env, homedirFn);
  return home ? path.join(home, 'addons', 'bus.json') : '';
}

function registryFilePath(env = process.env, homedirFn = os.homedir) {
  const home = addonsHomeDir(env, homedirFn);
  return home ? path.join(home, 'addons', 'registry.json') : '';
}

function readJsonNoSymlink(filePath, fsMod = fs) {
  if (!filePath) return null;
  try {
    if (fsMod.lstatSync(filePath).isSymbolicLink()) return null;
    const raw = fsMod.readFileSync(filePath, 'utf8');
    return parseJson(raw, null);
  } catch {
    return null;
  }
}

function readBusInfo({ env = process.env, fsMod = fs, platform = process.platform, homedirFn = os.homedir } = {}) {
  const file = busFilePath(env, homedirFn);
  const info = readJsonNoSymlink(file, fsMod);
  if (!isObj(info)) return null;
  if (info.v !== PROTOCOL) return null;
  if (typeof info.endpoint !== 'string' || !info.endpoint.trim()) return null;
  if (typeof info.token !== 'string' || !info.token.trim()) return null;
  if (!Number.isInteger(info.pid) || info.pid <= 1) return null;
  if (platform !== 'win32' && info.endpoint.startsWith('/')) {
    try {
      if (!fsMod.existsSync(info.endpoint)) return null;
    } catch {
      return null;
    }
  }
  return {
    v: info.v,
    endpoint: info.endpoint,
    pid: info.pid,
    process_start: info.process_start,
    token: info.token,
  };
}

function hasEnabledAddons({ env = process.env, fsMod = fs, homedirFn = os.homedir } = {}) {
  const reg = readJsonNoSymlink(registryFilePath(env, homedirFn), fsMod);
  if (!isObj(reg) || !isObj(reg.addons)) return false;
  return Object.values(reg.addons).some((entry) => isObj(entry) && entry.enabled === true);
}

function socketAddress(endpoint, platform = process.platform) {
  if (typeof endpoint !== 'string' || !endpoint) return '';
  if (platform === 'win32') {
    return endpoint.startsWith('\\\\.\\pipe\\') ? endpoint : `\\\\.\\pipe\\${endpoint}`;
  }
  return endpoint;
}

function boardPathById(boardId, { env = process.env, fsMod = fs, homedirFn = os.homedir } = {}) {
  if (typeof boardId !== 'string' || !BOARD_ID_RE.test(boardId)) return undefined;
  const home = addonsHomeDir(env, homedirFn);
  if (!home) return undefined;
  const file = path.join(home, 'boards', boardId);
  try {
    if (fsMod.lstatSync(file).isSymbolicLink()) return undefined;
    const target = fsMod.readFileSync(file, 'utf8').trim().replace(/^\\\\\?\\/, '');
    return target || undefined;
  } catch {
    return undefined;
  }
}

function validateHttpUrl(raw) {
  if (typeof raw !== 'string') return null;
  const trimmed = raw.trim();
  if (!trimmed || trimmed.length > 2048 || /[\x00-\x1f\x7f]/.test(trimmed)) return null;
  let parsed;
  try {
    parsed = new URL(trimmed);
  } catch {
    return null;
  }
  if (parsed.protocol !== 'http:' && parsed.protocol !== 'https:') return null;
  if (parsed.username || parsed.password) return null;
  return parsed.toString();
}

function expandHomePath(raw, homedirFn = os.homedir) {
  if (typeof raw !== 'string') return '';
  if (raw === '~') return homedirFn();
  if (raw.startsWith('~/') || raw.startsWith('~\\')) {
    return path.join(homedirFn(), raw.slice(2));
  }
  return raw;
}

function sanitizeLocalWebUrl(raw) {
  if (typeof raw !== 'string') return undefined;
  const trimmed = raw.trim();
  return LOCAL_WEB_URL_RE.test(trimmed) ? trimmed : undefined;
}

class AddonBusClient {
  constructor(opts = {}) {
    this.client = opts.client;
    this.vscode = opts.vscode;
    this.cliPath = typeof opts.cliPath === 'function' ? opts.cliPath : () => '';
    this.netMod = opts.netMod || net;
    this.fsMod = opts.fsMod || fs;
    this.cpMod = opts.cpMod || cp;
    this.platform = opts.platform || process.platform;
    this.env = opts.env || process.env;
    this.homedirFn = opts.homedirFn || os.homedir;
    this.addonsMod = opts.addonsMod || null;
    this.backoffBaseMs = Number.isInteger(opts.backoffBaseMs) && opts.backoffBaseMs > 0 ? opts.backoffBaseMs : DEFAULT_BACKOFF_BASE_MS;
    this.backoffMaxMs = Number.isInteger(opts.backoffMaxMs) && opts.backoffMaxMs > 0 ? opts.backoffMaxMs : DEFAULT_BACKOFF_MAX_MS;
    this.rpcTimeoutMs = Number.isInteger(opts.rpcTimeoutMs) && opts.rpcTimeoutMs > 0 ? opts.rpcTimeoutMs : DEFAULT_RPC_TIMEOUT_MS;
    this.helloTimeoutMs = Number.isInteger(opts.helloTimeoutMs) && opts.helloTimeoutMs > 0 ? opts.helloTimeoutMs : DEFAULT_HELLO_TIMEOUT_MS;
    this.autoStartWaitMs = Number.isInteger(opts.autoStartWaitMs) && opts.autoStartWaitMs > 0 ? opts.autoStartWaitMs : AUTO_START_WAIT_MS;
    this.autoStartPollMs = Number.isInteger(opts.autoStartPollMs) && opts.autoStartPollMs > 0 ? opts.autoStartPollMs : AUTO_START_POLL_MS;

    this.socket = null;
    this.unpipe = null;
    this._connected = false;
    this.connecting = null;
    this.spawningBus = null;
    this.disposed = false;
    this.wantConnected = false;
    this.reconnectTimer = null;
    this.reconnectAttempt = 0;
    this.nextSeq = 1;
    this.pending = new Map();
    this.slotMap = new Map();
    this.liveStatus = new Map();
    this.hostVersion = '';
  }

  _addons() {
    if (!this.addonsMod) this.addonsMod = require('./addons.js');
    return this.addonsMod;
  }

  get connected() {
    return this._connected && !this.disposed && !!this.socket && !this.socket.destroyed;
  }

  _readInfo() {
    return readBusInfo({ env: this.env, fsMod: this.fsMod, platform: this.platform, homedirFn: this.homedirFn });
  }

  _log(msg) {
    try {
      if (typeof this.client?.panelLog === 'function') {
        this.client.panelLog('addons', 'Entomatica: Add-ons', `[bus] ${msg}`);
      }
    } catch { /* ignore */ }
  }

  async connectIfEnabled() {
    if (this.disposed) return false;
    const enabled = hasEnabledAddons({ env: this.env, fsMod: this.fsMod, homedirFn: this.homedirFn });
    const existing = this._readInfo();
    if (!enabled && !existing) return false;
    return this.connect({ autoStart: enabled });
  }

  async ensureConnected({ autoStart = true } = {}) {
    if (this.disposed) return false;
    if (this.connected) return true;
    return this.connect({ autoStart });
  }

  async connect({ autoStart = false } = {}) {
    if (this.disposed) return false;
    if (this.connected) return true;
    this.wantConnected = true;
    if (this.connecting) {
      if (!autoStart && this.spawningBus && !this._readInfo()) return false;
      return this.connecting;
    }

    this.connecting = (async () => {
      try {
        clearTimeout(this.reconnectTimer);
        this.reconnectTimer = null;

        let info = this._readInfo();
        if (!info && autoStart) {
          info = await this._spawnBusAndWait();
        }
        if (!info || this.disposed) {
          if (this.wantConnected && !this.disposed) this._scheduleReconnect(false);
          return false;
        }

        try {
          await this._openAndHandshake(info);
          this.reconnectAttempt = 0;
          return true;
        } catch (err) {
          // Stale bus.json (dead process or refused socket): optionally auto-start once and retry.
          if (autoStart && !this.disposed) {
            const spawned = await this._spawnBusAndWait();
            if (spawned && !this.disposed) {
              try {
                await this._openAndHandshake(spawned);
                this.reconnectAttempt = 0;
                return true;
              } catch (err2) {
                this._log(`connect retry failed: ${err2?.message || err2}`);
              }
            }
          } else {
            this._log(`connect failed: ${err?.message || err}`);
          }
          if (this.wantConnected && !this.disposed) this._scheduleReconnect(false);
          return false;
        }
      } finally {
        this.connecting = null;
      }
    })();

    return this.connecting;
  }

  async _spawnBusAndWait() {
    if (this.disposed) return null;
    if (this.spawningBus) return this.spawningBus;

    this.spawningBus = (async () => {
      const cli = this.cliPath();
      if (!cli) return null;
      let exitedEarly = false;
      try {
        const child = this.cpMod.spawn(cli, ['addons', 'bus'], {
          detached: true,
          stdio: 'ignore',
          windowsHide: true,
          env: cliEnv(this.env),
        });
        child?.on?.('error', () => { exitedEarly = true; });
        child?.on?.('close', () => { exitedEarly = true; });
        child?.on?.('exit', () => { exitedEarly = true; });
        child?.unref?.();
      } catch (err) {
        this._log(`could not spawn addons bus: ${err?.message || err}`);
        return null;
      }

      const deadline = Date.now() + this.autoStartWaitMs;
      while (!this.disposed && !exitedEarly && Date.now() < deadline) {
        const info = this._readInfo();
        if (info) return info;
        await new Promise((resolve) => setTimer(resolve, this.autoStartPollMs));
      }
      return this._readInfo();
    })().finally(() => {
      this.spawningBus = null;
    });

    return this.spawningBus;
  }

  _openAndHandshake(info) {
    return new Promise((resolve, reject) => {
      const addr = socketAddress(info.endpoint, this.platform);
      if (!addr) return reject(new Error('Invalid bus endpoint'));

      let settled = false;
      let sock;
      try {
        sock = this.netMod.createConnection(addr);
        sock?.unref?.();
      } catch (err) {
        return reject(err);
      }

      const failBeforeReady = (err) => {
        if (settled) return;
        settled = true;
        clearTimeout(timer);
        if (unpipe) { try { unpipe(); } catch { /* ignore */ } }
        try { sock.destroy(); } catch { /* ignore */ }
        reject(err instanceof Error ? err : new Error(String(err)));
      };

      const nonce = crypto.randomBytes(16).toString('hex');
      const helloId = `h${this.nextSeq++}`;
      const timer = setTimer(() => failBeforeReady(new Error('Add-on bus hello timed out')), this.helloTimeoutMs);

      let unpipe = null;

      const onHelloFrame = (msg) => {
        if (!settled && msg && msg.id === helloId) {
          clearTimeout(timer);
          if (msg.error) {
            const detail = msg.error.detail || msg.error.message || msg.error.code || 'hello rejected';
            return failBeforeReady(new Error(`Add-on bus hello failed: ${detail}`));
          }
          const res = msg.result;
          if (!isObj(res) || res.protocol !== PROTOCOL || (res.nonce !== undefined && res.nonce !== nonce)) {
            return failBeforeReady(new Error('Invalid add-on bus hello reply'));
          }
          settled = true;
          this.socket = sock;
          this.unpipe = unpipe;
          this._connected = true;
          this.hostVersion = typeof res.host_version === 'string' ? res.host_version : '';
          this.slotMap.clear();
          resolve(res);
          return;
        }
        // Any frame arriving after hello (or interleaved notifications during handshake) goes to normal handler.
        this._handleFrame(msg);
      };

      unpipe = pipeJsonLines(
        sock,
        onHelloFrame,
        (err) => {
          this._log(`bus frame error: ${err?.message || err}`);
        },
        MAX_BUS_FRAME_BYTES,
      );

      sock.on('error', (err) => {
        if (!settled) return failBeforeReady(err);
        this._log(`bus socket error: ${err?.message || err}`);
      });

      sock.on('close', () => {
        if (!settled) return failBeforeReady(new Error('Add-on bus closed before hello completed'));
        this._onDisconnected(sock);
      });

      sock.on('connect', () => {
        if (settled || this.disposed) return;
        const frame = JSON.stringify({
          id: helloId,
          method: 'hello',
          params: {
            protocol: PROTOCOL,
            token: info.token,
            addon_id: UI_HOST_ID,
            role: 'ui_host',
            version: '1',
            nonce,
          },
        }) + '\n';
        try {
          sock.write(frame);
        } catch (err) {
          failBeforeReady(err);
        }
      });
    });
  }

  _onDisconnected(sock) {
    if (this.socket !== sock) return;
    this._connected = false;
    this.socket = null;
    if (this.unpipe) {
      try { this.unpipe(); } catch { /* ignore */ }
      this.unpipe = null;
    }
    for (const [id, entry] of this.pending.entries()) {
      clearTimeout(entry.timer);
      entry.reject(new Error('Add-on bus disconnected'));
      this.pending.delete(id);
    }
    if (!this.disposed && this.wantConnected) {
      this._scheduleReconnect(false);
    }
  }

  _scheduleReconnect(autoStart = false) {
    if (this.disposed || this.reconnectTimer || !this.wantConnected) return;
    const delay = Math.min(this.backoffMaxMs, this.backoffBaseMs * Math.pow(2, Math.min(this.reconnectAttempt, 6)));
    this.reconnectAttempt += 1;
    this.reconnectTimer = setTimer(() => {
      this.reconnectTimer = null;
      if (this.disposed || !this.wantConnected || this.connected) return;
      this.connect({ autoStart }).catch(() => {});
    }, delay);
  }

  disconnect() {
    this.wantConnected = false;
    clearTimeout(this.reconnectTimer);
    this.reconnectTimer = null;
    this._connected = false;
    const sock = this.socket;
    this.socket = null;
    if (this.unpipe) {
      try { this.unpipe(); } catch { /* ignore */ }
      this.unpipe = null;
    }
    if (sock) {
      try { sock.destroy(); } catch { /* ignore */ }
    }
    for (const [id, entry] of this.pending.entries()) {
      clearTimeout(entry.timer);
      entry.reject(new Error('Add-on bus disconnected'));
      this.pending.delete(id);
    }
  }

  dispose() {
    this.disposed = true;
    this.disconnect();
    this.slotMap.clear();
    this.liveStatus.clear();
  }

  rpc(method, params = {}, timeoutMs = this.rpcTimeoutMs) {
    if (!this.connected) {
      return Promise.reject(new Error('Add-on bus is not connected'));
    }
    const id = `r${this.nextSeq++}`;
    const line = JSON.stringify({ id, method, params: isObj(params) ? params : {} }) + '\n';
    if (Buffer.byteLength(line, 'utf8') > MAX_BUS_FRAME_BYTES) {
      return Promise.reject(new Error(`RPC '${method}' exceeds ${MAX_BUS_FRAME_BYTES} byte bus frame limit`));
    }
    return new Promise((resolve, reject) => {
      const timer = setTimer(() => {
        if (!this.pending.has(id)) return;
        this.pending.delete(id);
        reject(new Error(`Add-on bus RPC '${method}' timed out`));
      }, timeoutMs);
      this.pending.set(id, { resolve, reject, timer });
      try {
        this.socket.write(line);
      } catch (err) {
        clearTimeout(timer);
        this.pending.delete(id);
        reject(err);
      }
    });
  }

  async sendHostEvent({ addonId, source, panelId, slotId, event, payload }) {
    if (typeof addonId !== 'string' || !VALID_ADDON_ID_RE.test(addonId)) return null;
    if (!this.connected) {
      const ok = await this.connect({ autoStart: false }).catch(() => false);
      if (!ok) return null;
    }
    const params = {
      addon_id: addonId,
      source: source === 'slot' ? 'slot' : 'panel',
      panel_id: typeof panelId === 'string' && panelId ? panelId : null,
      slot_id: typeof slotId === 'string' && slotId ? slotId : null,
      event: String(event || ''),
      payload: isObj(payload) ? payload : {},
    };
    return this.rpc('ui.host_event', params);
  }

  async controlStatus(addonId) {
    if (!this.connected) return null;
    return this.rpc('control.status', addonId ? { addon_id: addonId } : {});
  }

  async startAddon(addonId) {
    const ok = await this.ensureConnected({ autoStart: true });
    if (!ok) throw new Error('Could not connect to the Entomatica Add-on Bus.');
    return this.rpc('control.start_addon', { addon_id: addonId });
  }

  async stopAddon(addonId) {
    if (!this.connected) {
      const ok = await this.connect({ autoStart: false });
      if (!ok) return null;
    }
    return this.rpc('control.stop_addon', { addon_id: addonId });
  }

  async reloadGrants(addonId, reason = 'updated') {
    if (!this.connected) return null;
    return this.rpc('control.reload_grants', { addon_id: addonId, reason });
  }

  getLiveStatus(addonId) {
    return this.liveStatus.get(addonId);
  }

  getAllLiveStatus() {
    return Object.fromEntries(this.liveStatus.entries());
  }

  getSlots() {
    return [...this.slotMap.values()];
  }

  _handleFrame(msg) {
    if (!isObj(msg)) return;
    // RPC reply
    if (msg.id !== undefined && msg.id !== null && typeof msg.method !== 'string') {
      const entry = this.pending.get(String(msg.id));
      if (!entry) return;
      this.pending.delete(String(msg.id));
      clearTimeout(entry.timer);
      if (msg.error) {
        const detail = msg.error.detail || msg.error.message || msg.error.code || 'bus error';
        const err = new Error(String(detail));
        err.code = msg.error.code;
        err.retryable = msg.error.retryable === true;
        entry.reject(err);
      } else {
        entry.resolve(msg.result);
      }
      return;
    }

    const method = typeof msg.method === 'string' ? msg.method : '';
    const params = isObj(msg.params) ? msg.params : msg;
    if (method === 'ui_dispatch' || method === 'ui.dispatch') {
      Promise.resolve(this._handleUiDispatch(params)).catch((err) => {
        this._log(`ui_dispatch error: ${err?.message || err}`);
      });
      return;
    }
    if (method === 'addon.status' || method === 'surface.announced') {
      this._handleAddonStatus(params);
    }
  }

  async _handleUiDispatch(params) {
    if (!isObj(params)) return;
    const op = typeof params.op === 'string' ? params.op : (typeof params.type === 'string' ? params.type : '');
    switch (op) {
      case 'ui.slot.update':
        return this._handleSlotUpdate(params);
      case 'ui.panel.post':
        return this._handlePanelPost(params);
      case 'focus.session':
        return this._handleFocusSession(params);
      case 'focus.file':
        return this._handleFocusFile(params);
      case 'open.url':
        return this._handleOpenUrl(params);
      case 'advice.publish':
        return this._handleAdvicePublish(params);
      case 'plan.propose':
        return this._handlePlanPropose(params);
      case 'addon.status':
      case 'surface.announced':
        return this._handleAddonStatus(params);
      default:
        return undefined;
    }
  }

  _handleSlotUpdate(params) {
    const addonId = params.addon_id ?? params.addonId;
    const slotId = params.slot_id ?? params.slotId;
    if (typeof addonId !== 'string' || !VALID_ADDON_ID_RE.test(addonId) || typeof slotId !== 'string' || !slotId) return;

    const rawTaskId = params.task_id ?? params.taskId;
    const taskId = rawTaskId !== undefined && rawTaskId !== null && rawTaskId !== '' ? String(rawTaskId).trim() : '';

    if (params.descriptor === null || params.descriptor === undefined) {
      if (taskId) {
        this.slotMap.delete(`${addonId}\0${slotId}\0${taskId}`);
      } else {
        const prefix = `${addonId}\0${slotId}\0`;
        for (const k of [...this.slotMap.keys()]) {
          if (k.startsWith(prefix)) this.slotMap.delete(k);
        }
      }
      this._flushSlots();
      return;
    }

    const mount = typeof params.mount === 'string' && params.mount
      ? params.mount
      : KIND_TO_MOUNT[params.descriptor?.kind];
    if (!mount) return;

    const candidate = {
      addonId,
      slotId,
      mount,
      descriptor: params.descriptor,
      ...(taskId ? { taskId } : {}),
    };
    const [safe] = this._addons().sanitizeSlotUpdates([candidate]);
    if (!safe) return;

    this.slotMap.set(`${safe.addonId}\0${safe.slotId}\0${safe.taskId || ''}`, safe);
    this._flushSlots();
  }

  _flushSlots() {
    if (typeof this.client?.postAddonSlots === 'function') {
      this.client.postAddonSlots([...this.slotMap.values()]);
    }
  }

  _handlePanelPost(params) {
    const addonId = params.addon_id ?? params.addonId;
    const panelId = params.panel_id ?? params.panelId;
    const message = params.message !== undefined ? params.message : params.payload;
    if (typeof addonId !== 'string' || !VALID_ADDON_ID_RE.test(addonId)) return;
    if (!isObj(message)) return;
    const safeMsg = this._addons().sanitizePanelPayload(message);
    if (!safeMsg) return;
    if (typeof this.client?.postToAddonPanel === 'function') {
      this.client.postToAddonPanel(addonId, typeof panelId === 'string' && panelId ? panelId : undefined, safeMsg);
    }
  }

  _boardMatchesCurrent(boardId) {
    if (!boardId) return true;
    const root = typeof this.client?.root === 'function' ? this.client.root() : undefined;
    if (!root) return false;
    const target = boardPathById(boardId, { env: this.env, fsMod: this.fsMod, homedirFn: this.homedirFn });
    if (!target) return true;
    return samePath(root, target, this.platform === 'win32');
  }

  async _handleFocusSession(params) {
    const rawTaskId = Number(params.task_id ?? params.taskId);
    const taskId = isPosInt(rawTaskId) ? rawTaskId : undefined;
    const boardId = typeof params.board_id === 'string' ? params.board_id : undefined;
    const provider = typeof params.provider === 'string' ? params.provider : '';
    const sessionId = typeof params.session_id === 'string' ? params.session_id : (typeof params.session === 'string' ? params.session : '');

    if (taskId && this._boardMatchesCurrent(boardId) && typeof this.client?.showTask === 'function') {
      const known = typeof this.client?.task === 'function' ? this.client.task(taskId) : true;
      if (known) {
        await this.client.showTask(taskId);
        return;
      }
    }

    // Closed Codex app-server threads can be focused directly via Codex's local route URI.
    if (provider === 'codex' && SAFE_SESSION_ID_RE.test(sessionId) && this.vscode?.env?.openExternal && this.vscode?.Uri?.parse) {
      const uri = this.vscode.Uri.parse(`openai-codex://route/local/${encodeURIComponent(sessionId)}`);
      await this.vscode.env.openExternal(uri);
      return;
    }

    if (taskId && typeof this.client?.showTask === 'function') {
      await this.client.showTask(taskId);
    }
  }

  async _handleFocusFile(params) {
    const rawTaskId = Number(params.task_id ?? params.taskId);
    const taskId = isPosInt(rawTaskId) ? rawTaskId : undefined;
    const boardId = typeof params.board_id === 'string' ? params.board_id : undefined;
    const relOrAbs = typeof params.path === 'string' ? params.path : '';
    const resolvedParam = typeof params.resolved_path === 'string' ? params.resolved_path : '';
    const outsideWorktree = params.outside_worktree === true;
    const wantDiff = params.mode === 'diff' || params.diff === true;
    const line = isPosInt(Number(params.line)) ? Number(params.line) : undefined;
    const column = isPosInt(Number(params.column)) ? Number(params.column) : 1;

    if (!relOrAbs && !resolvedParam) return;
    if (/[\x00-\x1f\x7f]/.test(relOrAbs) || /[\x00-\x1f\x7f]/.test(resolvedParam)) return;
    if (isUncPath(relOrAbs) || isUncPath(resolvedParam)) return;

    if (wantDiff && taskId && !outsideWorktree && relOrAbs && this._boardMatchesCurrent(boardId) && typeof this.client?.reviewDiff === 'function') {
      await this.client.reviewDiff(taskId, { path: relOrAbs });
      return;
    }

    let fullPath = '';
    if (outsideWorktree) {
      const candidate = resolvedParam || expandHomePath(relOrAbs, this.homedirFn);
      if (!candidate || !path.isAbsolute(candidate) || isUncPath(candidate)) return;
      fullPath = path.resolve(candidate);
    } else {
      const boardRoot = (boardId && boardPathById(boardId, { env: this.env, fsMod: this.fsMod, homedirFn: this.homedirFn }))
        || (typeof this.client?.root === 'function' ? this.client.root() : '');
      let base = boardRoot;
      if (taskId && boardRoot) {
        const task = typeof this.client?.task === 'function' ? this.client.task(taskId) : null;
        if (task?.isolated) {
          const wt = path.join(boardRoot, '.entomatica', 'worktrees', String(taskId));
          if (this.fsMod.existsSync(wt)) base = wt;
        }
      }
      if (resolvedParam && path.isAbsolute(resolvedParam) && !isUncPath(resolvedParam)) {
        const resolved = path.resolve(resolvedParam);
        if (base && !inside(base, resolved, false) && (!boardRoot || !inside(boardRoot, resolved, false))) return;
        fullPath = resolved;
      } else {
        if (!base || !relOrAbs || path.isAbsolute(relOrAbs)) return;
        const resolved = path.resolve(base, relOrAbs);
        if (!inside(base, resolved, false)) return;
        fullPath = resolved;
      }
    }

    try {
      if (this.fsMod.lstatSync(fullPath).isSymbolicLink()) return;
    } catch {
      // Allow opening virtual/not-yet-flushed check to fail cleanly in openTextDocument if absent.
    }

    if (!this.vscode?.workspace?.openTextDocument || !this.vscode?.window?.showTextDocument || !this.vscode?.Uri?.file) return;
    const doc = await this.vscode.workspace.openTextDocument(this.vscode.Uri.file(fullPath));
    const opts = { preview: true };
    if (line !== undefined && this.vscode.Position && this.vscode.Range) {
      const pos = new this.vscode.Position(Math.max(0, line - 1), Math.max(0, column - 1));
      opts.selection = new this.vscode.Range(pos, pos);
    }
    await this.vscode.window.showTextDocument(doc, opts);
  }

  async _handleOpenUrl(params) {
    const addonId = typeof params.addon_id === 'string' ? params.addon_id : 'add-on';
    const url = validateHttpUrl(params.url);
    if (!url) return;
    if (!this.vscode?.window?.showInformationMessage || !this.vscode?.env?.openExternal || !this.vscode?.Uri?.parse) return;
    const answer = await this.vscode.window.showInformationMessage(
      `Open ${url}?`,
      { modal: true, detail: `Add-on ${addonId} requested to open this external URL in your browser.` },
      'Open',
    );
    if (answer !== 'Open') return;
    await this.vscode.env.openExternal(this.vscode.Uri.parse(url));
  }

  _handleAdvicePublish(params) {
    const addonId = params.addon_id ?? params.addonId;
    if (typeof addonId !== 'string' || !VALID_ADDON_ID_RE.test(addonId)) return;
    const decision = isObj(params.decision) ? params.decision : (isObj(params.advice) ? params.advice : null);
    if (!decision) return;

    const target = params.target;
    const targetTaskId = isObj(target) && isPosInt(Number(target.task_id)) ? String(target.task_id) : '';
    const isComposer = target === 'composer' || (!target && !targetTaskId);

    // If advice carries standard advisor descriptor fields, project it cleanly into composer.advisor.
    if (isComposer && typeof decision.status === 'string' && typeof decision.headline === 'string') {
      const desc = {
        kind: 'advisor',
        status: decision.status,
        headline: decision.headline,
        ...(typeof decision.tone === 'string' ? { tone: decision.tone } : {}),
        ...(Array.isArray(decision.rows) ? { rows: decision.rows } : {}),
        ...(Array.isArray(decision.actions) ? { actions: decision.actions } : {}),
      };
      this._handleSlotUpdate({
        addon_id: addonId,
        slot_id: 'advice',
        mount: 'composer.advisor',
        descriptor: desc,
      });
    }

    if (typeof this.client?.post === 'function') {
      this.client.post({
        type: 'addonAdvice',
        addonId,
        boardId: typeof params.board_id === 'string' ? params.board_id : undefined,
        requestId: typeof params.request_id === 'string' ? params.request_id : undefined,
        target: target ?? 'composer',
        decision: this._addons().sanitizePanelPayload(decision),
      });
    }
  }

  _handlePlanPropose(params) {
    const addonId = params.addon_id ?? params.addonId;
    if (typeof addonId !== 'string' || !VALID_ADDON_ID_RE.test(addonId)) return;
    const planV2 = isObj(params.plan_v2) ? params.plan_v2 : (isObj(params.plan) ? params.plan : null);
    if (!planV2) return;

    const proposal = {
      type: 'addonPlanProposal',
      addonId,
      boardId: typeof params.board_id === 'string' ? params.board_id : undefined,
      requestId: typeof params.request_id === 'string' ? params.request_id : undefined,
      draftRev: Number.isSafeInteger(params.draft_rev) ? params.draft_rev : undefined,
      title: typeof params.title === 'string' ? params.title.slice(0, 120) : undefined,
      planV2: this._addons().sanitizePanelPayload(planV2),
      rationale: isObj(params.rationale_sidecar) ? this._addons().sanitizePanelPayload(params.rationale_sidecar) : undefined,
      draftOnly: true,
    };
    if (Array.isArray(this.client?.addonPlanProposals)) {
      this.client.addonPlanProposals.push(proposal);
      if (this.client.addonPlanProposals.length > 10) this.client.addonPlanProposals.shift();
    }
    if (typeof this.client?.post === 'function') {
      this.client.post(proposal);
    }
  }

  _handleAddonStatus(params) {
    if (!isObj(params)) return;
    const src = isObj(params.status) ? params.status : params;
    const addonId = params.addon_id ?? params.id ?? src.addon_id ?? src.id;
    if (typeof addonId !== 'string' || !VALID_ADDON_ID_RE.test(addonId)) return;

    const prev = this.liveStatus.get(addonId) || {};
    const hasWebUrl = Object.hasOwn(src, 'web_url') || Object.hasOwn(params, 'web_url');
    const rawWebUrl = Object.hasOwn(src, 'web_url') ? src.web_url : params.web_url;
    const webUrl = hasWebUrl
      ? (rawWebUrl === null ? undefined : sanitizeLocalWebUrl(rawWebUrl))
      : prev.web_url;
    const next = {
      ...prev,
      id: addonId,
      ...(typeof src.name === 'string' ? { name: src.name } : {}),
      ...(typeof src.version === 'string' ? { version: src.version } : {}),
      ...(typeof src.mode === 'string' ? { mode: src.mode } : {}),
      ...(typeof src.state === 'string' ? { state: src.state } : {}),
      ...(typeof src.enabled === 'boolean' ? { enabled: src.enabled } : {}),
      ...(typeof src.auto_start === 'boolean' ? { auto_start: src.auto_start } : {}),
      ...(typeof src.linked === 'boolean' ? { linked: src.linked } : {}),
      ...(typeof src.unsigned === 'boolean' ? { unsigned: src.unsigned } : {}),
      ...(typeof src.running === 'boolean' ? { running: src.running } : {}),
      ...(typeof src.connected === 'boolean' ? { connected: src.connected } : {}),
      ...(Number.isFinite(src.pid) ? { pid: src.pid } : {}),
      ...(Number.isFinite(src.restarts) ? { restarts: src.restarts } : {}),
      ...(Number.isFinite(src.lag) ? { lag: src.lag } : {}),
      ...(Number.isFinite(src.gaps) ? { gaps: src.gaps } : {}),
      ...(Number.isFinite(src.dropped) ? { dropped: src.dropped } : {}),
      ...(typeof src.last_stop === 'string' ? { last_stop: src.last_stop } : {}),
      ...(typeof src.last_error === 'string' ? { last_error: src.last_error } : {}),
      ...(Array.isArray(src.granted) ? { granted: src.granted } : {}),
      ...(Array.isArray(src.requires) ? { requires: src.requires } : {}),
      ...(Array.isArray(src.optional) ? { optional: src.optional } : {}),
      ...(src.board_scope !== undefined ? { board_scope: src.board_scope } : {}),
      ...(typeof src.retention === 'string' ? { retention: src.retention } : {}),
      ...(Array.isArray(src.panels) ? { panels: src.panels } : {}),
      ...(Array.isArray(src.slots) ? { slots: src.slots } : {}),
      ...(webUrl !== undefined ? { web_url: webUrl } : {}),
    };
    if (webUrl === undefined) delete next.web_url;
    this.liveStatus.set(addonId, next);

    // Clear stale UI slots when an add-on stops or faults.
    const isStopped = (typeof next.state === 'string' && STOPPED_STATES.has(next.state))
      || (next.running === false && next.connected === false);
    if (isStopped) {
      let removed = false;
      const prefix = `${addonId}\0`;
      for (const k of [...this.slotMap.keys()]) {
        if (k.startsWith(prefix)) {
          this.slotMap.delete(k);
          removed = true;
        }
      }
      if (removed) this._flushSlots();
    }

    if (typeof this.client?.post === 'function') {
      const sanitized = this._addons().sanitizeAddon(next);
      if (sanitized) this.client.post({ type: 'addonStatus', status: sanitized });
    }
  }
}

module.exports = {
  AddonBusClient,
  PROTOCOL,
  UI_HOST_ID,
  MAX_BUS_FRAME_BYTES,
  addonsHomeDir,
  busFilePath,
  registryFilePath,
  readBusInfo,
  hasEnabledAddons,
  socketAddress,
  boardPathById,
  validateHttpUrl,
  sanitizeLocalWebUrl,
};
