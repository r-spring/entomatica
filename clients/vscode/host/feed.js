'use strict';
// Board feed stream (`entomatica follow`), poll fallback, tick loop, history cache,
// peer draft relay, paste attachments, and installed-command/sidebar update checks.
//
// Extracted from clients/vscode/extension.js (GPL-3.0-only).

const cp = require('child_process');
const fs = require('fs');
const path = require('path');
const { readSettings: cardTerminalSettings } = require('../card-terminal.js');
const { cliEnv, endChild, isObj, parseJson, pipeJsonLines, reason, setTimer, stripErr } = require('../host-util.js');
const {
  ATTACH_MAX_BATCH_BYTES, ATTACH_MAX_BYTES, ATTACH_MAX_FILES, BLOCKED_ATTACH_EXT,
  CODEX_COOLDOWN_MS, IN_SESSION, LIM, MS, RE,
  attachmentsFolderAsync, decodeAttachment, exec, installed, labelFits,
  newerInstalledAsync, peerDraftFields, positive, safeAttachName, sinkVisible,
  viewTypeOf, writeAttachmentAsync,
} = require('./helpers.js');

function createFeedMethods(rt) {
  const { vscode, cliPath, clearCliCache, isTaskTab } = rt;

  return {
    lookInstalled() {
      if (this.gone) return;
      const nowMs = Date.now();
      if (!this.newerChecking && (!this.newerCheckedAt || nowMs - this.newerCheckedAt >= MS.lookThrottle)) {
        this.newerChecking = true;
        this.newerCheckedAt = nowMs;
        newerInstalledAsync(this.running, this.folder, this.extensionId).then((newer) => {
          this.newerChecking = false;
          if (!this.gone && newer !== this.newerSidebar) { this.newerSidebar = newer; if (this.state) this.setState(); }
        }, () => { this.newerChecking = false; });
      }
      const feed = this.feed;
      if (!feed || !feed.greeted) return;
      if (!this.replacing && nowMs - this.cliCheckedAt < MS.lookThrottle && installed(feed.cli) === feed.installed) return;
      this.cliCheckedAt = nowMs;
      clearCliCache();
      const cli = cliPath(), now = installed(cli);
      if (cli === feed.cli && now === feed.installed) { this.replacing = undefined; this.lookedSoon = 0; return; }
      if (now === cli || this.replacing !== now) { this.replacing = now === cli ? undefined : now; return this.lookSoon(); }
      if (this.proving) return;
      this.proving = true;
      exec(cli, ['--version'], 10000).then((out) => {
        this.proving = false; this.replacing = undefined;
        if (this.gone || this.feed !== feed) return;
        if (!out.ok || installed(cli) !== now) return this.lookSoon();
        this.lookedSoon = 0; this.stopFeed(); this.swapped = true; this.refresh();
      });
    },

    lookSoon() {
      if (this.gone || this.lookTimer || (this.lookedSoon || 0) >= 24) return;
      this.lookedSoon = (this.lookedSoon || 0) + 1;
      this.lookTimer = setTimer(() => { this.lookTimer = undefined; this.lookInstalled(); }, MS.lookSoon);
    },

    async restartExtensions() {
      const waiting = this.pendingMoves.size, has = (k) => [...this.owners.values()].some((o) => o.kind === k);
      const detail = [
        this.newerSidebar ? `This window runs Entomatica ${this.running}. ${this.newerSidebar} is installed and takes over.` : '',
        'Every extension in this window restarts.', 'Terminals and the tasks running in them keep running.',
        this.stopping() ? 'Reloading the window instead would close those terminals, and that ends the task in each.' : '',
        'A conversation in Claude\u2019s panel that is in the middle of a turn is interrupted.',
        has('antigravity') ? 'Tasks open in Antigravity\u2019s panel keep running and re-attach automatically after extensions restart.' : '',
        this.has('codex') ? 'Codex\u2019s panel starts again, through the program chatgpt.cliExecutable names now.' : '',
        has('codex') ? 'Tasks open in Codex\u2019s panel detach cleanly and re-attach automatically once Codex starts again.' : '',
        this.has('grok') ? 'Grok\u2019s panel starts again, through the program grok.cliPath names now.' : '',
        has('grok') ? 'Tasks open in Grok\u2019s panel detach cleanly and re-attach automatically once Grok starts again.' : '',
        waiting ? `${waiting === 1 ? 'A task waiting' : `${waiting} tasks waiting`} to move on from a usage limit ${waiting === 1 ? 'is' : 'are'} not moved: use Carry on\u2026 on ${waiting === 1 ? 'its card' : 'their cards'} after.` : '',
        this.jobs.size ? 'A Finish or a run of checks keeps running in its terminal, but this window does not say how it ended.' : '',
        this.signIns.size ? 'An account operation in a terminal keeps running. Finish it there.' : '',
      ].filter(Boolean).join('\n');
      if (await this.confirmModal('Restart every extension in this window?', detail, 'Restart extensions')) {
        if (this.saveReloadState) await Promise.resolve(this.saveReloadState(true)).catch(() => undefined);
        await vscode.commands.executeCommand('workbench.action.restartExtensionHost');
      }
    },

    where() {
      const root = this.root(), folder = root ? path.basename(root) : '';
      if (!root) return { mode: 'nofolder', folder };
      if (!this.on()) return { mode: 'off', folder };
      const cli = cliPath();
      if (!cli) return { mode: 'nocli', folder };
      return fs.existsSync(path.join(root, '.entomatica', 'board.sqlite3')) ? { mode: 'board', folder, root, cli } : { mode: 'empty', folder };
    },

    setState(patch = {}) {
      const cfg = vscode.workspace.getConfiguration('entomatica');
      const state = {
        mode: 'loading', folder: '', ...this.state, ...patch,
        error: (patch.error !== undefined ? patch.error : this.state && this.state.error) || '',
        here: [...this.terminals.keys()], closing: [...this.closing.keys()],
        pushed: this.pushed !== false, command: this.command,
        cardTerminal: cardTerminalSettings(vscode.workspace.getConfiguration('entomatica.cardTerminal')),
        cardClick: cfg.get('card.click', 'session') === 'card' ? 'card' : 'session',
        sidebar: this.running, newer: this.newerSidebar, longHorizon: this.horizonOn(),
        codexPanel: this.codexPanelState(), grokPanel: this.grokPanelState(), claudePanel: this.claudePanelState(),
        scheduleHeld: Object.fromEntries(this.scheduleHeld || []), readsItself: this.readingAllowed(), entomaticalTasks: this.entomaticalTaskCount(),
      };
      this.codexShown = state.codexPanel; this.grokShown = state.grokPanel; this.state = state;
      const text = JSON.stringify(state);
      if (text === this.sent) return;
      this.sent = text;
      this.wakeWaiters();
      this.post({ type: 'state', state });
      this.showStatus();
      for (const [k, v] of [['on', state.mode !== 'off'], ['newer', this.has('finishing')], ['codexPanels', this.has('codex')], ['grokPanels', this.has('grok')]]) {
        if (this.contextShown.get(k) !== v) {
          this.contextShown.set(k, v);
          vscode.commands.executeCommand('setContext', 'entomatica.' + k, v);
        }
      }
    },

    async refresh() {
      if (this.gone) return;
      const at = this.where();
      if (at.mode !== 'board') { this.stopFeed(); this.forget(); return this.setState({ mode: at.mode, folder: at.folder, error: '' }); }
      if ((this.feed && this.feed.cli !== at.cli) || (this.shownRoot && this.shownRoot !== at.root)) { this.stopFeed(); this.forget(); }
      this.shownRoot = at.root;
      if (this.feed) {
        this.ask({ type: 'refresh' });
        this.readChat();
        this.reconcileInterruptedPanels();
        this.syncActiveTabs(true);
        return;
      }
      if (this.pushed === false && this.noFeed === installed(at.cli)) return this.poll();
      this.startFeed(at);
    },

    startFeed(at) {
      clearTimeout(this.retry); this.retry = undefined; this.pushed = undefined;
      // Why the last feeds could not open the board stays on the page until one can.
      this.setState(this.refused > 1 || this.retries > 0 ? { folder: at.folder } : { mode: this.board ? 'board' : 'loading', folder: at.folder, error: '' });
      let child;
      try { child = cp.spawn(at.cli, ['--project', at.root, 'follow', '--events', String(LIM.backlog)], { cwd: at.root, env: cliEnv(), windowsHide: true, stdio: ['pipe', 'pipe', 'pipe'] }); }
      catch (e) { return this.feedRefused('The entomatica command could not be started: ' + reason(e)); }
      const feed = { child, root: at.root, cli: at.cli, installed: installed(at.cli), greeted: false, live: false, said: '', lastBoardLine: '' };
      this.feed = feed; this.starting = true; this.watching = ''; this.detailing = ''; this.processing = '';
      // A remote extension host can lose a pipe without getting a child exit.
      // Restart only the reader. A quiet board needs no timer after its first snapshot.
      const disconnected = (why) => {
        if (this.feed !== feed) return;
        this.feedEnded(feed, why);
        endChild(child, 1500);
      };
      feed.startup = setTimer(() => disconnected('Timed out waiting for the first board snapshot.'), 30000);
      pipeJsonLines(child.stdout, (raw) => {
        if (feed !== this.feed) return;
        if (raw === feed.lastBoardLine && this.state?.mode === 'board') return;
        const m = parseJson(raw, undefined);
        if (!isObj(m)) return;
        if (m.type === 'board' && m.board && m.board.version === 1 && Array.isArray(m.board.tasks)) feed.lastBoardLine = raw;
        this.line(feed, m);
      }, (err) => {
        if (feed !== this.feed) return;
        this.panelLog('feed', 'Entomatica: Feed', `stream warning: ${reason(err)}`);
        if (err.code === 'EOVERFLOW') this.setState({ error: 'A board update exceeded the feed limit. The displayed information may be out of date.' });
      }, 32 * 1024 * 1024, { raw: true });
      child.stderr.setEncoding('utf8'); child.stderr.on('data', (c) => { feed.said = (feed.said + c).slice(-2000); });
      for (const pipe of [child.stdin, child.stdout, child.stderr]) pipe.on('error', (e) => disconnected(reason(e)));
      child.on('error', (e) => this.feedEnded(feed, reason(e)));
      child.on('close', (_, signal) => this.feedEnded(feed, signal ? `Reader stopped by ${signal}` : undefined));
      this.watch();
    },

    line(feed, m) {
      if (feed !== this.feed || !m || typeof m.type !== 'string') return;
      let patch;
      if (m.type === 'board_patch') {
        const changed = new Map();
        if (!this.board || !positive(m.base) || m.base !== feed.revision || m.revision !== m.base + 1 || !Array.isArray(m.tasks)) return this.ask({ type: 'refresh' });
        for (const task of m.tasks) {
          if (!positive(task?.id) || changed.has(task.id) || !this.taskById.has(task.id)) return this.ask({ type: 'refresh' });
          changed.set(task.id, task);
        }
        patch = m.tasks;
        const tasks = this.board.tasks.map(t => changed.get(t.id) || t);
        m = { type: 'board', trusted: this.trusted, revision: m.revision, board: { ...this.board, tasks } };
      }
      switch (m.type) {
        case 'hello':
          if (m.protocol !== 1) { this.stopFeed(); this.forget(); return this.setState({ mode: 'error', error: 'The entomatica command is newer than this extension. Update this extension.' }); }
          feed.greeted = true; this.pushed = true; this.command = typeof m.command === 'string' ? m.command : ''; this.codexAttemptedAt = 0;
          if (this.swapped) { this.swapped = false; if (vscode.window.setStatusBarMessage) vscode.window.setStatusBarMessage(`Entomatica: now using command ${this.command || 'from before version numbers'}`, 10000); }
          this.processes.clear(); this.askDetails(); this.askProcs(); this.agents.clear(); this.swarms?.clear(); this.foldedWorkers?.clear(); this.post({ type: 'agentsClear' }); this.askAgents();
          this.readPrompts(); this.readModels(); this.readChat(true); this.claudeByItself(); this.grokByItself();
          return;
        case 'board': {
          clearTimeout(feed.startup);
          this.starting = false;
          if (!m.board || m.board.version !== 1 || !Array.isArray(m.board.tasks)) return this.setState({ mode: 'error', error: 'This board was written by a different version of the entomatica command. Update this extension.' });
          this.retries = 0; this.refused = 0; this.doneInPanel(this.board, m.board); this.readAtRuns(this.board, m.board);
          const first = !this.board;
          this.board = m.board; this.indexBoard(m.board); this.trusted = m.trusted === true; this.adoptTerminals(); this.pruneClosing();
          feed.revision = positive(m.revision);
          if (feed.revision) this.ask({ type: 'board_ack', revision: feed.revision });
          // The webview has its own sequence across reader restarts. Hidden views
          // mark 'board' dirty and receive the complete current snapshot on return.
          if (patch) m = { type: 'board', patch, base: this.boardRev - 1, revision: this.boardRev };
          else if (feed.revision) m = { ...m, revision: this.boardRev };
          for (const aid of [...this.agents.keys()]) if (!this.taskById.has(aid)) this.agents.delete(aid);
          if (this.swarms) for (const sid of [...this.swarms.keys()]) if (!this.taskById.has(sid)) this.swarms.delete(sid);
          const watched = new Set(this.watching ? this.watching.split(',').map(Number) : []);
          for (const key of [...this.postThrottle.keys()]) {
            const tid = Number(key.slice(7)), t = this.taskById.get(tid);
            if (!t || (!watched.has(tid) && !IN_SESSION.includes(t.state))) this.dropPostThrottle(tid);
          }
          const prevSent = this.sent;
          this.setState({ mode: 'board', error: '' });
          if (first) for (const known of this.prMessages()) this.post(known);
          if (this.sent === prevSent) this.showStatus();
          this.deliverDue();
          this.resumeReloadedTasks();
          this.reconcileInterruptedPanels();
          this.syncActiveTabs();
          this.scheduleConflicts();
          if (this.pendingMoves.size) this.movePending();
          if (this.pendingFinishes.size) this.checkPendingFinishes();
          this.scheduledStarts(); this.claudeByItself(); this.codexByItself(); this.grokByItself();
          break;
        }
        case 'events': {
          if (!Array.isArray(m.events)) return;
          const last = this.events.length ? this.events[this.events.length - 1].id : 0;
          const fresh = m.events.filter((e) => e && Number.isFinite(e.id) && e.id > last);
          if (!fresh.length) return;
          this.events = this.events.concat(fresh).slice(-LIM.backlog);
          if (feed.live) { this.notify(fresh); this.limitStops(fresh); }
          break;
        }
        case 'prefs': this.prefs = isObj(m.prefs) ? m.prefs : {}; this.syncPolicyPrefs(); break;
        case 'look':
          if (this.lookBusy || !this.takeLook(m.look)) return;
          break;
        case 'accounts':
          this.accountsError = typeof m.error === 'string' ? m.error : '';
          if (Array.isArray(m.accounts)) this.accounts = m.accounts;
          else if (this.accountsError) m = { ...m, accounts: this.accounts };
          else return;
          feed.live = true;
          break;
        case 'limits': if (!Array.isArray(m.limits)) return; this.limits = m.limits; break;
        case 'usage': if (!Array.isArray(m.usage)) return; this.usage = m.usage; if (!feed.paced) this.paceReading(feed); break;
        case 'screen': if (!positive(m.id)) return; this.screens.set(m.id, m); break;
        case 'detail':
          if (!positive(m.id) || !this.detailing.split(',').includes(String(m.id))) return;
          this.details.set(m.id, m);
          if (Object.hasOwn(m, 'swarm') && this.swarms) {
            if (isObj(m.swarm)) this.swarms.set(m.id, m.swarm);
            else if (m.swarm === null) this.swarms.delete(m.id);
          }
          break;
        case 'swarm': {
          if (!positive(m.id)) return;
          if (isObj(m.swarm)) this.swarms?.set(m.id, m.swarm);
          else if (m.swarm === null) this.swarms?.delete(m.id);
          else return;
          break;
        }
        case 'agents': {
          if (!positive(m.id) || !Array.isArray(m.agents)) return;
          const prev = this.agents.get(m.id);
          const hasLiveAgent = (map) => { if (!(map instanceof Map)) return false; for (const a of map.values()) if (a && !a.group && a.state === 'running') return true; return false; };
          const hadRunning = hasLiveAgent(prev);
          const kept = (!m.reset && prev) || new Map();
          for (const a of m.agents) if (a && typeof a.id === 'string') kept.set(a.id, a);
          for (const id of Array.isArray(m.gone) ? m.gone : []) kept.delete(id);
          const nowRunning = hasLiveAgent(kept);
          if (kept.size) this.agents.set(m.id, kept); else this.agents.delete(m.id);
          if (hadRunning !== nowRunning) {
            let cur = m.id;
            const seen = new Set();
            while (positive(cur) && !seen.has(cur)) {
              seen.add(cur);
              const owner = this.owners?.get(cur);
              if (owner && owner.kind === 'antigravity' && owner.conversation && !owner.closing && !owner.gone) {
                this.followSoon(MS.followBusy);
                break;
              }
              cur = this.task(cur)?.parent;
            }
            if (this.board) this.showStatus();
          }
          break;
        }
        // Only for the pages that show this task's processes, and kept only as long.
        case 'processes': {
          if (!positive(m.id) || !Array.isArray(m.processes) || !this.processing.split(',').includes(String(m.id))) return;
          const rows = (!m.reset && this.processes.get(m.id)?.rows) || new Map();
          for (const p of m.processes) if (p && typeof p.id === 'string') rows.set(p.id, p);
          for (const id of Array.isArray(m.gone) ? m.gone : []) rows.delete(id);
          this.processes.set(m.id, { watched: m.watched, shared: m.shared, hidden: m.hidden, rows });
          for (const s of this.sinks) if (s.procs.includes(m.id)) { if (sinkVisible(s)) s.webview.postMessage(m); else { s.dirty = true; s.dirtyTypes?.add('processes'); } }
          return;
        }
        case 'horizon':
          this.horizonStatus = isObj(m.horizon) ? m.horizon : undefined;
          this.horizonEnsureAuto();
          break;
        case 'agent_log': case 'error': break;
        default: return;
      }
      this.post(m);
    },

    feedEnded(feed, why) {
      if (feed !== this.feed) return;
      clearTimeout(feed.startup);
      this.feed = undefined; this.starting = false; this.stopReading(feed);
      const isUnsupportedFollow = !why && ((!this.command && !feed.said.trim()) || /unknown (?:command|subcommand)|unrecognized (?:command|subcommand)|not a command|usage:/i.test(feed.said));
      if (!feed.greeted && isUnsupportedFollow) { this.pushed = false; this.command = ''; this.swapped = false; this.noFeed = installed(feed.cli); return void this.refresh(); }
      const said = stripErr(why || feed.said);
      if (!feed.greeted) return this.feedRefused(said || 'The board reader closed before sending its first update. Trying again.');
      this.retries += 1;
      this.setState({ error: 'The entomatica command stopped following this board' + (said ? ': ' + said : '.') + ' Trying again.' });
      clearTimeout(this.retry);
      this.retry = setTimeout(() => { this.retry = undefined; this.refresh(); }, Math.min(30000, 500 * 2 ** this.retries));
    },

    // The command could not start or could not open the board: the board is busy or being made, or the command's
    // file is being replaced. It is tried again, and its words are shown from the second time in a row.
    feedRefused(words) {
      this.refused += 1;
      if (this.refused > 1) this.setState({ mode: 'error', error: words });
      clearTimeout(this.retry);
      this.retry = setTimeout(() => { this.retry = undefined; this.refresh(); }, Math.min(30000, 500 * 2 ** this.refused));
    },

    stopFeed() {
      const feed = this.feed;
      this.feed = undefined; this.starting = false; clearTimeout(this.retry); this.retry = undefined; this.stopReading(feed);
      if (feed) { clearTimeout(feed.startup); endChild(feed.child, 1500); }
    },

    ask(req) { if (this.feed) try { this.feed.child.stdin.write(JSON.stringify(req) + '\n'); } catch { /* gone */ } },

    syncFeedIds(field, cache, send) {
      const ids = [];
      for (const s of this.sinks) if (sinkVisible(s)) for (const id of s[field]) if (!ids.includes(id) && ids.length < LIM.watched) ids.push(id);
      const key = ids.join(','), tracked = { watch: 'watching', detail: 'detailing', procs: 'processing' }[field];
      if (key === this[tracked]) return;
      this[tracked] = key;
      for (const id of [...cache.keys()]) if (!ids.includes(id)) { cache.delete(id); if (field === 'watch') this.dropPostThrottle(id); }
      send(ids);
    },

    // The whole record of some tasks, for the page that draws time. The feed brings only the board's newest lines.
    // Cached per (root, id, updated, attempt); multiple misses batch via `events --ids` when supported.
    async readHistory(ids, w) {
      const todo = [...new Set((Array.isArray(ids) ? ids : []).filter(positive))].slice(0, LIM.history), root = this.root();
      const alive = () => !this.gone && this.root() === root && [...this.sinks].some((s) => s.webview === w);
      const sigOf = (id) => { const t = this.task(id); return t ? `${root}|${t.updated ?? ''}|${t.attempt ?? ''}` : ''; };
      const remember = (id, sig, events) => {
        if (!sig) return;
        this.historyCache.delete(id);
        this.historyCache.set(id, { sig, events });
        while (this.historyCache.size > LIM.history * 4) this.historyCache.delete(this.historyCache.keys().next().value);
      };
      const misses = [];
      for (const id of todo) {
        const sig = sigOf(id), hit = sig ? this.historyCache.get(id) : undefined;
        if (hit && hit.sig === sig) {
          if (!alive()) return;
          w.postMessage({ type: 'history', id, events: hit.events });
        } else misses.push({ id, sig });
      }
      if (!misses.length) return;
      if (misses.length > 1) {
        const out = await this.runQuiet(['events', '--ids', misses.map((m) => m.id).join(','), '--limit', String(LIM.historyLines), '--json'], 30000);
        if (!alive()) return;
        const parsed = out.ok ? parseJson(out.stdout, undefined) : undefined;
        const byId = isObj(parsed) ? (isObj(parsed.events) ? parsed.events : parsed) : undefined;
        if (byId && misses.every((m) => Array.isArray(byId[String(m.id)]))) {
          for (const { id, sig } of misses) {
            const events = byId[String(id)].slice(-LIM.historyLines).filter((e) => isObj(e) && e.task === id && Number.isFinite(e.id));
            remember(id, sig, events);
            w.postMessage({ type: 'history', id, events });
          }
          return;
        }
      }
      const queue = misses.slice();
      const next = async () => {
        for (let item = queue.shift(); item !== undefined; item = queue.shift()) {
          const out = await this.runQuiet(['events', String(item.id)], 30000);
          if (!alive()) return;
          const events = out.ok ? out.stdout.split('\n').slice(-LIM.historyLines - 1).map((l) => parseJson(l, undefined)).filter((e) => isObj(e) && e.task === item.id && Number.isFinite(e.id)) : [];
          if (out.ok) remember(item.id, item.sig, events);
          w.postMessage({ type: 'history', id: item.id, events, ...(out.ok ? {} : { error: out.error }) });
        }
      };
      await Promise.all([next(), next(), next()]);
    },

    sendProcesses(sink, ids) {
      for (const id of ids) { const p = this.processes.get(id); if (p) sink.webview.postMessage({ type: 'processes', id, reset: true, watched: p.watched, shared: p.shared, hidden: p.hidden, processes: [...p.rows.values()], gone: [] }); }
    },

    watch() { this.askDetails(); this.askProcs(); this.syncFeedIds('watch', this.screens, (ids) => this.ask({ type: 'watch', ids, lines: LIM.screenLines })); },
    askDetails() { if (this.feed && this.feed.greeted && this.has('finishing')) this.syncFeedIds('detail', this.details, (ids) => this.ask({ type: 'detail', ids })); },
    askProcs() { if (this.feed && this.feed.greeted) this.syncFeedIds('procs', this.processes, (ids) => this.ask({ type: 'processes', ids })); },

    askAgents() {
      const open = [];
      for (const { agent } of this.sinks) if (agent && open.length < LIM.watched && !open.some((a) => a.id === agent.id && a.agent === agent.agent)) open.push(agent);
      this.ask({ type: 'agent_open', open });
    },

    inFront(task) {
      const tab = vscode.window.tabGroups?.activeTabGroup?.activeTab;
      if (!task || !tab || vscode.window.state?.focused !== true) return false;
      if (this.agyTabs.get(this.owners.get(task.id)?.conversation || task.session)?.active) return true; // its tab has the conversation's title, not the task's
      const label = String(tab.label || ''), title = String(task.title || '').trim();
      if (isTaskTab(tab)) return label.startsWith(`#${task.id} `);
      return RE.convTab.test(viewTypeOf(tab)) && labelFits(label, title);
    },

    relayPeerDraft(m, webview) {
      const from = [...this.sinks].find((s) => s.webview === webview);
      if (!from) return;
      let out;
      if (m.action === 'offer' && typeof m.available === 'boolean') { from.offer = m.available; out = { type: 'peerDraft', available: m.available, from: from.kind }; }
      else if (m.action === 'request' && typeof m.requestId === 'string' && /^[\w-]{1,64}$/.test(m.requestId)) out = { type: 'peerDraft', request: m.requestId };
      else if (m.action === 'reply' && typeof m.requestId === 'string' && /^[\w-]{1,64}$/.test(m.requestId)) out = { type: 'peerDraft', requestId: m.requestId, fields: peerDraftFields(m.fields) };
      else return;
      for (const s of this.sinks) if (s !== from) s.webview.postMessage(out);
    },

    async attachData(m, webview) {
      const root = this.root(), target = typeof m.target === 'string' && RE.attachTarget.test(m.target) ? m.target : '';
      if (!this.on() || !root || !target) return undefined;
      if (!this.trusted) { this.warn('Attachments require a trusted board: run entomatica trust in this folder.'); return undefined; }
      const files = Array.isArray(m.files) ? m.files : [];
      const tooLarge = (Array.isArray(m.tooLarge) ? m.tooLarge : []).filter((n) => typeof n === 'string').map((n) => n.slice(0, 120));
      const refused = [], paths = [];
      let totalBytes = 0;
      const base = await attachmentsFolderAsync(root).catch(() => undefined);
      if (!base && files.length) refused.push('.entomatica/attachments could not be used');
      if (files.length > ATTACH_MAX_FILES) refused.push(`${files.length - ATTACH_MAX_FILES} past the ${ATTACH_MAX_FILES} at a time`);
      for (const file of base ? files.slice(0, ATTACH_MAX_FILES) : []) {
        const shown = file && typeof file.name === 'string' ? file.name.slice(0, 120) : 'a file', name = safeAttachName(file && file.name);
        if (!name) { refused.push(`${JSON.stringify(shown)} (its name is not a plain file name)`); continue; }
        if (BLOCKED_ATTACH_EXT.test(name)) { refused.push(`${name} (executable or script files cannot be attached)`); continue; }
        if (typeof file.data === 'string' && file.data.length <= Math.ceil(ATTACH_MAX_BYTES / 3) * 4 && totalBytes + Math.floor(file.data.length * 3 / 4) - 2 > ATTACH_MAX_BATCH_BYTES) { refused.push(`${name} (batch over 50 MB)`); continue; }
        const decoded = decodeAttachment(file.data);
        if (!decoded) { refused.push(`${name} (unreadable)`); continue; }
        if (decoded.tooLarge) { tooLarge.push(name); continue; }
        if (totalBytes + decoded.bytes.length > ATTACH_MAX_BATCH_BYTES) { refused.push(`${name} (batch over 50 MB)`); continue; }
        totalBytes += decoded.bytes.length;
        const written = await writeAttachmentAsync(base, name, decoded.bytes);
        if (written) paths.push(written); else refused.push(`${name} (not written)`);
      }
      if (paths.length) webview.postMessage({ type: 'attached', target, paths });
      const said = [tooLarge.length ? `Over 20 MB, not attached: ${tooLarge.join(', ')}.` : '', refused.length ? `Not attached: ${refused.join('; ')}.` : ''].filter(Boolean);
      if (said.length) this.warn(said.join(' '));
    },

    async poll() {
      if (this.reading) { this.again = true; return; }
      this.reading = true;
      try {
        do {
          this.again = false;
          const at = this.where();
          if (at.mode !== 'board' || this.feed) break;
          const out = await exec(at.cli, ['--project', at.root, 'list', '--json']);
          // Turned off, closed, followed by a feed or gone to another folder meanwhile: this answer is not its board.
          if (this.gone || this.feed || this.root() !== at.root || !this.on()) continue;
          if (!out.ok) { this.setState({ mode: 'error', folder: at.folder, error: out.error || 'The entomatica command failed.' }); continue; }
          const raw = out.stdout.trim(), unchanged = raw === this.lastPollJson && !!this.board;
          const board = unchanged ? this.board : parseJson(raw, undefined);
          if (!board) this.setState({ mode: 'error', folder: at.folder, error: 'The entomatica command answered with something this board cannot read.' });
          else if (board.version !== 1 || !Array.isArray(board.tasks)) this.setState({ mode: 'error', folder: at.folder, error: 'This board was written by a different version of the entomatica command. Update this extension.' });
          else {
            this.lastPollJson = raw; this.board = board; this.trusted = board.trusted === true; if (!unchanged) this.indexBoard(board); this.adoptTerminals();
            this.setState({ mode: 'board', folder: at.folder, error: '' });
            if (!unchanged) { this.post({ type: 'board', trusted: this.trusted, board }); this.showStatus(); }
            this.deliverDue();
            this.resumeReloadedTasks();
            this.reconcileInterruptedPanels();
            this.syncActiveTabs();
          }
        } while (this.again);
      } finally { this.reading = false; }
    },

    tick() {
      this.ticks += 1;
      if (this.ticks % 150 === 0) this.lookInstalled();
      if (this.state && ((this.has('codex') && this.codexPanelState() !== this.codexShown) || (this.has('grok') && this.grokPanelState() !== this.grokShown))) this.setState();
      if (this.trusted && this.codexDone !== this.command && (!this.codexAttemptedAt || Date.now() - this.codexAttemptedAt >= CODEX_COOLDOWN_MS)) this.codexByItself();
      this.maybePollPrs();
      this.syncActiveTabs();
      if (!this.feed && !this.retry && ([...this.sinks].some(sinkVisible) || this.ticks % 5 === 0)) this.refresh();
    },
  };
}

module.exports = { createFeedMethods };
