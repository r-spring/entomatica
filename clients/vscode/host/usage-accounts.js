'use strict';
// Usage refresh pacing, sign-in account management, usage-limit move-on, saved prompts,
// models list/sync, daily usage, and delegation logs.
//
// Extracted from clients/vscode/extension.js (GPL-3.0-only).

const { isObj, parseJson, reason, setTimer } = require('../host-util.js');
const {
  CONTEXTS, LIM, MAX_MOVED, MAX_RUN_READS, MS, PROVIDERS, RE, VER,
  exec, isRemoteSignIn, modelsOf, positive, promptOf, short, signInOf, sinkVisible, syncCoveredBy, word,
} = require('./helpers.js');

// Leave room for timer drift without disabling the shared CLI cache at one minute.
const usageFreshSeconds = (minutes) => Math.max(1, Math.round(minutes * 60 - Math.min(60, minutes * 6)));

function createUsageAccountsMethods(rt) {
  const { vscode, cliPath, globalSetting } = rt;

  return {
    async readDaily(w) {
      if (!this.guard(VER.scheduling, 'Daily usage')) return void w.postMessage({ type: 'daily', daily: null, error: this.refusal(VER.scheduling) });
      await this.postCli(w, 'daily', ['usage', 'daily', '--days', '14', '--json'], (d, o) => ({ daily: d && Array.isArray(d.days) ? d : null, error: d && Array.isArray(d.days) ? '' : o.error || 'The command answered with something this board cannot read.' }));
    },

    async readDelegationLog(id, w) {
      if (!this.task(id) || !this.on() || !this.has('delegating')) return;
      const found = await this.readObj(['show', String(id), '--json'], true);
      const log = Array.isArray(found?.detail?.delegation_log) ? found.detail.delegation_log : null;
      w.postMessage({ type: 'delegationLog', id, log, error: log ? '' : 'Who did what under delegation could not be read.' });
    },

    readMinutes() { const v = Number(vscode.workspace.getConfiguration('entomatica').get('usage.refreshMinutes', 15)); return Number.isFinite(v) && v > 0 ? v : 0; },
    readingAllowed() { return this.readMinutes() > 0 && this.context.globalState.get('usageReadingTold') === true; },

    usageStale(minutes = this.readMinutes()) {
      if (!minutes || !Array.isArray(this.usage) || !this.usage.length) return false;
      const nowSec = Math.floor(Date.now() / 1000), maxAge = Math.max(1, Math.round(minutes * 60));
      return this.usage.some((r) => r && !r.missing && (Boolean(r.error) ? nowSec - (Number(r.asked) || 0) >= 60 : nowSec - (Number(r.asked) || 0) >= maxAge));
    },

    stopReading(f) { if (!f) return; f.pace = (f.pace || 0) + 1; clearTimeout(f.readSoon); clearInterval(f.readTimer); f.readSoon = f.readTimer = f.readLater = undefined; },

    seen() {
      const f = this.feed;
      if (!f || f.readSoon || ![...this.sinks].some(sinkVisible)) return;
      if (f.readLater) { const b = f.readLater; f.readLater = undefined; clearTimeout(f.readSoon); f.readSoon = setTimeout(b, MS.readSoon); return; }
      if (f.paced && this.readingAllowed() && this.has('signing') && this.usageStale()) {
        const minutes = this.readMinutes();
        this.syncSignIns({ fresh: usageFreshSeconds(minutes), quiet: true });
      }
    },

    paceReading(feed) {
      this.stopReading(feed); feed.paced = true;
      const minutes = this.readMinutes();
      if (!minutes || !this.has('signing')) return;
      const pace = feed.pace, due = () => feed === this.feed && feed.pace === pace && !this.gone;
      const ask = () => this.syncSignIns({ fresh: usageFreshSeconds(minutes), quiet: true });
      let started = false;
      const begin = () => {
        if (!due()) return;
        feed.readSoon = undefined;
        if (![...this.sinks].some(sinkVisible)) {
          clearInterval(feed.readTimer);
          feed.readTimer = undefined;
          feed.readLater = begin;
          return;
        }
        feed.readLater = undefined;
        if (!started && !this.context.globalState.get('usageReadingTold') && !this.telling) {
          const fewer = 'Only when I ask', every = minutes === 1 ? 'every minute' : `every ${minutes} minutes`;
          this.telling = (async () => {
            const ans = await vscode.window.showInformationMessage(`Entomatica asks each sign-in's own program how much is used, ${every} while a board is visible. No prompt is sent and no model is called.`, fewer, 'OK');
            if (ans === undefined || this.gone) return; // closed without an answer: it is asked again in the next window
            await this.context.globalState.update('usageReadingTold', true);
            if (!this.gone && ans === fewer) await vscode.workspace.getConfiguration('entomatica').update('usage.refreshMinutes', 0, vscode.ConfigurationTarget.Global);
            if (!this.gone && this.state) this.setState();
          })().finally(() => { this.telling = undefined; });
        }
        started = true;
        // Another window may already have refreshed the rows while this board was hidden.
        if (feed.readTimer || this.usageStale(minutes)) ask();
        if (!feed.readTimer) feed.readTimer = setInterval(begin, Math.max(1000, Math.min(minutes * 60000, 2 ** 31 - 1)));
      };
      feed.readSoon = setTimeout(begin, MS.readSoon);
    },

    readAtRuns(before, after) {
      if (!Array.isArray(before?.tasks) || !Array.isArray(after?.tasks) || !this.has('scheduling') || !this.readingAllowed() || !this.on()) return;
      const was = new Map(before.tasks.filter((t) => t && positive(t.id)).map((t) => [t.id, t]));
      for (const t of after.tasks) {
        const prev = t && was.get(t.id);
        if (!prev || (prev.state === 'running') === (t.state === 'running')) continue;
        // A requeued task can already have a different account from the run that just ended.
        const signIn = signInOf(t.state === 'running' ? t : prev);
        if (!signIn) continue;
        const key = `${signIn.provider}:${signIn.account}`;
        if (Date.now() - (this.runReads.get(key) || 0) < 60000) continue;
        this.runReads.delete(key);
        this.runReads.set(key, Date.now());
        while (this.runReads.size > MAX_RUN_READS) this.runReads.delete(this.runReads.keys().next().value);
        this.syncSignIns({ ...signIn, fresh: 60, quiet: true, wait: true });
      }
    },

    // An omitted account means every sign-in of this provider. An empty name means its own sign-in.
    async syncSignIns({ provider, account, fresh, quiet = false, wait = false } = {}) {
      if (this.gone) return;
      if (this.syncing) {
        const req = { provider, account, ...(fresh !== undefined ? { fresh } : {}), ...(quiet ? { quiet } : {}) };
        if (!wait && syncCoveredBy(this.syncActive, req)) {
          if (!quiet && this.syncActive) this.syncActive.quiet = false;
          return;
        }
        const cover = this.syncQueue.find((q) => syncCoveredBy(q, req));
        if (cover) {
          if (!quiet) delete cover.quiet;
          return;
        }
        let anyLoud = !quiet;
        this.syncQueue = this.syncQueue.filter((q) => {
          if (!syncCoveredBy(req, q)) return true;
          if (!q.quiet) anyLoud = true;
          return false;
        });
        if (anyLoud) delete req.quiet;
        this.syncQueue.push(req);
        return;
      }
      const root = this.root(), cli = cliPath();
      if (!root || !cli || !this.on()) return;
      const args = ['--project', root, 'account', 'sync', ...(provider ? ['--provider', provider] : []), ...(provider && account !== undefined ? ['--account', account] : []), ...(fresh !== undefined ? ['--fresh', String(fresh)] : [])];
      this.syncing = true; this.syncActive = { provider, account, ...(fresh !== undefined ? { fresh } : {}), quiet }; this.post({ type: 'usageBusy', busy: true });
      try {
        const out = await exec(cli, args, MS.usage);
        if (this.gone) return;
        if (!out.ok && !(this.syncActive ? this.syncActive.quiet : quiet)) this.warn((/^Command failed/.test(out.error) ? '' : out.error) || 'none of the accounts asked could be read. The Accounts list says why for each one.');
        if (this.feed) this.ask({ type: 'wake' });
        else if (this.has('signing')) {
          const res = await this.cliJson(['account', 'usage', '--json'], { kind: 'array', quiet: true });
          if (this.gone) return;
          if (res.ok) { this.usage = res.data; this.post({ type: 'usage', usage: res.data }); }
        }
      } finally {
        this.syncing = false; this.syncActive = null;
        if (this.gone) this.syncQueue.length = 0;
        else this.post({ type: 'usageBusy', busy: false });
      }
      if (!quiet || !this.models || Date.now() - (this.modelsReadAt || 0) >= MS.modelsAgain) this.readModels();
      const next = this.syncQueue.shift();
      if (next) await this.syncSignIns({ ...next, wait: true });
    },

    async refreshSignIns(m) {
      let w = {};
      if (m && m.provider !== undefined && m.provider !== '') {
        const row = signInOf(m);
        if (!row || m.account === null) return;
        w = m.account === undefined ? { provider: row.provider } : row;
      } else if (m && m.account !== undefined) return;
      if (this.guard(VER.signing, 'Refresh')) await this.syncSignIns(w);
    },

    showOpenSignIn(provider, account, action = 'Sign in') {
      for (const [terminal, active] of this.signIns) {
        if (active.provider !== provider || active.account !== account) continue;
        terminal.show();
        if (active.action !== action) this.warn(`Finish or close the open “${active.action}” terminal before choosing “${action}”.`);
        return true;
      }
      return false;
    },

    signInTerminal(provider, account, out, archive = false) {
      const action = archive ? 'Sign out and archive' : out ? 'Sign out' : 'Sign in';
      if (this.showOpenSignIn(provider, account, action)) return;
      const remote = !out && isRemoteSignIn(vscode.env?.remoteName);
      const t = this.openCliTerminal({
        name: `${action}: ${PROVIDERS[provider]}${account ? ' ' + account : ''}`,
        args: archive ? ['account', 'remove', account, '--provider', provider, '--logout', '--pause']
          : ['account', out ? 'logout' : 'login', '--provider', provider, ...(account ? ['--account', account] : []), '--pause'],
        icon: 'account',
        env: remote ? { ENTOMATICA_REMOTE_LOGIN: '1' } : undefined,
      });
      if (t) this.signIns.set(t, { provider, account, action });
      else this.warn(`Could not open a terminal. Choose ${action} again in Accounts.`);
    },

    async addSignIn(provider) {
      if (typeof provider !== 'string' || !Object.hasOwn(PROVIDERS, provider) || !this.guard(VER.signing, 'Add account')) return;
      if (provider === 'antigravity') return this.signInTerminal(provider, '', false);
      const name = PROVIDERS[provider];
      const validateInput = (v) => {
        const account = v.trim();
        if (!RE.account.test(account)) return 'Use up to 100 letters, digits or - _ . @ +. Avoid a leading dot or dash and a trailing dot or .lock.';
        if (/^(?:con|prn|aux|nul|com[1-9]|lpt[1-9])(?:\.|$)/i.test(account)) return 'That name is reserved on Windows. Choose another name.';
        return undefined;
      };
      const typed = await vscode.window.showInputBox({
        title: `Add a ${name} account`, placeHolder: 'work or name@example.com',
        prompt: `Enter a name or email. A new account opens ${name} sign-in in a terminal. A removed account returns with its saved login.`,
        validateInput,
      });
      const account = typeof typed === 'string' ? typed.trim() : '';
      if (!account || validateInput(account)) return;
      const matches = this.accounts.filter((a) => a.provider === provider && typeof a.name === 'string' && a.name.toLowerCase() === account.toLowerCase());
      const existing = matches.find((a) => a.name === account) || (matches.length === 1 && matches[0]);
      if (this.showOpenSignIn(provider, existing?.name || account)) return;
      if (existing) {
        if (await this.confirmModal(`${existing.name} is already in ${name} Accounts.`, 'Sign in using the existing folder? To add a separate account, choose a different name.', 'Sign in', 'info')) this.signInTerminal(provider, existing.name, false);
        return;
      }
      const made = await this.call(['account', 'new', account, '--provider', provider, '--json']);
      if (!made?.ok) return;
      const result = parseJson(made.stdout);
      if (result?.provider === provider && typeof result.name === 'string' && result.name.toLowerCase() === account.toLowerCase() && result.restored === true) {
        return this.info(`Restored ${result.name} in ${name} Accounts. Its login and conversations are unchanged.`);
      }
      // Older commands print a creation message even with --json.
      const created = result?.provider === provider && result.name === account && result.restored === false;
      if (!created && !made.stdout.startsWith('Made ')) {
        return this.warn(`Could not confirm that ${account} was created. Check ${name} Accounts before signing in.`);
      }
      this.signInTerminal(provider, account, false);
    },

    async restoreSignIn() {
      if (!this.guard(VER.signing, 'Restore account')) return;
      const { data: removed, out } = await this.cliJson(['account', 'list', '--hidden', '--json'], { kind: 'array', quiet: true });
      if (!removed) {
        if (/Unknown option --hidden/i.test(out.error)) return this.warn('Update the Entomatica command to restore removed accounts.');
        return this.err(out.error || 'Could not read the removed accounts.');
      }
      const choices = removed.filter((a) => a?.hidden === true && signInOf({ provider: a.provider, account: a.name }, true))
        .map((a) => ({ label: a.name, description: PROVIDERS[a.provider], provider: a.provider }));
      if (!choices.length) return this.info('There are no removed accounts to restore.');
      const pick = await vscode.window.showQuickPick(choices, { title: 'Restore a removed account', placeHolder: 'Choose an account to put back on the list' });
      if (pick) await this.run(['account', 'restore', pick.label, '--provider', pick.provider], true);
    },

    async signInOrOut(m, out) {
      const w = signInOf(m);
      if (!w || !this.guard(VER.signing, out ? 'Log out' : 'Sign in')) return;
      if (out) {
        if (this.showOpenSignIn(w.provider, w.account, 'Sign out')) return;
        const name = PROVIDERS[w.provider], label = w.account ? `the ${name} sign-in ${w.account}` : `${name}\u2019s own sign-in`;
        if (!(await this.confirmModal(`Sign out of ${label}?`, `This runs ${name}\u2019s own sign-out for ${label}, in a terminal you can watch. Sessions running on this sign-in will stop being able to answer until it is signed in again.`, 'Sign out'))) return;
      }
      this.signInTerminal(w.provider, w.account, out);
    },

    async removeSignIn(m) {
      const w = signInOf(m, true);
      if (!w || !this.guard(VER.signing, 'Remove')) return;
      const { provider, account } = w, name = PROVIDERS[provider];
      const row = this.accounts.find((a) => a.provider === provider && a.name === account);
      if (!row) return this.changed(true);
      const args = ['account', 'remove', account, '--provider', provider];
      if (!row.found && typeof row.managed !== 'boolean') {
        if (await this.confirmModal(`Forget the ${name} name ${account}?`, 'Only this name is removed. The folder, login and conversations stay in place. An automatically discovered folder may reappear under its original name.', 'Forget name')) await this.run(args, true);
        return;
      }
      if (typeof row.managed !== 'boolean') return this.warn('Update the Entomatica command to remove discovered accounts without moving their folders.');
      const remove = 'Remove from list', archive = 'Sign out and archive';
      const reading = this.usage?.find((r) => r.provider === provider && r.accounts?.includes(account));
      const busy = this.board?.tasks?.some((t) => t.provider === provider && t.account === account && ['starting', 'running'].includes(t.state));
      const canArchive = row.managed && !busy && !reading?.default && !reading?.missing;
      const detail = 'Removing from the list keeps your login, conversations and running tasks. You can bring it back under Add account → Restore removed.'
        + (reading?.default ? ' This name also points to this computer’s sign-in, which stays on the list.' : '')
        + (busy && row.managed ? ' You can archive this folder once its tasks have stopped.' : '')
        + (canArchive ? `\n\nSign out and archive runs ${name} sign-out in a terminal and moves the folder, including conversations, to Entomatica’s removed folder. Stop its tasks first.` : '');
      const answer = await vscode.window.showWarningMessage(`Remove ${account} from ${name} Accounts?`, { modal: true, detail }, remove, ...(canArchive ? [archive] : []));
      if (answer === archive && canArchive) return this.signInTerminal(provider, account, true, true);
      if (answer === remove && await this.run([...args, '--hide'])) {
        if (await this.info(`Removed ${account} from the ${name} list. Its login is unchanged.`, 'Undo') !== 'Undo') return;
        // Notifications can outlive a restore in the picker or a change in another window.
        const hidden = await this.readList(['account', 'list', '--hidden', '--json']);
        if (hidden?.some((a) => a?.hidden === true && a.provider === provider && a.name === account && a.dir === row.dir)) {
          await this.run(['account', 'restore', account, '--provider', provider], true);
        }
      }
    },

    async moveSignIn(m) {
      const w = signInOf(m);
      if (w && (m.by === -1 || m.by === 1) && this.guard(VER.signing, 'Changing the order of sign-ins')) await this.run(['account', 'move', '--provider', w.provider, ...(w.account ? ['--account', w.account] : ['--own']), m.by < 0 ? '--up' : '--down']);
    },

    limitStops(events) {
      if (!this.has('signing')) return;
      const now = Date.now() / 1000;
      for (const ev of events) {
        if (!ev || ev.kind !== 'hook' || !positive(ev.task) || typeof ev.data !== 'string') continue;
        const said = parseJson(ev.data);
        if (!said || said.limit !== true || !Number.isFinite(ev.at) || now - ev.at > 120) continue;
        const task = this.task(ev.task);
        if (!task || !Object.hasOwn(PROVIDERS, task.provider)) continue;
        const key = `${task.id}:${task.attempt}`;
        if (!this.moved.has(key)) {
          this.moved.add(key);
          while (this.moved.size > MAX_MOVED) this.moved.delete(this.moved.values().next().value);
          this.limitStopped(task.id, task.attempt);
        }
      }
    },

    async nextFor(id, attempt) {
      const task = this.task(id);
      if (!task) return undefined;
      const { data: f, out } = await this.cliJson(['continue', String(id), '--next', '--check'], { quiet: true });
      const provider = f && typeof f.provider === 'string' && Object.hasOwn(PROVIDERS, f.provider) ? f.provider : undefined;
      if (!provider) { this.warn(`where #${id} ${short(task.title)} could move to is not known. ${out.error || 'The command answered with something this board cannot read.'}`); return undefined; }
      const txt = (v) => (typeof v === 'string' ? word(v) : '');
      const next = isObj(f.next) && typeof f.next.account === 'string' && (f.next.account === '' || RE.account.test(f.next.account)) ? { account: f.next.account, called: txt(f.next.called) || f.next.account || `${PROVIDERS[provider]}\u2019s own sign-in` } : null;
      const passed = (Array.isArray(f.passed) ? f.passed : []).filter(isObj).map((p) => ({ called: txt(p.called), why: txt(p.why) })).filter((p) => p.called);
      const smaller = isObj(f.fallback) && txt(f.fallback.model) ? { model: txt(f.fallback.model), why: txt(f.fallback.why) } : null;
      return { attempt, provider, from: txt(f.from) || `${PROVIDERS[provider]}\u2019s own sign-in`, next, passed, smaller };
    },

    async limitStopped(id, attempt) {
      const plan = await this.nextFor(id, attempt);
      await this.changed();
      await this.until(() => { const n = this.task(id); return !n || n.flag === 'limited' || !['running', 'starting'].includes(n.state); });
      const task = this.task(id);
      if (!plan || !task) return;
      const name = `#${id} ${short(task.title)}`;
      if (plan.next && task.provider === 'codex' && task.place === 'panel' && this.has('finishVerbose')) Object.assign(plan, { place: 'terminal', args: ['--next', '--place', 'terminal'] });
      if (plan.next && globalSetting('entomatica', 'limits.moveOn', false) === true) return this.moveOn(id, plan);
      if (vscode.workspace.getConfiguration('entomatica').get('notifications', true) === false || !this.part('msg.limit')) return;
      if (!plan.next) {
        const a = await this.warn(`${name} stopped at a usage limit, and no other ${PROVIDERS[plan.provider]} sign-in can take it now. Carry on… lets you pick an agent for a new conversation. Resume keeps this one.`, 'Carry on\u2026', 'Accounts', 'Open');
        if (a === 'Carry on\u2026') return this.pageDo('carryOn', { id });
        else if (a === 'Accounts') return this.pageDo('accounts');
        else if (a === 'Open') return this.pageDo('open', id);
        return;
      }
      const move = `Move to ${plan.next.called}`, a = await this.warn(`${name} stopped at a usage limit on ${plan.from}. Moving ends this session and starts a new conversation on the other sign-in. Resume keeps this conversation.`, move, 'Open');
      if (a === move) return this.moveOn(id, plan);
      if (a === 'Open') return this.pageDo('open', id);
    },

    dropPending(id, wait) { if (!wait || this.pendingMoves.get(id) === wait) this.pendingMoves.delete(id); if (wait) clearTimeout(wait.timer); },

    async moveOn(id, plan) {
      const task = this.task(id), name = task ? `#${id} ${short(task.title)}` : `Task #${id}`;
      if (!task || task.attempt !== plan.attempt) return void this.warn(`${name} was not carried on: it changed since ${plan.sure ? 'you chose' : 'it stopped at the limit'}.`);
      if (!plan.sure && ['running', 'starting'].includes(task.state) && task.flag !== 'limited') return void this.warn(`${name} was not carried on: its session is no longer stopped at a usage limit.`);
      if (['review', 'failed', 'queued'].includes(task.state)) return this.finishMove(id, plan);
      const goes = plan.next.called ? `carries on with ${plan.next.called}` : 'carries on', wait = { ...plan, timer: undefined };
      this.pendingMoves.set(id, wait);
      wait.timer = setTimer(() => { if (this.pendingMoves.get(id) === wait) { this.pendingMoves.delete(id); this.warn(`${name} was not carried on: its session did not end within ten minutes. Use Carry on\u2026 on its card once it has.`); } }, MS.moveWait);
      if (!this.terminals.has(id) && this.adoptTerminals()) this.setState();
      const own = this.terminals.get(id), live = ['running', 'starting'].includes(task.state), stops = live && (task.held || (this.stopping() && !task.ticket));
      let why = '';
      if (stops) {
        const out = await this.runQuiet(['stop', String(id)]);
        if (!out.ok && (task.held || !(RE.stopCannot.test(out.error) || RE.stopNoOwner.test(out.error)))) { this.dropPending(id, wait); return void this.warn(`${name} was not carried on: its session could not be stopped. ${out.error}`); }
        // Its session is ending because of this, so what its flag says from here on no longer decides.
        if (out.ok) wait.sure = true; else why = ` The board could not stop it: ${out.error}`;
      }
      if (stops && !why) { /* waiting */ }
      else if ((why && RE.stopNoOwner.test(why)) || task.state === 'interrupted') { await this.autoResolveTask(task, true); }
      else if (live && own) { wait.sure = true; this.terminals.delete(id); this.closedHere(id); own.dispose(); this.setState(); if (why) this.info(`${name} ${goes} once its session has ended: its terminal in this window was closed instead.${why}`); }
      else this.info(`${name} ${goes} once you close ${task.place === 'panel' ? 'its conversation in Claude\u2019s panel' : 'its session in the terminal it runs in'}. ${why ? why.trim() : 'It cannot be ended from this window.'}`);
      await this.changed(); this.movePending();
    },

    movePending() {
      for (const [id, wait] of [...this.pendingMoves]) {
        const t = this.task(id);
        if (!t || t.attempt !== wait.attempt || ['done', 'queued'].includes(t.state)) this.dropPending(id, wait);
        else if (!wait.sure && ['running', 'starting'].includes(t.state) && t.flag !== 'limited') { this.dropPending(id, wait); this.warn(`#${id} ${short(t.title)} was not carried on: its session went on working.`); }
        else if (t.state === 'interrupted') { if (!this.closing.has(id)) this.reconcileInterruptedPanels(); }
        else if (['review', 'failed'].includes(t.state)) { this.dropPending(id, wait); this.finishMove(id, wait); }
      }
    },

    async finishMove(id, plan) {
      const before = this.task(id), name = before ? `#${id} ${short(before.title)}` : `Task #${id}`, args = ['continue', String(id), ...(plan.args || ['--next'])];
      const out = plan.prompt === undefined ? await this.runQuiet(args) : await this.withFile('carry-on', plan.prompt, (f) => this.runQuiet([...args, '--prompt-file', f]));
      if (!out.ok) { this.warn(`${name} was not carried on${plan.next.called ? ` on ${plan.next.called}` : ''}. ${out.error}`); return this.changed(); }
      this.terminalStarts.delete(id);
      await this.changed();
      const shown = () => { const t = this.task(id); return !!t && t.state === 'queued' && !t.session && t.provider === plan.provider && (!plan.place || (t.place || 'terminal') === plan.place); };
      await this.until(shown, 5000);
      const task = this.task(id), account = task && typeof task.account === 'string' ? task.account : plan.next.account;
      const called = plan.chosen || account === plan.next.account ? plan.next.called : account || `${PROVIDERS[plan.provider]}\u2019s own sign-in`;
      if (!plan.chosen) this.savePref(`ui.account.${plan.provider}`, JSON.stringify(account));
      const why = shown() ? this.startHeld(task) : 'The board does not show it yet: press Start on its card.';
      this.info(`${name} carries on${called ? ` with ${called}` : ''}, in a new conversation.${why ? ` It waits in Queued. ${why}` : ''}`);
      if (!why) await this.start(id);
    },

    async readPrompts(quiet = true) {
      if (!this.has('handing') || !this.root() || !cliPath()) return undefined;
      this.listing += 1;
      try {
        const list = await this.readList(['prompts', '--json'], quiet);
        if (!list) return undefined;
        this.prompts = list.map(promptOf).filter(Boolean);
        this.post({ type: 'prompts', prompts: this.prompts });
        return this.prompts;
      } finally { this.listing -= 1; }
    },

    async readModels() {
      if (!this.has('handing') || !this.root() || !cliPath()) return;
      this.listing += 1;
      try { const found = await this.readObj(['models', '--json'], true); if (found) { this.models = modelsOf(found); this.modelsReadAt = Date.now(); this.post(this.modelsMessage()); } }
      finally { this.listing -= 1; }
    },

    async buildPrompt(m, w) {
      const requestId = typeof m.requestId === 'string' && m.requestId.length <= 64 ? m.requestId : '';
      if (!requestId) return;
      const reply = (b) => w.postMessage({ type: 'promptBuilt', requestId, text: '', ...b });
      if (!this.guard(VER.handing, 'Saved prompts')) return reply();
      const saved = (this.prompts || []).find((p) => p.id === m.prompt);
      if (!saved || !saved.enabled) { this.err('that saved prompt is switched off or no longer there.'); return reply(); }
      let subject = typeof m.subject === 'string' ? m.subject.trim() : '';
      if (!subject) {
        const typed = await vscode.window.showInputBox({ title: saved.name, prompt: 'What is it about? Your words go where the saved prompt says. Nothing is added or started.' });
        if (typeof typed !== 'string') return reply();
        subject = typed.trim();
      }
      if (subject.length > LIM.prompt) { this.err('the words in the prompt box are too long to be a subject.'); return reply(); }
      const built = await this.withFile('subject', subject, (f) => this.readObj(['prompts', 'build', saved.id, '--subject-file', f, '--json']));
      if (!built || typeof built.text !== 'string' || !built.text.trim()) return reply();
      const parts = (Array.isArray(built.parts) ? built.parts : []).filter((p) => p && typeof p.label === 'string' && p.label.trim()).map((p) => ({ label: p.label.trim().slice(0, 120), guess: typeof p.guess === 'string' ? p.guess.slice(0, 40) : '' }));
      reply({ id: saved.id, name: saved.name, text: built.text, parts });
    },

    async savePrompt(text) {
      if (!this.guard(VER.handing, 'Save as prompt')) return;
      const body = typeof text === 'string' ? text.trim() : '';
      if (!body) return void this.info('write the prompt in the New task box first, then choose Save as prompt. Put {{subject}} where the subject goes.');
      if (body.length > LIM.prompt) return void this.err('that prompt is longer than 64 KiB and was not saved.');
      const ans = await this.runPrompts([
        { key: 'name', opts: { title: 'Save as prompt', prompt: 'A short name for its button. Its text is what is in the prompt box now, where {{subject}} marks where the subject goes.', validateInput: (v) => (word(v) ? undefined : 'Type a name.') }, map: (v) => word(v).slice(0, 80) },
        { key: 'context', pick: Object.entries(CONTEXTS).map(([value, label]) => ({ label, value })), opts: (r) => ({ title: `What else goes in ${r.name}?`, placeHolder: 'What the board finds is added to the prompt, and said to be found by matching words.' }) },
      ]);
      if (ans?.name && (await this.withFile('prompt', body, (f) => this.run(['prompts', 'save', '--name', ans.name, '--prompt-file', f, '--context', ans.context], true)))) await this.readPrompts();
    },

    async managePrompts() {
      if (!this.guard(VER.handing, 'Manage saved prompts')) return;
      for (;;) {
        const list = await this.readPrompts(false);
        if (!list) return;
        if (!list.length) return void this.info('there are no saved prompts yet. Write one in the prompt box and choose Save as prompt.');
        const remove = { iconPath: new vscode.ThemeIcon('trash'), tooltip: 'Delete this saved prompt. You confirm first.' };
        const picked = await this.pickWithButtons(list.map((p) => ({ label: p.name, description: [p.enabled ? 'On' : 'Off', CONTEXTS[p.context]].join(' \u00b7 '), detail: p.description || p.prompt.split(/\r?\n/).find((l) => l.trim()) || undefined, buttons: [remove], id: p.id, enabled: p.enabled })), { title: 'Saved prompts', placeholder: 'Pick one to switch it on or off. Only those that are on have a button on the form.', matchOnDescription: true, matchOnDetail: true });
        if (!picked) return;
        if (picked.button) {
          if (await this.confirmModal(`Delete the saved prompt ${picked.item.label}?`, 'Its button goes from the New task form of every board. Its text is not kept anywhere else.', 'Delete')) await this.call(['prompts', 'delete', picked.item.id], true);
          continue;
        }
        await this.call(['prompts', 'save', '--id', picked.item.id, picked.item.enabled ? '--off' : '--on']);
      }
    },

    modelsMessage() {
      return { type: 'models', providers: this.models || {}, ...(this.modelAsks.size ? { asking: [...this.modelAsks.keys()] } : {}), ...(this.modelFails.size ? { failed: Object.fromEntries([...this.modelFails].map(([p, w]) => [p, w.text])) } : {}) };
    },

    syncModels(provider) {
      const all = provider === 'all';
      if ((!all && (typeof provider !== 'string' || !Object.hasOwn(PROVIDERS, provider))) || !this.guard(VER.handing, 'Listing models')) return undefined;
      if (all) return Promise.all(Object.keys(PROVIDERS).map((one) => this.syncModels(one)));
      if (this.modelAsks.has(provider)) return this.modelAsks.get(provider);
      const asking = Promise.all([...this.modelAsks.values()]).then(async () => {
        try {
          const root = this.root(), cli = cliPath();
          if (!root || !cli) throw new Error('the entomatica command was not found');
          const out = await exec(cli, ['--project', root, 'models', 'sync', '--provider', provider], MS.sync);
          const said = out.stdout.split(/\r?\n/).map((l) => l.trim()).filter(Boolean).join(' ');
          if (!out.ok) this.modelFails.set(provider, { at: Date.now(), text: (said || out.error || 'its program gave no answer').replace(/^[a-z]+: not asked: /, '').replace(/ The list kept from before is unchanged$/, '').slice(0, 300) });
        } catch (e) { this.modelFails.set(provider, { at: Date.now(), text: reason(e).slice(0, 300) }); }
        try { await this.readModels(); } catch { /* best effort */ }
        finally { this.modelAsks.delete(provider); try { this.post(this.modelsMessage()); } catch { /* closed */ } }
      });
      this.modelAsks.set(provider, asking); this.modelFails.delete(provider); this.post(this.modelsMessage());
      return asking;
    },

    async wantModels(provider) {
      if (typeof provider !== 'string' || !Object.hasOwn(PROVIDERS, provider) || !this.on() || !this.has('handing')) return;
      const failed = this.modelFails.get(provider);
      if (this.modelAsks.has(provider) || (failed && Date.now() - failed.at < MS.modelsAgain)) return;
      const fresh = () => { const r = this.models?.[provider]; return !!r && r.choices.length > 0 && Date.now() / 1000 - r.at < 86400; };
      if (fresh()) return;
      await this.readModels();
      if (this.models && !fresh()) await this.syncModels(provider);
    },
  };
}

module.exports = { createUsageAccountsMethods };
