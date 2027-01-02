'use strict';
// Entomatica for VS Code. A sidebar board over the standalone `entomatica` command.
// The command owns every task and session; this host runs `entomatica follow`, forwards events,
// executes explicit user subcommands, and opens each task in its terminal or provider panel.
// Licensed GPL-3.0-only.

const vscode = require('vscode');
const crypto = require('crypto');
const fs = require('fs');
const path = require('path');
const speech = require('./speech.js');
const agy = require('./antigravity.js');
const { CardTerminalHost, readSettings: cardTerminalSettings } = require('./card-terminal.js');
const { createReviewEditor, COMMANDS: REVIEW_COMMANDS } = require('./review-editor.js');
const { NotificationRingBuffer } = require('./media/board/notifications.js');
const grokPanel = require('./grok-panel.js');
const { AddonBusClient } = require('./addons-bus.js');
const { atLeast, isChildDone, isObj, parseJson, reason, relaySetting, setTimer, terminalClearEnv } = require('./host-util.js');
const {
  ATTACH_MAX_BYTES, BASE_SCHEME, CODEX_KEY, CODEX_SEC, DEFER_WHEN_HIDDEN, HORIZON_SETTING,
  LIM, MS, PARTS, POLICY_PREF_MAP, POST_COALESCE_MS, PR_REFRESH_SETTING, PROVIDERS, RE,
  SETTINGS_FOR, SETTINGS_PAGES, TRANSCRIPT_SCHEME, VER, VIEW, WRAPPER_KEY, WRAPPER_SEC,
  checkList, cleanAgyOrchestrator, createRuntime, decodeAttachment, exec, horizonResumeCmd,
  laneOf, noticeOf, policyPrefArgs, positive, safeAttachName, short, sinkVisible,
  splitCommand, taskList, transcriptOf, versionIn, which, bundledCodex,
} = require('./host/helpers.js');
const { createFeedMethods } = require('./host/feed.js');
const { createBoardHtmlMethods } = require('./host/board-html.js');
const { createPrsScheduleMethods } = require('./host/prs-schedule.js');
const { createFinishMethods } = require('./host/finish.js');
const { createSessionsMethods } = require('./host/sessions.js');
const { createProvidersMethods } = require('./host/providers.js');
const { createUsageAccountsMethods } = require('./host/usage-accounts.js');
const { createPlansMethods } = require('./host/plans.js');
const { createHorizonSpeechMethods } = require('./host/horizon-speech.js');

const rt = createRuntime({ vscode, defaultRoot: __dirname, gradePart: 'msg.grade' });
const { bundledCliPath, clearCliCache, cliPath, destroyAgyAgent, tabColumn } = rt;

// ---- Extension host client ----------------------------------------------------------------------

class Client {
  constructor(context) {
    Object.assign(this, {
      context, sinks: new Set(), terminals: new Map(), terminalStarts: new Map(), views: new Set(), channels: new Map(), panelCache: new Map(),
      state: undefined, sent: '', feed: undefined, starting: false, pushed: undefined, noFeed: '',
      retries: 0, refused: 0, reading: false, again: false, ticks: 0, watching: '', detailing: '', processing: '', listing: 0,
      jobs: new Map(), refines: new Map(), refineHeld: [], signIns: new Map(), sides: new Map(), transcripts: new Map(),
      syncing: false, syncActive: null, syncQueue: [], telling: undefined, lookWork: [], partsTold: '', lookBusy: false, prefs_: Promise.resolve(),
      asked: undefined, panel: undefined, ending: new AbortController(), fileRuns: new Set(),
      dictation: undefined, dictationItem: undefined, dictatingShown: false, speechRecorder: undefined,
      agyHost: undefined, agyPanel: undefined, owners: new Map(), panelStarting: new Set(), agyTabs: new Map(), claudeTabs: new WeakMap(),
      swarms: new Map(), foldedWorkers: new Set(), codexGoals: new Map(),
      reconcilingPanels: false, agyReconcileWoke: false, syncingTabs: false, lastAgySyncAt: 0, lastDiscoverCliAt: 0,
      panelAttachUnsupported: false, reloadResumeChecked: false, reloadResumeQueue: null, reloadClaudeTimers: new Map(), reloadResumeStartedAt: Date.now(),
      finishLogs: new Map(), finishingIds: new Set(), gradeSkipped: new Set(), finishing: new Map(), finishQueue: Promise.resolve(), goingOn: new Set(),
      conflictsBusy: false, codexSeen: relaySetting(vscode, CODEX_SEC, CODEX_KEY), codexWriting: false, codexShown: '', grokShown: '', codexDone: '', codexLastWhy: '', codexAttemptedAt: 0, grokKept: '',
      horizonAutoAttempted: new Set(), scheduleTaking: new Set(), runReads: new Map(),
      waiters: new Set(), openTimers: new Set(), newerCheckedAt: 0, newerChecking: false, cliCheckedAt: 0, chatReading: undefined,
      contextShown: new Map(), postThrottle: new Map(), legacyChecking: false, historyCache: new Map(), speechKeepCache: undefined,
      folder: context.extension?.extensionUri?.fsPath || context.extensionUri?.fsPath || '',
      extensionId: context.extension?.id || 'r-spring.entomatica', newerSidebar: '', swapped: false,
      addonPanels: new Map(), addonSlots: [], addonEventLog: [], addonPlanProposals: [],
    });
    this.addonBus = new AddonBusClient({ client: this, vscode, cliPath });
    this.running = String(context.extension?.packageJSON?.version || '') || versionIn(this.folder);
    this.bell = new NotificationRingBuffer({ onChange: () => this.post({ type: 'notifications', items: this.bell.list(), unread: this.bell.unreadCount() }) });
    this.cardTerminals = new CardTerminalHost({
      cliPath: () => cliPath(), root: () => this.root(), command: () => this.command,
      settings: () => cardTerminalSettings(vscode.workspace.getConfiguration('entomatica.cardTerminal')),
      post: (w, m) => w.postMessage(m),
    });
    const sf = this.speechFile();
    if (sf && !fs.existsSync(sf)) { const old = this.oldSpeech(); if (Object.keys(old).length) try { speech.writeKept(sf, old); } catch { /* retry */ } }
    this.forget();
    fs.promises.rm(this.refineFolder(), { recursive: true, force: true }).catch(() => {});
    this.status = vscode.window.createStatusBarItem(vscode.StatusBarAlignment.Left, 0);
    this.status.command = VIEW + '.focus';
    this.timer = setInterval(() => this.tick(), 2000);
    if (vscode.window.onDidChangeWindowState) context.subscriptions.push(vscode.window.onDidChangeWindowState((n) => { if (n && n.focused) { this.lookInstalled(); if ([...this.sinks].some(sinkVisible)) this.seen(); } }));
    this.lookInstalled();
    context.subscriptions.push(
      this.status, { dispose: () => this.dispose() },
      vscode.window.onDidCloseTerminal((c) => this.onTerminalClosed(c)),
      vscode.workspace.onDidChangeWorkspaceFolders(() => { for (const v of this.views) v.title = this.boardName(); this.refresh(); }),
      vscode.workspace.onDidChangeConfiguration((e) => this.onConfigChanged(e)),
      ...(vscode.window.onDidChangeActiveColorTheme ? [vscode.window.onDidChangeActiveColorTheme(() => { if (!this.gone) this.pushAddonThemeVars(); })] : []),
      ...(vscode.window.tabGroups?.onDidChangeTabs ? [vscode.window.tabGroups.onDidChangeTabs(() => { if (!this.gone) this.syncActiveTabs(); })] : []),
    );
    this.addonBus.connectIfEnabled().catch(() => {});
  }
  get speechSetup() {
    if (!this._speechSetup) {
      const { createSpeechSetup } = require('./speech-setup.js');
      this._speechSetup = createSpeechSetup({ vscode, client: this, splitCommand });
    }
    return this._speechSetup;
  }
  get integrations() {
    if (!this._integrations) {
      const { createIntegrations } = require('./integrations.js');
      this._integrations = createIntegrations({ cli: (a, ms) => this.runQuiet(a, ms), vscode, awake: () => this.awake(), confirm: (m, o, l) => vscode.window.showWarningMessage(m, o, l) });
    }
    return this._integrations;
  }
  resetBoardState({ detaching = false } = {}) {
    for (const w of (this.pendingMoves || new Map()).values()) clearTimeout(w.timer);
    for (const w of (this.pendingFinishes || new Map()).values()) clearTimeout(w.timer);
    for (const t of (this.closing || new Map()).values()) clearTimeout(t);
    for (const t of (this.reloadClaudeTimers || new Map()).values()) clearTimeout(t);
    if (this.reloadClaudeTimers) this.reloadClaudeTimers.clear();
    for (const entry of (this.postThrottle || new Map()).values()) clearTimeout(entry.timer);
    if (this.postThrottle) this.postThrottle.clear();
    clearTimeout(this.scheduleTimer); clearTimeout(this.conflictsTimer); clearTimeout(this.reconcileTimer); clearTimeout(this.agyFollow);
    this.scheduleTimer = this.conflictsTimer = this.reconcileTimer = this.agyFollow = undefined;
    if (this.cardTerminals) this.cardTerminals.dispose();
    for (const o of [...(this.owners || new Map()).values()]) {
      o.quiet = true;
      for (const w of o.waiters.splice(0)) w.done(undefined);
      if (detaching && !o.gone && !o.closing) this.tellOwner(o, { detach: true, why: 'Editor window reloading' });
      this.closeOwner(o);
    }
    if (this.owners) this.owners.clear();
    if (this.codexGoals) this.codexGoals.clear();
    if (!detaching) {
      for (const tab of [...(this.agyTabs || new Map()).values()]) { try { tab.dispose(); } catch { /* closed */ } }
    }
    if (this.agyTabs) this.agyTabs.clear();
    if (this.finishLogs) this.finishLogs.clear();
    if (this.finishing) this.finishing.clear();
    if (this.finishingIds) this.finishingIds.clear();
    if (this.goingOn) this.goingOn.clear();
    if (this.terminalStarts) this.terminalStarts.clear();
    if (this.gradeSkipped) this.gradeSkipped.clear();
    if (this.horizonAutoAttempted) this.horizonAutoAttempted.clear();
    if (this.historyCache) this.historyCache.clear();
    this.addonSlots = [];
  }
  dispose() {
    this.gone = true;
    clearInterval(this.timer); clearTimeout(this.retry); clearTimeout(this.lookTimer);
    this.retry = this.lookTimer = undefined;
    for (const t of this.openTimers) clearTimeout(t);
    this.openTimers.clear();
    for (const w of [...this.waiters]) w(true);
    this.waiters.clear();
    this.stopFeed(); this.cancelDictation(); this.ending.abort();
    this.resetBoardState({ detaching: true });
    if (this._speechSetup) this._speechSetup.dispose();
    if (this.themes) this.themes.dispose();
    if (this.panel) { const p = this.panel; this.panel = undefined; try { p.dispose(); } catch { /* closed */ } }
    if (this.addonBus) { try { this.addonBus.dispose(); } catch { /* closed */ } }
    for (const p of [...(this.addonPanels || new Map()).values()]) { try { p.dispose?.(); } catch { /* closed */ } }
    if (this.addonPanels) this.addonPanels.clear();
    if (this.dictationItem) { this.dictationItem.dispose(); this.dictationItem = undefined; }
    for (const ch of this.channels.values()) { try { ch.dispose?.(); } catch { /* closed */ } }
    this.channels.clear();
    destroyAgyAgent();
  }
  onTerminalClosed(closed) {
    let ours = false;
    for (const [id, term] of this.terminals) if (term === closed) { ours = true; this.terminals.delete(id); this.terminalStarts.delete(id); this.closedHere(id); }
    // Login and logout already read this account. Refresh the feed without asking the provider twice.
    if (this.signIns.delete(closed)) ours = true;
    for (const [map, fn] of [[this.jobs, (v) => this.jobEnded(v, closed.exitStatus)], [this.refines, (v) => this.refineEnded(v, closed.exitStatus)]]) {
      const hit = map.get(closed);
      if (hit) { ours = true; map.delete(closed); fn(hit); }
    }
    if (this.dictation?.terminal === closed) this.cancelDictation();
    if (this.desk === closed) { ours = true; this.desk = undefined; }
    if (ours) this.refresh();
  }
  onConfigChanged(e) {
    let needState = false, needRefresh = false;
    if (e.affectsConfiguration('entomatica.path')) { clearCliCache(); this.codexAttemptedAt = 0; needRefresh = true; }
    if (e.affectsConfiguration('entomatica.codex.connect')) { this.codexAttemptedAt = 0; this.panelCache.delete('codex'); needState = true; }
    if (e.affectsConfiguration('entomatica.usage.refreshMinutes')) { if (this.feed && this.feed.paced) this.paceReading(this.feed); needState = true; }
    if (e.affectsConfiguration('entomatica.' + PR_REFRESH_SETTING)) { this.prNextPollAt = 0; this.post({ type: 'prConfig', refreshSeconds: this.prRefreshSeconds() }); }
    if (e.affectsConfiguration('entomatica.cardTerminal') || e.affectsConfiguration('entomatica.card.click')) needState = true;
    if (e.affectsConfiguration('entomatica.' + HORIZON_SETTING)) { needState = true; this.horizonEnsureAuto(); }
    if (POLICY_PREF_MAP.some(({ setting }) => e.affectsConfiguration('entomatica.' + setting))) this.syncPolicyPrefs();
    if (e.affectsConfiguration('entomatica') && (this.settingsShown || [...this.sinks].some((s) => s.settingsShown))) {
      const msg = this.settingsMessage();
      for (const s of this.sinks) if (this.settingsShown || s.settingsShown) s.webview.postMessage(msg);
    }
    if (e.affectsConfiguration(`${WRAPPER_SEC}.${WRAPPER_KEY}`)) { this.panelCache.delete('claude'); needState = true; }
    if (e.affectsConfiguration(`${grokPanel.GROK_SECTION}.${grokPanel.GROK_KEY}`)) { this.panelCache.delete('grok'); needState = true; }
    if (e.affectsConfiguration(`${CODEX_SEC}.${CODEX_KEY}`)) { this.panelCache.delete('codex'); this.codexAttemptedAt = 0; this.codexSettingChanged(); needState = false; }
    if (needState && this.state) this.setState();
    if (needRefresh) this.refresh();
  }

  // ---- Shared host primitives -------------------------------------------------------------------

  info(text, ...btns) { return vscode.window.showInformationMessage('Entomatica: ' + text, ...btns); }
  warn(text, ...btns) { return vscode.window.showWarningMessage('Entomatica: ' + text, ...btns); }
  err(text, ...btns) { return vscode.window.showErrorMessage('Entomatica: ' + text, ...btns); }
  askOpen(kind, text, id) { Promise.resolve(this[kind](text, 'Open')).then((a) => (a === 'Open' ? this.pageDo('open', id) : undefined), () => {}); }
  // With several folders open: the first that has a board, and then that one for as long as it is open.
  root() {
    const folders = (vscode.workspace.workspaceFolders || []).filter((x) => x.uri.scheme === 'file').map((x) => x.uri.fsPath);
    if (folders.length < 2) return folders[0];
    const key = folders.join('\0');
    if (this.boardFoldersKey !== key || this.boardFolder === undefined) {
      this.boardFoldersKey = key;
      this.boardFolder = folders.find((f) => fs.existsSync(path.join(f, '.entomatica', 'board.sqlite3'))) || null;
    }
    return this.boardFolder || folders[0];
  }
  on() { return this.context.workspaceState.get('on', true) !== false; }
  awake() { if (this.on()) return true; vscode.window.showInformationMessage('Entomatica is off in this folder. Turn it on first.'); return false; }
  indexBoard(board) {
    const map = new Map();
    if (board && Array.isArray(board.tasks)) {
      for (const t of board.tasks) if (t && t.id !== undefined) map.set(t.id, t);
    }
    this.taskById = map;
    this.taskByIdBoard = board;
    this.boardRev = (this.boardRev || 0) + 1;
    this.wakeWaiters();
  }
  task(id) {
    if (this.state?.mode !== 'board' || !this.board) return undefined;
    if (this.taskByIdBoard !== this.board) this.indexBoard(this.board);
    return this.taskById.get(id);
  }
  has(k) { return atLeast(this.command, VER[k]); }
  stopping() { return atLeast(this.command, VER.stopping); }
  showSettings() { return this.state?.mode === 'board' ? this.pageDo('settings') : this.openSettings('all'); }
  openSettings(about) {
    const narrower = typeof about === 'string' && Object.hasOwn(SETTINGS_FOR, about) ? SETTINGS_FOR[about] : '';
    return vscode.commands.executeCommand('workbench.action.openSettings', `@ext:${this.extensionId}${narrower ? ' ' + narrower : ''}`);
  }
  boardName() { const r = this.root(); return vscode.workspace.name || (r ? path.basename(r) : '') || 'Board'; }
  dropPostThrottle(id) {
    const key = `screen:${id}`, entry = this.postThrottle.get(key);
    if (entry) { clearTimeout(entry.timer); this.postThrottle.delete(key); }
  }
  postRaw(message) {
    const defer = Boolean(message && DEFER_WHEN_HIDDEN.has(message.type));
    for (const s of this.sinks) {
      if (defer && !sinkVisible(s)) {
        s.dirty = true;
        if (s.dirtyTypes) s.dirtyTypes.add(message.type);
        continue;
      }
      // Retained views may still be running an older copy of the board script.
      if (message?.type === 'board' && message.patch && !s.boardPatches) {
        s.webview.postMessage({ type: 'board', trusted: this.trusted, board: this.board, revision: this.boardRev });
      } else s.webview.postMessage(message);
    }
  }
  post(message) {
    if (message && message.type === 'screen' && positive(message.id)) {
      const key = `screen:${message.id}`, now = Date.now();
      let entry = this.postThrottle.get(key);
      if (!entry) { entry = { lastAt: 0, pending: null, timer: undefined }; this.postThrottle.set(key, entry); }
      const wait = POST_COALESCE_MS - (now - entry.lastAt);
      if (wait <= 0 && !entry.timer) {
        entry.lastAt = now;
        this.postRaw(message);
      } else {
        entry.pending = message;
        if (!entry.timer) {
          entry.timer = setTimeout(() => {
            entry.timer = undefined;
            const next = entry.pending;
            entry.pending = null;
            if (!this.gone && next) { entry.lastAt = Date.now(); this.postRaw(next); }
          }, Math.max(1, wait));
          entry.timer.unref?.();
        }
      }
      return;
    }
    this.postRaw(message);
  }
  tooOld(what, version = VER.finishing) { this.info(`${what} needs the entomatica command ${version} or later. This window follows ${this.command ? 'version ' + this.command : 'an older one'}. Install the current command: this window starts using it by itself within five minutes, or when the window gains focus.`); }
  channel(key, title) {
    let ch = this.channels.get(key);
    if (!ch) {
      ch = vscode.window.createOutputChannel(title);
      this.channels.set(key, ch);
      if (this.context && Array.isArray(this.context.subscriptions)) this.context.subscriptions.push(ch);
    }
    return ch;
  }
  openCliTerminal({ name, args, icon = 'layers', location, showPreserve, env }) {
    const root = this.root(), cli = cliPath();
    if (!root || !cli) return undefined;
    const mergedEnv = env && typeof env === 'object' ? { ...env, ...terminalClearEnv() } : terminalClearEnv();
    const t = vscode.window.createTerminal({ name, shellPath: cli, shellArgs: ['--project', root, ...args], cwd: root, env: mergedEnv, iconPath: new vscode.ThemeIcon(icon), isTransient: true, ...(location !== undefined ? { location } : {}) });
    if (showPreserve !== undefined) t.show(showPreserve); else t.show();
    return t;
  }
  // A title that starts with -- would be read as an option. Only a command that knows `--` can be told it is not one.
  titleArgs(title) {
    if (!title.startsWith('--')) return [title];
    if (this.has('dashTitles')) return ['--', title];
    this.tooOld('A title that starts with --', VER.dashTitles);
    return undefined;
  }
  guard(minVer, what, checkAwake = true) {
    if (checkAwake && !this.awake()) return false;
    if (minVer && !atLeast(this.command, minVer)) { this.tooOld(what, minVer); return false; }
    return true;
  }
  refusal(minVer) { return this.on() ? `This needs the entomatica command ${minVer} or later.` : 'Entomatica is off in this folder. Turn it on first.'; }
  async cliJson(args, { timeout, quiet = false, kind = 'object', fallback } = {}) {
    const root = this.root(), cli = cliPath();
    if (!root || !cli) { if (!quiet) await this.refresh(); return { ok: false, data: undefined, out: { ok: false, code: 1, stdout: '', error: 'the entomatica command was not found' } }; }
    const out = await exec(cli, ['--project', root, ...args], timeout);
    const parsed = out.ok ? parseJson(out.stdout, undefined) : undefined;
    const valid = kind === 'array' ? Array.isArray(parsed) : kind === 'any' ? parsed !== undefined : isObj(parsed);
    if (valid) return { ok: true, data: parsed, out };
    if (!quiet) this.err(out.error || fallback || 'the command answered with something this board cannot read.');
    return { ok: false, data: undefined, out };
  }
  async postCli(webview, outType, args, map, opts = {}) {
    const { ok, data, out } = await this.cliJson(args, { quiet: true, ...opts });
    webview.postMessage({ type: outType, ...map(ok ? data : undefined, out) });
    return ok ? data : undefined;
  }
  async confirmModal(title, detail, yes, kind = 'warning') {
    const text = Array.isArray(detail) ? detail.filter(Boolean).join('\n\n') : detail;
    return (await vscode.window[kind === 'info' ? 'showInformationMessage' : 'showWarningMessage'](title, { modal: true, ...(text ? { detail: text } : {}) }, yes)) === yes;
  }
  async runPrompts(steps, init = {}) {
    const res = { ...init };
    for (const s of steps) {
      if (s.when && !s.when(res)) continue;
      const opts = typeof s.opts === 'function' ? s.opts(res) : s.opts;
      if (s.pick) {
        const picked = await vscode.window.showQuickPick(typeof s.pick === 'function' ? s.pick(res) : s.pick, opts);
        if (!picked) return undefined;
        res[s.key] = s.map ? s.map(picked, res) : (typeof picked === 'string' ? picked : (picked.value !== undefined ? picked.value : picked.label));
      } else {
        const raw = await vscode.window.showInputBox(opts);
        if (raw === undefined) return undefined;
        const val = s.keepRaw ? raw : raw.trim();
        if (!s.optional && !val) return undefined;
        if (val || !s.omitEmpty) res[s.key] = s.map ? s.map(val, res) : val;
      }
    }
    return res;
  }
  forget() {
    this.resetBoardState();
    Object.assign(this, {
      board: undefined, command: '', dueAsked: new Set(), dueRunning: new Set(), taskById: new Map(), taskByIdBoard: undefined, trusted: false, events: [], prefs: {}, policySynced: new Map(), look: undefined, lookStable: '', accounts: [],
      screens: new Map(), details: new Map(), conflicts: null, conflictsPending: false, conflictsTimer: undefined, conflictsSig: '', agents: new Map(), swarms: new Map(), foldedWorkers: new Set(), processes: new Map(), prompts: undefined, models: undefined, modelsReadAt: 0,
      modelAsks: new Map(), modelFails: new Map(), limits: undefined, usage: undefined, accountsError: '', moved: new Set(),
      pendingMoves: new Map(), pendingFinishes: new Map(), horizonStatus: undefined, closing: new Map(), scheduleTimer: undefined,
      reconcileTimer: undefined, agyFollow: undefined, followingPanels: false, followPanelsAgain: false,
      syncingTabs: false, lastAgySyncAt: 0, lastDiscoverCliAt: 0, reloadResumeChecked: false, reloadResumeQueue: null,
      scheduleWait: new Map(), scheduleHeld: new Map(), scheduleErred: new Set(),
      prCache: null, prSeenByRemote: new Map(), prNewByRemote: new Map(), prRemotes: null, prRemotesAt: 0,
      prReading: false, prWatchOpen: false, prWatchRemote: '', prWatchState: 'open', prNextPollAt: 0,
      boardRev: 0, lastPollJson: '', lastChatJson: '', chatMessages: undefined, chatReadAt: 0,
      legacyCache: undefined, legacyCheckedAt: 0, settingsShown: false, boardFoldersKey: undefined, boardFolder: undefined,
    });
  }
  closedHere(id) {
    if (!this.stopping()) return;
    const task = this.task(id);
    if (!task || task.held || !['running', 'starting'].includes(task.state)) return;
    clearTimeout(this.closing.get(id));
    const timer = setTimer(() => {
      if (this.closing.get(id) !== timer) return;
      this.closing.delete(id);
      if (this.gone) return;
      this.setState();
      if (this.pendingMoves.size) this.movePending();
    }, MS.closeGrace);
    this.closing.set(id, timer);
    this.setState();
  }
  pruneClosing() {
    for (const [id, timer] of [...this.closing]) {
      const t = this.task(id);
      if (!t || !['running', 'starting'].includes(t.state)) { clearTimeout(timer); this.closing.delete(id); }
    }
  }
  addonThemeVars() {
    const palette = typeof this.look?.palette === 'string' ? this.look.palette : '';
    const kind = vscode.window?.activeColorTheme?.kind;
    const isLight = palette === 'paper' || palette === 'harbour-light'
      || (!['spruce', 'graphite', 'harbour-dark'].includes(palette) && (kind === 1 || kind === 4));
    const presets = {
      paper: { '--ea-bg': '#f2ede2', '--ea-surface': '#fffcf5', '--ea-fg': '#34312b', '--ea-muted': '#665f53', '--ea-border': '#beb29f', '--ea-accent': '#963f26', '--ea-ok': '#076a56', '--ea-warn': '#9d4500', '--ea-err': '#ad242e', '--ea-kind': 'light' },
      spruce: { '--ea-bg': '#0e1c19', '--ea-surface': '#172d27', '--ea-fg': '#dfede5', '--ea-muted': '#acc6ba', '--ea-border': '#426358', '--ea-accent': '#bce77d', '--ea-ok': '#bce77d', '--ea-warn': '#ffc476', '--ea-err': '#ffa7a3', '--ea-kind': 'dark' },
      graphite: { '--ea-bg': '#151519', '--ea-surface': '#222229', '--ea-fg': '#e3e3ea', '--ea-muted': '#b5b5c5', '--ea-border': '#484857', '--ea-accent': '#bdaaff', '--ea-ok': '#8adbc3', '--ea-warn': '#ffbc69', '--ea-err': '#ff989f', '--ea-kind': 'dark' },
    };
    const base = presets[palette] || (isLight
      ? { '--ea-bg': '#edf2f6', '--ea-surface': '#ffffff', '--ea-fg': '#243844', '--ea-muted': '#495c6d', '--ea-border': '#8799a7', '--ea-accent': '#075779', '--ea-ok': '#006250', '--ea-warn': '#814400', '--ea-err': '#a62328', '--ea-kind': 'light' }
      : { '--ea-bg': '#10171f', '--ea-surface': '#1b2632', '--ea-fg': '#e0e8f0', '--ea-muted': '#b4c4d4', '--ea-border': '#566b7d', '--ea-accent': '#9ddcf8', '--ea-ok': '#73ddc5', '--ea-warn': '#ffcf74', '--ea-err': '#ffa69c', '--ea-kind': 'dark' });
    const vars = { ...base };
    const parts = isObj(this.look?.parts) ? this.look.parts : null;
    if (parts) {
      const hex = /^#[0-9a-fA-F]{6}(?:[0-9a-fA-F]{2})?$/;
      for (const [partKey, cssKey] of [['color.boardBackground', '--ea-bg'], ['color.cardBackground', '--ea-surface'], ['color.text', '--ea-fg'], ['color.mutedText', '--ea-muted'], ['color.border', '--ea-border'], ['color.accent', '--ea-accent'], ['color.error', '--ea-err']]) {
        if (typeof parts[partKey] === 'string' && hex.test(parts[partKey])) vars[cssKey] = parts[partKey];
      }
    }
    return vars;
  }
  postAddonSlots(slots) {
    const safe = require('./addons').sanitizeSlotUpdates(slots);
    this.addonSlots = safe;
    this.post({ type: 'addonSlots', slots: safe });
    return safe;
  }
  postToAddonPanel(id, panelId, message) {
    if (!(this.addonPanels instanceof Map) || typeof id !== 'string') return 0;
    let sent = 0;
    const frame = { type: 'addonPanelMessage', message };
    for (const [key, panel] of this.addonPanels.entries()) {
      if (panelId ? key === `${id}:${panelId}` : key.startsWith(`${id}:`)) {
        try {
          if (panel?.webview?.postMessage) {
            panel.webview.postMessage(frame);
            sent += 1;
          }
        } catch { /* panel disposed */ }
      }
    }
    return sent;
  }
  pushAddonThemeVars() {
    if (!(this.addonPanels instanceof Map) || !this.addonPanels.size) return 0;
    return require('./addons').pushThemeVarsToPanels(this, this.addonThemeVars());
  }
  async openAddonPanelCommand() {
    if (!this.awake()) return undefined;
    if (this.trusted !== true) return this.warn('Trust this board before opening an add-on panel.');
    const { data } = await this.cliJson(['addons', 'list'], { quiet: true, timeout: 15000 });
    const rawList = Array.isArray(data) ? data : (Array.isArray(data?.addons) ? data.addons : []);
    const choices = [];
    for (const a of rawList) {
      if (!isObj(a) || a.enabled !== true || typeof a.id !== 'string') continue;
      const panels = Array.isArray(a.panels) ? a.panels : (Array.isArray(a.ui?.panels) ? a.ui.panels : []);
      for (const p of panels) {
        if (!isObj(p) || typeof p.id !== 'string') continue;
        const live = this.addonBus?.getLiveStatus?.(a.id);
        choices.push({
          label: String(p.title || a.name || a.id),
          description: a.name && a.name !== p.title ? `${a.name} (${a.id})` : a.id,
          detail: live?.state || a.state || 'enabled',
          addonId: a.id,
          panelId: p.id,
        });
      }
    }
    if (!choices.length) {
      const pick = await vscode.window.showInformationMessage(
        'No enabled add-ons with panels are installed.',
        'Open Settings',
      );
      if (pick === 'Open Settings') return this.showSettings();
      return undefined;
    }
    const chosen = choices.length === 1
      ? choices[0]
      : await vscode.window.showQuickPick(choices, { title: 'Open Add-on Panel', placeHolder: 'Choose an add-on panel to open' });
    if (!chosen) return undefined;
    return require('./addons').manage(this, vscode, cliPath, { action: 'open-panel', id: chosen.addonId, panelId: chosen.panelId }, this.view?.webview);
  }
  handleAddonEvent(source, ev) {
    try {
      if (!isObj(ev) || typeof ev.id !== 'string' || typeof ev.event !== 'string') return undefined;
      const record = {
        source,
        id: ev.id,
        ...(ev.panelId ? { panelId: ev.panelId } : {}),
        ...(ev.slotId ? { slotId: ev.slotId } : {}),
        event: ev.event,
        payload: isObj(ev.payload) ? ev.payload : {},
        at: Date.now(),
      };
      if (!Array.isArray(this.addonEventLog)) this.addonEventLog = [];
      this.addonEventLog.push(record);
      if (this.addonEventLog.length > 100) this.addonEventLog.shift();
      if (typeof this.onAddonEvent === 'function') {
        try { this.onAddonEvent(record); } catch { /* listener isolated */ }
      }
      if (ev.event === 'open_panel') {
        const panelId = typeof record.payload.panel_id === 'string'
          ? record.payload.panel_id
          : (typeof record.payload.panelId === 'string' ? record.payload.panelId : undefined);
        return require('./addons').manage(this, vscode, cliPath, { action: 'open-panel', id: ev.id, panelId }, this.view?.webview);
      }
      if (ev.event === 'refresh') return this.refresh();
      const taskId = positive(Number(record.payload.task_id ?? record.payload.taskId));
      const rawVerdict = record.payload.verdict;
      if (ev.event === 'verdict' && taskId && ['pass', 'miss', 'partial', 'rejected', 'withdrawn'].includes(rawVerdict)) {
        if (rawVerdict === 'pass' || rawVerdict === 'miss' || rawVerdict === 'rejected') {
          this.gradeTask(taskId, { verdict: rawVerdict === 'pass' ? 'pass' : 'miss' });
        }
      }
      if (this.addonBus && ev.event !== 'export_file' && ev.event !== 'import_file') {
        this.addonBus.sendHostEvent({
          addonId: ev.id,
          source,
          panelId: record.panelId,
          slotId: record.slotId,
          event: ev.event,
          payload: record.payload,
        }).catch(() => {});
      }
      this.panelLog('addons', 'Entomatica: Add-ons', `[${source}] ${ev.id}: ${ev.event}`);
    } catch { /* never throw from add-on event handling */ }
    return undefined;
  }
  onAddonPanelEvent(ev) { return this.handleAddonEvent('panel', ev); }
  onAddonSlotEvent(ev) { return this.handleAddonEvent('slot', ev); }
  showStatus() {
    const board = this.state?.mode === 'board' ? this.board : undefined;
    if (!board || !this.part('vscode.statusBar')) return void this.status.hide();
    const count = (l) => board.tasks.filter((t) => laneOf(t) === l).length, needs = count('needs'), review = count('review');
    this.status.text = `$(layers) Entomatica ${board.occupied}/${board.limit}` + (needs ? `  $(warning) ${needs}` : '') + (review ? `  $(eye) ${review}` : '');
    this.status.tooltip = `Entomatica: ${board.occupied} of ${board.limit} slots in use, ${count('queued')} queued, ${review} to review` + (needs ? `, ${needs} need you` : '');
    this.status.show();
  }
  part(id) {
    const known = PARTS.get(id), standard = known.default !== undefined ? known.default : !known.kind;
    const kept = isObj(this.look?.parts) ? this.look.parts[id] : undefined;
    return typeof kept === typeof standard ? kept : standard;
  }
  showParts() {
    const now = ['addTask', 'openBoard', 'search'].map((name) => [name, !this.part('vscode.' + name)]), told = JSON.stringify(now);
    if (told !== this.partsTold && (this.partsTold || now.some(([, off]) => off))) {
      this.partsTold = told;
      for (const [name, off] of now) vscode.commands.executeCommand('setContext', 'entomatica.off.' + name, off);
    }
    if (typeof this.bell.keep === 'function') this.bell.keep(this.part('bell.keep'));
    this.showStatus();
    this.pushAddonThemeVars();
  }
  notify(events) {
    if (!events.length) return;
    const latest = new Map(), incByTask = new Map(), histByTask = new Map(), nextCur = new Map(), prevCur = new Map();
    const bucket = (map, id, ev) => { const l = map.get(id); if (l) l.push(ev); else map.set(id, [ev]); };
    const advance = (map, cur, id, pred) => {
      const list = map.get(id);
      if (!list) return undefined;
      let idx = cur.get(id) || 0;
      while (idx < list.length && pred(list[idx])) idx += 1;
      cur.set(id, idx);
      return { list, idx };
    };
    for (const e of events) if (e && positive(e.task) && e.kind !== 'background') bucket(incByTask, e.task, e);
    for (const e of this.events) if (e && positive(e.task) && (e.kind === 'attention' || e.kind === 'state')) bucket(histByTask, e.task, e);
    for (const ev of events) {
      const id = ev && positive(ev.task);
      if (!id) continue;
      if (ev.kind === 'attention' && ev.data === 'working') latest.delete(id);
      const task = this.task(id), nHit = advance(incByTask, nextCur, id, (x) => x.id <= ev.id), pHit = advance(histByTask, prevCur, id, (x) => x.id < ev.id);
      const next = nHit ? nHit.list[nHit.idx] : undefined, was = pHit && pHit.idx > 0 ? pHit.list[pHit.idx - 1] : undefined;
      const said = noticeOf(ev, { hook: next?.kind === 'hook' ? parseJson(next.data) || undefined : undefined, before: was?.kind === 'attention' ? was.data : '', stopped: !!(task?.stopped) || this.closing.has(id) || this.finishingIds.has(id) });
      if (!said || (said.kind !== 'needs-you' && this.inFront(task)) || (ev.kind === 'exit' && this.owners.has(id))) continue;
      latest.set(id, said);
    }
    const BELL = { 'needs-you': 'bell.needsYou', finished: 'bell.finished', error: 'bell.error' };
    const notifyOn = vscode.workspace.getConfiguration('entomatica').get('notifications', true) !== false;
    for (const [id, said] of latest) {
      const task = this.task(id), name = task ? `#${id} ${short(task.title)}` : `Task #${id}`;
      if (this.part(BELL[said.kind] || 'bell.other')) this.bell.push({ kind: said.kind, title: `${name} ${said.text}`, cardId: String(id) });
      const limit = said.text === 'stopped at a usage limit.';
      if (notifyOn && !(limit && this.has('signing')) && this.part(limit ? 'msg.limit' : said.kind === 'needs-you' ? 'msg.needsYou' : said.kind === 'finished' ? 'msg.finished' : 'msg.failed')) {
        this.askOpen(said.warn ? 'warn' : 'info', `${name} ${said.text}`, id);
      }
    }
  }
  wakeWaiters() {
    if (!this.waiters || !this.waiters.size) return;
    for (const check of [...this.waiters]) check(false);
  }
  until(test, limit = 3000) {
    if (test()) return Promise.resolve(true);
    return new Promise((resolve) => {
      let done = false;
      const finish = (ok) => {
        if (done) return;
        done = true;
        this.waiters.delete(check);
        clearTimeout(deadline);
        clearInterval(fallback);
        resolve(ok);
      };
      const check = (disposing) => {
        const hit = Boolean(test());
        if (hit || disposing) finish(hit);
      };
      const deadline = setTimer(() => finish(Boolean(test())), limit);
      const fallback = setInterval(() => check(false), Math.min(250, Math.max(40, limit)));
      fallback.unref?.();
      this.waiters.add(check);
    });
  }
  async changed(force = false) { if (this.feed) this.ask(force ? { type: 'refresh' } : { type: 'wake' }); else await this.refresh(); }
  wake() { return this.changed(false); }
  async call(args, tell = false, timeout) {
    if (!this.awake()) return undefined;
    const root = this.root(), cli = cliPath();
    if (!root || !cli) { await this.refresh(); return undefined; }
    const out = await exec(cli, ['--project', root, ...args], timeout);
    if (!out.ok) this.err(out.error || 'that did not work.');
    else if (tell && out.stdout.trim()) this.info(out.stdout.trim());
    await this.changed();
    return out;
  }
  async run(args, tell = false, timeout) { const o = await this.call(args, tell, timeout); return !!o && o.ok; }
  async runQuiet(args, timeout) { const root = this.root(), cli = cliPath(); return !root || !cli ? { ok: false, stdout: '', error: 'the entomatica command was not found' } : exec(cli, ['--project', root, ...args], timeout); }
  async readList(args, quiet = false) { return (await this.cliJson(args, { quiet, kind: 'array' })).data; }
  async readObj(args, quiet = false) { return (await this.cliJson(args, { quiet, kind: 'object' })).data; }
  async withFile(kind, text, use) {
    const folder = this.context.globalStorageUri.fsPath;
    await fs.promises.mkdir(folder, { recursive: true });
    const file = path.join(folder, `${kind}-${crypto.randomBytes(8).toString('hex')}.txt`);
    await fs.promises.writeFile(file, text, { encoding: 'utf8', mode: 0o600 });
    try { return await use(file); } finally { await fs.promises.rm(file, { force: true }).catch(() => {}); }
  }
  async setOn(on) { await this.context.workspaceState.update('on', on); await this.refresh(); if (on) vscode.commands.executeCommand(VIEW + '.focus'); }
  turnOn() { return this.setOn(true); }
  turnOff() { return this.setOn(false); }
  async handle(message, webview) {
    if (this.cardTerminals.handle(message, webview)) return undefined;
    const type = message && typeof message.type === 'string' ? message.type : '';
    if (!type) return undefined;
    const id = positive(message && message.id);
    if (Object.hasOwn(ID_ACTIONS, type)) return id ? this[ID_ACTIONS[type]](id) : undefined;
    if (Object.hasOwn(SIMPLE_HANDLERS, type)) return this[SIMPLE_HANDLERS[type]]();
    const fn = Object.hasOwn(MESSAGE_HANDLERS, type) ? MESSAGE_HANDLERS[type] : undefined;
    return fn ? fn.call(this, message, webview, id) : undefined;
  }
}

Object.assign(
  Client.prototype,
  createFeedMethods(rt),
  createBoardHtmlMethods(rt),
  createPrsScheduleMethods(rt),
  createFinishMethods(rt),
  createSessionsMethods(rt),
  createProvidersMethods(rt),
  createUsageAccountsMethods(rt),
  createPlansMethods(rt),
  createHorizonSpeechMethods(rt),
);

// ---- Message Dispatch Tables --------------------------------------------------------------------

const ID_ACTIONS = {
  start: 'start', show: 'showTask', stop: 'stopTask', send: 'sendTo', done: 'markDone', resume: 'resumeTask',
  rename: 'renameTask', fixChecks: 'fixChecks', delete: 'deleteTask', check: 'checkTask',
  leaveFinish: 'leaveFinish', openFolder: 'openTaskFolder', copyFolder: 'copyTaskFolder', viewTranscript: 'viewTranscript',
  chooseDelivery: 'chooseDelivery', deliverNow: 'deliverNow', writeHandoff: 'writeHandoff', resumeFixFinish: 'resumeFixFinish',
  cancelPendingFinish: 'cancelPendingFinish',
};
const SIMPLE_HANDLERS = {
  refresh: 'refresh', on: 'turnOn', off: 'turnOff', importEntomatical: 'importEntomatical', limit: 'setLimit',
  promptManage: 'managePrompts', openTab: 'openPanel', restartExtensions: 'restartExtensions', finishClean: 'finishClean',
  themeEditor: 'openThemeEditor',
  claudeConnect: 'connectClaudePanel', claudeDisconnect: 'disconnectClaudePanel',
  codexConnect: 'connectCodexPanel', codexDisconnect: 'disconnectCodexPanel',
};
const setSinkIds = (c, w, f, ids, run) => { const s = [...c.sinks].find((x) => x.webview === w); if (s) { s[f] = (Array.isArray(ids) ? ids : []).filter(positive).slice(0, LIM.watched); return c[run](); } };
const askAgentMsg = (c, type, m) => (positive(m.id) && typeof m.agent === 'string' && Number.isSafeInteger(m.o) ? c.ask({ type, id: m.id, agent: m.agent, o: m.o, i: Number.isSafeInteger(m.i) && m.i >= 0 ? m.i : 0 }) : undefined);
const forwardGoal = (c, m, op) => { const o = c.owners.get(Number(m.id)); if (!o) return void c.warn(`#${Number(m.id)} is not open in Codex\u2019s panel in this window, so its goal was not changed. Use the window that opened it.`); if ((o?.kind === 'codex' || o?.kind === 'antigravity') && o.child?.stdin && !o.child.stdin.destroyed) try { o.child.stdin.write(JSON.stringify({ goal: op, ...(typeof m.objective === 'string' ? { objective: m.objective.slice(0, LIM.goalObj) } : {}) }) + '\n'); } catch { /* closed */ } };
const MESSAGE_HANDLERS = {
  boardSnapshot(_, w) {
    if (this.state?.mode === 'board' && this.board) w.postMessage({ type: 'board', trusted: this.trusted, board: this.board, revision: this.boardRev });
  },
  async ready(m, w) {
    for (const s of this.sinks) if (s.webview === w) s.boardPatches = m.boardPatches === true;
    if (!this.state) await this.refresh();
    this.greet(w);
    if (this.asked) { w.postMessage(this.asked); this.asked = undefined; }
    for (const s of this.sinks) if (s.webview === w) { s.ready = true; for (const held of s.held?.splice(0) || []) w.postMessage(held); }
    if (this.dictation) this.paintDictation(w);
    if (['board', 'empty'].includes(this.state?.mode)) this.speechSetup.offer(w);
    for (const ended of this.refineHeld.splice(0)) w.postMessage(ended);
    for (const s of this.sinks) if (s.webview !== w && s.offer) w.postMessage({ type: 'peerDraft', available: true, from: s.kind });
  },
  add(m, w) {
    return this.add({
      title: String(m.title || ''), worktree: !!m.worktree, provider: String(m.provider || ''), model: m.model, effort: m.effort, account: m.account, permission: m.permission,
      ultracode: m.ultracode, place: String(m.place || ''), prompt: String(m.prompt || ''), parent: m.parent, after: typeof m.after === 'string' && m.after.trim() ? m.after : undefined,
      checks: typeof m.checks === 'string' && m.checks.trim() ? m.checks : undefined, start: m.start === true, untitled: m.untitled === true, deliver: m.deliver,
      goalMode: m.goalMode === true, swarmMode: m.swarmMode === true, agyOrchestrator: cleanAgyOrchestrator(m.agyOrchestrator),
      longHorizon: isObj(m.longHorizon) ? m.longHorizon : undefined,
    }, w);
  },
  create(m) { return this.create(positive(m.limit)); },
  showFinishOutput() { this.finishOutput().show(true); },
  edit(m, w, id) { return id ? this.edit(id, m.changes, w) : undefined; },
  finish(m, _, id) { return id ? this.finishTask(id, { verdict: m.verdict, related: m.related === true }) : undefined; },
  async finishLocal(m, _, id) {
    const task = id && this.task(id), verdict = task && !this.finishingIds.has(id) ? await this.askGrade(task, m.verdict) : '';
    return task && verdict !== undefined ? this.finishReview(id, { push: false, verdict }) : undefined;
  },
  async finishInTerminal(m, _, id) {
    const task = id && this.task(id), prevVerdict = this.finishLogs.get(id)?.verdict;
    const verdict = task && !this.finishingIds.has(id) ? await this.askGrade(task, m.verdict || prevVerdict) : '';
    return task && verdict !== undefined ? this.finishInTerminal(id, { verdict }) : undefined;
  },
  resolveConflicts(_, __, id) { return id ? this.resumeFixFinish(id, { prepareConflict: true }) : undefined; },
  reviewOpen(m, _, id) { return id ? vscode.commands.executeCommand(REVIEW_COMMANDS.open, { id, title: m.title }) : undefined; },
  reviewDiffWith(m, _, id) { return id ? vscode.commands.executeCommand(REVIEW_COMMANDS.diffWith, { id, title: m.title }) : undefined; },
  openExternalUrl(m) { return typeof m.url === 'string' && /^https:\/\//i.test(m.url) ? vscode.env.openExternal(vscode.Uri.parse(m.url)) : undefined; },
  accountSettings(m) { const u = typeof m.provider === 'string' && Object.hasOwn(SETTINGS_PAGES, m.provider) ? SETTINGS_PAGES[m.provider] : undefined; return u ? vscode.env.openExternal(vscode.Uri.parse(u)) : undefined; },
  previousTask(m, w) { return typeof m.requestId === 'string' && m.requestId.length <= 64 ? this.previousTask(m.requestId, w) : undefined; },
  accountLogin(m) { return this.signInOrOut(m, false); },
  accountLogout(m) { return this.signInOrOut(m, true); },
  accountRestore() { return this.restoreSignIn(); },
  schedule(m, _, id) { return id && ['reset', 'at', 'cancel'].includes(m.how) ? this.scheduleTask(id, m.how) : undefined; },
  clearNotifications() { this.bell.clear(); },
  markNotificationsRead() { this.bell.markAllRead(); },
  dictate(m, w) { return this.dictate(w, m.target); },
  dictateCancel(_, w) { if (this.dictation?.owner === w) this.cancelDictation(); },
  speechSetup(m) { return this.speechSetup.handle(m); },
  history(m, w) { return this.readHistory(m.ids, w); },
  detail(m, w) { return setSinkIds(this, w, 'detail', m.ids, 'askDetails'); },
  // A list unfolded here that another page already shows gets the processes known so far.
  procs(m, w) {
    const sink = [...this.sinks].find((s) => s.webview === w), had = sink?.procs || [];
    setSinkIds(this, w, 'procs', m.ids, 'askProcs');
    if (sink) this.sendProcesses(sink, sink.procs.filter((id) => !had.includes(id)));
  },
  watch(m, w) { return setSinkIds(this, w, 'watch', m.ids, 'watch'); },
  agentOpen(m, w) { const s = [...this.sinks].find((x) => x.webview === w); if (s) { s.agent = positive(m.id) && typeof m.agent === 'string' ? { id: m.id, agent: m.agent } : undefined; return this.askAgents(); } },
  agentBefore(m) { return askAgentMsg(this, 'agent_before', m); },
  agentEntry(m) { return askAgentMsg(this, 'agent_entry', m); },
  look(m, w) { return this.saveLook(m.look, w); },
  lookParts(m, w) { return this.saveLookParts(m, w); },
  addon(m, w) { return require('./addons').manage(this, vscode, cliPath, m, w); },
  measure(m, w) { return require('./measurement').manage(this, vscode, cliPath, m.action, w); },
  vscodeSettings(_, w) {
    for (const s of this.sinks) if (s.webview === w) s.settingsShown = true;
    return w.postMessage(this.settingsMessage());
  },
  vscodeSetting(m) { return this.setSetting(m.key, m.value); },
  planPick(_, w) { return this.pickPlan(w); },
  pref(m) { return this.savePref(m.key, m.value); },
  exportTheme(m) { return this.exportTheme(m.name, m.text); },
  workspaceSources(m, w) { return this.workspaceSources(m.workspace, w); },
  settings() { return this.openSettings('all'); },
  deliverTarget(m) { return this.deliverTarget(m.target); },
  grokConnect() { return this.toggleGrokPanel(true); },
  grokDisconnect() { return this.toggleGrokPanel(false); },
  pauseGoal(m) { return forwardGoal(this, m, 'pause'); },
  resumeGoal(m) {
    const id = positive(Number(m?.id));
    if (!id) return undefined;
    return this.resumeCodexGoal(id, { objective: typeof m?.objective === 'string' ? m.objective.slice(0, LIM.goalObj) : undefined });
  },
  async cardTerminalPaste(m, w, id) {
    if (!id || !w || typeof w.postMessage !== 'function') return undefined;
    const gen = Number.isSafeInteger(m.gen) && m.gen >= 0 ? m.gen : undefined;
    let text = '';
    try {
      const read = await vscode.env.clipboard.readText();
      if (typeof read === 'string') text = read.slice(0, 2 * 1024 * 1024);
    } catch { return undefined; }
    if (this.gone) return undefined;
    w.postMessage({ type: 'cardTerminalPasted', id, ...(gen !== undefined ? { gen } : {}), text });
    return undefined;
  },
  longHorizonResume(m) { return this.horizonOn() ? vscode.env.clipboard.writeText(horizonResumeCmd(m.live === true)) : undefined; },
  async chatPost(m, w) {
    const text = typeof m.text === 'string' ? m.text.trim() : '';
    if (!text) return undefined;
    if (!this.guard(VER.wave5, 'Agent chat')) return void w.postMessage({ type: 'chatFailed', text, targets: Array.isArray(m.targets) ? m.targets : [], priority: m.priority === true, error: this.refusal(VER.wave5) });
    if (text.length > LIM.prompt) return void w.postMessage({ type: 'chatFailed', text: text.slice(0, 200), targets: [], priority: m.priority === true, error: 'Message exceeds the 64 KiB maximum length.' });
    const targets = Array.isArray(m.targets) ? m.targets.filter((n) => Number.isInteger(n) && n > 0) : [];
    const args = ['chat', 'post', ...(targets.length ? ['--to', targets.join(',')] : []), ...(m.priority === true ? ['--priority'] : [])];
    const out = await this.withFile('chat', text, (f) => this.runQuiet([...args, '--text-file', f], 15000));
    if (!out.ok) return void w.postMessage({ type: 'chatFailed', text, targets, priority: m.priority === true, error: out.error });
    const { ok, data } = await this.cliJson(['chat', 'read', '--json'], { timeout: 15000, quiet: true, kind: 'array' });
    if (ok) {
      this.lastChatJson = JSON.stringify(data); this.chatMessages = data; this.chatReadAt = Date.now();
      const msg = { type: 'chat', messages: data };
      if (w && ![...this.sinks].some((s) => s.webview === w && sinkVisible(s))) w.postMessage(msg);
      this.post(msg);
    }
  },
};
const DISPATCH_MODES = {
  idmw: (fn) => function (m, w, id) { return id ? this[fn](id, m, w) : undefined; },
  idwm: (fn) => function (m, w, id) { return id ? this[fn](id, w, m) : undefined; },
  idw: (fn) => function (_, w, id) { return id ? this[fn](id, w) : undefined; },
  idm: (fn) => function (m, _, id) { return id ? this[fn](id, m) : undefined; },
  wm: (fn) => function (m, w) { return this[fn](w, m); },
  mw: (fn) => function (m, w) { return this[fn](m, w); },
  w: (fn) => function (_, w) { return this[fn](w); },
  m: (fn) => function (m) { return this[fn](m); },
};
for (const [k, fn, mode] of [
  ['typeIn', 'typeIn', 'idmw'], ['prPreview', 'prPreview', 'idwm'], ['prCreate', 'prCreate', 'idwm'], ['prStatus', 'prStatus', 'idw'],
  ['changes', 'readChanges', 'idw'], ['reviewDiff', 'reviewDiff', 'idm'], ['carryOn', 'carryOnTask', 'idm'], ['carryOnNext', 'carryOnNext', 'idw'],
  ['delegationLog', 'readDelegationLog', 'idw'], ['prList', 'prList', 'wm'], ['prWatch', 'prWatch', 'm'], ['prTackle', 'prTackle', 'wm'], ['refine', 'refine', 'mw'], ['loadHandoff', 'loadHandoff', 'w'],
  ['usageDaily', 'readDaily', 'w'], ['promptBuild', 'buildPrompt', 'mw'], ['attach', 'attachFiles', 'w'], ['attachData', 'attachData', 'mw'],
  ['peerDraft', 'relayPeerDraft', 'mw'], ['importTheme', 'importTheme', 'w'], ['accountSync', 'refreshSignIns', 'm'], ['accountRemove', 'removeSignIn', 'm'],
  ['accountMove', 'moveSignIn', 'm'], ['deliverEvery', 'deliverEvery', 'turns'], ['accountAdd', 'addSignIn', 'provider'], ['modelsSync', 'syncModels', 'provider'],
  ['modelsWanted', 'wantModels', 'provider'], ['promptSave', 'savePrompt', 'text'], ['copyText', 'copyText', 'text'], ['openSettings', 'openSettings', 'about'],
  ['longHorizon', 'horizonPreview', 'mw'], ['longHorizonQueue', 'horizonQueue', 'mw'], ['longHorizonLocal', 'horizonLocal', 'mw'],
  ['grade', 'gradeTask', 'idm'], ['longHorizonToggle', 'horizonToggle', 'm'], ['longHorizonInsights', 'horizonInsights', 'mw'], ['longHorizonBackfill', 'horizonBackfill', 'mw'],
]) {
  MESSAGE_HANDLERS[k] = DISPATCH_MODES[mode] ? DISPATCH_MODES[mode](fn) : function (m) { return this[fn](m[mode]); };
}
for (const t of ['profileLoad', 'profileSave', 'profileDelete', 'profileVerify', 'profileApply']) MESSAGE_HANDLERS[t] = function (m, w) { return this.handleProfileMessage(m, w); };
for (const t of ['planPreview', 'planRun', 'planPresetSave', 'planPresetDelete']) MESSAGE_HANDLERS[t] = function (m, w) { return this.handlePlanMessage(m, w); };

// ---- Activation & Lifecycle ---------------------------------------------------------------------

function activate(context) {
  rt.setExtensionRoot((context && context.extensionPath) || __dirname);
  clearCliCache();
  const client = new Client(context);
  const direct = ['addTask', 'refresh', 'setLimit', 'turnOn', 'turnOff', 'importEntomatical', 'connectClaudePanel', 'disconnectClaudePanel', 'connectCodexPanel', 'disconnectCodexPanel', 'focusBoard', 'showErrors', 'restartExtensions', 'dictateTerminal', 'stopDictation', 'cancelDictation', 'setUpDictation'];
  const commands = [
    ...direct.map((n) => [n, () => client[n]()]),
    ['connectGrokPanel', () => client.toggleGrokPanel(true)], ['disconnectGrokPanel', () => client.toggleGrokPanel(false)],
    ...[['startNext', 'start'], ['openBoard', 'openPanel'], ['openAddonPanel', 'openAddonPanelCommand'], ['openDesk', 'openDesk'], ['search', 'searchTasks'], ['openSettings', 'showSettings'], ['themeEditor', 'openThemeEditor']].map(([c, m]) => [c, () => client[m]()]),
    ...[['context.obsidian', 'obsidianContext'], ['context.obsidianScan', 'obsidianScan'], ['context.asana', 'asanaContext'], ['context.asanaRefresh', 'asanaRefresh'], ['issues.list', 'issuesList'], ['vault.upload', 'vaultUpload']].map(([c, k]) => [c, () => client.runIntegration(k)]),
    ...[['appearance', 'appearance'], ['manageProfileTemplates', 'profiles'], ['openPrs', 'prs']].map(([c, p]) => [c, () => client.pageDo(p)]),
    ['runPlan', () => client.pickPlan()],
    ['planFirst', async () => {
      if (!client.awake()) return undefined;
      const raw = await vscode.window.showInputBox({ prompt: 'Plan name for Plan First task' });
      const name = typeof raw === 'string' ? raw.trim() : '';
      const named = name && !/[\0\r\n]/.test(name) ? client.titleArgs(name) : undefined;
      if (!named) return undefined;
      const r = await client.runQuiet(['add', '--plan-first', ...named], 15000);
      if (r.ok) await client.changed();
      vscode.window[r.ok ? 'showInformationMessage' : 'showErrorMessage'](r.ok ? `Queued plan-first task: ${name}` : `Plan First failed: ${r.error}`);
    }],
    ['setupWorkspace', async () => {
      if (!client.awake()) return undefined;
      const root = client.root();
      if (!root) return vscode.window.showWarningMessage('Open a workspace folder first.');
      const o = await client.runQuiet(['setup', root, '--json'], 30000);
      if (o.ok) await client.refresh();
      vscode.window[o.ok ? 'showInformationMessage' : 'showErrorMessage'](o.ok ? 'Entomatica workspace is ready.' : `Workspace setup failed: ${o.error}`);
    }],
    ['parkAllAndSweepOrphans', async () => {
      if (!client.awake()) return undefined;
      const planOut = await client.runQuiet(['park', '--json'], 30000);
      if (!planOut.ok) return vscode.window.showErrorMessage(`Park scan failed: ${planOut.error}`);
      let plan; try { plan = JSON.parse(planOut.stdout || '{}'); } catch (e) { return vscode.window.showErrorMessage(`Park scan returned invalid JSON: ${reason(e)}`); }
      const token = plan?.confirmation_token ?? '';
      if (token !== '' && (typeof token !== 'string' || !RE.confirmToken.test(token) || token.startsWith('-'))) return vscode.window.showErrorMessage('Park scan returned an invalid confirmation token.');
      const count = Array.isArray(plan?.to_park) ? plan.to_park.length : 0;
      if (!(await client.confirmModal(`Park ${count} active ${count === 1 ? 'session' : 'sessions'} and look for leftover worktrees?`, '', 'Confirm'))) return undefined;
      const parked = token ? await client.runQuiet(['park', '--confirm', token, '--json'], 30000) : { ok: !count, stdout: '', error: 'The scan gave no confirmation token, so nothing was stopped.' };
      if (!parked.ok) return client.bell.push({ kind: 'error', title: 'Park and sweep failed', detail: String(parked.error || '') });
      const report = parseJson(parked.stdout, undefined), done = Array.isArray(report?.parked_ids) ? report.parked_ids.length : count;
      const missed = (Array.isArray(report?.errors) ? report.errors : []).filter(Array.isArray).map(([id, why]) => `#${id} could not be stopped: ${why}.`);
      const swept = await client.runQuiet(['sweep', '--json'], 30000);
      const sweptData = swept.ok ? parseJson(swept.stdout) : undefined;
      const left = Array.isArray(sweptData?.orphan_worktrees) ? sweptData.orphan_worktrees.length : undefined;
      const folders = left === undefined ? 'The leftover worktrees could not be read.' : left ? `${left} leftover ${left === 1 ? 'worktree' : 'worktrees'}: run  entomatica sweep  to see and remove.` : 'No leftover worktrees.';
      await client.changed();
      return client.bell.push({ kind: missed.length ? 'error' : 'info', title: missed.length ? 'Not every session was parked' : 'Sessions parked', detail: [`${done} ${done === 1 ? 'session' : 'sessions'} parked.`, ...missed, folders].join(' ') });
    }],
    ['setupLocalSpeech', () => require('./speech-wizard.js').runLocalSpeechWizard({ vscode, config: { update: (k, v) => client.saveSpeech({ [k]: v }), updateMany: (vals) => client.saveSpeech(vals) } })],
    ['parakeetFiles', async () => { const read = client.speechReader(), options = speech.speechSettings((k, fb) => (k === 'provider' ? 'parakeet' : read(k, fb))); const run = require('./speech-wizard.js').runParakeetFileCommand({ vscode, options, signal: client.ending.signal }); client.fileRuns.add(run); try { return await run; } catch (e) { return client.err(reason(e)); } finally { client.fileRuns.delete(run); } }],
  ];
  context.subscriptions.push(
    vscode.window.registerWebviewViewProvider(VIEW, { resolveWebviewView: (v) => client.showIn(v) }, { webviewOptions: { retainContextWhenHidden: true } }),
    ...commands.map(([name, fn]) => vscode.commands.registerCommand('entomatica.' + name, fn)),
    vscode.workspace.registerTextDocumentContentProvider(BASE_SCHEME, { provideTextDocumentContent: (u) => client.sideText(u) }),
    vscode.workspace.registerTextDocumentContentProvider(TRANSCRIPT_SCHEME, { provideTextDocumentContent: (u) => client.transcriptText(u) }),
    ...(vscode.window.registerWebviewPanelSerializer ? [vscode.window.registerWebviewPanelSerializer(agy.VIEW_TYPE, { deserializeWebviewPanel: (tab, state) => client.restoreAgyTab(tab, state) })] : []),
  );
  if (vscode.comments?.createCommentController) {
    createReviewEditor({
      vscode, cli: (args) => client.runQuiet(args, 60000).then((o) => { if (!o.ok) throw new Error(o.error || 'review command failed'); return o.stdout; }),
      models: async () => { if (!client.models) await client.readModels(); return Object.keys(PROVIDERS).flatMap((p) => ((client.models?.[p]?.choices) || []).filter((c) => !c.hidden).map((c) => ({ label: c.label, description: PROVIDERS[p], provider: p, model: c.value }))); },
      tasks: () => (client.state?.mode === 'board' && client.board ? client.board.tasks : []).filter((t) => t.isolated && t.attempt > 0).map((t) => ({ id: t.id, title: t.title, state: t.state })).reverse(),
      start: async (id) => { if (await client.until(() => client.task(id))) await client.start(id, true); },
    }).register(context);
  } else for (const cmd of Object.values(REVIEW_COMMANDS)) context.subscriptions.push(vscode.commands.registerCommand(cmd, () => client.info('inline diff review requires a host with the Comments API.')));
  client.refresh();
  return (current = client);
}
let current;
function deactivate() {
  const c = current; current = undefined;
  destroyAgyAgent();
  if (!c) return undefined;
  const children = [];
  if (c.feed?.child) children.push(c.feed.child);
  for (const o of c.owners?.values?.() || []) if (o?.child && !o.gone) children.push(o.child);
  if (c.cardTerminals?.liveChildren) children.push(...c.cardTerminals.liveChildren());
  const waits = children.map((child) => {
    if (isChildDone(child) || typeof child.once !== 'function') return Promise.resolve();
    return new Promise((resolve) => {
      let settled = false;
      const finish = () => { if (!settled) { settled = true; clearTimeout(t); resolve(); } };
      child.once('close', finish);
      child.once('exit', finish);
      const t = setTimer(() => { try { if (!child.killed && child.exitCode === null) child.kill(); } catch { /* gone */ } finish(); }, 800);
    });
  });
  const saved = c.saveReloadState ? c.saveReloadState(true) : undefined;
  const dict = c.cancelDictation();
  c.dispose();
  // A transcription of files is ended by that; its temporary folder is given a moment to go.
  if (c.fileRuns.size) waits.push(Promise.race([Promise.allSettled([...c.fileRuns]), new Promise((done) => setTimeout(done, 1500))]));
  if (saved) waits.push(Promise.race([Promise.resolve(saved), new Promise((done) => setTimeout(done, 500))]));
  if (!waits.length) return dict;
  return Promise.allSettled([dict, ...waits]).then(() => undefined);
}

module.exports = {
  activate, deactivate, which, bundledCliPath, bundledCodex, splitCommand, atLeast, taskList, checkList,
  noticeOf, transcriptOf, tabColumn, safeAttachName, decodeAttachment, policyPrefArgs, ATTACH_MAX_BYTES,
};
