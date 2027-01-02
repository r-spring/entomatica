'use strict';
// Unified 4-provider panel engine: Claude wrapper panel, Antigravity server/tabs/owners,
// and Codex & Grok relay panels.
//
// Extracted from clients/vscode/extension.js (GPL-3.0-only).

const cp = require('child_process');
const fs = require('fs');
const os = require('os');
const path = require('path');
const agy = require('../antigravity.js');
const grokPanel = require('../grok-panel.js');
const { keepRelayAsync, keepWrapperAsync, keepGrokRelayAsync, relayIn, wrapperIn } = require('../codex-relay.js');
const {
  cliEnv, defaultRelayMaxAgeMs, endChild, inside, isFileAsync, isObj, isUncPath, parseJson, pipeJsonLines,
  reason, relayAnnounced, relayBefore, relayBeside, relayConnectPlan, relayDisconnectPlan,
  relaySetting, samePath, setTimer, stripErr, tmpFile, writeJsonAtomicAsync,
} = require('../host-util.js');
const {
  BYPASS_KEY, CLAUDE_EXT, CODEX_BEFORE, CODEX_COOLDOWN_MS, CODEX_EDITOR, CODEX_EXT,
  CODEX_KEY, CODEX_SEC, IN_SESSION, LIM, MS, OPEN_PANEL, PANEL_SPECS, RE, RELOAD_STATE_KEY, VER, WINDOWS,
  WRAPPER_KEY, WRAPPER_SEC,
  bundledCodex, cleanAgyOrchestrator, collectSwarmWorkerIds, createAgyDiskScanner, dropCodexLeftover, exec, expandHome, firstLine, hasDiskActiveInSubtree, homeDir,
  isClaudeTab, isEntomaticalRelay, isExec, isForeignRelay, isOurRelay, isOurWrapper, labelFits,
  positive, providerName, saysOpen, selectActiveAgyConversations, short, which,
} = require('./helpers.js');

// A task number can refer to a later attempt, even during one editor reload.
function runIdentity(t) {
  return { id: t.id, attempt: t.attempt, provider: t.provider || '', place: t.place || 'terminal', account: t.account || '', session: t.session || '' };
}
function sameRun(saved, task) {
  if (!task) return false;
  const live = runIdentity(task);
  return Object.keys(live).every((k) => live[k] === saved[k]);
}

function createProvidersMethods(rt) {
  const { vscode, cliPath, globalSetting, agyHost } = rt;

  return {
    cachedPanel(kind, key, fresh, compute) {
      if (!fresh) { const hit = this.panelCache.get(kind); if (hit && hit.key === key && Date.now() - hit.at < MS.panelTtl) return hit.val; }
      const val = compute();
      this.panelCache.set(kind, { key, val, at: Date.now() });
      return val;
    },

    panelConnected() { const v = relaySetting(vscode, WRAPPER_SEC, WRAPPER_KEY); return isOurWrapper(v) && isExec(v); },

    bypassTurnedOff() {
      const c = vscode.workspace.getConfiguration(WRAPPER_SEC);
      const info = c.inspect && c.inspect(BYPASS_KEY);
      if (info && typeof info === 'object') return info.globalValue !== true;
      return c.get(BYPASS_KEY) !== true;
    },

    claudePanelState(fresh = false) {
      if (!vscode.extensions.getExtension(CLAUDE_EXT)) return 'missing';
      const val = relaySetting(vscode, WRAPPER_SEC, WRAPPER_KEY);
      return !isOurWrapper(val) ? 'off' : this.cachedPanel('claude', val, fresh, () => (isExec(val) ? 'connected' : 'broken'));
    },

    dropPanel(kind) { this.panelCache.delete(kind); this.setState(); },

    async refreshPanelBinary({ cacheKey, keptField, sec, key, binName, isOurs, copy, remoteBefore = false, onUpdated, onError }) {
      if (this.gone || !this.trusted || this[keptField] === this.command) return;
      if (remoteBefore && vscode.env.remoteName) return;
      const cfg = vscode.workspace.getConfiguration(sec), cur = relaySetting(vscode, sec, key), cli = cliPath(), home = homeDir();
      if (!isOurs(cur) || !cli || !home) return;
      const beside = relayBeside(cli, binName, WINDOWS);
      if (!isExec(beside)) return;
      try {
        const target = await copy({ cli, beside, home, version: this.command });
        if (samePath(cur, target) || (!remoteBefore && vscode.env.remoteName)) { this[keptField] = this.command; return; }
        await cfg.update(key, target, vscode.ConfigurationTarget.Global);
        this[keptField] = this.command; this.dropPanel(cacheKey);
        onUpdated(target, cur);
      } catch (e) { onError(e, cur); }
    },

    claudeByItself() {
      return this.refreshPanelBinary({
        cacheKey: 'claude', keptField: 'claudeKept', sec: WRAPPER_SEC, key: WRAPPER_KEY, binName: 'entomatica-claude',
        isOurs: isOurWrapper, copy: ({ cli, home, version }) => keepWrapperAsync(cli, home, version),
        onUpdated: (wrapper, cur) => this.info(`Claude\u2019s panel now runs the same command as this board, from ${wrapper}, and updates with it. claudeCode.claudeProcessWrapper named ${cur}. A conversation already open keeps the old command until it is stopped and resumed.`),
        onError: (e, cur) => this.warn(`the command Claude\u2019s panel runs could not be brought up to date, so it still runs ${cur}. ${reason(e)}`),
      });
    },

    async allowBypass(task) {
      if (task.permission !== 'bypass') return true;
      const cfg = vscode.workspace.getConfiguration(WRAPPER_SEC);
      if (!this.bypassTurnedOff() && cfg.get(BYPASS_KEY) === true) return true;
      const name = `#${task.id} ${short(task.title)}`;
      if (!(await this.confirmModal('Allow Bypass permissions in Claude\u2019s panel?', `${name} is set to Bypass permissions, which is not enabled in your user settings (${WRAPPER_SEC}.${BYPASS_KEY}). Allowing it enables that setting for this VS Code profile. Every Claude conversation can then be put in that mode, and each stays in its own until you do.`, 'Allow and open'))) return false;
      try { await cfg.update(BYPASS_KEY, true, vscode.ConfigurationTarget.Global); }
      catch (e) { this.err(`${name} was not opened. It is set to Bypass permissions, and Claude\u2019s panel could not be made to allow that. ${reason(e)}`); return false; }
      Promise.resolve(this.info(`Claude\u2019s panel now allows Bypass permissions in this VS Code profile, because ${name} is set to it. Other conversations stay in their own mode.`, 'Show the setting')).then((a) => (a === 'Show the setting' ? vscode.commands.executeCommand('workbench.action.openSettings', `${WRAPPER_SEC}.${BYPASS_KEY}`) : undefined), () => {});
      return true;
    },

    async connectClaudePanel(lead = '') {
      if (vscode.env?.remoteName) { this.err(`connecting Claude\u2019s panel is not supported in a remote window (${vscode.env.remoteName}). Connect it in a local VS Code window.`); return false; }
      if (!vscode.extensions.getExtension(CLAUDE_EXT)) { this.err('the Claude Code extension is not installed in this VS Code profile.'); return false; }
      const cli = cliPath(), home = homeDir();
      if (!cli) { this.err('the entomatica command was not found. Install it first.'); return false; }
      const beside = relayBeside(cli, 'entomatica-claude', WINDOWS);
      if (!isExec(beside)) { this.err(`entomatica-claude was not found beside the entomatica command, at ${beside}. Install the command again.`); return false; }
      if (!home) { this.err('ENTOMATICA_HOME must be a full path.'); return false; }
      const cfg = vscode.workspace.getConfiguration(WRAPPER_SEC), cur = relaySetting(vscode, WRAPPER_SEC, WRAPPER_KEY);
      if (isOurWrapper(cur) && isExec(cur)) { if (!lead) this.info('Claude\u2019s panel is already connected.'); return true; }
      const wrapper = wrapperIn(home), inner = path.join(home, 'claude-inner-wrapper'), other = cur && !isOurWrapper(cur) ? cur : '', otherExp = expandHome(other), keep = otherExp ? (path.isAbsolute(otherExp) && isExec(otherExp) ? otherExp : which(otherExp)) : undefined;
      // Left by an earlier Connect: entomatica-claude would still run what the setting no longer names.
      const stale = !keep && !isOurWrapper(cur) ? firstLine(inner) : '';
      const detail = [
        'Every Claude panel conversation in this VS Code profile will start through entomatica-claude:', wrapper,
        'It is a copy of the one this board uses, brought up to date with it. It passes straight through unless a board task is waiting to open in the panel.',
        ...(keep ? ['', `The program this setting names now keeps running after it. Its path is saved in ${inner}:`, keep] : other ? ['', `The setting now names ${other}, which was not found as a program, so it would stop running.`] : []),
        ...(stale ? ['', `${inner} still names a program from an earlier Connect, ${stale}. It is deleted, so that program no longer runs.`] : []),
        '', 'Entomatica: Disconnect Claude\u2019s Panel puts the setting back.',
      ].join('\n');
      if (!(await this.confirmModal((lead ? lead + ' ' : '') + 'Connect Claude\u2019s panel to Entomatica?', detail, 'Connect', 'info'))) return false;
      try {
        await keepWrapperAsync(cli, home, this.command);
        if (keep) { await fs.promises.mkdir(home, { recursive: true, mode: 0o700 }); await fs.promises.writeFile(inner, keep, { encoding: 'utf8', mode: 0o600 }); }
        else if (stale) await fs.promises.rm(inner, { force: true });
        const earlier = this.context.globalState.get('claudePanelBefore');
        await this.context.globalState.update('claudePanelBefore', isOurWrapper(cur) && earlier ? earlier : { value: other, inner: keep || '' });
        await cfg.update(WRAPPER_KEY, wrapper, vscode.ConfigurationTarget.Global);
      } catch (e) { this.err('Claude\u2019s panel could not be connected. ' + reason(e)); return false; }
      this.dropPanel('claude'); this.info('Claude\u2019s panel is connected.');
      return true;
    },

    async disconnectClaudePanel() {
      const cfg = vscode.workspace.getConfiguration(WRAPPER_SEC), cur = relaySetting(vscode, WRAPPER_SEC, WRAPPER_KEY);
      if (!isOurWrapper(cur)) { this.info('Claude\u2019s panel is not connected.'); return false; }
      const home = homeDir(), inner = home ? path.join(home, 'claude-inner-wrapper') : '', saved = inner ? firstLine(inner) : '';
      const earlier = this.context.globalState.get('claudePanelBefore'), before = earlier ? String(earlier.value || '') : saved, remove = saved && (earlier ? saved === earlier.inner : true);
      const detail = [before ? `The setting goes back to ${before}.` : 'The setting is removed, so Claude\u2019s panel starts Claude directly.', remove ? `${inner} is deleted.` : '', 'A task waiting for the panel returns to Queued within two minutes.'].filter(Boolean).join(' ');
      if (!(await this.confirmModal('Disconnect Claude\u2019s panel from Entomatica?', detail, 'Disconnect', 'info'))) return false;
      try {
        await cfg.update(WRAPPER_KEY, before || undefined, vscode.ConfigurationTarget.Global);
        if (remove) await fs.promises.rm(inner, { force: true });
        await this.context.globalState.update('claudePanelBefore', undefined);
      } catch (e) { this.err('Claude\u2019s panel could not be disconnected. ' + reason(e)); return false; }
      this.dropPanel('claude'); this.info('Claude\u2019s panel is disconnected.');
      return true;
    },

    async prepareClaudePanelResume(task) {
      const session = typeof task.session === 'string' ? task.session.trim() : '', root = this.root();
      if (!session || !/^[A-Za-z0-9_-]{8,128}$/.test(session) || !root) return;
      const defDir = path.join(os.homedir(), '.claude'), tAt = (d, c) => path.join(d, 'projects', String(c || '').replace(/[^A-Za-z0-9]/g, '-'), `${session}.jsonl`);
      const envDir = expandHome(String(process.env.CLAUDE_CONFIG_DIR || '').trim());
      const edDir = envDir && path.isAbsolute(envDir) ? envDir : defDir;
      let ideDir = edDir;
      try {
        const hit = (vscode.workspace.getConfiguration(WRAPPER_SEC).get('environmentVariables') || []).find((e) => {
          if (!e || typeof e.name !== 'string' || e.name.toUpperCase() !== 'CLAUDE_CONFIG_DIR' || typeof e.value !== 'string') return false;
          const v = expandHome(e.value.trim());
          return Boolean(v && path.isAbsolute(v));
        });
        if (hit) ideDir = expandHome(hit.value.trim());
      } catch { /* fallback */ }
      const taskCwd = task.isolated ? path.join(root, '.entomatica', 'worktrees', String(task.id)) : root, dirs = [];
      const add = (d) => { if (d && typeof d === 'string' && !dirs.some((x) => samePath(x, d))) dirs.push(d); };
      const isDirAsync = (p) => fs.promises.stat(p).then((s) => s.isDirectory(), () => false);
      let taskDir = defDir;
      if (typeof task.account === 'string' && RE.account.test(task.account)) {
        const named = (a) => a?.provider === 'claude' && a.name === task.account;
        let row = this.accounts?.find(named) || this.usage?.find((r) => r?.provider === 'claude' && r.accounts?.includes(task.account));
        // An existing task can still use a removed alias. Resolve it before guessing from the folder name.
        if (!row) row = (await this.readList(['account', 'list', '--hidden', '--json'], true))?.find((a) => a?.hidden === true && named(a));
        const entoHome = homeDir();
        const entoAcct = entoHome ? path.join(entoHome, 'sign-ins', 'claude', task.account) : '';
        const g = path.join(os.homedir(), '.claude-accounts', task.account);
        if (typeof row?.dir === 'string' && (!row.dir || path.isAbsolute(row.dir))) taskDir = row.dir || defDir;
        else if (entoAcct && await isDirAsync(entoAcct)) taskDir = entoAcct;
        else if (await isDirAsync(g)) taskDir = g;
      }
      for (const d of [taskDir, ideDir, edDir, defDir, ...(Array.isArray(this.usage) ? this.usage.filter((r) => r?.provider === 'claude' && typeof r.dir === 'string').map((r) => r.dir.trim()) : [])]) add(d);
      let real = '';
      for (const p of [tAt(taskDir, taskCwd), tAt(taskDir, root), tAt(ideDir, root), tAt(defDir, taskCwd), tAt(defDir, root)]) if (await isFileAsync(p)) { real = p; break; }
      if (!real) {
        let best = -1;
        for (const dir of dirs) {
          for (const e of (await fs.promises.readdir(path.join(dir, 'projects'), { withFileTypes: true }).catch(() => []))) {
            if (!e.isDirectory()) continue;
            const c = path.join(dir, 'projects', e.name, `${session}.jsonl`), st = await fs.promises.stat(c).catch(() => null);
            if (st?.isFile() && st.size > best) { real = c; best = st.size; }
          }
        }
      }
      if (!real) return;
      for (const dest of [tAt(taskDir, taskCwd), tAt(ideDir, root), tAt(edDir, root)]) {
        if (samePath(real, dest) || await fs.promises.stat(dest).then(() => true, () => false)) continue;
        try {
          await fs.promises.mkdir(path.dirname(dest), { recursive: true });
          try { await fs.promises.link(real, dest); } catch (err) {
            if (err?.code !== 'EEXIST') {
              const tmp = tmpFile(dest, 4);
              try { await fs.promises.copyFile(real, tmp); await fs.promises.rename(tmp, dest); }
              catch (copyErr) { await fs.promises.rm(tmp, { force: true }).catch(() => {}); throw copyErr; }
            }
          }
        } catch (err) { this.panelLog('claude', 'Entomatica: Claude\u2019s panel', `could not prepare resume transcript ${dest}: ${reason(err)}`); }
      }
    },

    async startInPanel(task, automatic = false, opts = {}) {
      if (task.provider === 'antigravity') return this.startInAntigravity(task, automatic, opts);
      if (task.provider === 'codex' && this.has('codex')) return this.startRelayPanel('codex', task, automatic, opts);
      // Grok's extension draws only the sessions it opened itself, and opens none by id: a new one would run unseen.
      if (task.provider === 'grok' && this.has('grok') && !task.session) return this.offerPlace(task, `Task #${task.id} was not started: Grok\u2019s panel cannot show a conversation that the board starts. Open it in a terminal instead.`);
      if (task.provider === 'grok' && this.has('grok')) return this.startRelayPanel('grok', task, automatic, opts);
      if (task.provider !== 'claude') return this.offerPlace(task, `Task #${task.id} opens in ${providerName(task)}\u2019s panel, and only Claude\u2019s panel is connected so far.`);
      if (!vscode.extensions.getExtension(CLAUDE_EXT)) return this.offerPlace(task, `Task #${task.id} opens in Claude\u2019s panel, but the Claude Code extension is not installed in this VS Code profile.`);
      const id = task.id, key = `claude:${id}`;
      if (this.panelStarting.has(key)) return;
      this.panelStarting.add(key);
      let failed;
      try {
        if (!this.panelConnected() && !(await this.connectClaudePanel(`Task #${id} opens in Claude\u2019s panel, which is not connected to Entomatica yet.`))) return;
        if (!(await this.allowBypass(task))) return;
        if (task.session) { await this.closeClaudeTab(task); await this.prepareClaudePanelResume(task); }
        if ((!task.ticket || opts.freshTicket) && !(await this.run(['start', String(id)]))) return;
        const col = this.tabColumn(automatic);
        let session = task.session;
        if (session) { const now = await this.readObj(['show', String(id), '--json'], true); if (now?.task?.id === id) session = now.task.session; }
        try { await vscode.commands.executeCommand(OPEN_PANEL, ...(col !== undefined ? [session || undefined, undefined, col] : session ? [session] : [])); }
        catch (e) { failed = reason(e); }
      } finally { this.panelStarting.delete(key); }
      if (failed === undefined || (await this.err(`Claude\u2019s panel did not open (${failed}). Task #${id} returns to Queued within two minutes.`, 'Retry')) !== 'Retry') return;
      // The start above holds for two minutes. Only a task that is back in Queued is started again.
      await this.until(() => this.task(id)?.ticket);
      return this.startInPanel(this.task(id) || task, automatic);
    },

    async showInClaude(task) {
      const groups = vscode.window.tabGroups, front = () => groups?.activeTabGroup?.activeTab, before = front();
      await this.prepareClaudePanelResume(task);
      try { await vscode.commands.executeCommand(OPEN_PANEL, task.session); } catch (e) { return void this.err(`Claude\u2019s panel did not open (${reason(e)}).`); }
      if (task.state !== 'running') return;
      // These keys go to whichever Claude tab is in front, so it has to be this conversation's: one that was there already
      // only if it is known to be, and one that has just come only if it does not carry another task's title.
      if (groups) {
        const named = (tab, x) => labelFits(String(tab?.label || ''), String(x.title || '').trim());
        const another = (tab) => (this.board?.tasks || []).some((x) => x.id !== task.id && IN_SESSION.includes(x.state) && named(tab, x));
        const own = (tab) => isClaudeTab(tab) && (this.claudeTabs.get(tab) === task.session || (named(tab, task) && !another(tab)));
        if (await this.until(() => front() !== before, own(before) ? 500 : 3000)) await new Promise((r) => setTimeout(r, 200));
        const tab = front();
        if (!isClaudeTab(tab) || (tab === before ? !own(tab) : another(tab) && !named(tab, task))) return;
        this.claudeTabs.set(tab, task.session);
      }
      await this.tryCommands(['claude-vscode.focusLastMessage'], ...Array(task.attention === 'asked' ? 20 : 2).fill(['claude-vscode.nextPrompt']));
      const ed = vscode.window.activeTextEditor;
      if (!ed || ed.selection.isEmpty) await this.tryCommands(['claude-vscode.focus', 'keyboardOnly']);
    },

    antigravity() { return this.agyPanel || (this.agyPanel = agy.create(this.agyHost || agyHost())); },
    agyDiskSnapshot(seedIds) {
      try {
        if (!this.agyDiskScanner) this.agyDiskScanner = createAgyDiskScanner();
        return this.agyDiskScanner.scan(seedIds);
      } catch {
        return { extraLinks: new Map(), diskActive: new Set(), killedIds: new Set() };
      }
    },
    hasActiveAgent(taskId) {
      const m = this.agents?.get(taskId);
      if (!(m instanceof Map)) return false;
      for (const a of m.values()) if (a && !a.group && a.state === 'running') return true;
      return false;
    },
    // Strictly downward work check (own RPC/disk swarm/subagents, live agents, and descendant subcards).
    // Never reads ancestor state so parent and child can never mutually latch each other in `running`.
    hasDownwardActiveWork(taskId, convId, convs, diskActive, extraLinks, killedIds) {
      const isKilled = (id, c) => Boolean(c?.killed || (killedIds instanceof Set && killedIds.has(id)));
      const c = convId && convs instanceof Map ? convs.get(convId) : undefined;
      if (c && !isKilled(convId, c) && (c.running || c.waiting)) return true;
      if (convId && hasDiskActiveInSubtree(convId, diskActive, extraLinks, convs, killedIds)) return true;
      if (positive(taskId) && this.hasActiveAgent(taskId)) return true;
      const tasks = Array.isArray(this.board?.tasks) ? this.board.tasks : [];
      if (!positive(taskId) || !tasks.length) return false;
      const children = new Map();
      for (const t of tasks) {
        if (!t || !positive(t.parent) || !positive(t.id) || t.parent === t.id) continue;
        let list = children.get(t.parent);
        if (!list) children.set(t.parent, (list = []));
        list.push(t);
      }
      const seen = new Set([taskId]), stack = [taskId];
      while (stack.length) {
        const cur = stack.pop();
        for (const d of children.get(cur) || []) {
          if (seen.has(d.id)) continue;
          seen.add(d.id);
          if (d.state === 'done') continue;
          if ((d.state === 'starting' || d.state === 'running') && d.attention !== 'idle') return true;
          if (this.hasActiveAgent(d.id)) return true;
          if (d.provider === 'antigravity' && d.session && d.state !== 'queued' && d.state !== 'failed') {
            const dc = convs instanceof Map ? convs.get(d.session) : undefined;
            if (dc && !isKilled(d.session, dc) && (dc.running || dc.waiting)) return true;
            if (hasDiskActiveInSubtree(d.session, diskActive, extraLinks, convs, killedIds)) return true;
          }
          stack.push(d.id);
        }
      }
      return false;
    },
    panelLog(k, title, t) { try { this.channel(k, title).appendLine(`${new Date().toISOString()} ${t}`); } catch { /* ignore */ } },
    agyLog(t) { this.panelLog('agy', 'Entomatica: Antigravity\u2019s panel', t); },
    codexLog(t) { this.panelLog('codex', 'Entomatica: Codex\u2019s panel', t); },
    darkTheme() { const k = vscode.window.activeColorTheme?.kind, l = vscode.ColorThemeKind ? [vscode.ColorThemeKind.Light, vscode.ColorThemeKind.HighContrastLight] : [1, 4]; return !l.includes(k); },

    async agreePanel(kind, lead = '') {
      const s = PANEL_SPECS[kind];
      if (!s || !s.agreeKey || this.context.globalState.get(s.agreeKey) === true) return true;
      if (!(await this.confirmModal((lead ? lead + ' ' : '') + s.agreeTitle, s.agreeDetail, s.agreeBtn))) return false;
      await this.context.globalState.update(s.agreeKey, true);
      return true;
    },

    saveReloadState(syncNow = false) {
      if (this.gone && !syncNow) return undefined;
      const root = this.root();
      if (!root || !this.context?.workspaceState?.update) return undefined;
      // The first board frame may adopt surviving terminals before reading the old manifest.
      if (!syncNow && !this.reloadResumeChecked) return undefined;
      const byId = new Map();
      const put = (t) => {
        if (positive(t?.attempt) && positive(t.id) && ['starting', 'running'].includes(t.state)) byId.set(t.id, runIdentity(t));
      };
      for (const o of (this.owners || new Map()).values()) {
        if (!o || o.gone || !positive(o.id)) continue;
        const t = this.task(o.id);
        const session = o.conversation || o.thread || o.session || t?.session || '';
        if (!session || t?.provider !== o.kind || t.place !== 'panel' || session !== t.session || (o.ready?.attempt && t.attempt !== o.ready.attempt)) continue;
        put(t);
      }
      for (const t of Array.isArray(this.board?.tasks) ? this.board.tasks : []) {
        if (!t || !positive(t.id) || !t.session) continue;
        if (t.provider === 'claude' && t.place === 'panel') put(t);
      }
      for (const id of (this.terminals || new Map()).keys()) {
        const t = this.task(id);
        if (t && t.place !== 'panel') put(t);
      }
      const tasks = [...byId.values()];
      if (!tasks.length) {
        const prev = this.context.workspaceState.get(RELOAD_STATE_KEY);
        if (prev && samePath(prev.root, root)) return this.context.workspaceState.update(RELOAD_STATE_KEY, undefined);
        return undefined;
      }
      return this.context.workspaceState.update(RELOAD_STATE_KEY, { root, at: Date.now(), tasks });
    },

    spawnOwner(id, root, cli, kind = 'antigravity', attach = false) {
      let child;
      try {
        child = kind === 'grok' ? grokPanel.spawnGrokOwner(cp, cli, root, id, process.pid, attach)
          : cp.spawn(cli, ['--project', root, 'panel', String(id), ...(attach ? ['--attach'] : []), ...(kind === 'codex' ? ['--window', String(process.pid)] : [])], { cwd: root, env: cliEnv(), windowsHide: true, stdio: ['pipe', 'pipe', 'pipe'] });
      } catch (e) { return { error: reason(e) }; }
      const owner = { id, kind, child, said: '', waiters: [], conversation: '', thread: '', session: '', told: '', running: false, settle: 0, missing: 0, closing: false, gone: false, quiet: false, title: '', folder: '', model: '', effort: '', orchestrator: undefined, sending: 0 };
      owner.first = this.ownerAnswer(owner, (m) => isObj(m.ready), MS.ready);
      pipeJsonLines(child.stdout, (m) => (kind === 'codex' ? this.relaySaid('codex', owner, m) : kind === 'grok' ? this.grokSaid(owner, m) : this.ownerSaid(owner, m)), (err) => {
        const msg = `#${owner.id}: owner stream error: ${reason(err)}`;
        if (kind === 'codex' || kind === 'grok') this.codexLog(`${PANEL_SPECS[kind].logPrefix}${msg}`);
        else this.agyLog(msg);
      });
      child.stderr.setEncoding('utf8'); child.stderr.on('data', (c) => { owner.said = (owner.said + c).slice(-2000); });
      child.stdin.on('error', () => {}); child.on('error', (e) => this.ownerGone(owner, reason(e))); child.on('close', () => this.ownerGone(owner));
      return owner;
    },

    ownerAnswer(owner, test, ms) {
      if (owner.gone) return Promise.resolve(undefined);
      return new Promise((resolve) => {
        const w = { test, done: (m) => (clearTimeout(w.timer), resolve(m)) };
        w.timer = setTimer(() => { owner.waiters = owner.waiters.filter((x) => x !== w); resolve(undefined); }, ms);
        owner.waiters.push(w);
      });
    },

    tellOwner(owner, line) { if (!owner.gone) { if (line.end) owner.closing = true; try { owner.child.stdin.write(JSON.stringify(line) + '\n'); } catch { /* gone */ } } },
    tellState(owner, state) { if (owner.told !== state && !owner.closing) { owner.told = state; this.tellOwner(owner, { state }); } },
    settleWaiter(owner, m) { const w = owner.waiters.find((x) => x.test(m)); if (w) { owner.waiters = owner.waiters.filter((x) => x !== w); w.done(m); } },
    closeOwner(owner) { owner.closing = true; endChild(owner.child, 5000); },

    ownerSaid(owner, m) {
      this.settleWaiter(owner, m);
      if (typeof m.error === 'string') this.agyLog(`#${owner.id}: the board refused a line: ${m.error}`);
      else if (m.ask === 'stop') this.ownerStop(owner);
      else if (isObj(m.goal)) this.post({ type: 'codexGoal', id: owner.id, goal: m.goal });
      else if (isObj(m.ended)) { owner.closing = true; owner.ended = m.ended; this.agyLog(`#${owner.id}: ended (${m.ended.how}${m.ended.why ? ': ' + m.ended.why : ''}), now ${m.ended.state}`); }
      else if (m.ask !== undefined) this.agyLog(`#${owner.id}: an ask this window does not know: ${JSON.stringify(m.ask)}`);
    },

    async ownerStop(owner) {
      if (owner.closing || owner.gone || owner.stopping) return;
      owner.stopping = true;
      if (!owner.conversation) return this.tellOwner(owner, { end: 'stopped', why: 'Stopped before its conversation began' });
      let why = 'Stopped from the board';
      try {
        const { extraLinks } = this.agyDiskSnapshot([owner.conversation]);
        await this.antigravity().stop(owner.conversation, extraLinks);
      } catch (e) { why = `Stopped from the board, but Antigravity\u2019s panel did not confirm the cancel: ${reason(e)}`; }
      this.tellOwner(owner, { end: 'stopped', why });
    },

    ownerGone(owner, why = '') {
      if (owner.gone) return;
      owner.gone = true; owner.closing = true;
      for (const w of owner.waiters.splice(0)) w.done(undefined);
      if (this.owners.get(owner.id) === owner) this.owners.delete(owner.id);
      if (owner.kind === 'codex' || owner.kind === 'grok') this.panelCache.delete(owner.kind);
      this.wakeWaiters();
      if (owner.ready && !owner.ended && !this.gone) {
        const said = stripErr(why || owner.said), spec = PANEL_SPECS[owner.kind] || PANEL_SPECS.antigravity;
        if (owner.kind === 'codex' || owner.kind === 'grok') {
          this.codexLog(`${spec.logPrefix}#${owner.id}: its owner ended without a last line${said ? ': ' + said : ''}`);
          if (!owner.quiet) this.warn(`the process that ran #${owner.id} ${short(owner.title || '')} in ${spec.label}\u2019s panel ended without a word${said ? ': ' + said : '.'} Entomatica will move it to Review automatically once its session stops.`);
        } else {
          this.agyLog(`#${owner.id}: its owner ended without a last line${said ? ': ' + said : ''}`);
          if (!owner.quiet) this.warn(`the board stopped following #${owner.id} ${short(owner.title || '')} in Antigravity\u2019s panel${said ? ': ' + said : '.'} Its conversation may still run there.`);
        }
      }
      if (!this.gone) { this.saveReloadState(); this.setState(); this.changed(); }
    },

    async runPanelStart(kind, task, opts, body) {
      const id = task.id, spec = PANEL_SPECS[kind], key = `${kind}:${id}`;
      if (this.panelStarting.has(key)) return;
      if (this.owners.get(id) && !this.owners.get(id).gone) return kind === 'antigravity' ? this.showInAntigravity(task) : this.showInRelayPanel(kind, task);
      if (!vscode.extensions.getExtension(spec.extId)) return this.offerPlace(task, `Task #${id} opens in ${spec.label}\u2019s panel, but the ${spec.label} extension${kind === 'grok' ? ` (${spec.extId})` : ''} is not installed in this VS Code profile.`);
      if (spec.agreeKey && !(await this.agreePanel(kind, `Task #${id} opens in ${spec.label}\u2019s panel.`))) return this.offerPlace(task, `Task #${id} was left where it was: it opens in ${spec.label}\u2019s panel only once you say yes to that.`);
      if (kind !== 'antigravity') {
        const conn = kind === 'codex' ? this.codexPanelState(true) : this.grokPanelState(true);
        if (conn === 'off') {
          if (kind === 'codex') { if (!(await this.codexByItself({ now: true, lead: `task #${id} opens in Codex\u2019s panel. ` }))) await this.connectCodexPanel(`Task #${id} opens in Codex\u2019s panel, which is not connected to Entomatica.`); }
          else await this.toggleGrokPanel(true);
          return;
        }
        if (conn === 'restart') return this.offerCodexRestart(kind === 'codex'
          ? `Entomatica: task #${id} opens in Codex\u2019s panel. It is connected, but Codex in this window has not started through entomatica-codex yet. Restart extensions\u2026, then press Start again.`
          : `Entomatica: task #${id} opens in Grok\u2019s panel. grok.cliPath names entomatica-grok, but Grok in this window has not started through it yet. Restart extensions\u2026, then press Start again.`);
      }
      if (this.panelStarting.has(key) || this.owners.has(id)) return;
      this.panelStarting.add(key);
      try { await body(id, spec); } finally { this.panelStarting.delete(key); this.setState(); }
    },

    async claimAndSpawnOwner(kind, task, opts, automatic) {
      const id = task.id, root = this.root(), cli = cliPath();
      if (!root || !cli || ((!task.ticket || opts.freshTicket) && !(await this.run(['start', String(id)])))) return null;
      const owner = this.spawnOwner(id, root, cli, kind);
      if (owner.error) return { error: owner.error };
      owner.automatic = automatic;
      this.owners.set(id, owner);
      const first = await owner.first;
      return { owner, first };
    },

    startInAntigravity(task, automatic = false, opts = {}) {
      if (!this.has('paneling')) return this.tooOld('Opening a task in Antigravity\u2019s panel', VER.paneling);
      return this.runPanelStart('antigravity', task, opts, async (id) => {
        const failed = (why) => this.offerPlace(task, `Task #${id} did not open in Antigravity\u2019s panel. ${why}`), panel = this.antigravity();
        const reach = await panel.available();
        if (!reach.ok) return failed(reach.error);
        const started = await this.claimAndSpawnOwner('antigravity', task, opts, automatic);
        if (!started) return;
        if (started.error) return failed(`The entomatica command could not be started (${started.error}). The task returns to Queued within two minutes.`);
        const { owner, first } = started;
        if (!first) { this.closeOwner(owner); return failed(stripErr(owner.said) || 'The entomatica command did not say it was ready.'); }
        const r = first.ready;
        Object.assign(owner, { ready: r, title: typeof r.title === 'string' && r.title ? r.title : task.title, folder: typeof r.folder === 'string' ? r.folder : '', model: typeof r.model === 'string' ? r.model : '', effort: typeof r.effort === 'string' ? r.effort : '', orchestrator: cleanAgyOrchestrator(r.orchestrator) });
        const end = (how, why) => { owner.quiet = true; this.tellOwner(owner, { end: how, why }); this.closeOwner(owner); return failed(why); };
        let conv = typeof r.conversation === 'string' && r.conversation ? r.conversation : '', model = '', createdNew = false;
        if (!conv) {
          try { const b = await panel.begin({ folder: owner.folder, repository: typeof r.project === 'string' ? r.project : '', model: owner.model || undefined, effort: owner.effort || undefined, orchestrator: owner.orchestrator }); conv = b.conversation; model = typeof b.model === 'string' ? b.model : ''; createdNew = Boolean(conv); }
          catch (e) { return end('failed', `Antigravity\u2019s panel did not begin its conversation: ${reason(e)}`); }
        }
        const dropNew = async (closeTab) => {
          if (!conv) return;
          if (closeTab || createdNew) await panel.stop(conv).catch(() => undefined);
          if (createdNew) { await panel.archive(conv).catch(() => undefined); if (closeTab) this.agyTabs.get(conv)?.dispose(); }
        };
        if (owner.closing || owner.gone) {
          await dropNew(false);
          this.closeOwner(owner);
          return failed('The board ended the attempt while its conversation was being made. Nothing was sent to it.');
        }
        const rec = this.ownerAnswer(owner, (m) => typeof m.recorded === 'string' || typeof m.error === 'string', MS.record);
        this.tellOwner(owner, { conversation: conv, ...(model ? { model } : {}) });
        const ans = await rec;
        if (!ans || ans.recorded !== conv) {
          await dropNew(false);
          return end('failed', `The board could not record its conversation (${ans && typeof ans.error === 'string' ? ans.error : 'it gave no answer'}), so nothing was sent to it.`);
        }
        // Until its first prompt is in, a rest or an ending the list still shows is not this turn's.
        owner.conversation = conv; owner.sending += 1; this.saveReloadState(); this.setState();
        if (!createdNew && conv && (opts.unarchive || (await panel.conversations(true).catch(() => undefined))?.get(conv)?.archived === true)) {
          await panel.unarchive(conv).catch(() => undefined);
        }
        const unsent = async (why) => { owner.closing = true; await dropNew(true); return end('failed', why); };
        let tab;
        try { tab = await this.openAgyTab(conv, { folder: owner.folder, automatic }); } catch (e) { return createdNew ? unsent(`Its tab did not open: ${reason(e)}`) : end('failed', `Its tab did not open: ${reason(e)}`); }
        const prompt = typeof r.prompt === 'string' ? r.prompt : '';
        if (!automatic && !prompt) this.focusAgyTab(tab);
        if (prompt && !owner.closing && !owner.gone) {
          try { await panel.send(conv, prompt, { model: owner.model || undefined, effort: owner.effort || undefined, orchestrator: owner.orchestrator }); }
          catch (e) { return unsent(`Its first prompt was not sent: ${reason(e)}`); }
          owner.settle = Date.now() + MS.settle; owner.running = true; this.tellState(owner, 'running');
        }
        owner.sending -= 1;
        this.followSoon(!prompt ? 0 : MS.followBusy);
      });
    },

    followSoon(delay) {
      clearTimeout(this.agyFollow); this.agyFollow = undefined;
      const live = [...this.owners.values()].filter((o) => o.conversation && !o.closing && !o.gone);
      if (!live.length || this.gone) return;
      if (this.followingPanels) { this.followPanelsAgain = true; return; }
      const nextDelay = delay !== undefined ? delay
        : live.some((o) => o.running && o.told !== 'waiting') ? MS.followBusy
        : live.some((o) => o.told === 'waiting') ? MS.followWaiting
        : MS.followRest;
      this.agyFollow = setTimer(() => this.followPanels(), nextDelay);
    },

    async followPanels() {
      this.agyFollow = undefined;
      if (this.gone) return;
      if (this.followingPanels) { this.followPanelsAgain = true; return; }
      this.followingPanels = true;
      try {
        const all = await this.antigravity().conversations().catch(() => undefined);
        if (all && !this.gone) {
          const seed = new Set([...all.keys(), ...this.agyTabs.keys()]);
          for (const o of this.owners.values()) if (o?.conversation && !o.closing && !o.gone) seed.add(o.conversation);
          for (const t of Array.isArray(this.board?.tasks) ? this.board.tasks : []) if (t?.provider === 'antigravity' && t.session) seed.add(t.session);
          const { extraLinks, diskActive, killedIds } = this.agyDiskSnapshot(seed);
          const view = agy.propagateParentLinks(all, extraLinks, killedIds);
          for (const o of [...this.owners.values()]) {
            if (!o.conversation || o.closing || o.gone) continue;
            const c = view.get(o.conversation);
            const downward = this.hasDownwardActiveWork(o.id, o.conversation, view, diskActive, extraLinks, killedIds);
            if (!c) {
              if (downward) { o.missing = 0; o.running = true; this.tellState(o, 'running'); continue; }
              if (++o.missing >= 2) this.tellOwner(o, { end: 'gone', why: 'Antigravity\u2019s panel no longer lists its conversation' });
              continue;
            }
            o.missing = 0;
            if (c.waiting || downward) { o.running = true; this.tellState(o, c.waiting ? 'waiting' : 'running'); }
            else if (!o.sending && Date.now() >= o.settle) {
              if (o.running && (c.cancelled || c.failed)) this.tellOwner(o, c.cancelled ? { end: 'stopped', why: 'It was cancelled in Antigravity\u2019s panel' } : { end: 'failed', why: 'Antigravity\u2019s panel says its turn failed' });
              else { o.running = false; this.tellState(o, 'idle'); }
            }
          }
          for (const [c, tab] of this.agyTabs) { const t = view.get(c)?.title; if (t && tab.title !== t) tab.title = t; }
        }
      } finally {
        this.followingPanels = false;
        if (!this.gone) {
          const delay = this.followPanelsAgain ? MS.followBusy : undefined;
          this.followPanelsAgain = false;
          this.followSoon(delay);
        }
      }
    },

    attachedToRun(owner, ready, root, expected) {
      const cur = this.task(owner.id);
      if (!this.gone && this.on() && this.trusted && samePath(root, this.root()) && !owner.gone && !owner.closing &&
          this.owners.get(owner.id) === owner && ready.task === owner.id && ready.conversation === expected.session &&
          ready.attempt === expected.attempt && sameRun(expected, cur) && ['starting', 'running'].includes(cur.state)) return true;
      owner.quiet = true;
      this.tellOwner(owner, { detach: true, why: 'Session changed during reload' });
      this.closeOwner(owner);
      return false;
    },

    async attachAntigravityOwner(task, conv, { openTab = false, initialState = '', automatic = true, convs, diskActive, extraLinks, killedIds, expected } = {}) {
      const id = task?.id, root = this.root(), cli = cliPath();
      if (this.gone || !this.trusted || !this.on() || !positive(id) || !conv || !root || !cli) return false;
      if (!this.has('panelAttach') || this.panelAttachUnsupported) return false;
      const key = `antigravity:${id}`;
      if (this.panelStarting.has(key) || (this.owners.get(id) && !this.owners.get(id).gone)) return false;
      this.panelStarting.add(key);
      try {
        const owner = this.spawnOwner(id, root, cli, 'antigravity', true);
        if (owner.error) return false;
        owner.automatic = automatic; owner.quiet = true;
        this.owners.set(id, owner);
        const first = await owner.first;
        if (!first || !isObj(first.ready)) {
          if (/unknown|unrecognized|usage:/i.test(owner.said || '')) this.panelAttachUnsupported = true;
          this.closeOwner(owner);
          return false;
        }
        const r = first.ready;
        if (expected && !this.attachedToRun(owner, r, root, expected)) return false;
        Object.assign(owner, {
          ready: r, quiet: false,
          title: typeof r.title === 'string' && r.title ? r.title : (task.title || ''),
          folder: typeof r.folder === 'string' ? r.folder : '',
          model: typeof r.model === 'string' ? r.model : '',
          effort: typeof r.effort === 'string' ? r.effort : '',
          orchestrator: cleanAgyOrchestrator(r.orchestrator),
        });
        const rec = this.ownerAnswer(owner, (m) => typeof m.recorded === 'string' || typeof m.error === 'string', MS.record);
        this.tellOwner(owner, { conversation: conv });
        const ans = await rec;
        if (expected && !this.attachedToRun(owner, r, root, expected)) return false;
        if (!ans || ans.recorded !== conv) {
          owner.quiet = true;
          this.tellOwner(owner, { end: 'gone', why: 'Could not re-attach conversation' });
          this.closeOwner(owner);
          return false;
        }
        owner.conversation = conv;
        if (openTab && (!this.agyTabs.has(conv) || !automatic) && this.context.globalState.get('antigravityPanelAgreed') === true && vscode.extensions.getExtension(agy.EXTENSION)) {
          const tab = await this.openAgyTab(conv, { folder: owner.folder, automatic }).catch(() => undefined);
          if (!automatic && tab) await this.focusAgyTab(tab);
          if (expected && !this.attachedToRun(owner, r, root, expected)) return false;
        }
        let nextState = initialState;
        if (nextState === 'idle') {
          const disk = diskActive instanceof Set && extraLinks instanceof Map ? { diskActive, extraLinks, killedIds } : this.agyDiskSnapshot([conv]);
          if (this.hasDownwardActiveWork(id, conv, convs, disk.diskActive, disk.extraLinks, disk.killedIds)) nextState = 'running';
        }
        if (nextState === 'running' || nextState === 'waiting' || nextState === 'idle') {
          owner.running = nextState !== 'idle';
          this.tellState(owner, nextState);
        }
        this.saveReloadState();
        this.setState();
        this.followSoon(MS.followBusy);
        return true;
      } finally {
        this.panelStarting.delete(key);
      }
    },

    async attachRelayPanel(kind, task, opts = {}) {
      const id = task?.id, root = this.root(), cli = cliPath();
      if (this.gone || !this.trusted || !this.on() || !positive(id) || !root || !cli) return false;
      if (!this.has(kind) || !this.has('panelAttach') || this.panelAttachUnsupported) return false;
      const ready = kind === 'codex' ? this.codexAnnounced() : this.grokAnnounced();
      if (!ready) return false;
      const key = `${kind}:${id}`;
      if (this.panelStarting.has(key) || (this.owners.get(id) && !this.owners.get(id).gone)) return false;
      this.panelStarting.add(key);
      try {
        const owner = this.spawnOwner(id, root, cli, kind, true);
        if (owner.error) return false;
        owner.automatic = opts.automatic !== false; owner.quiet = true;
        this.owners.set(id, owner);
        const first = await owner.first;
        if (!first || !isObj(first.ready)) {
          if (/unknown|unrecognized|usage:/i.test(owner.said || '')) this.panelAttachUnsupported = true;
          this.closeOwner(owner);
          return false;
        }
        const r = first.ready;
        if (opts.expected && !this.attachedToRun(owner, r, root, opts.expected)) return false;
        Object.assign(owner, {
          ready: r, quiet: false,
          title: typeof r.title === 'string' && r.title ? r.title : (task.title || ''),
          folder: typeof r.folder === 'string' ? r.folder : '',
          model: typeof r.model === 'string' ? r.model : '',
          ...(kind === 'grok' ? { session: typeof r.conversation === 'string' ? r.conversation : (task.session || '') } : {}),
        });
        this.saveReloadState();
        this.setState();
        return true;
      } finally {
        this.panelStarting.delete(key);
      }
    },

    resumeReloadedTasks() {
      if (this.gone || this.reloadResumeChecked || !this.trusted || !this.on() || !this.board) return;
      this.reloadResumeChecked = true;
      const root = this.root();
      const saved = this.context?.workspaceState?.get?.(RELOAD_STATE_KEY);
      if (!isObj(saved) || !root || !samePath(saved.root, root) || !Array.isArray(saved.tasks)) return;
      if (!Number.isFinite(saved.at) || saved.at > Date.now() || Date.now() - saved.at > MS.reloadResumeTtl) {
        this.context.workspaceState.update(RELOAD_STATE_KEY, undefined);
        return;
      }
      const q = new Map();
      for (const item of saved.tasks) {
        if (isObj(item) && positive(item.id) && positive(item.attempt) && sameRun(item, this.task(item.id))) q.set(item.id, item);
      }
      if (q.size) {
        this.reloadResumeQueue = q;
        this.reloadResumeStartedAt = Date.now();
      }
      this.context.workspaceState.update(RELOAD_STATE_KEY, undefined);
    },

    async reconcileInterruptedPanels() {
      if (this.gone || this.reconcilingPanels || !this.trusted || !this.on()) return;
      const tasks = Array.isArray(this.board?.tasks) ? this.board.tasks : [];
      const queue = this.reloadResumeQueue instanceof Map ? this.reloadResumeQueue : null;
      for (const [id, saved] of queue || []) {
        const task = this.task(id);
        if (!sameRun(saved, task) || this.owners.has(id) || ['done', 'queued'].includes(task.state)
          || Date.now() - this.reloadResumeStartedAt > MS.reloadResumeTtl) queue.delete(id);
      }
      const lost = tasks.filter((t) => t && positive(t.id) && !this.owners.has(t.id)
        && (t.state === 'interrupted' || t.reattaching === true || queue?.has(t.id))).map((t) => ({ ...t, ...runIdentity(t) }));
      if (!lost.length) {
        if (queue && !queue.size) this.reloadResumeQueue = null;
        clearTimeout(this.reconcileTimer); this.reconcileTimer = undefined;
        return;
      }
      const root = this.root(), cli = cliPath();
      if (!root || !cli) return;
      const stillHere = () => !this.gone && this.trusted && this.on() && samePath(root, this.root());
      const current = (t) => {
        const cur = this.task(t.id);
        return stillHere() && sameRun(t, cur) && cur.state === t.state && !this.owners.has(t.id);
      };
      this.reconcilingPanels = true;
      clearTimeout(this.reconcileTimer); this.reconcileTimer = undefined;
      let resolved = false, stillRunning = false;
      const canAttach = this.has('panelAttach') && !this.panelAttachUnsupported;
      try {
        const agyLost = lost.filter((t) => t.provider === 'antigravity' && t.place === 'panel');
        const agyExt = vscode.extensions.getExtension(agy.EXTENSION);
        const noCheck = agyLost.filter((t) => (!t.session || !agyExt) && t.state === 'interrupted');
        const withConv = agyLost.filter((t) => !!t.session && !!agyExt);
        const resolveTasks = async (list) => {
          if (!list.length) return false;
          const results = await Promise.all(list.filter(current).map((t) => exec(cli, ['--project', root, 'resolve', String(t.id)])));
          return results.some((out) => out.ok);
        };
        if (await resolveTasks(noCheck)) resolved = true;
        if (withConv.some(current)) {
          const wantWake = withConv.some((t) => t.reattaching || queue?.has(t.id)) || this.context.globalState.get('antigravityPanelAgreed') === true;
          let all = await this.antigravity().conversations(true).catch(() => undefined);
          if (!all && !this.agyReconcileWoke && wantWake && withConv.some(current)) {
            this.agyReconcileWoke = true;
            all = await this.antigravity().conversations(false).catch(() => undefined);
          }
          if (all instanceof Map) {
            const { extraLinks, diskActive, killedIds } = this.agyDiskSnapshot(new Set([...all.keys(), ...withConv.map((t) => t.session)]));
            const view = agy.propagateParentLinks(all, extraLinks, killedIds);
            const stopped = [];
            for (const t of withConv) {
              if (!current(t)) continue;
              const c = view.get(t.session);
              const downward = this.hasDownwardActiveWork(t.id, t.session, view, diskActive, extraLinks, killedIds);
              const fromReload = Boolean(t.reattaching || (queue?.has(t.id) && ['starting', 'running'].includes(t.state)));
              if (canAttach) {
                if (c && (c.running || c.waiting || downward || fromReload || this.agyTabs.has(t.session))) {
                  const attached = await this.attachAntigravityOwner(t, t.session, {
                    expected: fromReload ? t : undefined,
                    openTab: fromReload && !this.agyTabs.has(t.session),
                    initialState: c.waiting ? 'waiting' : (c.running || downward) ? 'running' : 'idle',
                    convs: view, diskActive, extraLinks, killedIds,
                  });
                  if (attached) { queue?.delete(t.id); resolved = true; }
                  else if (c.running || c.waiting || downward || fromReload) stillRunning = true;
                } else if (downward || (!c && fromReload && Date.now() - (this.reloadResumeStartedAt || 0) < 15000)) {
                  stillRunning = true;
                } else {
                  queue?.delete(t.id);
                  if (t.state === 'interrupted') stopped.push(t);
                }
              } else {
                if (!c ? !downward : (!c.running && !c.waiting && !downward)) stopped.push(t);
                else stillRunning = true;
              }
            }
            if (await resolveTasks(stopped)) resolved = true;
          } else {
            stillRunning = true;
          }
        }
        // Codex & Grok panel re-attachment after reload
        for (const kind of ['codex', 'grok']) {
          const relayLost = lost.filter((t) => t.provider === kind && t.place === 'panel' && t.session
            && ['starting', 'running'].includes(t.state) && (t.reattaching || queue?.has(t.id)));
          if (!relayLost.length) continue;
          if (!canAttach || !this.has(kind)) { for (const t of relayLost) queue?.delete(t.id); continue; }
          const announced = kind === 'codex' ? this.codexAnnounced() : this.grokAnnounced();
          if (!announced) {
            if (Date.now() - (this.reloadResumeStartedAt || 0) < 60000) stillRunning = true;
            else for (const t of relayLost) queue?.delete(t.id);
            continue;
          }
          for (const t of relayLost) {
            if (!current(t)) continue;
            const ok = await this.attachRelayPanel(kind, t, { expected: t });
            if (ok) { queue?.delete(t.id); resolved = true; }
            else if (Date.now() - (this.reloadResumeStartedAt || 0) < 60000) stillRunning = true;
            else queue?.delete(t.id);
          }
        }
        // Claude panel & terminals from reloadResumeQueue
        if (queue && queue.size) {
          for (const [id, saved] of [...queue.entries()]) {
            const t = this.task(id);
            if (!stillHere() || !sameRun(saved, t) || ['queued', 'done'].includes(t.state)) { queue.delete(id); continue; }
            if (saved.provider === 'claude' && saved.place === 'panel' && t.session) {
              if (['starting', 'running'].includes(t.state)) { queue.delete(id); continue; }
              if (!vscode.extensions.getExtension(CLAUDE_EXT) || !this.panelConnected()) { queue.delete(id); continue; }
              if (!this.reloadClaudeTimers.has(id)) {
                const timer = setTimer(async () => {
                  this.reloadClaudeTimers.delete(id);
                  const cur = this.task(id);
                  const canOpen = () => stillHere() && sameRun(saved, this.task(id)) &&
                    ['review', 'failed', 'interrupted'].includes(this.task(id).state) && this.panelConnected();
                  if (!canOpen()) return;
                  try { await this.prepareClaudePanelResume(cur); } catch { return; }
                  if (!canOpen()) return;
                  const col = this.tabColumn(true);
                  await vscode.commands.executeCommand(OPEN_PANEL, ...(col !== undefined ? [cur.session, undefined, col] : [cur.session])).catch(() => undefined);
                }, MS.reloadClaudeGrace);
                this.reloadClaudeTimers.set(id, timer);
              }
              queue.delete(id);
            } else if (saved.place !== 'panel') {
              if (this.terminals.has(id)) { queue.delete(id); continue; }
              if (t.held && ['starting', 'running'].includes(t.state)) {
                this.openTerminal(t, ['attach', String(id)], true);
                queue.delete(id);
              } else if (!['starting', 'running'].includes(t.state)) {
                queue.delete(id);
                if (!t.provider || !t.session) continue;
                if (t.state === 'interrupted') {
                  this.askOpen('warn', `Check whether #${id} stopped before resuming its terminal session.`, id);
                  continue;
                }
                if (!['review', 'failed'].includes(t.state)) continue;
                const expected = { ...saved, state: t.state };
                const sends = saysOpen(t) || this.canResumeWithCliPrompt(t) ? ' and sends “Resume.” as your message' : '';
                this.info(`The terminal for #${id} ${short(t.title)} ended. Resume opens the saved conversation${sends}.`, 'Resume', 'Open card')
                  .then((choice) => {
                    if (!current(expected) || this.terminals.has(id)) return;
                    if (choice === 'Resume') return this.resumeTask(id);
                    if (choice === 'Open card') return this.pageDo('open', id);
                  }).catch((e) => { if (stillHere()) this.err(reason(e)); });
              }
            } else if (!['starting', 'running'].includes(t.state)) {
              queue.delete(id);
            }
          }
        }
        if (queue && !queue.size && this.reloadResumeQueue === queue) this.reloadResumeQueue = null;
        if (resolved && stillHere()) await this.changed();
      } finally {
        this.reconcilingPanels = false;
        if (stillRunning && stillHere()) {
          this.reconcileTimer = setTimer(() => { this.reconcileTimer = undefined; if (!this.gone) this.reconcileInterruptedPanels(); }, MS.followWaiting);
        }
      }
    },

    async syncActiveTabs(force = false) {
      if (this.gone || this.syncingTabs || !this.trusted || !this.on() || this.state?.mode !== 'board') return;
      if (!this.has('panelAttach') || this.panelAttachUnsupported) return;
      const root = this.root(), cli = cliPath();
      if (!root || !cli) return;
      const now = Date.now();
      const doAgy = force || now - (this.lastAgySyncAt || 0) >= MS.discoverPoll;
      const doCli = force || now - (this.lastDiscoverCliAt || 0) >= MS.discoverCliPoll;
      if (!doAgy && !doCli) return;
      this.syncingTabs = true;
      let boardChanged = false;
      try {
        const tasks = Array.isArray(this.board?.tasks) ? this.board.tasks : [];
        const bySession = new Map();
        for (const t of tasks) if (t && t.session) bySession.set(t.session, t);
        const ownedSessions = new Set();
        for (const o of this.owners.values()) {
          if (o && !o.gone && !o.closing) {
            if (o.conversation) ownedSessions.add(o.conversation);
            if (o.thread) ownedSessions.add(o.thread);
            if (o.session) ownedSessions.add(o.session);
          }
        }
        const knownWorkers = collectSwarmWorkerIds(this.swarms, this.agents, tasks, this.foldedWorkers);
        let agyMap, agyView, agyDisk;
        if (doAgy) {
          this.lastAgySyncAt = Date.now();
          if (vscode.extensions.getExtension(agy.EXTENSION)) {
            agyMap = await this.antigravity().conversations(true).catch(() => undefined);
            if (agyMap instanceof Map && !this.gone) {
              const seed = new Set([...agyMap.keys(), ...this.agyTabs.keys()]);
              for (const t of tasks) if (t?.provider === 'antigravity' && t.session) seed.add(t.session);
              agyDisk = this.agyDiskSnapshot(seed);
              agyView = agy.propagateParentLinks(agyMap, agyDisk.extraLinks, agyDisk.killedIds);
              const items = selectActiveAgyConversations(agyView, root, process.platform, this.agyTabs, { ...agyDisk, knownWorkers });
              for (const { id: convId, conv, active, open } of items) {
                if (this.gone || ownedSessions.has(convId) || knownWorkers.has(convId)) continue;
                const existing = bySession.get(convId);
                const downward = this.hasDownwardActiveWork(existing?.id, convId, agyView, agyDisk.diskActive, agyDisk.extraLinks, agyDisk.killedIds);
                const initState = conv.waiting ? 'waiting' : (conv.running || downward) ? 'running' : 'idle';
                if (existing) {
                  if (existing.provider === 'antigravity' && existing.place === 'panel' && !this.owners.has(existing.id)) {
                    const shouldAttach = active || downward || (open && (existing.reattaching || existing.state === 'interrupted' || existing.state === 'running'));
                    if (shouldAttach) {
                      const ok = await this.attachAntigravityOwner(existing, convId, { initialState: initState, convs: agyView, diskActive: agyDisk.diskActive, extraLinks: agyDisk.extraLinks, killedIds: agyDisk.killedIds });
                      if (ok) { ownedSessions.add(convId); boardChanged = true; }
                    }
                  }
                } else if (active) {
                  const args = [
                    '--project', root, 'adopt', '--provider', 'antigravity', '--place', 'panel',
                    '--session', convId, '--state', conv.waiting ? 'needs-input' : 'running',
                    ...(conv.title ? ['--title', conv.title] : []), '--json',
                  ];
                  const out = await exec(cli, args, 10000);
                  if (!out.ok) {
                    if (/unknown|unrecognized|usage:/i.test(out.error || '')) { this.panelAttachUnsupported = true; break; }
                    continue;
                  }
                  const res = parseJson(out.stdout, undefined);
                  if (res?.action === 'folded_worker') {
                    this.foldedWorkers?.add(convId);
                    knownWorkers.add(convId);
                    continue;
                  }
                  if (res?.action === 'needs_attach' && positive(res.id)) {
                    boardChanged = true;
                    const fakeTask = { id: res.id, title: conv.title || 'Active Antigravity session', provider: 'antigravity', place: 'panel', session: convId };
                    const ok = await this.attachAntigravityOwner(fakeTask, convId, { initialState: initState, convs: agyView, diskActive: agyDisk.diskActive, extraLinks: agyDisk.extraLinks, killedIds: agyDisk.killedIds });
                    if (ok) ownedSessions.add(convId);
                  } else if (res && ['adopted', 'reactivated', 'updated'].includes(res.action)) {
                    boardChanged = true;
                  }
                }
              }
            }
          }
        }
        if (doCli && !this.gone && !this.panelAttachUnsupported) {
          this.lastDiscoverCliAt = Date.now();
          const disc = await exec(cli, ['--project', root, 'discover', '--json', '--include-inactive'], 10000);
          if (disc.ok && !this.gone) {
            const parsed = parseJson(disc.stdout, undefined);
            const list = Array.isArray(parsed?.sessions) ? parsed.sessions : [];
            const agyIds = list.filter((s) => s?.provider === 'antigravity' && s.session_id).map((s) => s.session_id);
            const cliDisk = agyDisk || (agyIds.length ? this.agyDiskSnapshot(undefined) : undefined);
            for (const s of list) {
              if (this.gone || !s || !s.session_id || !s.provider) continue;
              if (ownedSessions.has(s.session_id) || knownWorkers.has(s.session_id)) continue;
              if (s.provider === 'antigravity' && agyMap instanceof Map && agyMap.has(s.session_id)) continue;
              if (s.provider === 'antigravity' && cliDisk?.extraLinks?.has(s.session_id)) continue;
              if (s.provider === 'antigravity' && cliDisk?.killedIds?.has(s.session_id) && !bySession.has(s.session_id)) continue;
              const place = s.provider === 'antigravity'
                ? ((s.kind === 'cli' || s.kind === 'terminal') ? 'terminal' : 'panel')
                : (s.kind === 'ide' || s.kind === 'vscode' || s.kind === 'panel') ? 'panel' : 'terminal';
              const args = [
                '--project', root, 'adopt', '--provider', s.provider, '--place', place,
                '--session', s.session_id, '--state', s.status || 'running',
                ...(positive(s.pid) ? ['--pid', String(s.pid)] : []),
                ...(typeof s.title === 'string' && s.title ? ['--title', s.title] : []),
                ...(typeof s.cwd === 'string' && s.cwd ? ['--cwd', s.cwd] : []),
                ...(typeof s.account === 'string' && s.account ? ['--account', s.account] : []),
                ...(typeof s.transcript === 'string' && s.transcript ? ['--transcript', s.transcript] : []),
                '--json',
              ];
              const out = await exec(cli, args, 10000);
              if (!out.ok) {
                if (/unknown|unrecognized|usage:/i.test(out.error || '')) { this.panelAttachUnsupported = true; break; }
                continue;
              }
              const res = parseJson(out.stdout, undefined);
              if (res?.action === 'folded_worker') {
                this.foldedWorkers?.add(s.session_id);
                knownWorkers.add(s.session_id);
                continue;
              }
              if (res?.action === 'needs_attach' && positive(res.id)) {
                boardChanged = true;
                if (s.provider === 'antigravity') {
                  const baseState = s.status === 'needs-input' ? 'waiting' : s.status === 'review' ? 'idle' : 'running';
                  const initState = baseState === 'idle' && this.hasDownwardActiveWork(res.id, s.session_id, agyView, cliDisk?.diskActive, cliDisk?.extraLinks, cliDisk?.killedIds) ? 'running' : baseState;
                  await this.attachAntigravityOwner({ id: res.id, title: s.title || '', provider: 'antigravity', place: 'panel', session: s.session_id }, s.session_id, {
                    initialState: initState, convs: agyView, diskActive: cliDisk?.diskActive, extraLinks: cliDisk?.extraLinks, killedIds: cliDisk?.killedIds,
                  });
                } else if ((s.provider === 'codex' && this.codexAnnounced()) || (s.provider === 'grok' && this.grokAnnounced())) {
                  await this.attachRelayPanel(s.provider, { id: res.id, title: s.title || '', provider: s.provider, place: 'panel', session: s.session_id });
                }
              } else if (res && ['adopted', 'reactivated', 'updated'].includes(res.action)) {
                boardChanged = true;
              }
            }
          }
        }
        if (boardChanged && !this.gone) await this.changed();
      } finally {
        this.syncingTabs = false;
      }
    },

    validatePanelSend(label, task, m, keyHint) {
      const name = `#${task.id} ${short(task.title)}`, text = typeof m.text === 'string' ? m.text : '';
      if (!text.trim() || (typeof m.key === 'string' && m.key)) { this.warn(`only a line of text goes to a conversation in ${label}\u2019s panel. ${keyHint}`); return null; }
      if (text.length > LIM.typeMost || /[\u0000-\u001f\u007f]/.test(text)) { this.warn(`one line of at most ${LIM.typeMost} characters goes to ${name} at once.`); return null; }
      return { name, text };
    },

    async focusAgyTab(tab) {
      try { if (tab && await this.until(() => tab.active, 1000)) { await new Promise((r) => setTimeout(r, 100)); if (tab.active) await tab.webview.postMessage({ type: 'agyFocus' }); } } catch { /* closed */ }
    },

    async showInAntigravity(task) {
      const id = task.id, owner = this.owners.get(id), conv = owner?.conversation || task.session;
      if (!conv) return void this.info(`#${id} ${short(task.title)} has no conversation in Antigravity\u2019s panel yet.`);
      if (!this.agyTabs.has(conv)) { if (!vscode.extensions.getExtension(agy.EXTENSION)) return void this.err(agy.NOT_INSTALLED); if (!(await this.agreePanel('antigravity'))) return; }
      let tab;
      try { tab = await this.openAgyTab(conv, { folder: owner ? owner.folder : '' }); } catch (e) { return void this.err(`the conversation of #${id} did not open. ${reason(e)}`); }
      await this.focusAgyTab(tab);
    },

    async sendInAntigravity(task, m) {
      const v = this.validatePanelSend('Antigravity', task, m, 'Press keys in its tab.');
      if (!v) return false;
      let owner = this.owners.get(task.id);
      if ((!owner || !owner.conversation || owner.closing || owner.gone) && task.state === 'running' && task.session && vscode.extensions.getExtension(agy.EXTENSION) && this.has('panelAttach') && !this.panelAttachUnsupported) {
        await this.attachAntigravityOwner(task, task.session, { openTab: true, initialState: 'idle', automatic: false });
        owner = this.owners.get(task.id);
      }
      if (!owner || !owner.conversation || owner.closing || owner.gone) { this.warn(`${v.name} is not open in Antigravity\u2019s panel in this window. A line from its card goes only through the window that opened it: type it in its tab there.`); return false; }
      owner.sending += 1;
      try { await this.antigravity().send(owner.conversation, v.text, { model: owner.model || undefined, effort: owner.effort || undefined, orchestrator: owner.orchestrator }); owner.settle = Date.now() + MS.settle; }
      catch (e) { this.err(`nothing was sent to ${v.name}. ${reason(e)}`); return false; }
      finally { owner.sending -= 1; }
      owner.running = true; this.tellState(owner, 'running'); this.followSoon(MS.followBusy);
      return true;
    },

    async openAgyTab(conv, { folder = '', automatic = false } = {}) {
      const show = () => { const open = this.agyTabs.get(conv); if (open) open.reveal(undefined, automatic); return open; };
      if (show()) return this.agyTabs.get(conv);
      const made = await this.antigravity().tab(conv, { folder: folder || undefined, dark: this.darkTheme() });
      if (show()) return this.agyTabs.get(conv);
      const col = this.tabColumn(automatic);
      const tab = vscode.window.createWebviewPanel(made.viewType, made.title, { viewColumn: col !== undefined ? col : vscode.ViewColumn.Active, preserveFocus: automatic }, made.options);
      this.attachAgyTab(conv, tab); tab.webview.html = made.html;
      return tab;
    },

    attachAgyTab(conv, tab) {
      this.agyTabs.set(conv, tab);
      const { extensionUri } = vscode.extensions.getExtension(agy.EXTENSION) || {};
      if (extensionUri) tab.iconPath = vscode.Uri.joinPath(extensionUri, 'img', 'logo.png');
      const l = tab.webview.onDidReceiveMessage((m) => this.agyBridge(m, tab).catch(() => undefined));
      tab.onDidDispose(() => { l.dispose(); if (this.agyTabs.get(conv) === tab) this.agyTabs.delete(conv); });
      this.antigravity().conversations().then((all) => { for (const [c, tb] of this.agyTabs) { const t = all.get(c)?.title; if (t && tb.title !== t) tb.title = t; } }).catch(() => undefined);
    },

    async agyTabTitle(c) { try { const all = await this.antigravity().conversations(), t = all.get(c)?.title || ''; return [...all.values()].filter((x) => x.title === t).length === 1 ? t : ''; } catch { return ''; } },

    isAllowedAgyFile(fsPath) {
      if (!fsPath || isUncPath(fsPath)) return false;
      const canonical = (p) => {
        const abs = path.resolve(p);
        try { return fs.realpathSync(abs); } catch { /* walk up to nearest existing ancestor */ }
        const tail = [];
        let cur = abs;
        for (;;) {
          const parent = path.dirname(cur);
          if (parent === cur) return abs;
          tail.unshift(path.basename(cur));
          cur = parent;
          try { return path.join(fs.realpathSync(cur), ...tail); } catch { /* continue */ }
        }
      };
      const resolved = canonical(fsPath);
      const roots = [
        ...(vscode.workspace.workspaceFolders || []).filter((f) => f?.uri?.scheme === 'file').map((f) => f.uri.fsPath),
        path.join(os.homedir(), '.gemini', 'antigravity'),
        path.join(os.homedir(), '.gemini', 'antigravity-cli'),
        homeDir(),
      ].filter(Boolean).map(canonical);
      return roots.some((base) => inside(base, resolved, true));
    },

    async agyBridge(m, tab) {
      if (tab && m && m.type === 'agyStorage') { const r = await agy.handleStorage(m, this.context.globalState); if (r) await tab.webview.postMessage(r); return; }
      const what = agy.bridge(m);
      if (!what) return;
      if (what.open === 'external') return void (await vscode.env.openExternal(vscode.Uri.parse(what.url)));
      if (isUncPath(what.file)) return;
      const uri = /^file:/i.test(what.file) ? vscode.Uri.parse(what.file) : vscode.Uri.file(what.file);
      const targetPath = uri.fsPath || (!/^file:/i.test(what.file) ? what.file : '');
      if (isUncPath(targetPath)) return;
      if (targetPath && !this.isAllowedAgyFile(targetPath)) {
        if (!(await this.confirmModal('Open file outside this workspace?', targetPath, 'Open', 'info'))) return;
      }
      if (what.line) try { const at = new vscode.Position(what.line - 1, 0); return void (await vscode.window.showTextDocument(uri, { selection: new vscode.Range(at, at) })); } catch { /* non-text */ }
      await vscode.commands.executeCommand('vscode.open', uri);
    },

    async restoreAgyTab(tab, state) {
      const saved = agy.savedState(state);
      if (!saved || this.context.globalState.get('antigravityPanelAgreed') !== true || !vscode.extensions.getExtension(agy.EXTENSION)) return tab.dispose();
      const open = this.agyTabs.get(saved.conversation);
      if (open && open !== tab) { tab.dispose(); return open.reveal(); }
      let disposed = false; tab.onDidDispose(() => { disposed = true; });
      const made = await this.antigravity().tab(saved.conversation, { folder: saved.folder, dark: this.darkTheme() }).catch(() => undefined);
      if (disposed) return;
      const cur = this.agyTabs.get(saved.conversation);
      if (!made || (cur && cur !== tab)) return tab.dispose();
      tab.webview.options = made.options; this.attachAgyTab(saved.conversation, tab); tab.webview.html = made.html;
      this.reconcileInterruptedPanels();
      this.syncActiveTabs(true);
    },

    doneInPanel(before, after) {
      if (!Array.isArray(before?.tasks) || !Array.isArray(after?.tasks)) return;
      const was = new Map(before.tasks.map((t) => [t.id, t.state]));
      for (const t of after.tasks) {
        if (t && t.state === 'done' && was.has(t.id) && was.get(t.id) !== 'done' && t.provider === 'antigravity' && t.place === 'panel' && t.session) {
          if (vscode.workspace.getConfiguration('entomatica').get('antigravity.archiveWhenDone', true) !== false && this.context.globalState.get('antigravityPanelAgreed') === true && vscode.extensions.getExtension(agy.EXTENSION)) {
            (async () => {
              try {
                const p = this.antigravity();
                const all = await p.conversations();
                const { extraLinks, diskActive, killedIds } = this.agyDiskSnapshot(new Set([...(all instanceof Map ? all.keys() : []), t.session]));
                const view = all instanceof Map ? agy.propagateParentLinks(all, extraLinks, killedIds) : all;
                const c = view instanceof Map ? view.get(t.session) : undefined;
                if (!c || c.running || c.waiting || this.hasDownwardActiveWork(t.id, t.session, view, diskActive, extraLinks, killedIds)) return;
                await p.archive(t.session);
              }
              catch (e) { return this.agyLog(`#${t.id}: its conversation was not archived: ${reason(e)}`); }
              this.agyLog(`#${t.id}: its conversation ${t.session} was archived in Antigravity\u2019s list`);
              if (this.agyTabs.has(t.session)) this.agyTabs.get(t.session).dispose();
            })();
          }
        }
      }
    },

    // ---- Codex & Grok relay panels --------------------------------------------------------------

    codexSetting() { return relaySetting(vscode, CODEX_SEC, CODEX_KEY); },
    codexAnnounced() { const h = homeDir(); return !!h && relayAnnounced(path.join(h, 'codex-relay'), process.pid, defaultRelayMaxAgeMs()); },
    grokAnnounced() { return grokPanel.grokAnnounced(homeDir(), process.pid); },
    codexAuto() { return this.has('codexSharing') && !vscode.env.remoteName && globalSetting('entomatica', 'codex.connect', true) !== false && (!WINDOWS || vscode.workspace.getConfiguration(CODEX_SEC).get('runCodexInWindowsSubsystemForLinux', false) !== true); },
    codexThrough(s) { if (isOurRelay(s)) return true; if (!isEntomaticalRelay(s) || !this.codexAuto()) return false; const r = firstLine(path.join(path.dirname(s), 'codex-inner')); return isOurRelay(r) && isExec(r); },
    offerCodexRestart(text) { Promise.resolve(vscode.window.showInformationMessage(text, 'Restart extensions\u2026')).then((a) => (a === 'Restart extensions\u2026' ? this.restartExtensions() : undefined)); },

    codexPanelState(fresh = false) {
      if (!this.has('codex')) return '';
      if (!vscode.extensions.getExtension(CODEX_EXT)) return 'missing';
      const s = this.codexSetting();
      return this.cachedPanel('codex', `${this.command}|${s}|${this.codexAuto() ? 1 : 0}`, fresh, () => (!this.codexThrough(s) ? 'off' : this.codexAnnounced() ? 'connected' : 'restart'));
    },

    grokPanelState(fresh = false) {
      if (!this.has('grok')) return '';
      const inst = Boolean(vscode.extensions.getExtension(grokPanel.GROK_EXTENSION));
      if (!inst) return 'missing';
      const s = grokPanel.grokSetting(vscode);
      return this.cachedPanel('grok', s, fresh, () => grokPanel.grokPanelState({ extensionInstalled: inst, setting: s, announced: grokPanel.grokAnnounced(homeDir(), process.pid) }));
    },

    grokByItself() {
      if (!this.has('grok') || !vscode.extensions.getExtension(grokPanel.GROK_EXTENSION)) return;
      return this.refreshPanelBinary({
        cacheKey: 'grok', keptField: 'grokKept', sec: grokPanel.GROK_SECTION, key: grokPanel.GROK_KEY, binName: 'entomatica-grok',
        isOurs: grokPanel.canRefreshGrokRelay, remoteBefore: true, copy: ({ beside, home, version, cli }) => keepGrokRelayAsync(beside, home, version, cli),
        onUpdated: (relay, cur) => this.codexLog(`[grok] refreshed grok.cliPath to stable ${relay} (was ${cur})`),
        onError: (e) => this.codexLog(`[grok] could not refresh entomatica-grok: ${reason(e)}`),
      });
    },

    async codexByItself({ now = false, lead = '' } = {}) {
      if (this.gone || !this.trusted || this.codexWriting || (!now && this.codexDone === this.command) || this.state?.mode !== 'board' || !this.codexAuto()) return false;
      if (!now && this.codexAttemptedAt && Date.now() - this.codexAttemptedAt < CODEX_COOLDOWN_MS) return false;
      const ext = vscode.extensions.getExtension(CODEX_EXT);
      if (!ext) { this.codexAttemptedAt = Date.now(); return false; }
      const cur = this.codexSetting(), ours = isOurRelay(cur), theirs = isEntomaticalRelay(cur), foreign = isForeignRelay(cur);
      if (cur && !theirs && !ours && !foreign) { this.codexAttemptedAt = Date.now(); return false; }
      const through = this.codexThrough(cur);
      if (!now && this.codexDone && !through) return false;
      const found = this.codexFound(cur);
      if (found.why) { this.codexAttemptedAt = Date.now(); if (this.codexLastWhy !== found.why) { this.codexLastWhy = found.why; this.codexLog('not connected: ' + found.why); } return false; }
      this.codexLastWhy = ''; this.codexWriting = true;
      let leftover = '';
      try {
        if (through && !ours) await this.keepCodexRelay(found); else leftover = await this.takeCodexPanel(found, cur);
        this.codexDone = this.command;
        this.codexAttemptedAt = 0;
      } catch (e) { this.codexAttemptedAt = Date.now(); this.codexSeen = this.codexSetting(); this.codexLog('not connected: ' + reason(e)); if (now) this.err('Codex\u2019s panel could not be connected. ' + reason(e)); return false; }
      finally { this.codexWriting = false; }
      this.dropPanel('codex');
      if (through || (!now && !foreign && this.context.globalState.get('codexPanelTold') === (cur || 'nothing'))) return true;
      this.context.globalState.update('codexPanelTold', cur || 'nothing');
      if (leftover === 'stuck') { this.warn('Codex\u2019s panel is not connected in this VS Code profile. Its own settings.json has an old chatgpt.cliExecutable line that wins over the setting for every profile. Take that line out, then restart extensions.'); return true; }
      const [restart, undo] = ['Restart extensions\u2026', 'Disconnect\u2026'], running = (now || ext.isActive) && !this.codexAnnounced();
      const text = [
        `${lead}Codex\u2019s panel is connected, so that Codex tasks can open in it. chatgpt.cliExecutable names entomatica-codex now, in every VS Code profile on this computer.`,
        foreign ? `It named ${cur}, a path of another operating system, which cannot run here. If you sync your settings, leave chatgpt.cliExecutable out of the sync.` : '',
        leftover ? 'An old copy of that setting in this profile\u2019s own settings.json was in the way and has been taken out.' : theirs ? 'Entomatical joins it when it next starts, and both apps then have the panel.' : '',
        running ? `Codex in this window has to start again first${now ? ', then press Start again' : ''}.` : '',
      ].filter(Boolean).join(' ');
      Promise.resolve(this.info(text, ...(running ? [restart] : []), undo)).then((a) => (a === restart ? this.restartExtensions() : a === undo ? this.disconnectCodexPanel() : undefined));
      return true;
    },

    codexSettingChanged() {
      this.panelCache.delete('codex');
      const now = this.codexSetting(), was = this.codexSeen;
      this.codexSeen = now;
      if (now === was) return;
      if (this.state) this.setState();
      if (!this.has('codex') || !isOurRelay(was) || isOurRelay(now)) return;
      if (this.codexThrough(now)) return this.codexLog(`chatgpt.cliExecutable names Entomatical\u2019s relay, ${now}, which runs entomatica-codex`);
      const who = isEntomaticalRelay(now) ? 'Entomatical took it back for its own relay, as it does when it starts' : 'another program changed it';
      this.warn(`chatgpt.cliExecutable no longer names entomatica-codex: ${who}${now ? `, and it names ${now} now` : ', and it names nothing now'}. Codex\u2019s panel starts through it from Codex\u2019s next start, in every window. Tasks set to open in Codex\u2019s panel wait until you connect it again.`, 'Connect Codex\u2019s Panel\u2026')
        .then((a) => (a === 'Connect Codex\u2019s Panel\u2026' ? this.connectCodexPanel() : undefined));
    },

    codexFound(cur) {
      const ext = vscode.extensions.getExtension(CODEX_EXT);
      if (!ext) return { why: 'the Codex extension (openai.chatgpt) is not installed in this VS Code profile.' };
      const cli = cliPath();
      if (!cli) return { why: 'the entomatica command was not found. Install it first.' };
      const beside = relayBeside(cli, 'entomatica-codex', WINDOWS);
      if (!isExec(beside)) return { why: `entomatica-codex was not found beside the entomatica command, at ${beside}. Install the command ${VER.codex} or later again.` };
      const folder = ext.extensionPath || ext.extensionUri?.fsPath || '', codex = bundledCodex(folder) || which('codex');
      if (!codex) return { why: `the Codex extension\u2019s own codex was not found in its folder${folder ? `, under ${path.join(folder, 'bin')}` : ''}. Update or reinstall the Codex extension.` };
      const home = homeDir();
      if (!home) return { why: 'ENTOMATICA_HOME must be a full path.' };
      // A deliberately configured command name lets Linux and Windows SSH hosts each use PATH.
      // Keep the default absolute path for new connections and repairs of stale absolute paths.
      const relay = cur === 'entomatica-codex' ? cur : relayIn(home);
      return { cli, beside, relay, codex, home, program: path.join(home, 'codex-program'), before: path.join(home, CODEX_BEFORE) };
    },

    async keepCodexRelay({ beside, home, program, codex }) {
      await keepRelayAsync(beside, home, this.command);
      if (!samePath(firstLine(program), codex)) await fs.promises.writeFile(program, codex + '\n', { encoding: 'utf8', mode: 0o600 });
    },

    async takeCodexPanel(found, cur) {
      const { relay } = found;
      await this.keepCodexRelay(found);
      if (!isOurRelay(cur) && !isForeignRelay(cur)) await writeJsonAtomicAsync(path.join(found.home, CODEX_BEFORE), { value: cur || null }, 0, { mode: 0o600, dirMode: 0o700 });
      const leftover = await dropCodexLeftover(this.context.globalStorageUri?.fsPath);
      if (leftover) this.codexLog(`an old chatgpt.cliExecutable line in this profile\u2019s own settings.json: ${leftover}`);
      if (!samePath(cur, relay)) { this.codexSeen = relay; await vscode.workspace.getConfiguration(CODEX_SEC).update(CODEX_KEY, relay, vscode.ConfigurationTarget.Global); }
      this.codexLog(`connected: chatgpt.cliExecutable names ${relay} (it named ${cur || 'nothing'}); ${found.program} names ${found.codex}`);
      return leftover;
    },

    async setCodexAuto(on) {
      const s = vscode.workspace.getConfiguration('entomatica');
      if (this.has('codexSharing') && (s.get('codex.connect', true) !== false) !== on) await s.update('codex.connect', on, vscode.ConfigurationTarget.Global);
    },

    async connectCodexPanel(lead = '') {
      if (vscode.env?.remoteName) { this.err(`connecting Codex\u2019s panel is not supported in a remote window (${vscode.env.remoteName}). Connect it in a local VS Code window.`); return false; }
      if (vscode.extensions.getExtension(CODEX_EXT) && !this.has('codex')) { this.tooOld('Connecting Codex\u2019s panel', VER.codex); return false; }
      const cur = this.codexSetting(), found = this.codexFound(cur);
      if (found.why) { this.err(found.why); return false; }
      const { relay, codex, program, before } = found, ours = isOurRelay(cur), mine = (v) => isOurRelay(v) || isForeignRelay(v);
      if (this.codexThrough(cur) && (!ours || (samePath(cur, relay) && samePath(firstLine(program), codex)))) {
        if (this.codexAnnounced()) { if (!lead) this.info('Codex\u2019s panel is connected, and Codex in this window runs through entomatica-codex.'); }
        else this.offerCodexRestart('Entomatica: Codex\u2019s panel is connected already, but Codex in this window has not started through entomatica-codex yet. Restart extensions\u2026 starts it again.');
        return true;
      }
      const plan = relayConnectPlan({
        label: 'Codex', section: CODEX_SEC, key: CODEX_KEY, binName: 'entomatica-codex',
        current: cur, relay, beforeFile: before, kept: mine(cur) ? relayBefore(before) : { value: cur },
        isOurs: mine, isTheirs: isEntomaticalRelay, lead, disconnectLabel: 'Entomatica: Disconnect Codex\u2019s Panel',
        middleDetail: [
          this.has('codexSharing') ? 'If you also use Entomatical: it writes the setting back to its own program when it next starts, and that program then runs entomatica-codex, so both apps have Codex\u2019s panel.'
            : 'While this holds, Entomatical\u2019s own Codex cards cannot use Codex\u2019s panel. Entomatical writes the setting back to its own program when it next starts, and after that Entomatica asks again. One app at a time has Codex\u2019s panel.',
          `The path of the Codex extension\u2019s own codex is written on the first line of ${program}, in Entomatica\u2019s own folder. That is the program entomatica-codex runs:`, codex,
        ],
        tailDetail: ['Codex has to start again for this to take effect. Restart extensions\u2026 does that in this window without closing its terminals: it is offered next, and asks first.'],
      });
      if (!(await this.confirmModal(plan.question, plan.detail, 'Connect'))) return false;
      try { await this.takeCodexPanel(found, cur); await this.setCodexAuto(true); }
      catch (e) { this.codexSeen = this.codexSetting(); this.err('Codex\u2019s panel could not be connected. ' + reason(e)); return false; }
      this.dropPanel('codex');
      this.offerCodexRestart('Entomatica: Codex\u2019s panel is connected. Codex in this window starts through entomatica-codex once it starts again: Restart extensions\u2026 does that.');
      return true;
    },

    async disconnectCodexPanel() {
      if (!this.has('codex')) { this.tooOld('Disconnecting Codex\u2019s panel', VER.codex); return false; }
      const cur = this.codexSetting(), joined = !isOurRelay(cur) && this.codexThrough(cur);
      if (!isOurRelay(cur) && !joined) { this.info('Codex\u2019s panel is not connected: chatgpt.cliExecutable does not name entomatica-codex.'); return false; }
      const home = homeDir(), before = home ? path.join(home, CODEX_BEFORE) : '';
      const plan = relayDisconnectPlan({
        label: 'Codex', section: CODEX_SEC, key: CODEX_KEY, binName: 'entomatica-codex',
        current: cur, beforeFile: '', kept: before ? relayBefore(before) : undefined, isOurs: (v) => isOurRelay(v) || isForeignRelay(v), isTheirs: isEntomaticalRelay, joined,
        middleDetail: [
          joined ? '' : 'If Entomatical is the app that should have Codex\u2019s panel, it also writes the setting to its own program itself when it next starts.',
          home ? `${path.join(home, 'codex-program')} stays as it is.` : '',
          this.has('codexSharing') ? 'Entomatica no longer connects it by itself: the setting entomatica.codex.connect is turned off. Connect Codex\u2019s Panel turns it on again.' : '',
        ],
        tailDetail: ['A task set to open in Codex\u2019s panel cannot start there until you connect it again.' + (joined ? '' : ' Codex in this window keeps running through entomatica-codex until it starts again: Restart extensions\u2026 is offered next, and asks first.')],
      });
      if (!(await this.confirmModal(plan.question, plan.detail, 'Disconnect'))) return false;
      try {
        await this.setCodexAuto(false); this.codexSeen = plan.back;
        if (!joined) await vscode.workspace.getConfiguration(CODEX_SEC).update(CODEX_KEY, plan.back || undefined, vscode.ConfigurationTarget.Global);
        if (before) fs.rmSync(before, { force: true });
      } catch (e) { this.codexSeen = this.codexSetting(); this.err('Codex\u2019s panel could not be disconnected. ' + reason(e)); return false; }
      this.codexLog(`disconnected: chatgpt.cliExecutable ${plan.back ? 'names ' + plan.back : 'is removed'}`);
      this.dropPanel('codex');
      if (!joined) this.offerCodexRestart('Entomatica: Codex\u2019s panel is disconnected. Codex in this window stops running through entomatica-codex once it starts again: Restart extensions\u2026 does that.');
      return true;
    },

    async toggleGrokPanel(connect) {
      if (connect && vscode.env?.remoteName) { this.err(`connecting Grok\u2019s panel is not supported in a remote window (${vscode.env.remoteName}). Connect it in a local VS Code window.`); return false; }
      const was = this.grokPanelState(true), ok = await grokPanel[connect ? 'connectGrokPanel' : 'disconnectGrokPanel']({ vscode, fs, home: homeDir(), cli: cliPath(), windows: WINDOWS, version: this.command, log: (t) => this.codexLog('[grok] ' + t) });
      if (ok) {
        this.dropPanel('grok');
        if (!connect || was !== 'connected') this.offerCodexRestart(`Entomatica: Grok\u2019s panel is ${connect ? 'connected. Grok in this window starts' : 'disconnected. Grok in this window stops running'} through entomatica-grok once it starts again: Restart extensions\u2026 does that.`);
      }
      return ok;
    },

    startRelayPanel(kind, task, automatic = false, opts = {}) {
      return this.runPanelStart(kind, task, opts, async (id, spec) => {
        const started = await this.claimAndSpawnOwner(kind, task, opts, automatic);
        if (!started) return;
        if (started.error) return void this.err(`task #${id} did not open in ${spec.label}\u2019s panel: the entomatica command could not be started (${started.error}). It returns to Queued within two minutes.`);
        const { owner, first } = started;
        if (!first) {
          owner.quiet = true; this.closeOwner(owner);
          const said = stripErr(owner.said), st = kind === 'codex' ? this.codexPanelState(true) : this.grokPanelState(true);
          const ans = await this.warn(`task #${id} did not open in ${spec.label}\u2019s panel. ${said || 'The entomatica command did not say it was ready.'}`, ...(spec.refusedRe.test(said) ? [st === 'off' ? spec.connectBtn : 'Restart extensions\u2026'] : []));
          if (ans === spec.connectBtn) return kind === 'codex' ? this.connectCodexPanel() : this.toggleGrokPanel(true);
          if (ans === 'Restart extensions\u2026') return this.restartExtensions();
          return;
        }
        const r = first.ready;
        Object.assign(owner, { ready: r, title: typeof r.title === 'string' && r.title ? r.title : task.title, folder: typeof r.folder === 'string' ? r.folder : '', model: typeof r.model === 'string' ? r.model : '', ...(kind === 'grok' ? { session: typeof r.conversation === 'string' ? r.conversation : '' } : {}) });
        this.saveReloadState();
        this.codexLog(`${spec.logPrefix}#${id}: ready, attempt ${r.attempt}${r.conversation ? ', carrying on ' + r.conversation : ''}; ${typeof r.permission_note === 'string' ? r.permission_note : ''}`);
      });
    },

    relaySaid(kind, owner, m) {
      const spec = PANEL_SPECS[kind];
      this.settleWaiter(owner, m);
      if (isObj(m.open)) {
        if (kind === 'codex') {
          const thread = typeof m.open.thread === 'string' ? m.open.thread : '', editor = typeof m.open.editor === 'string' && /^[A-Za-z0-9._-]{1,100}$/.test(m.open.editor) ? m.open.editor : CODEX_EDITOR;
          if (!RE.codexThread.test(thread) || (typeof m.open.uri === 'string' && m.open.uri !== `openai-codex://route/local/${thread}`)) return this.codexLog(`#${owner.id}: an open line this window does not take: ${JSON.stringify(m.open).slice(0, 300)}`);
          owner.thread = thread; owner.editor = editor; this.setState();
          this.openCodexConversation(thread, editor, owner.automatic).catch((e) => this.err(`Codex\u2019s panel did not open the conversation of #${owner.id} (${reason(e)}). Its prompt goes only once the panel has it open: Open panel on its card tries again.`));
        } else {
          const session = typeof m.open.session === 'string' ? m.open.session : '';
          if (!RE.grokSession.test(session)) return this.codexLog(`[grok] #${owner.id}: an open line this window does not take: ${JSON.stringify(m.open).slice(0, 300)}`);
          owner.session = session; this.setState();
          Promise.resolve(vscode.commands.executeCommand('grok.open')).then(() => (m.open.resume === true ? vscode.commands.executeCommand('grok.newSession') : undefined)).catch((e) => this.err(`Grok\u2019s panel did not open the conversation of #${owner.id} (${reason(e)}). Open the Grok panel manually to view it.`));
        }
      } else if (m.seen === true) {
        owner.seen = true;
        this.wakeWaiters();
      } else if (isObj(m.sent)) this.codexLog(`${spec.logPrefix}#${owner.id}: a line was sent${kind === 'codex' ? (typeof m.sent.turn === 'string' ? ', turn ' + m.sent.turn : '') : (typeof m.sent.id === 'string' ? ', id ' + m.sent.id : '')}`);
      else if (typeof m.error === 'string') {
        this.codexLog(`${spec.logPrefix}#${owner.id}: ${m.error}`);
        if (m.about === 'goal_set') this.warn(`the goal of #${owner.id} ${short(owner.title || '')} was not changed. ${m.error}`);
      } else if (kind === 'codex' && (m.goal === null || isObj(m.goal))) {
        owner.goal = m.goal;
        if (m.goal === null) this.codexGoals?.delete(owner.id);
        else this.codexGoals?.set(owner.id, m.goal);
        this.wakeWaiters();
        this.post({ type: 'codexGoal', id: owner.id, goal: m.goal });
      } else if (isObj(m.ended)) {
        owner.closing = true; owner.ended = m.ended;
        const st = m.ended.state === 'failed' ? 'failed' : 'review', why = typeof m.ended.why === 'string' ? m.ended.why.trim() : '';
        this.codexLog(`${spec.logPrefix}#${owner.id}: ended (${m.ended.how}${why ? ': ' + why : ''}), now ${st}`);
        if (!owner.quiet && !this.gone) this[st === 'failed' ? 'warn' : 'info'](`#${owner.id} ${short(owner.title || '')} in ${spec.label}\u2019s panel ${st === 'failed' ? 'failed' : 'moved to Review'}${why ? ': ' + why : '.'}`);
      }
    },

    grokSaid(owner, m) { return this.relaySaid('grok', owner, m); },

    openCodexConversation(thread, editor = CODEX_EDITOR, automatic = false) {
      const uri = vscode.Uri.from({ scheme: 'openai-codex', authority: 'route', path: '/local/' + thread });
      const home = ((!automatic && vscode.window.tabGroups?.all) || []).find((g) => g.tabs.some(({ input }) => input?.uri?.scheme === uri.scheme && input.uri.path === uri.path));
      const col = home ? home.viewColumn : this.tabColumn(automatic);
      return vscode.commands.executeCommand('vscode.openWith', uri, editor, { preview: false, ...(automatic ? { preserveFocus: true } : {}), ...(col !== undefined ? { viewColumn: col } : {}) });
    },

    async showInRelayPanel(kind, task) {
      const spec = PANEL_SPECS[kind], owner = this.owners.get(task.id);
      const key = kind === 'codex' ? (owner?.thread || (RE.codexThread.test(String(task.session || '')) ? task.session : '')) : (owner?.session || (RE.grokSession.test(String(task.session || '')) ? task.session : ''));
      if (!key) return void this.info(`#${task.id} ${short(task.title)} has no conversation in ${spec.label}\u2019s panel yet.`);
      if (!vscode.extensions.getExtension(spec.extId)) return void this.err(`the ${spec.label} extension (${spec.extId}) is not installed in this VS Code profile.`);
      try { await (kind === 'codex' ? this.openCodexConversation(key, owner?.editor || CODEX_EDITOR) : vscode.commands.executeCommand('grok.open')); }
      catch (e) { this.err(`the conversation of #${task.id} did not open in ${spec.label}\u2019s panel. ${reason(e)}`); }
    },

    resumableCodexGoal(id) {
      const owner = this.owners.get(id);
      const raw = owner && owner.goal !== undefined ? owner.goal : (this.codexGoals?.has(id) ? this.codexGoals.get(id) : this.details.get(id)?.goal);
      const g = typeof raw === 'string' ? parseJson(raw, null) : raw;
      return isObj(g) && ['paused', 'blocked', 'stalled'].includes(g.status) ? g : null;
    },

    async resumeCodexGoal(id, opts = {}) {
      const task = this.task(id);
      if (!task || !this.awake()) return false;
      if (['review', 'failed', 'done'].includes(task.state)) { await this.resumeTask(id); return true; }
      await this.showInRelayPanel('codex', task);
      let owner = this.owners.get(id);
      if ((!owner || owner.kind !== 'codex' || owner.closing || owner.gone) && task.session && this.codexAnnounced() && this.has('panelAttach') && !this.panelAttachUnsupported) {
        await this.attachRelayPanel('codex', task, { automatic: false });
        owner = this.owners.get(id);
        if (owner && !owner.gone && !owner.closing) await this.until(() => this.gone || owner.gone || owner.closing || (owner.thread && (owner.seen || owner.goal !== undefined)), MS.ready);
      }
      if (!owner || owner.kind !== 'codex' || owner.closing || owner.gone) {
        this.warn(`#${id} is not open in Codex\u2019s panel in this window, so its goal was not changed. Use the window that opened it.`);
        return false;
      }
      this.tellOwner(owner, { goal: 'resume', ...(typeof opts.objective === 'string' && opts.objective ? { objective: opts.objective.slice(0, LIM.goalObj) } : {}) });
      return true;
    },

    async sendInRelayPanel(kind, task, m) {
      const spec = PANEL_SPECS[kind], v = this.validatePanelSend(spec.label, task, m, 'Press keys in the panel itself.');
      if (!v) return false;
      let owner = this.owners.get(task.id);
      if ((!owner || owner.kind !== kind || owner.closing || owner.gone) && task.state === 'running' && task.session && this.has('panelAttach') && !this.panelAttachUnsupported && (kind === 'codex' ? this.codexAnnounced() : this.grokAnnounced())) {
        await this.attachRelayPanel(kind, task, { automatic: false });
        owner = this.owners.get(task.id);
        if (owner && !owner.gone && !owner.closing) await this.until(() => this.gone || owner.gone || owner.closing || owner.seen, MS.ready);
      }
      if (!owner || owner.kind !== kind || owner.closing || owner.gone) { this.warn(`${v.name} is not open in ${spec.label}\u2019s panel in this window. A line from its card goes only through the window that opened it: type it in ${spec.label}\u2019s panel there.`); return false; }
      const answered = this.ownerAnswer(owner, (x) => isObj(x.sent) || (typeof x.error === 'string' && !x.about), MS.codexSend);
      this.tellOwner(owner, { send: v.text });
      const ans = await answered;
      if (ans && ans.sent) { if (vscode.window.setStatusBarMessage) vscode.window.setStatusBarMessage(`Entomatica: sent to ${v.name} in ${spec.label}\u2019s panel`, 4000); return true; }
      this.warn(`nothing was sent to ${v.name}. ${ans && typeof ans.error === 'string' ? ans.error : `The process that runs it in ${spec.label}\u2019s panel did not answer.`}`);
      return false;
    },

    sendInGrok(task, m) { return this.sendInRelayPanel('grok', task, m); },
  };
}

module.exports = { createProvidersMethods };
