'use strict';
// Finish pipeline, conflict radar & auto-resolution, pending auto-finishes, panel/tab
// cleanup, checks, resume, go-on/sayTo, rename, and fix-checks/leave-finish helpers.
//
// Extracted from clients/vscode/extension.js (GPL-3.0-only).

const { guardTrustedCli, isObj, launchGuardedTerminal, parseJson, reason, setTimer } = require('../host-util.js');
const {
  FINISH_CONFLICTS, FINISH_PUSH, GO_ON, IN_SESSION, LIM, MS, RE, VER,
  killPidTree, labelFits, laneOf, pidAlive, positive, saysOpen, short, streamCommand, viewTypeOf,
} = require('./helpers.js');

const GIT_AUTH_NON_REMOTE_STAGE_RE = /(?:^|\n)\s*finish stopped while (?:running the checks|committing the work|merging\b|checking the task|stopping\b|bringing the work|removing the task|marking the task|switching the task|ending leftover)/i;

const GIT_AUTH_ERROR_RE = new RegExp([
  'wincredman',
  'unable to persist credentials',
  'could not read username',
  'could not read password',
  'terminal prompts disabled',
  'failed to execute prompt script',
  '/dev/tty',
  'authentication failed',
  'invalid username or token',
  'support for password authentication was removed',
  'permission denied\\s*\\(publickey[^)]*\\)',
  'host key verification failed',
  'could not read from remote repository',
  'gcm_interactive',
  'cannot prompt because',
  'interactivity has been disabled',
  'credential-manager[^\\n]*(?:interactive|prompt|failed|unable|cannot|could not|disabled|denied|error)',
  '(?:interactive|prompt)[^\\n]*credential-manager',
  'could not open a connection to your authentication agent',
  'logon failed',
  'could not authenticate',
  'interactive terminal',
].join('|'), 'i');

function isGitAuthFinishError(text) {
  const hay = String(text || '');
  if (!hay.trim()) return false;
  if (GIT_AUTH_NON_REMOTE_STAGE_RE.test(hay)) return false;
  return GIT_AUTH_ERROR_RE.test(hay);
}

function createFinishMethods(rt) {
  const { vscode, cliPath } = rt;

  return {
    finishOutput() { return this.channel('finish', 'Entomatica: Finish'); },
    finishPush() { const r = this.prefs['ui.finish-push'], k = parseJson(r, r); return FINISH_PUSH.includes(k) ? k : 'push'; },
    finishConflicts() { const r = this.prefs['ui.finish-conflicts'], k = parseJson(r, r); return FINISH_CONFLICTS.includes(k) ? k : 'resolve'; },
    setFinishing(id, stage) { if (stage) this.finishing.set(String(id), stage); else this.finishing.delete(String(id)); this.post({ type: 'finishing', active: Object.fromEntries(this.finishing) }); },

    async finishTask(id, opts = {}) {
      const task = this.task(id);
      if (!task || !this.guard(VER.finishing, 'Finish')) return;
      if (this.finishingIds.has(id)) return this.finishOutput().show(true);
      const review = ['review', 'needs'].includes(laneOf(task)), wanted = this.finishPush();
      const related = task.running_via || opts.related;
      const caution = 'Related tasks or subagents are still active. Finishing may interrupt their work.';
      if (review && (wanted !== 'ask' || !task.isolated)) {
        if (related) {
          const effect = task.isolated ? `Finish will end this session, commit and merge the changes after checks pass${wanted === 'push' ? ', then push' : ''}.` : 'Finish will end this session and mark the task done.';
          if (!await this.confirmModal(`Finish #${id} while related work is active?`, [caution, effect], 'Finish anyway')) return;
          const current = this.task(id);
          if (!current || current.attempt !== task.attempt || current.state !== task.state || current.attention !== task.attention || current.isolated !== task.isolated) return this.warn('The task changed. Review it before finishing.');
        }
        const verdict = await this.askGrade(task, opts.verdict);
        return verdict === undefined ? undefined : this.finishReview(id, { push: wanted === 'push', verdict });
      }
      if (!task.isolated) return void this.info(`task #${id} works in the project folder. Only a task with its own worktree can be finished.`);
      if (!review && IN_SESSION.includes(task.state)) return void this.info(`task #${id} is in a session. Finish it once the session has ended.`);
      const streams = review || this.has('finishVerbose'), checks = Array.isArray(this.details.get(id)?.checks) ? this.details.get(id).checks.length : 0;
      const [yes, push, passBtn, missBtn] = ['Finish, no push', 'Finish and push', 'Finish \u00b7 Pass', 'Finish \u00b7 Miss'];
      const detail = [
        ...(related ? [caution, ''] : []),
        ...(IN_SESSION.includes(task.state) ? ['Its session is ended and its panel closed first.', ''] : []),
        'Finish brings this work into the project. Mark done, when available, changes only the task status.',
        '', streams ? 'Follow progress in the Entomatica: Finish output channel.' : 'In a terminal you can watch, Finish follows these steps.',
        '\u2022 commits what is not committed in the task\u2019s folder',
        '\u2022 merges the project\u2019s branch into the task\u2019s branch, in the task\u2019s folder',
        checks ? `\u2022 runs its ${checks === 1 ? 'check' : checks + ' checks'}` : '\u2022 runs its checks, if it has any',
        '\u2022 moves the project\u2019s branch up to the task\u2019s work',
        /^\s*(false|0|off)\s*$/i.test(String(this.prefs['ui.prune-worktree-on-finish'])) ? '\u2022 marks it done, and keeps the task\u2019s folder and branch' : '\u2022 removes the task\u2019s folder and branch, and marks it done',
        '', 'A file that looks like a secret, a conflict or a failed check stops it before the project folder is touched.', '', `${yes} pushes nothing.`,
        '', 'Finish and push first fetches and merges upstream changes. It then pushes every unpublished commit on the project branch, including commits from other tasks.',
      ].join('\n');
      const buttons = this.horizonOn() ? [passBtn, missBtn, yes, push] : [yes, push];
      const answer = await vscode.window.showWarningMessage(`Finish task #${id} ${short(task.title)}?`, { modal: true, detail }, ...buttons);
      if (!buttons.includes(answer)) return;
      const verdict = answer === passBtn ? 'pass' : answer === missBtn ? 'miss' : (opts.verdict === 'pass' || opts.verdict === 'miss' ? opts.verdict : undefined);
      if (streams) return this.finishReview(id, { push: answer === push, verdict });
      this.openJob(task, 'Finish', ['finish', String(id), ...(answer === push ? ['--push'] : []), ...(verdict ? ['--' + verdict] : [])]);
    },

    pendingFinishesSnapshot() {
      const out = {};
      for (const [id, item] of this.pendingFinishes.entries()) {
        out[String(id)] = { onto: item.onto || 'main', files: Array.isArray(item.files) ? item.files : [], push: item.push !== false, attempt: item.autoResolveAttempt || 0 };
      }
      return out;
    },

    broadcastPendingFinishes() { this.post({ type: 'pendingFinishes', active: this.pendingFinishesSnapshot() }); },

    armPendingFinish(id, entry) {
      this.disarmPendingFinish(id, false);
      const timer = setTimer(() => {
        if (this.pendingFinishes.get(id) !== item) return;
        this.disarmPendingFinish(id, true);
        const task = this.task(id);
        this.warn(`auto-finish timed out for #${id}${task ? ' ' + short(task.title) : ''}. Press Finish once conflicts are resolved.`);
      }, MS.pendingFinishTtl);
      const item = { ...entry, id, timer, startedAt: Date.now(), checking: false };
      this.pendingFinishes.set(id, item);
      this.broadcastPendingFinishes();
    },

    disarmPendingFinish(id, broadcast = true) {
      const cur = this.pendingFinishes.get(id);
      if (!cur) return false;
      if (cur.timer) clearTimeout(cur.timer);
      this.pendingFinishes.delete(id);
      if (broadcast) this.broadcastPendingFinishes();
      return true;
    },

    cancelPendingFinish(id) {
      if (!this.disarmPendingFinish(id, true)) return;
      const task = this.task(id);
      this.info(`cancelled auto-finish for #${id}${task ? ' ' + short(task.title) : ''}. Press Finish manually when ready.`);
    },

    isConflictFinishError(errText, stage = '') {
      const hay = `${stage}\n${errText || ''}`.toLowerCase();
      return hay.includes('changed the same places') || hay.includes('merge conflict') || hay.includes('still hold a conflict')
        || hay.includes('still contain conflict markers') || (hay.includes('conflict') && (hay.includes('merging') || hay.includes('auto-merging')));
    },

    canDeliverToTask(task) { return Boolean(task && task.state !== 'done' && (saysOpen(task) || task.session || this.terminals.has(task.id))); },

    buildConflictResolvePrompt(task, prep, autoFinish = true) {
      const target = String((prep && (prep.target || prep.onto)) || 'main').replace(/[\r\n\t]+/g, ' ').trim();
      const files = Array.isArray(prep && prep.files) ? prep.files : [];
      const shownFiles = files.slice(0, 10).join(', ') + (files.length > 10 ? ` (+${files.length - 10} more)` : '');
      const ours = Array.isArray(prep && prep.ours_commits) ? prep.ours_commits.slice(0, 4).join('; ') : '';
      const theirs = Array.isArray(prep && prep.theirs_commits) ? prep.theirs_commits.slice(0, 4).join('; ') : '';
      return [
        `Merge conflicts with ${target} are already marked in your worktree (${shownFiles || 'see git status'}).`,
        ours ? `Your branch commits on these files: ${ours}.` : '',
        theirs ? `${target} commits on these files: ${theirs}.` : '',
        'Resolve every conflict marker keeping both changes intact, verify zero conflict markers remain, run focused checks, and commit the merge with git add and git commit --no-edit.',
        `Do not push, do not merge into ${target}, and do not switch branches.`,
        autoFinish ? 'End your turn once committed — Entomatica will automatically finish this card.' : 'End your turn once committed so the user can finish this card.',
      ].filter(Boolean).join(' ').replace(/[\r\n]+/g, ' ').trim();
    },

    canResumeWithCliPrompt(task) {
      return Boolean(task && task.session && task.place !== 'panel' && ['codex', 'grok', 'antigravity'].includes(task.provider) && this.has('resumePrompt'));
    },

    async deliverMessageToTask(id, message) {
      const task = this.task(id);
      if (!task) return false;
      if (task.state === 'running' && task.attention === 'idle') { await this.goOn(task, true, message); return true; }
      if (task.state === 'running' && this.terminals.has(id)) return (await this.withFile('message', message, (f) => this.runQuiet(['send', String(id), '--text-file', f]))).ok;
      if (!['review', 'failed', 'done'].includes(task.state)) return false;
      if (saysOpen(task) || this.canResumeWithCliPrompt(task)) { await this.resumeTask(id, { message }); return true; }
      const sent = await this.withFile('message', message, (f) => this.runQuiet(['send', String(id), '--text-file', f]));
      await this.resumeTask(id, { message });
      if (!sent.ok && !this.gone) {
        const ready = await this.until(() => { const live = this.task(id); return this.gone || (live?.state === 'running' && live.attention === 'idle' && (live.held || this.terminals.has(id))); }, MS.goOnOpen);
        const live = ready ? this.task(id) : undefined;
        if (!this.gone && live?.state === 'running' && live.attention === 'idle' && !this.finishingIds.has(id)) await this.sayTo(live, message);
      }
      return true;
    },

    async prepareAndDeliverConflict(id, task, { push, verdict, autoResolveAttempt = 0, autoFinish = true, log = () => {}, onActiveSettleFail, onBeforePrep = () => {} }) {
      const liveNow = this.task(id) || task;
      if (liveNow.state === 'starting' || (liveNow.state === 'running' && liveNow.attention !== 'idle')) {
        onBeforePrep('Stopping active turn before preparing conflicts\u2026');
        await this.runQuiet(['stop', String(id)]);
        await this.changed();
        const settled = await this.until(() => { const c = this.task(id); return !c || !IN_SESSION.includes(c.state) || (c.state === 'running' && c.attention === 'idle'); }, MS.finishStop);
        if (!settled) { if (onActiveSettleFail) onActiveSettleFail(); else log('could not settle active turn before prepare-resolve'); return { status: 'stop' }; }
      }
      onBeforePrep('Preparing merge conflicts\u2026');
      const prepArgs = ['prepare-resolve', String(id), ...(push && this.has('finishAutoResolve') ? ['--push'] : []), '--json'];
      const prep = await this.readObj(prepArgs, true);
      if (!isObj(prep)) return { status: 'missing', prep };
      if (prep.status === 'clean' || prep.status === 'up_to_date') return { status: 'clean', prep };
      if (prep.status !== 'conflicts' || !Array.isArray(prep.files) || !prep.files.length) return { status: 'other', prep };
      const latestTask = this.task(id) || liveNow, prompt = this.buildConflictResolvePrompt(latestTask, prep, autoFinish);
      if (autoFinish) {
        this.armPendingFinish(id, {
          push, verdict, autoResolveAttempt, taskTip: String(prep.task_tip || ''), baseTip: String(prep.base_tip || ''),
          onto: String(prep.target || prep.onto || 'main'), files: prep.files, attemptBefore: latestTask.attempt || 0, sawWorking: false,
        });
      }
      const delivered = await this.deliverMessageToTask(id, prompt);
      if (!delivered && autoFinish) this.disarmPendingFinish(id, true);
      return { status: delivered ? 'armed' : 'undelivered', prep, latestTask };
    },

    async handleFinishConflict(id, task, opts = {}) {
      const push = opts.push !== false, verdict = opts.verdict, autoResolveAttempt = Number(opts.autoResolveAttempt) || 0;
      const log = typeof opts.log === 'function' ? opts.log : () => {}, mode = opts.forceResolve ? 'resolve' : this.finishConflicts();
      if (mode === 'stop' || !task || !task.isolated || !this.canDeliverToTask(task)) return 'stop';
      if (mode === 'ask') {
        const files = Array.isArray(opts.files) ? opts.files : [];
        const shown = files.length ? ` (${files.slice(0, 5).join(', ')}${files.length > 5 ? ', \u2026' : ''})` : '';
        const resolveBtn = 'Resolve & auto-finish', stopBtn = 'Stop Finish';
        const answer = await vscode.window.showWarningMessage(
          `Finish of #${id} ${short(task.title)} hit merge conflicts${shown}. Resolve them in this task\u2019s session and auto-finish?`,
          { modal: true }, resolveBtn, stopBtn,
        );
        if (answer !== resolveBtn) return 'stop';
      }
      const res = await this.prepareAndDeliverConflict(id, task, {
        push, verdict, autoResolveAttempt, autoFinish: true, log,
        onBeforePrep: (stage) => this.setFinishing(id, stage),
      });
      const reasons = { missing: 'prepare-resolve returned no structured answer; falling back to Finish', clean: `prepare-resolve reported ${res.prep?.status}; continuing Finish directly`, other: `prepare-resolve returned status=${res.prep?.status || 'unknown'}; stopping`, undelivered: 'could not deliver conflict resolution prompt to task session' };
      if (res.status !== 'armed') { if (reasons[res.status]) log(reasons[res.status]); if (res.status === 'clean') { await this.refreshConflicts(); return 'clean'; } return 'stop'; }
      const { prep, latestTask } = res;
      log(`prepared conflicts in ${prep.files.join(', ')} against ${prep.target || prep.onto || 'main'}; sending to task session and arming auto-finish`);
      this.info(`#${id} ${short(latestTask.title)} is resolving conflicts in ${prep.files.slice(0, 3).join(', ')}${prep.files.length > 3 ? ` (+${prep.files.length - 3})` : ''} and will finish automatically once committed.`);
      return 'armed';
    },

    checkPendingFinishes() {
      for (const [id, pending] of [...this.pendingFinishes.entries()]) {
        if (pending.checking || this.finishingIds.has(id)) continue;
        const task = this.task(id);
        if (!task || task.state === 'done' || task.stopped) { this.disarmPendingFinish(id, true); continue; }
        const pauseWhy = task.attention === 'asked' ? 'because it asked a question. Answer it, then press Finish.'
          : (task.flag === 'limited' || task.state === 'failed' || task.state === 'interrupted') ? `(${task.flag === 'limited' ? 'usage limit reached' : task.state}). Press Finish once ready.` : '';
        if (pauseWhy) { this.disarmPendingFinish(id, true); this.warn(`auto-finish paused for #${id} ${short(task.title)} ${pauseWhy}`); continue; }
        if ((task.state === 'running' && task.attention !== 'idle') || (task.attempt || 0) > (pending.attemptBefore || 0)) pending.sawWorking = true;
        const turnDone = (task.state === 'running' && task.attention === 'idle') || task.state === 'review';
        if (!turnDone || (!pending.sawWorking && Date.now() - pending.startedAt < 3000)) continue;
        pending.checking = true;
        this.verifyAndAutoFinish(id, pending).catch(() => { if (this.pendingFinishes.get(id) === pending) pending.checking = false; });
      }
    },

    async verifyAndAutoFinish(id, pending) {
      const task = this.task(id);
      if (!task || this.pendingFinishes.get(id) !== pending) return;
      const args = ['finish-check', String(id), ...(pending.push ? ['--push'] : []), ...(pending.taskTip ? ['--expect-ancestor', pending.taskTip] : []), ...(pending.baseTip ? ['--expect-ancestor', pending.baseTip] : []), '--json'];
      const check = this.has('finishAutoResolve') ? await this.readObj(args, true) : null;
      if (this.pendingFinishes.get(id) !== pending) return;
      if (!pending.sawWorking && check && pending.taskTip && check.head === pending.taskTip) { pending.checking = false; return; }
      if (check) {
        const unresolved = [];
        if (check.midway) unresolved.push(Array.isArray(check.unmerged_files) && check.unmerged_files.length ? check.unmerged_files.join(', ') : 'merge still in progress');
        if (Array.isArray(check.marker_files) && check.marker_files.length) unresolved.push(`conflict markers in ${check.marker_files.join(', ')}`);
        if (Array.isArray(check.secret_files) && check.secret_files.length) unresolved.push(`secret-like files: ${check.secret_files.join(', ')}`);
        if (check.ancestors_ok === false) unresolved.push('merge commit is missing task or base history');
        if (unresolved.length) {
          this.disarmPendingFinish(id, true);
          this.warn(`auto-finish paused for #${id} ${short(task.title)} (${unresolved.join('; ')}). Resolve and press Finish.`);
          return;
        }
      }
      this.disarmPendingFinish(id, true);
      await this.finishReview(id, { push: pending.push, verdict: pending.verdict, autoResolveAttempt: (pending.autoResolveAttempt || 0) + 1 });
    },

    async closeTabsMatching(match, kind, log = () => {}) {
      const groups = vscode.window.tabGroups && Array.isArray(vscode.window.tabGroups.all) ? vscode.window.tabGroups.all : [];
      if (!groups.length || typeof vscode.window.tabGroups.close !== 'function') return;
      const toClose = [];
      for (const g of groups) {
        for (const tab of Array.isArray(g && g.tabs) ? g.tabs : []) {
          const vt = viewTypeOf(tab), inp = tab?.input || {}, label = String(tab?.label || '');
          const hay = `${(inp.uri && (inp.uri.path || inp.uri.fsPath || String(inp.uri))) || ''}\0${inp.id || inp.sessionId || inp.conversationId || ''}`;
          if (match(vt, label, hay)) toClose.push(tab);
        }
      }
      if (toClose.length) {
        log(`closing ${toClose.length} ${kind} tab(s): ${toClose.map((t) => `${t.label || viewTypeOf(t)}`).join(', ')}`);
        try { await vscode.window.tabGroups.close(toClose); } catch (e) { log(`could not close ${kind} tab(s): ${reason(e)}`); }
      }
    },

    async closeClaudeTab(task, log = () => {}) {
      const session = typeof task.session === 'string' ? task.session.trim() : '', title = typeof task.title === 'string' ? task.title.trim() : '';
      const liveOthers = (this.board?.tasks || []).filter((o) => o && o.id !== task.id && ['starting', 'running'].includes(o.state));
      await this.closeTabsMatching((vt, label, hay) => /(^|-)claudeVSCodePanel$/.test(vt) && ((session && hay.includes(session)) || (labelFits(label, title) && !liveOthers.some((o) => labelFits(label, String(o.title || '').trim())))), 'Claude', log);
    },

    async closeTaskPanel(task, log) {
      const id = task.id, owner = this.owners.get(id);
      const sessions = new Set([task.session, owner?.conversation, owner?.thread, owner?.session].filter((s) => typeof s === 'string' && s.trim().length >= 6));
      const unheld = task.provider === 'antigravity' ? [...sessions].find((c) => !this.agyTabs.has(c)) : undefined;
      const agyTitle = unheld ? await this.agyTabTitle(unheld) : '';
      for (const conv of sessions) { const tab = this.agyTabs.get(conv); if (tab) { log(`closing Antigravity tab for conversation ${conv}`); try { tab.dispose(); } catch (e) { log(`failed to close Antigravity tab ${conv}: ${reason(e)}`); } } }
      let termPidPromise;
      const terminal = this.terminals.get(id);
      if (terminal) {
        log(`closing task terminal for #${id}`);
        termPidPromise = Promise.resolve(terminal.processId).catch(() => undefined);
        this.terminals.delete(id);
        try { terminal.dispose(); } catch (e) { log(`failed to dispose task terminal for #${id}: ${reason(e)}`); }
        this.setState();
      }
      const prefix = `#${id} `, expected = `#${id} ${short(task.title || '')}`;
      await this.closeTabsMatching((vt, label, hay) => RE.convTab.test(vt) && ([...sessions].some((s) => hay.includes(s)) || (/entomatica\.antigravityTab$/.test(vt) && (label.startsWith(prefix) || (agyTitle && label === agyTitle))) || label === expected || label.startsWith(prefix)), 'panel', log);
      if (task.provider === 'claude' && task.place === 'panel') await this.closeClaudeTab(task, log);
      return { termPidPromise };
    },

    isGitAuthFinishError,

    finishReviewFailed(id, task, errText, fullLog, stage = '', pushed = true, verdict = undefined) {
      const out = this.finishOutput();
      const errStr = String(errText || '');
      out.appendLine(`[${new Date().toISOString()}] FAILED #${id} (${stage || 'finish'}): ${errStr}`);
      out.show(true);
      const canMarkDone = Boolean(task && task.state !== 'done' && errStr.toLowerCase().includes('has no branch'));
      const canFinishInTerminal = Boolean(!canMarkDone && pushed && task?.isolated && isGitAuthFinishError(errStr));
      const canFinishLocal = Boolean(
        !canMarkDone && pushed && task?.isolated && (
          canFinishInTerminal
          || /unrelated (git )?histories|while pushing|refused the push|could not fetch|follows no branch on a remote|non-fast-forward|protected branch|has commits not in/i.test(`${stage}\n${errStr}`)
        ),
      );
      const canResumeFix = Boolean(!canMarkDone && !canFinishLocal && task && task.state !== 'done' && this.canDeliverToTask(task));
      const keptVerdict = ['pass', 'miss'].includes(verdict) ? verdict : undefined;
      const text = String(fullLog || '').slice(-LIM.streamCap);
      const entry = { ok: false, at: Date.now() / 1000, stage, error: errStr, text, canFinishLocal, canFinishInTerminal, canMarkDone, ...(keptVerdict ? { verdict: keptVerdict } : {}) };
      this.finishLogs.delete(id);
      this.finishLogs.set(id, entry);
      while (this.finishLogs.size > LIM.finishLogs) this.finishLogs.delete(this.finishLogs.keys().next().value);
      this.post({ type: 'finishLog', id, log: entry });
      const [doneBtn, termBtn, localBtn, resumeFixBtn, showBtn, fixBtn] = ['Mark done', 'Finish in Terminal', 'Finish, no push', 'Resume to fix', 'Show Output', 'Fix Error\u2026'];
      const buttons = canMarkDone ? [doneBtn, showBtn]
        : canFinishInTerminal ? [termBtn, localBtn, showBtn]
        : canFinishLocal ? [localBtn, showBtn, fixBtn]
        : canResumeFix ? [resumeFixBtn, showBtn, fixBtn]
        : [showBtn, fixBtn];
      const note = canMarkDone
        ? `Finish stopped because #${id} has no branch. Mark done changes only its status. The files stay in place.`
        : canFinishInTerminal
          ? `Finish of #${id}${task ? ' ' + short(task.title) : ''} failed: Git could not authenticate non-interactively. Use Finish in Terminal to authenticate and push.`
          : `Finish of #${id}${task ? ' ' + short(task.title) : ''} failed. ${short(errStr.split(/\r?\n/)[0] || errStr)}`;
      Promise.resolve(this.err(note, ...buttons)).then(async (a) => {
        if (a === doneBtn) await this.markDone(id);
        else if (a === termBtn) await this.finishInTerminal(id, { verdict: keptVerdict });
        else if (a === localBtn) await this.finishReview(id, { push: false, verdict: keptVerdict });
        else if (a === resumeFixBtn) await this.resumeFixFinish(id);
        else if (a === showBtn) out.show(true);
        else if (a === fixBtn) await this.pageDo('carryOn', { id, from: 'finish' });
      }, () => {});
    },

    finishInTerminal(id, opts = {}) {
      const taskId = positive(id), task = taskId && this.task(taskId);
      if (!task || !this.guard(VER.finishing, 'Finish')) return false;
      if (this.finishingIds.has(taskId)) { this.finishOutput().show(true); return false; }
      if (!task.isolated) {
        this.info(`task #${taskId} works in the project folder. Only a task with its own worktree can be finished.`);
        return false;
      }
      const guard = guardTrustedCli(
        this, vscode, cliPath,
        { postMessage: (m) => { if (m && m.error) this.warn(m.error); } },
        'finishTerminal', 'finishing in a terminal',
      );
      if (!guard) return false;
      const { root, cli } = guard;
      const prevVerdict = this.finishLogs.get(taskId)?.verdict;
      const rawVerdict = opts.verdict !== undefined ? opts.verdict : prevVerdict;
      const verdict = ['pass', 'miss'].includes(rawVerdict) ? rawVerdict : undefined;
      const args = [
        '--project', root, 'finish', String(taskId), '--push',
        ...(verdict ? ['--' + verdict] : []),
        '--stop',
        ...(this.has('finishVerbose') ? ['--verbose', '--kill-helpers'] : []),
      ];
      const termName = `Entomatica Finish #${taskId}`;
      const unsafe = [cli, ...args].some((s) => /\$\{|[\x00-\x1f\x7f\u0080-\u009f]/.test(s));
      launchGuardedTerminal(vscode, termName, cli, args, root, this);
      if (unsafe) return false;
      this.disarmPendingFinish(taskId, true);
      this.finishLogs.delete(taskId);
      this.post({ type: 'finishLog', id: taskId, log: null });
      if (typeof vscode.window.onDidCloseTerminal === 'function') {
        let handled = false;
        let sub;
        sub = vscode.window.onDidCloseTerminal((closed) => {
          if (handled) return;
          if (this.gone) { handled = true; sub?.dispose?.(); return; }
          const closedName = closed && (closed.name || closed.creationOptions?.name || closed.options?.name);
          if (closedName !== termName) return;
          handled = true;
          sub?.dispose?.();
          this.post({ type: 'ended', id: taskId });
          this.changed();
          if (this.has('conflictRadar')) this.scheduleConflicts(true);
        });
      }
      return true;
    },

    async finishReview(id, opts = {}) {
      const push = opts.push !== false, verdict = ['pass', 'miss'].includes(opts.verdict) ? opts.verdict : undefined, autoResolveAttempt = Number(opts.autoResolveAttempt) || 0, task = this.task(id);
      if (!task || !this.guard(VER.finishing, 'Finish')) return;
      if (this.finishingIds.has(id)) return this.finishOutput().show(true);
      if (task.state === 'interrupted' && !(await this.autoResolveTask(task, true))) return;
      this.disarmPendingFinish(id, true);
      this.finishingIds.add(id); this.finishLogs.delete(id); this.post({ type: 'finishLog', id, log: null });
      this.setFinishing(id, this.finishing.size > 0 ? 'Queued behind another Finish\u2026' : 'Starting Finish\u2026');
      const stageRules = [['waiting for another finish', 'Waiting for board finish lock\u2026'], ['$ git commit', 'Committing changes\u2026'], ['$ git fetch', 'Fetching remote\u2026'], ['$ git merge --ff-only', 'Updating main branch\u2026'], ['$ git merge', 'Merging branches\u2026'], ['$ git push', 'Pushing to remote\u2026'], ['$ git worktree remove', 'Removing worktree\u2026']];
      const run = async () => {
        const liveTask = this.task(id) || task, out = this.finishOutput(), lines = [];
        let lineChars = 0;
        const log = (t) => {
          const l = `[${new Date().toISOString()}] [#${id}] ${t}`;
          lines.push(l);
          lineChars += l.length + 1;
          while (lineChars > LIM.streamCap && lines.length > 1) lineChars -= lines.shift().length + 1;
          out.appendLine(l);
        };
        const fullLog = () => lines.join('\n').slice(-LIM.streamCap);
        try {
          out.appendLine('');
          log(`Starting Finish for #${id} ${liveTask.title} (state=${liveTask.state}, provider=${liveTask.provider || 'none'}, place=${liveTask.place}, isolated=${liveTask.isolated}, push=${push}, autoResolveAttempt=${autoResolveAttempt})`);

          if (liveTask.isolated && !opts.skipPrecheck && autoResolveAttempt < LIM.finishAutoResolveMax && this.finishConflicts() !== 'stop' && this.has('finishAutoResolve')) {
            this.setFinishing(id, 'Checking for merge conflicts\u2026');
            const pre = await this.readObj(['finish-check', String(id), ...(push ? ['--push'] : []), '--json'], true);
            if (pre && typeof pre === 'object' && pre.has_branch) {
              const clashFiles = [
                ...(Array.isArray(pre.unmerged_files) ? pre.unmerged_files : []),
                ...(Array.isArray(pre.conflicts_with_main) ? pre.conflicts_with_main : []),
                ...(Array.isArray(pre.conflicts_with_remote) ? pre.conflicts_with_remote : []),
              ];
              if (clashFiles.length > 0) {
                log(`precheck detected conflicts in ${clashFiles.join(', ')} before stopping session`);
                const outcome = await this.handleFinishConflict(id, liveTask, { push, verdict, autoResolveAttempt, files: clashFiles, onto: pre.remote_target || pre.onto || 'main', log });
                if (outcome === 'armed') return;
              }
            }
          }

          const owner = this.owners.get(id);
          if (IN_SESSION.includes(liveTask.state) || (owner && !owner.gone)) {
            this.setFinishing(id, 'Stopping session\u2026');
            const stopRes = await this.runQuiet(['stop', String(id)]);
            if (!stopRes.ok) log(`stop note/error: ${stopRes.error}`);
            else if (liveTask.provider === 'claude' && liveTask.place === 'panel') await this.closeClaudeTab(liveTask, log);
            if (owner && owner.kind === 'antigravity' && !owner.closing && !owner.gone) await this.ownerStop(owner);
            await this.changed();
            const stopWait = Number.isFinite(opts.stopWaitMs) && opts.stopWaitMs > 0 ? opts.stopWaitMs : MS.finishStop;
            let lastPing = Date.now();
            let stopped = await this.until(() => {
              const c = this.task(id);
              if (!c || !IN_SESSION.includes(c.state)) return true;
              if (Date.now() - lastPing >= 2000) { lastPing = Date.now(); if (this.feed) this.ask({ type: 'wake' }); }
              return false;
            }, stopWait);
            if (!stopped) {
              const fresh = await this.readObj(['show', String(id), '--json'], true);
              const freshTask = fresh?.task?.id === id ? fresh.task : undefined;
              if (!freshTask || !IN_SESSION.includes(freshTask.state)) {
                log(`session already settled in board (${freshTask ? freshTask.state : 'gone'}); continuing Finish`);
                await this.changed();
                stopped = true;
              }
            }
            if (!stopped) {
              const c = this.task(id), why = `Task #${id} is still ${c ? c.state : 'running'} after waiting ${stopWait}ms to stop. Repository actions were skipped so nothing is merged while it is writing.`;
              log(`ERROR: ${why}`);
              return this.finishReviewFailed(id, liveTask, why, fullLog(), 'stopping the session', push);
            }
          }
          this.setFinishing(id, 'Closing panel\u2026');
          const { termPidPromise } = await this.closeTaskPanel(liveTask, log);
          this.setFinishing(id, 'Cleaning up helpers\u2026');
          if (owner && !owner.gone) {
            const pid = owner.child?.pid;
            log(`stopping panel owner process for #${id}${pid ? ` (pid ${pid})` : ''}`);
            owner.quiet = true; this.closeOwner(owner);
            if (!(await this.until(() => owner.gone, 1500)) && pid) log(`killPidTree(${pid}) -> ${await killPidTree(pid)}`);
          }
          if (termPidPromise) {
            const pid = await Promise.race([termPidPromise, new Promise((r) => setTimeout(() => r(undefined), 1000))]);
            if (positive(pid)) { await new Promise((r) => setTimeout(r, 400)); if (pidAlive(pid)) log(`killPidTree(${pid}) -> ${await killPidTree(pid)}`); }
          }
          if (!liveTask.isolated) {
            this.setFinishing(id, 'Marking done\u2026');
            const doneRes = await this.runQuiet(['done', String(id), ...(verdict ? ['--' + verdict] : [])]);
            await this.changed();
            if (!doneRes.ok) return this.finishReviewFailed(id, liveTask, doneRes.error || 'Could not mark task done', fullLog(), 'marking the task done', false);
            return this.finishedNote(id, `finished #${id} ${short(liveTask.title)} (panel closed; marked done).`, verdict);
          }
          const root = this.root(), cli = cliPath();
          if (!root || !cli) return this.finishReviewFailed(id, liveTask, 'the entomatica command was not found', fullLog(), 'checking command', push);
          this.setFinishing(id, push ? 'Committing, merging & pushing\u2026' : 'Committing & merging locally\u2026');
          const args = ['--project', root, 'finish', String(id), ...(push ? ['--push'] : []), ...(verdict ? ['--' + verdict] : [])];
          if (!push) {
            const c = await this.readObj(['changes', String(id), '--json'], true);
            if (c && c.has_folder === true && c.has_branch === true && typeof c.onto === 'string' && c.ahead === 0 && Array.isArray(c.loose) && !c.loose.length) args.push('--skip-checks');
          }
          args.push('--stop', ...(this.has('finishVerbose') ? ['--verbose', '--kill-helpers'] : []));
          log(`$ ${cli} ${args.join(' ')}`);
          const res = await streamCommand(cli, args, root, (stream, line) => {
            if (!line) return;
            log(`[${stream}] ${line}`);
            if (stream !== 'stdout') return;
            const lower = line.toLowerCase();
            if (lower.includes('check ') && lower.includes(' of ')) return this.setFinishing(id, 'Running checks\u2026');
            const hit = stageRules.find(([n]) => lower.includes(n));
            if (hit) this.setFinishing(id, hit[1]);
          });
          this.post({ type: 'ended', id }); await this.changed();
          if (!res.ok) {
            const errText = res.error || `Finish exited with code ${res.code}`;
            if (liveTask.isolated && autoResolveAttempt < LIM.finishAutoResolveMax && this.finishConflicts() !== 'stop' && this.has('conflictRadar') && this.isConflictFinishError(errText, 'merging')) {
              log('Finish hit a merge conflict mid-flight; pivoting to conflict resolution + auto-finish');
              if ((await this.handleFinishConflict(id, this.task(id) || liveTask, { push, verdict, autoResolveAttempt, log })) === 'armed') return;
            }
            return this.finishReviewFailed(id, liveTask, errText, fullLog(), 'finishing repository actions', push, verdict);
          }
          this.finishLogs.delete(id); this.post({ type: 'finishLog', id, log: null });
          log(`Finished #${id} cleanly${push ? '' : ' (local only)'}.`);
          if (!opts.skipConflictSchedule) this.scheduleConflicts(true);
          this.finishedNote(id, `finished #${id} ${short(liveTask.title)}${push ? '' : ' (local only; nothing pushed)'}.`, verdict);
        } finally { this.finishingIds.delete(id); this.setFinishing(id, null); }
      };
      const next = this.finishQueue.then(run, run);
      this.finishQueue = next.catch(() => {});
      return next;
    },

    scheduleConflicts(force = false) {
      if (!this.on() || !this.board || !this.has('conflictRadar')) return;
      const sig = (this.board.tasks || []).filter((t) => t && t.isolated).map((t) => `${t.id}:${t.state}:${t.attempt || 0}`).join(',');
      if (!force && sig === this.conflictsSig) return;
      this.conflictsSig = sig;
      if (this.conflictsTimer) clearTimeout(this.conflictsTimer);
      this.conflictsTimer = setTimer(() => { this.conflictsTimer = undefined; this.refreshConflicts().catch(() => {}); }, force ? 150 : 600);
    },

    async refreshConflicts() {
      if (this.gone || !this.on() || !this.board) return this.conflicts;
      if (this.conflictsBusy) { this.conflictsPending = true; return this.conflicts; }
      if (!this.has('conflictRadar')) return null;
      this.conflictsBusy = true;
      this.conflictsPending = false;
      // When it was asked, by which a card tells whether a Finish stopped before or after it.
      const root = this.root(), at = Date.now() / 1000;
      try {
        const got = await this.readObj(['conflicts', '--json'], true);
        if (!this.on() || this.root() !== root) return this.conflicts;
        if (got && Array.isArray(got.tasks)) { this.conflicts = { ...got, at }; this.post({ type: 'conflicts', conflicts: this.conflicts }); return this.conflicts; }
        return this.conflicts;
      } finally {
        this.conflictsBusy = false;
        if (this.conflictsPending && !this.gone) {
          this.conflictsPending = false;
          this.scheduleConflicts(true);
        }
      }
    },

    async finishClean() {
      if (!this.guard(VER.finishing, 'Finish')) return;
      clearTimeout(this.conflictsTimer); this.conflictsTimer = undefined;
      const radar = await this.refreshConflicts(), candidates = Array.isArray(radar?.clean_review) ? [...radar.clean_review] : [];
      if (!candidates.length) return void this.info('no clean Review cards are ready to Finish right now.');
      const push = this.finishPush() !== 'local';
      let finished = 0, radarFresh = true, needRefresh = false;
      const skipped = [];
      for (let i = 0; i < candidates.length; i += 1) {
        const id = candidates[i];
        if (needRefresh) {
          const latest = await this.refreshConflicts();
          radarFresh = true; needRefresh = false;
          const row = Array.isArray(latest?.tasks) ? latest.tasks.find((t) => t && t.id === id) : undefined;
          if (Array.isArray(row?.conflicts_with_main) && row.conflicts_with_main.length > 0) { skipped.push(id); continue; }
        }
        await this.finishReview(id, { push, skipConflictSchedule: true });
        if (!this.finishLogs.has(id)) { finished += 1; radarFresh = false; needRefresh = true; }
        else skipped.push(id);
      }
      if (!radarFresh) await this.refreshConflicts();
      if (skipped.length) this.info(`finished ${finished} clean card${finished === 1 ? '' : 's'}; skipped ${skipped.map((n) => `#${n}`).join(', ')} (conflicted or stopped).`);
    },

    checkTask(id) {
      const task = this.task(id);
      if (!task || !this.guard(VER.finishing, 'Run checks')) return;
      if (IN_SESSION.includes(task.state)) return void this.info(`task #${id} is in a session. Run its checks once the session has ended.`);
      this.openJob(task, 'Checks', ['check', String(id)]);
    },

    openJob(task, what, args) { const t = this.openCliTerminal({ name: `${what} #${task.id} ${short(task.title)}`, args: [...args, '--pause'] }); if (t) this.jobs.set(t, { id: task.id, what }); },

    jobEnded(job, exit) {
      this.post({ type: 'ended', id: job.id });
      const code = exit && Number.isInteger(exit.code) ? exit.code : undefined;
      if (code === undefined) return;
      const task = this.task(job.id), name = `#${job.id}` + (task ? ' ' + short(task.title) : '');
      const text = job.what === 'Finish' ? (code === 0 ? `finished ${name}.` : `Finish of ${name} stopped. The card says where and why.`)
        : (code === 0 ? `every check of ${name} passed.` : `a check of ${name} failed. The card shows what it said.`);
      this.askOpen(code === 0 ? 'info' : 'warn', text, job.id);
    },

    async resumeTask(id, opts = {}) {
      const task = this.task(id);
      if (!task || !this.awake()) return;
      if (this.finishingIds.has(id)) return void this.info(`the Finish of #${id} ${short(task.title)} is under way, so nothing was resumed.`);
      const customMsg = typeof opts.message === 'string' && opts.message.trim() ? opts.message.trim() : '';
      const line = customMsg || GO_ON;
      const name = `#${id} ${short(task.title)}`;
      if (task.state === 'starting' && task.ticket) {
        await this.start(id);
        if (saysOpen(task)) this.goOnOnceOpen(task, line, { customMsg: Boolean(customMsg), sameAttempt: true }).catch((e) => this.err(`nothing was sent to ${name}. ${reason(e)}`));
        return;
      }
      if (task.state === 'running' && !customMsg && task.provider === 'codex' && task.place === 'panel' && this.resumableCodexGoal?.(id)) {
        return this.resumeCodexGoal(id);
      }
      if (task.state === 'running' && task.attention === 'idle') return this.goOn(task, true, line);
      if (!['review', 'failed', 'done'].includes(task.state)) return;
      const ran = Number.isInteger(task.attempt) && task.attempt >= 1;
      let wait = false;
      if (ran && task.provider && task.flag === 'limited' && this.has('scheduling')) {
        const [now, later] = ['Resume now', 'Wait for the reset'];
        const detail = `It stopped at a usage limit. ${now} opens the same conversation on the same sign-in${saysOpen(task) || this.canResumeWithCliPrompt(task) ? ` and sends it \u201c${line}\u201d as your message` : ''}. To start a new conversation on another account, cancel and choose Carry on… on the card.\n\n${later} opens it by itself once its sign-in\u2019s limit resets, while an editor window has this board open. Nothing is sent to it then.`;
        const ans = await vscode.window.showWarningMessage(`Resume ${name}?`, { modal: true, detail }, now, later);
        if (ans !== now && ans !== later) return;
        wait = ans === later;
      }
      const why = ran ? this.startHeld(task) : 'It has not run yet.';
      if (!(await this.run(['requeue', String(id)]))) return;
      if (wait) return this.run(['schedule', String(id), '--after-reset'], true);
      if (why) return void this.info(`${name} is in Queued. ${why}`);
      const useCliPrompt = this.canResumeWithCliPrompt(task);
      await this.start(id, false, { freshTicket: true, unarchive: task.state === 'done', ...(useCliPrompt ? { resumePrompt: line } : {}) });
      if (saysOpen(task)) this.goOnOnceOpen(task, line, { customMsg: Boolean(customMsg) }).catch((e) => this.err(`nothing was sent to ${name}. ${reason(e)}`));
    },

    async resumeFixFinish(id, opts = {}) {
      const task = this.task(id);
      if (!task || !this.awake()) return;
      const kept = this.details.get(id), fact = isObj(kept?.finish) ? kept.finish : undefined, log = this.finishLogs.get(id);
      const stageRaw = String((fact && fact.stage) || (log && log.stage) || '').replace(/[\r\n\t]+/g, ' ').trim();
      const errRaw = String((fact && fact.text) || (log && log.error) || '').toLowerCase();
      const radarRow = Array.isArray(this.conflicts?.tasks) ? this.conflicts.tasks.find((t) => t && t.id === id) : undefined;
      const isConflict = Boolean(
        opts.prepareConflict || stageRaw.includes('merging') || errRaw.includes('changed the same places')
        || errRaw.includes('conflict') || (Array.isArray(radarRow?.conflicts_with_main) && radarRow.conflicts_with_main.length > 0),
      );
      const push = this.finishPush() !== 'local', autoFinish = opts.autoFinish !== false && this.finishConflicts() !== 'stop';
      if (isConflict && task.isolated && this.has('conflictRadar')) {
        const res = await this.prepareAndDeliverConflict(id, task, {
          push, autoResolveAttempt: 0, autoFinish,
          onActiveSettleFail: () => this.warn(`task #${id} is still stopping; wait a moment and click Resolve conflicts again.`),
        });
        if (res.status === 'stop') return;
        if (res.status === 'clean') {
          await this.refreshConflicts();
          if (autoFinish && this.has('finishAutoResolve')) return this.finishReview(id, { push, skipPrecheck: true });
          return void this.info(`merged ${res.prep.target || res.prep.onto || 'main'} cleanly into #${id} \u2014 ready to Finish.`);
        }
        if (res.status === 'armed' || res.status === 'undelivered') return;
      }
      const stagePart = stageRaw ? ` while ${stageRaw}` : '';
      const message = `Finish stopped${stagePart}. Read \`entomatica show ${id}\`, fix the cause (resolve any merge conflicts) and commit in your worktree. Do not push, merge into the project's branch, or switch branches.`;
      await this.deliverMessageToTask(id, message);
    },

    async goOn(task, show = true, message = GO_ON) {
      const id = task.id;
      if (this.goingOn.has(id)) return;
      this.goingOn.add(id);
      try {
        if (!this.terminals.has(id) && this.adoptTerminals()) this.setState();
        if (!task.held && task.place !== 'panel' && !this.terminals.has(id)) return void this.info(`#${id} ${short(task.title)} runs in a terminal of another window. Type there to go on.`);
        if (show) await this.showTask(id);
        if (!(await this.sayTo(task, message))) return;
        await this.until(() => { const now = this.task(id); return this.gone || !now || now.attempt !== task.attempt || now.state !== 'running' || now.attention !== 'idle'; }, MS.goOnSeen);
      } finally { this.goingOn.delete(id); }
    },

    async goOnOnceOpen(before, message = GO_ON, opts = {}) {
      const id = before.id;
      const minAttempt = opts.sameAttempt ? before.attempt : before.attempt + 1;
      const again = () => { const t = this.task(id); return !this.gone && t && t.state === 'running' && t.attempt >= minAttempt ? t : undefined; };
      const waits = (t) => !!t && t.attention === 'idle' && t.session === before.session;
      await this.until(() => this.gone || !this.task(id) || !!(again() && again().attention), MS.goOnOpen);
      const open = again();
      if (open && open.provider === 'codex' && open.place === 'panel' && !opts.customMsg) {
        const owner = this.owners.get(id);
        if (owner && owner.goal === undefined && (open.goal_mode || this.codexGoals?.has(id) || this.details.get(id)?.goal)) {
          await this.until(() => this.gone || owner.gone || owner.goal !== undefined, 500);
        }
        if (this.resumableCodexGoal?.(id) && !this.finishingIds.has(id)) {
          await this.resumeCodexGoal(id);
          return;
        }
      }
      if (open && !open.attention) this.warn(`#${id} ${short(open.title)} was opened again, but it has not said that it waits at its prompt, so nothing was sent to it.`);
      if (!waits(open)) return;
      if (open.place !== 'panel') await new Promise((r) => setTimeout(r, MS.goOnSettle));
      const task = again();
      if (waits(task) && !this.finishingIds.has(id)) await this.goOn(task, true, message);
    },

    async sayTo(task, text) {
      const id = task.id;
      if (task.held || (task.place === 'panel' && task.provider !== 'claude')) return this.typeIn(id, { text });
      if (task.place === 'panel') {
        let out;
        try { out = await this.withFile('type', text, (f) => this.runQuiet(['type', String(id), '--text-file', f, '--enter'])); } catch (e) { out = { ok: false, error: reason(e) }; }
        if (!out.ok) this.warn(`nothing was sent to #${id} ${short(task.title)}. Type in its panel to go on. ${out.error || 'The command did not say why.'}`);
        return out.ok;
      }
      const terminal = this.terminals.get(id);
      if (!terminal) return false;
      terminal.sendText(text, false);
      await new Promise((r) => setTimeout(r, 150));
      terminal.sendText('', true);
      return true;
    },

    startHeld(task) {
      if (task.provider && !this.trusted) return 'This board is not trusted on this computer yet: run  entomatica trust  in this folder.';
      if (task.ready === false) return 'It waits for another task to be done.';
      if (this.board && this.board.occupied >= this.board.limit) return this.board.limit === 1 ? 'The one slot is in use.' : `All ${this.board.limit} slots are in use.`;
      return '';
    },

    async renameTask(id) {
      const task = this.task(id), live = !!task && ['starting', 'running'].includes(task.state);
      if (!task || (live && !this.stopping()) || !this.awake()) return;
      const title = await vscode.window.showInputBox({
        title: `Rename task #${id}`, value: task.title || '',
        prompt: live && task.provider === 'claude' ? 'A title you give stays from then on. Its conversation in Claude Code keeps the name it was started with; only a new conversation takes this one.' : 'A title you give stays from then on.',
        validateInput: (t) => (!t.trim() ? 'Write a title' : t.trim().length > 200 ? 'At most 200 characters' : undefined),
      });
      if (typeof title === 'string' && title.trim() && title.trim() !== task.title) await this.editFields(id, { title: title.trim() });
    },

    async fixChecks(id) {
      const task = this.task(id), res = this.details.get(id)?.results;
      if (!task || task.state === 'done' || !res || res.passed !== false || !this.awake()) return;
      const failed = (Array.isArray(res.ran) ? res.ran : []).filter((r) => r && r.ok === false && typeof r.command === 'string' && r.command.trim());
      if (!failed.length) return;
      const said = failed.slice(0, 5).map((r) => [`$ ${r.command.trim()}`, r.code == null ? 'It was stopped before it finished.' : `It ended with exit code ${r.code}.`, typeof r.tail === 'string' && r.tail.trim() ? r.tail.trim().slice(-4000) : ''].filter(Boolean).join('\n'));
      await this.withFile('message', ['The checks of this task failed the last time they ran. Find the cause and fix it, then end your turn. What they said:', ...said].join('\n\n'), (f) => this.run(['send', String(id), '--text-file', f], true));
    },

    async leaveFinish(id) {
      const task = this.task(id), fin = this.details.get(id)?.finish;
      if (task && fin && fin.ok === false && typeof fin.text === 'string' && fin.text.trim() && this.awake()) await this.withFile('message', fin.text.trim(), (f) => this.run(['send', String(id), '--text-file', f], true));
    },
  };
}

module.exports = { createFinishMethods, isGitAuthFinishError };
