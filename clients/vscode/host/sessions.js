'use strict';
// Task CRUD, terminal session control (start/show/stop/send/type), diff/refine/transcripts,
// handoffs & carry-on, legacy Entomatical import, search, errors, and file attach dialogs.
//
// Extracted from clients/vscode/extension.js (adapted in parts from r-spring/entomatical,
// branch development/entomatica, revision 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee, GPL-3.0).
// Licensed GPL-3.0-only.

const crypto = require('crypto');
const fs = require('fs');
const path = require('path');
const agy = require('../antigravity.js');
const timings = require('../timings.js');
const { atLeast, inside, isFile, isObj, isUncPath, parseJson, readJson, reason, samePath } = require('../host-util.js');
const {
  BASE_SCHEME, CLAUDE_EXT, IN_SESSION, LEGACY_TTL_MS, LIM, MS, PANEL_SPECS, PERMISSIONS,
  PLACES, PROVIDERS, RE, TAB_PLACES, TRANSCRIPT_SCHEME, TYPE_KEYS, ULTRACODE, VER, WINDOWS,
  checkCount, checkList, cleanAgyOrchestrator, deliveryTurns, exec, finishFixPromptText,
  gitRead, isOurCommand, numbered, positive, refineAnswersOf, refineResultOf, short,
  sinkVisible, splitCommand, taskList, transcriptOf, which, word,
} = require('./helpers.js');

function createSessionsMethods(rt) {
  const { vscode, cliPath, globalSetting, tabColumn: computeTabColumn } = rt;

  return {
    entomaticalTaskCount() {
      const root = this.root();
      if (!root) return 0;
      const file = path.join(root, '.entomatical', 'tasks.json');
      const now = Date.now();
      if (!this.legacyChecking && (!this.legacyCheckedAt || this.legacyCache?.file !== file || now - this.legacyCheckedAt >= LEGACY_TTL_MS)) {
        this.legacyChecking = true;
        this.legacyCheckedAt = now;
        (async () => {
          try {
            const st = await fs.promises.stat(file).catch(() => undefined);
            if (!st || !st.isFile()) {
              const changed = Boolean(this.legacyCache && this.legacyCache.count !== 0);
              this.legacyCache = { file, mtimeMs: 0, size: 0, count: 0 };
              if (changed && !this.gone && this.state) this.setState();
              return;
            }
            if (this.legacyCache && this.legacyCache.file === file && this.legacyCache.mtimeMs === st.mtimeMs && this.legacyCache.size === st.size) return;
            const raw = await fs.promises.readFile(file, 'utf8').catch(() => '');
            const parsed = parseJson(raw), list = Array.isArray(parsed) ? parsed : (Array.isArray(parsed?.tasks) ? parsed.tasks : []);
            const prevCount = this.legacyCache?.file === file ? this.legacyCache.count : 0;
            this.legacyCache = { file, mtimeMs: st.mtimeMs, size: st.size, count: list.length };
            if (list.length !== prevCount && !this.gone && this.state) this.setState();
          } finally { this.legacyChecking = false; }
        })();
      }
      return this.legacyCache?.file === file ? this.legacyCache.count : 0;
    },

    async importEntomatical() {
      if (!this.awake()) return;
      const root = this.root();
      if (!root) return void this.warn('open a project folder first.');
      const cli = cliPath();
      if (!cli) return void this.err('the entomatica command was not found. Install it first.');
      const prev = await exec(cli, ['--project', root, 'import-entomatical', '--dry-run', '--json'], 30000);
      if (!prev.ok) return void this.err(`could not read Entomatical board. ${prev.error || ''}`.trim());
      const p = parseJson(prev.stdout);
      if (!p) return void this.err('unexpected preview output from import-entomatical.');
      if (!p.imported) {
        const here = p.skipped_existing || 0, busy = p.skipped_running || 0, left = p.total - here - busy;
        const why = [here ? `${here} already imported` : '', busy ? `${busy} still running in Entomatical: stop ${busy === 1 ? 'it' : 'them'} there first` : '', left > 0 ? `${left} not taken over` : ''].filter(Boolean);
        return void this.info(p.total ? `there is nothing to import from Entomatical. Of its ${p.total} card${p.total === 1 ? '' : 's'}, ${why.join(', ')}.` : 'Entomatical has no cards to import here.');
      }
      const ok = await this.confirmModal(`Import ${p.imported} card${p.imported === 1 ? '' : 's'} from Entomatical?`, [
        `${p.imported_open} open and ${p.imported_done} done cards will be imported into Entomatica with their turn history, timeline, and search index.`,
        p.skipped_existing ? `${p.skipped_existing} already imported card(s) will be skipped.` : '',
        p.skipped_running ? `${p.skipped_running} card(s) currently running in Entomatical will be skipped so nothing collides.` : '',
        p.initialized ? 'A new .entomatica board will be created and trusted in this folder.' : '',
        '.entomatical/ is never modified or deleted.',
      ], 'Import', 'info');
      if (!ok) return;
      const res = await exec(cli, ['--project', root, 'import-entomatical', '--json'], 120000);
      if (!res.ok) return void this.err(`import failed. ${res.error || ''}`.trim());
      const done = parseJson(res.stdout);
      await this.refresh();
      if (!done) return void this.info('imported tasks from Entomatical.');
      const parts = [`Imported ${done.imported} card${done.imported === 1 ? '' : 's'} (${done.imported_open} open, ${done.imported_done} done)`, done.turns_imported ? `${done.turns_imported} turns` : '', done.worktrees_adopted ? `${done.worktrees_adopted} branch${done.worktrees_adopted === 1 ? '' : 'es'} adopted` : ''].filter(Boolean);
      this.info(`${parts.join(', ')}.`);
      const lost = (Array.isArray(done.warnings) ? done.warnings : []).filter((w) => typeof w === 'string' && w.trim());
      if (lost.length) this.warn(`not everything was carried over. ${lost.slice(0, 10).join('; ')}${lost.length > 10 ? `; and ${lost.length - 10} more` : ''}.`);
    },

    async askCount(count, verb, title, prompt, value) {
      if (!count) {
        const typed = await vscode.window.showInputBox({ title, prompt, value, validateInput: checkCount });
        if (!typed) return;
        count = Number(typed);
      }
      await this.run([verb, String(count)]);
    },

    create(limit) { return this.askCount(limit, 'init', 'Create an Entomatica board in this folder', 'How many tasks may run at once?', '4'); },
    setLimit(count) { return this.awake() ? this.askCount(count, 'limit', 'Slots', 'How many tasks may run at once? Lowering it never stops a task that is running.', String(this.board ? this.board.limit : 4)) : undefined; },

    async addTask() {
      if (!this.awake()) return;
      if (this.state?.mode === 'board' && [...this.sinks].some(sinkVisible)) return void this.hand({ type: 'do', what: 'compose' });
      const pDesc = {
        claude: ['Claude\u2019s panel', 'A conversation in the Claude Code panel', ''],
        antigravity: ['Antigravity\u2019s panel', 'A conversation in Antigravity\u2019s own panel, in a tab of its own', VER.paneling],
        codex: ['Codex\u2019s panel', 'A conversation in Codex\u2019s own panel, with this window\u2019s Codex sign-in', VER.codex],
        grok: ['Grok\u2019s panel', 'A conversation in Grok\u2019s own panel, through entomatica-grok', VER.grok],
      };
      const form = await this.runPrompts([
        { key: 'title', opts: { title: 'Add a task', prompt: 'A short title for the board.' }, keepRaw: true },
        { key: 'worktree', pick: [{ label: 'Project folder', description: 'Works in this folder', value: false }, { label: 'Own worktree', description: 'A new Git branch and folder for this task alone', value: true }], opts: { title: 'Where should this task work?' } },
        { key: 'provider', pick: [{ label: 'None', description: 'You pick a program each time you start it', value: '' }, ...Object.entries(PROVIDERS).map(([value, label]) => ({ label, description: 'Starts with your prompt', value }))], opts: { title: 'Which agent runs it?' } },
        { key: 'place', pick: (r) => {
          const items = [{ label: 'Terminal', description: 'Closing the terminal or the editor leaves it running', value: 'held' }, { label: 'VS Code terminal', description: 'A terminal in this window. Closing it ends the session.', value: 'terminal' }];
          const p = pDesc[r.provider];
          if (p && (!p[2] || atLeast(this.command, p[2]))) items.unshift({ label: 'Panel', description: p[1], value: 'panel' });
          return items;
        }, opts: { title: 'Where does it open?' } },
        { key: 'prompt', when: (r) => !!r.provider, optional: true, keepRaw: true, opts: { title: 'Prompt', prompt: 'What should it do? Optional: leave it empty to type it once it opens.' } },
      ], { prompt: '' });
      if (form) await this.add(form);
    },

    async add(form, webview) {
      const fail = (error) => { if (webview) webview.postMessage({ type: 'addFailed', error: error || 'Could not add task.' }); return undefined; };
      if (!this.awake()) return fail('Entomatica is off in this folder.');
      if (!form) return undefined;
      const title = String(form.title || '').replace(/\s+/g, ' ').trim();
      if (!title) return undefined;
      const provider = PROVIDERS[form.provider] ? form.provider : '';
      let place = PLACES.includes(form.place) ? form.place : 'terminal';
      const goalMode = form.goalMode === true && (provider === 'codex' || provider === 'antigravity');
      const swarmMode = form.swarmMode === true && provider === 'antigravity';
      if (goalMode && provider === 'codex') place = 'panel';
      if (place === 'panel' && Object.hasOwn(PANEL_SPECS, provider) && !atLeast(this.command, PANEL_SPECS[provider].minVer)) { this.tooOld(`Opening a task in ${PANEL_SPECS[provider].label}\u2019s panel`, PANEL_SPECS[provider].minVer); return fail(); }
      if (place === 'panel' && !this.takesPanel(provider)) place = 'terminal';
      const prompt = provider ? String(form.prompt || '').trim() : '', args = ['add', ...(form.worktree ? ['--worktree'] : [])];
      if (prompt.length > LIM.prompt) { this.err('That prompt is longer than 64 KiB and was not added.'); return fail('Prompt exceeds 64 KiB.'); }
      if (provider) {
        args.push('--provider', provider);
        const isAgyOrch = provider === 'antigravity' && agy.isOrchestrator(word(form.model));
        for (const k of ['model', 'effort', 'account']) {
          if (k === 'effort' && isAgyOrch) continue;
          const val = word(form[k]);
          if (val) {
            if (val.startsWith('-')) { this.err(`Invalid ${k} value.`); return fail(`Invalid ${k} value.`); }
            args.push('--' + k, val);
          }
        }
        if (PERMISSIONS.includes(form.permission)) args.push('--permission', form.permission);
        if (ULTRACODE.includes(form.ultracode)) args.push('--ultracode', form.ultracode);
        if (goalMode) args.push('--goal');
        if (swarmMode) args.push('--swarm');
        if (isAgyOrch) this.pushOrchArgs(args, form.agyOrchestrator, false);
      }
      if (place !== 'terminal') args.push('--place', place);
      if (positive(form.parent)) args.push('--parent', String(form.parent));
      if (form.untitled === true && this.has('titling')) args.push('--untitled');
      if (!this.order(args, form.after, form.checks, false)) return fail();
      const named = this.titleArgs(title);
      if (!named) return fail(this.refusal(VER.dashTitles));
      const out = prompt && (prompt.length > LIM.longPrompt || /[\r\n]/.test(prompt))
        ? await this.withFile('prompt', prompt, (f) => this.call([...args, '--prompt-file', f, ...named]))
        : await this.call([...args, ...(prompt ? ['--prompt', prompt] : []), ...named]);
      if (out && out.ok && /^Note: /.test(out.error)) this.warn(out.error.replace(/^Note: /, '').replace(/\s*\n\s*Note: /g, ' '));
      if (!out || !out.ok) return fail(out && out.error ? out.error : 'Could not add task.');
      const m = /Queued #(\d+)/.exec(out.stdout), id = m ? Number(m[1]) : undefined;
      if (id && form.longHorizon && prompt) await this.horizonRecord(id, form.longHorizon, prompt);
      if (id && form.worktree && this.has('delivering')) {
        const turns = deliveryTurns(form.deliver), given = positive(form.parent) ? 0 : deliveryTurns(this.board?.deliver) || 0;
        if (turns !== undefined && turns !== given) await this.run(['edit', String(id), '--deliver', String(turns)]);
      }
      if (form.start && id && (await this.until(() => this.task(id))) && this.board.occupied < this.board.limit && this.task(id).ready !== false) await this.start(id, true);
      return id;
    },

    pushOrchArgs(args, rawOrch, clearEmpty = false) {
      const orch = cleanAgyOrchestrator(rawOrch);
      if (!orch) { if (clearEmpty) args.push('--no-agy-orchestrator'); return; }
      for (const [k, flag] of [['planner', '--agy-planner'], ['plannerEffort', '--agy-planner-effort'], ['executor', '--agy-executor'], ['executorEffort', '--agy-executor-effort']]) {
        if (orch[k] || clearEmpty) args.push(flag, orch[k] || '');
      }
    },

    order(args, after, checks, editing) {
      if (after === undefined && checks === undefined) return true;
      if (!this.has('finishing')) { this.tooOld('Waiting for other tasks and checks'); return false; }
      if (after !== undefined) {
        const list = taskList(after);
        if (list === undefined) { this.err('After takes task numbers, such as 3, 5.'); return false; }
        if (list || editing) args.push('--after', list);
      }
      if (checks !== undefined) {
        const list = checkList(checks);
        if (list === undefined) { this.err(`a task takes at most ${LIM.checks} checks, each one line of at most ${LIM.checkLen} characters.`); return false; }
        for (const c of list) args.push('--check', c);
        if (!list.length && editing) args.push('--no-checks');
      }
      return true;
    },

    async edit(id, changes, webview) {
      const task = this.task(id);
      if (!task || !isObj(changes)) return;
      if (!(await this.editFields(id, changes))) {
        if (webview) webview.postMessage({ type: 'editFailed', id });
        return;
      }
      const turns = deliveryTurns(changes.deliver);
      if (turns !== undefined && task.isolated && this.has('delivering')) {
        if (!(await this.run(['edit', String(id), '--deliver', String(turns)])) && webview) webview.postMessage({ type: 'editFailed', id });
      }
    },

    async editFields(id, changes) {
      const task = this.task(id), provider = typeof changes.provider === 'string' ? changes.provider.trim() : task ? task.provider : '';
      const place = typeof changes.place === 'string' ? changes.place.trim() : task ? task.place : '';
      if (place === 'panel' && (changes.place !== undefined || changes.provider !== undefined)) {
        const spec = PANEL_SPECS[provider];
        if (spec && !atLeast(this.command, spec.minVer)) { this.tooOld(`Opening a task in ${spec.label}\u2019s panel`, spec.minVer); return false; }
      }
      const args = ['edit', String(id)], title = word(changes.title), allow = { provider: PROVIDERS, permission: PERMISSIONS, ultracode: ULTRACODE, place: PLACES };
      if (title) { if (title.startsWith('-')) { this.err('Task title cannot start with "-".'); return false; } args.push('--title', title); }
      for (const k of ['provider', 'model', 'effort', 'account', 'permission', 'ultracode', 'place']) {
        if (typeof changes[k] !== 'string' || changes[k].length > 200) continue;
        const v = changes[k].trim();
        if (v.startsWith('-') || (v && allow[k] && !(Array.isArray(allow[k]) ? allow[k].includes(v) : Object.hasOwn(allow[k], v)))) { this.err(`Invalid ${k} value.`); return false; }
        args.push('--' + k, v);
      }
      if (typeof changes.goalMode === 'boolean') args.push(changes.goalMode ? '--goal' : '--no-goal');
      if (typeof changes.swarmMode === 'boolean') args.push(changes.swarmMode ? '--swarm' : '--no-swarm');
      if (Object.hasOwn(changes, 'agyOrchestrator')) this.pushOrchArgs(args, changes.agyOrchestrator, true);
      if (!this.order(args, typeof changes.after === 'string' ? changes.after : undefined, Array.isArray(changes.checks) ? changes.checks : undefined, true)) return false;
      if (typeof changes.prompt === 'string') {
        const p = changes.prompt.trim();
        if (p.length > LIM.prompt) { this.err('That prompt is longer than 64 KiB and was not saved.'); return false; }
        if (p.length > LIM.longPrompt || /[\r\n]/.test(p)) return this.withFile('prompt', p, (f) => this.run([...args, '--prompt-file', f]));
        args.push('--prompt', p);
      }
      if (args.length > 2) return this.run(args);
      return true;
    },

    async autoResolveTask(task, cancelActive = false) {
      if (!task || !positive(task.id)) return false;
      const root = this.root(), cli = cliPath();
      if (!root || !cli) return false;
      if (cancelActive && task.provider === 'antigravity' && task.place === 'panel' && task.session && vscode.extensions.getExtension(agy.EXTENSION)) {
        await this.antigravity().stop(task.session).catch(() => undefined);
      }
      const out = await exec(cli, ['--project', root, 'resolve', String(task.id)]);
      if (out.ok && !this.gone) await this.changed();
      return out.ok;
    },

    async markDone(id) {
      const task = this.task(id);
      if (!task || !this.awake()) return;
      if (!['queued', 'failed'].includes(task.state)) return this.run(['done', String(id)]);
      if (!this.stopping()) return this.tooOld(`Marking a ${task.state} task done`, VER.stopping);
      const ok = await this.confirmModal(`Mark task #${id} ${short(task.title)} done?`, [
        task.state === 'queued' ? 'It leaves Queued and does not start.' : 'It stays as it ended and is not run again.',
        'Only its status changes, to Done. Nothing is committed, merged, deleted or published. Resume brings it back.',
        task.isolated ? `Its folder .entomatica/worktrees/${id} and its branch entomatica/${id} stay as they are. Finish\u2026 brings their work into the project; Delete\u2026 can remove them.` : '',
      ], 'Mark done');
      if (ok) await this.run(['done', String(id)]);
    },

    async deleteTask(id) {
      const task = this.task(id);
      if (!task || !this.awake()) return;
      const question = `Delete task #${id} ${short(task.title)}?`, found = task.isolated && this.has('finishing') ? await this.readObj(['changes', String(id), '--json'], true) : undefined;
      if (!found || (found.has_folder !== true && found.has_branch !== true)) {
        const detail = 'It is taken off the board with its history.' + (task.isolated && !found ? ' What its folder and branch hold could not be read, so they are left as they are.' : '');
        if (await this.confirmModal(question, detail, 'Delete')) await this.run(['delete', String(id)], true);
        return;
      }
      const onto = typeof found.onto === 'string' ? found.onto : '', commits = Number.isInteger(found.ahead) ? found.ahead : 0, files = Array.isArray(found.loose) ? found.loose.length : 0;
      const lost = [commits ? `${commits} commit${commits === 1 ? '' : 's'}` : '', files ? `${files >= LIM.loose ? LIM.loose + ' or more' : files} uncommitted file${files === 1 ? '' : 's'}` : ''].filter(Boolean).join(' and ');
      const only = 'Delete the task only', all = lost ? 'Throw its work away too' : 'Delete with its folder and branch', miss = `${all} \u00b7 Miss`;
      const detail = [
        `${only}: its folder .entomatica/worktrees/${id} and its branch entomatica/${id} stay as they are.`,
        !onto ? 'The project folder is on no branch, so what they hold that is nowhere else cannot be said. Only the task can be deleted from here.'
          : lost ? `${all}: ${lost} that ${onto} does not have will be lost for good. Files Git ignores in that folder go too.`
            : `${all}: ${onto} already has everything in them. Files Git ignores in that folder go too.`,
      ].join('\n\n');
      const buttons = [only, ...(onto ? [all, ...(this.horizonOn() ? [miss] : [])] : [])];
      const answer = await vscode.window.showWarningMessage(question, { modal: true, detail }, ...buttons);
      if (!buttons.includes(answer)) return;
      if (answer !== only && !(await this.run(['discard', String(id), ...(lost ? ['--force'] : []), ...(answer === miss ? ['--miss'] : [])]))) return;
      await this.run(['delete', String(id)], true);
    },

    async readChanges(id, w) {
      if (this.task(id) && this.root() && cliPath() && this.on() && this.has('finishing')) {
        await this.postCli(w, 'changes', ['changes', String(id), '--json'], (c, o) => ({ id, changes: c || null, error: c ? '' : o.error || 'The command answered with something this board cannot read.' }));
      }
    },

    taskFolder(id, task) {
      const root = this.root();
      if (!root || !task || !task.isolated) return undefined;
      const folder = path.join(root, '.entomatica', 'worktrees', String(id));
      try { return fs.statSync(folder).isDirectory() ? folder : undefined; } catch { return undefined; }
    },

    side(entry, shown) {
      const key = crypto.createHash('sha256').update(JSON.stringify(entry)).digest('hex').slice(0, 32);
      this.sides.set(key, entry);
      if (this.sides.size > 2000) this.sides.delete(this.sides.keys().next().value);
      return vscode.Uri.from({ scheme: BASE_SCHEME, path: `/${key}/${shown}` });
    },

    async sideText(uri) { const s = this.sides.get(String(uri?.path || '').split('/')[1] || ''); return !s || s.empty ? '' : ((await gitRead(s.cwd, ['show', `${s.ref}:${s.path}`])) || '').toString('utf8'); },

    async reviewDiff(id, message) {
      const task = this.task(id), root = this.root();
      if (!task || !root || !this.guard(VER.finishing, 'Review diff')) return;
      const changes = await this.readObj(['changes', String(id), '--json']);
      if (!changes) return;
      const name = `#${id} ${short(task.title)}`, isolated = changes.isolated === true && !!task.isolated;
      const folder = isolated ? path.join(root, '.entomatica', 'worktrees', String(id)) : root, here = isolated ? !!this.taskFolder(id, task) : true;
      const paths = [...new Set([...(Array.isArray(changes.files) ? changes.files : []), ...(Array.isArray(changes.loose) ? changes.loose : [])].map((f) => (f && typeof f.path === 'string' ? f.path : '')).filter((p) => p && !p.includes('\0') && inside(folder, path.resolve(folder, p))))];
      const asked = typeof message.path === 'string' ? message.path : undefined;
      if (asked !== undefined && !paths.includes(asked)) return void this.info(`that file is not among the files ${name} changed now. Look again on its card.`);
      if (!paths.length) return void this.info(`${name} has no changed files to show.`);
      let base = 'HEAD', baseName = 'last commit';
      const branch = `entomatica/${id}`, hasBranch = isolated && changes.has_branch === true && changes.branch === branch;
      if (hasBranch && typeof changes.onto === 'string' && RE.refName.test(changes.onto)) {
        const commit = ((await gitRead(root, ['merge-base', changes.onto, branch])) || '').toString('utf8').trim();
        base = RE.commit.test(commit) ? commit : changes.onto; baseName = changes.onto;
      }
      // By commit and not by name: a name moves with the next commit, and VS Code keeps showing what it read under it before.
      const pinned = async (at, ref) => { const c = ((await gitRead(at, ['rev-parse', '--verify', '--quiet', `${ref}^{commit}`])) || '').toString('utf8').trim(); return RE.commit.test(c) ? c : ref; };
      if (!RE.commit.test(base)) base = await pinned(here ? folder : root, base);
      const tip = !here && hasBranch ? await pinned(root, branch) : '';
      const cwd = here ? folder : root, file = (p) => path.resolve(folder, p), left = (p) => this.side({ cwd, ref: base, path: p }, p);
      const right = (p) => (here && isFile(file(p)) ? vscode.Uri.file(file(p)) : this.side(tip ? { cwd: root, ref: tip, path: p } : { empty: true, path: p }, p));
      const pick = asked !== undefined ? [asked] : paths;
      if (pick.length > 1) try { return void (await vscode.commands.executeCommand('vscode.changes', `${name} (task \u2194 ${baseName})`, pick.map((p) => [vscode.Uri.file(file(p)), left(p), right(p)]))); } catch { /* fallback */ }
      await vscode.commands.executeCommand('vscode.diff', left(pick[0]), right(pick[0]), `#${id} ${pick[0]} (task \u2194 ${baseName})`, { preview: true });
    },

    async withTaskFolder(id, copy) {
      const task = this.task(id);
      if (!task || (!copy && !this.awake())) return;
      const folder = this.taskFolder(id, task);
      if (!folder) return void this.info(`#${id} ${short(task.title)} has no folder of its own${task.isolated ? ' now' : ''}.`);
      if (copy) { await vscode.env.clipboard.writeText(folder); this.info(`copied the folder of #${id}: ${folder}`); }
      else if (await this.confirmModal(`Open the folder of #${id} ${short(task.title)} in a new window?`, folder, 'Open', 'info')) await vscode.commands.executeCommand('vscode.openFolder', vscode.Uri.file(folder), { forceNewWindow: true });
    },

    openTaskFolder(id) { return this.withTaskFolder(id, false); },
    copyTaskFolder(id) { return this.withTaskFolder(id, true); },
    refineFolder() { return path.join((this.context.storageUri || this.context.globalStorageUri).fsPath, 'refine'); },

    async refine(m, w) {
      if (!m || !RE.refineId.test(String(m.id || ''))) return;
      const id = String(m.id), say = (why) => w.postMessage({ type: 'refineFailed', id, why }), draft = typeof m.draft === 'string' ? m.draft : '';
      if (!this.guard(VER.refining, 'Refine draft')) return say(this.refusal(VER.refining));
      if (!draft.trim()) return say('Write a draft first.');
      if (draft.length > LIM.refineDraft) return say('The draft is too long to refine: at most 60,000 characters.');
      if ([...this.refines.values()].some((r) => r.webview === w)) return say('Another refinement from this view is still running in its terminal. Let it end, or press Ctrl+C there, then try again.');
      let answers;
      if (m.answers !== undefined && !(answers = refineAnswersOf(m.answers))) return say('The answers could not be sent: at most three, and at most 8,000 characters in all.');
      const ok = (v, re) => (typeof v === 'string' && v && re.test(v) ? v : '');
      const pick = isObj(m.pick) && ['claude', 'codex'].includes(m.pick.provider) ? { provider: m.pick.provider, account: ok(m.pick.account, RE.account), model: ok(m.pick.model, /^(?!-)[^\s]{1,200}$/), effort: ok(m.pick.effort, /^[a-z0-9_-]{1,20}$/i) } : undefined;
      if (!this.root() || !cliPath()) return say('The entomatica command was not found.');
      const folder = path.join(this.refineFolder(), crypto.randomBytes(8).toString('hex'));
      await fs.promises.mkdir(folder, { recursive: true });
      const files = { folder, draft: path.join(folder, 'draft.txt'), answers: answers ? path.join(folder, 'answers.json') : undefined, result: path.join(folder, 'result.json') };
      await fs.promises.writeFile(files.draft, draft, { encoding: 'utf8', mode: 0o600 });
      if (answers) await fs.promises.writeFile(files.answers, JSON.stringify(answers), { encoding: 'utf8', mode: 0o600 });
      const args = ['refine', '--draft-file', files.draft, ...(answers ? ['--answers-file', files.answers] : []), '--result-file', files.result];
      if (pick) { args.push('--provider', pick.provider); for (const k of ['account', 'model', 'effort']) if (pick[k]) args.push('--' + k, pick[k]); }
      const terminal = this.openCliTerminal({ name: answers ? 'Refine draft: answers' : 'Refine draft', args: [...args, '--pause'], icon: 'sparkle', showPreserve: true, ...(vscode.TerminalLocation ? { location: vscode.TerminalLocation.Panel } : {}) });
      if (!terminal) return;
      this.refines.set(terminal, { id, webview: w, files, pick });
      const words = !pick ? 'Claude, on its default sign-in, fable, max effort'
        : [PROVIDERS[pick.provider], pick.account ? `on ${pick.account}` : 'on its default sign-in', pick.model || (pick.provider === 'claude' ? 'fable' : 'the newest Astra model'), pick.effort ? `${pick.effort} effort` : pick.provider === 'claude' ? 'max effort' : 'its highest effort'].join(', ');
      w.postMessage({ type: 'refining', id, words });
    },

    refineEnded(round, exit) {
      const code = exit && Number.isInteger(exit.code) ? exit.code : undefined;
      const result = code === 0 ? refineResultOf(readJson(round.files.result)) : undefined;
      try { fs.rmSync(round.files.folder, { recursive: true, force: true }); } catch {}
      const msg = result ? { type: 'refined', id: round.id, ...result, pick: round.pick || null }
        : { type: 'refineFailed', id: round.id, why: code === undefined ? 'Its terminal closed before the command ended.' : code === 0 ? 'It ended without a result this form can use.' : `It ended with exit code ${code}.` };
      if ([...this.sinks].some((s) => s.webview === round.webview)) round.webview.postMessage(msg);
      else if (this.sinks.size) this.post(msg);
      else this.refineHeld = [...this.refineHeld, msg].slice(-5);
    },

    async viewTranscript(id) {
      const task = this.task(id);
      if (!task || !this.guard(VER.handing, 'View transcript')) return;
      const found = await this.readObj(['show', String(id), '--json']);
      if (!found) return;
      const text = transcriptOf(isObj(found.task) ? found.task : task, found.detail), key = crypto.createHash('sha256').update(text).digest('hex').slice(0, 16);
      this.transcripts.set(key, text);
      if (this.transcripts.size > 50) this.transcripts.delete(this.transcripts.keys().next().value);
      try { await vscode.commands.executeCommand('vscode.open', vscode.Uri.from({ scheme: TRANSCRIPT_SCHEME, path: `/${key}/Task ${id} transcript.md` }), { preview: true }); }
      catch (err) { this.err(`the transcript of #${id} did not open (${reason(err)}).`); }
    },

    transcriptText(uri) { return this.transcripts.get(String(uri?.path || '').split('/')[1] || '') || 'This transcript is no longer kept. Open it again from the task.'; },

    pickWithButtons(items, options) {
      return new Promise((resolve) => {
        const pick = vscode.window.createQuickPick();
        Object.assign(pick, options, { items });
        let done = false;
        const finish = (v) => { if (!done) { done = true; resolve(v); pick.dispose(); } };
        pick.onDidAccept(() => finish(pick.selectedItems[0] ? { item: pick.selectedItems[0] } : undefined));
        pick.onDidTriggerItemButton((e) => finish({ item: e.item, button: e.button }));
        pick.onDidHide(() => finish(undefined));
        pick.show();
      });
    },

    async loadHandoff(w) {
      if (!this.guard(VER.handing, 'Load handoff')) return;
      let archived = false;
      for (;;) {
        const docs = await this.readList(['handoffs', '--json']);
        if (!docs) return;
        const usable = docs.filter((d) => d && typeof d.name === 'string' && RE.docName.test(d.name) && !/[\\/]/.test(d.name));
        if (!usable.length) { if (!archived) this.info('there are no handoff docs in docs/handoffs yet.'); return; }
        const archive = { iconPath: new vscode.ThemeIcon('archive'), tooltip: 'Archive: move this doc to docs/handoffs/archive. You confirm first.' };
        const picked = await this.pickWithButtons(usable.map((d) => {
          const st = typeof d.state === 'string' && d.state ? d.state : (this.task(d.task)?.state || '');
          return { label: typeof d.title === 'string' && d.title.trim() ? d.title.trim() : d.name, description: [typeof d.day === 'string' ? d.day : '', d.name].filter(Boolean).join(' \u00b7 '), detail: [positive(d.task) ? `started as #${d.task}${st ? ` (${st})` : ''}` : '', positive(d.by) ? `written by #${d.by}` : ''].filter(Boolean).join(' \u00b7 ') || undefined, buttons: [archive], name: d.name };
        }), { title: 'Load handoff', placeholder: 'Its text goes in the New task form. Nothing is added or started.', matchOnDescription: true, matchOnDetail: true });
        if (!picked) return;
        if (picked.button) {
          if (await this.confirmModal(`Archive ${picked.item.name}?`, 'It moves to docs/handoffs/archive. Nothing is committed: that is yours to do.', 'Archive')) { const out = await this.call(['handoffs', 'archive', picked.item.name], true); archived = archived || !!(out && out.ok); }
          continue;
        }
        const doc = await this.readObj(['handoffs', '--show', picked.item.name, '--json']);
        if (!doc) return;
        if (typeof doc.prompt !== 'string' || !doc.prompt.trim()) return void this.err(`${picked.item.name} has nothing to put in a prompt.`);
        return void w.postMessage({ type: 'insertPrompt', prompt: doc.prompt, title: (word(typeof doc.title === 'string' ? doc.title : '') || picked.item.label).slice(0, 200) });
      }
    },

    async previousTask(requestId, w) {
      const reply = (text) => w.postMessage({ type: 'previousTask', requestId, text });
      if (!this.guard(VER.handing, 'Previous task')) return reply('');
      const done = (this.state?.mode === 'board' && this.board ? this.board.tasks : []).filter((t) => t.state === 'done').sort((a, b) => (b.updated || 0) - (a.updated || 0) || b.id - a.id);
      if (!done.length) { this.info('no task on this board is done yet.'); return reply(''); }
      const pick = await vscode.window.showQuickPick(done.map((t) => ({ label: `#${t.id} ${t.title}`, description: [PROVIDERS[t.provider], t.isolated ? 'own worktree' : ''].filter(Boolean).join(' \u00b7 ') || undefined, id: t.id })), { title: 'Previous task', placeHolder: 'Type to search the done tasks by title. Only its title and a command go in the prompt.', matchOnDescription: true });
      if (!pick) return reply('');
      const rec = await this.readObj(['reference', String(pick.id)]);
      if (!rec) return reply('');
      if (typeof rec.stamp !== 'string' || !RE.stamp.test(rec.stamp)) { this.err(`the record of #${pick.id} came without a stamp this board can read.`); return reply(''); }
      const id = positive(rec.id) || pick.id, title = word(typeof rec.title === 'string' && rec.title ? rec.title : this.task(id)?.title || '') || `Task ${id}`;
      reply(`Previous task #${id} "${title.replace(/"/g, "'")}": run  entomatica reference ${id} ${rec.stamp}  to read what it did.`);
    },

    async writeHandoff(id) { if (this.task(id) && this.guard(VER.handing, 'Write handoff')) await this.run(['handoff', String(id)], true); },
    takesPanel(p) { const s = PANEL_SPECS[p]; return p === 'claude' || (!!s && atLeast(this.command, s.minVer)); },

    async carryOnTask(id, m) {
      const task = this.task(id);
      if (!task || !this.guard(VER.handing, 'Carry on')) return;
      const name = `#${id} ${short(task.title)}`, ch = isObj(m.choice) ? m.choice : {}, start = ['answer', 'prompt', 'finish'].includes(ch.from) ? ch.from : 'handoff';
      const live = IN_SESSION.includes(task.state), ran = Number.isInteger(task.attempt) && task.attempt >= 1;
      if (!ran || task.ticket || (task.state === 'done' && start !== 'finish')) return void this.info(`${name} can carry on in a new conversation once it has run, and before it is done.`);
      if (m.attempt !== task.attempt || m.state !== task.state) return void this.warn(`${name} changed while you chose, so it was not carried on. Open Carry on\u2026 again.`);
      const provider = Object.hasOwn(PROVIDERS, ch.provider) ? ch.provider : task.provider;
      if (!Object.hasOwn(PROVIDERS, provider)) return void this.warn(`choose an agent to carry ${name} on with.`);
      const str = (v) => (typeof v === 'string' ? v.trim() : '');
      let place = PLACES.includes(ch.place) ? ch.place : task.place || 'terminal';
      if (place === 'panel' && !this.takesPanel(provider)) place = 'terminal';
      const wanted = { model: str(ch.model), effort: str(ch.effort), permission: PERMISSIONS.includes(ch.permission) ? ch.permission : '', place, account: !(provider === 'codex' && place === 'panel') && RE.account.test(str(ch.account)) ? str(ch.account) : '' };
      let prompt;
      if (start === 'prompt') prompt = str(task.prompt);
      else if (start === 'finish') { const fact = this.details.get(id)?.finish, log = this.finishLogs.get(id); prompt = finishFixPromptText(task, (fact && typeof fact.text === 'string' && fact.text.trim()) || log?.error || 'Finish stopped with an error.', log?.text || ''); }
      if (prompt === '') return void this.info(`${name} has no prompt to start from. Choose its last answer.`);
      const other = provider !== task.provider, next = ch.next === true && !other && this.has('signing') ? await this.nextFor(id, task.attempt) : undefined;
      if (ch.next === true && !other && (!next || !next.next)) { if (next) this.warn(`no other ${PROVIDERS[provider]} account can take ${name} now. Open Carry on\u2026 again.`); return; }
      const args = start === 'handoff' ? [] : ['--no-handoff'];
      if (next) args.push('--next');
      else if (other) args.push('--provider', provider, '--account', wanted.account);
      else if (wanted.account !== (task.account || '')) args.push('--account', wanted.account);
      for (const k of ['model', 'effort', 'permission', 'place']) if (k === 'place' ? wanted.place !== (task.place || 'terminal') : other || wanted[k] !== (task[k] || '')) args.push('--' + k, wanted[k]);
      if ((prompt !== undefined || args.includes('--permission') || args.includes('--place')) && !this.has('finishVerbose')) return this.tooOld('Carrying on that way', VER.finishVerbose);
      const called = next ? next.next.called : other ? PROVIDERS[provider] + (wanted.account ? ` (${wanted.account})` : '') : args.includes('--account') ? wanted.account || `${PROVIDERS[provider]}\u2019s own sign-in` : '';
      const plan = { attempt: task.attempt, provider, place, next: { account: next ? next.next.account : wanted.account, called }, chosen: !next, sure: true, args, prompt };
      if (!live) { if (task.state === 'done' && !(await this.run(['requeue', String(id)]))) return; return this.finishMove(id, plan); }
      const desc = { handoff: 'its handoff doc, or its last answer when it has none', answer: 'its last answer', prompt: 'its prompt, as if it had never run', finish: 'the error its last Finish gave' }[start];
      if (await this.confirmModal(`Carry ${name} on in a new conversation${called ? ` on ${called}` : ''}?`, `Its session is ended first. The new conversation starts from ${desc}.`, 'End it and carry on')) await this.moveOn(id, plan);
    },

    async carryOnNext(id, w) {
      const task = this.task(id);
      if (!task || !this.awake() || !this.has('signing')) return;
      const plan = await this.nextFor(id, task.attempt);
      w.postMessage({ type: 'carryOnNext', id, ...(plan ? { provider: plan.provider, next: plan.next, passed: plan.passed, smaller: plan.smaller } : { unknown: true }) });
    },

    async attachFiles(w) {
      const root = this.root();
      const picked = await vscode.window.showOpenDialog({ title: 'Attach files', openLabel: 'Attach', canSelectFiles: true, canSelectFolders: false, canSelectMany: true, ...(root ? { defaultUri: vscode.Uri.file(root) } : {}) });
      const paths = (Array.isArray(picked) ? picked : []).map((u) => (u && typeof u.fsPath === 'string' ? u.fsPath : '')).filter((p) => p && !/[\r\n]/.test(p));
      if (paths.length) w.postMessage({ type: 'attached', paths });
    },

    async searchTasks() {
      if (!this.guard(VER.finishing, 'Search Tasks')) return;
      const typed = await vscode.window.showInputBox({ title: 'Search tasks', prompt: 'Words from a task\u2019s title, prompt, prompts or answers. A task must hold every word.' });
      const words = String(typed || '').split(/\s+/).map((p) => p.replace(/^-+/, '')).filter(Boolean);
      if (!words.length) return;
      const found = await this.readList(['search', ...words, '--n', '50', '--json']);
      if (!found) return;
      if (!found.length) return void this.info('no task holds all of those words.');
      const states = { queued: 'Queued', starting: 'Starting', running: 'Running', review: 'Review', failed: 'Failed', done: 'Done', interrupted: 'Checking status' };
      const pick = await vscode.window.showQuickPick(found.filter((r) => r && positive(r.id)).map((r) => ({ label: `#${r.id} ${String(r.title || '')}`, description: states[r.state] || String(r.state || ''), detail: typeof r.match === 'string' && r.match !== String(r.title || '') ? r.match : undefined, id: r.id })), { title: `Tasks holding ${words.join(' ')}`, matchOnDescription: true, matchOnDetail: true });
      if (pick) await this.pageDo('open', pick.id);
    },

    async showErrors() {
      if (!this.guard(VER.finishing, 'Show Error Log')) return;
      const found = await this.readList(['errors', '--n', '200', '--json']);
      if (!found) return;
      const out = this.channel('errors', 'Entomatica errors'); out.clear();
      if (!found.length) out.appendLine('Nothing has gone wrong that the command recorded for this board.');
      for (const e of found) {
        if (!isObj(e)) continue;
        const t = (k) => (typeof e[k] === 'string' ? e[k].trim() : '');
        out.appendLine([Number.isFinite(e.at) ? new Date(e.at * 1000).toLocaleString() : '', t('action'), positive(e.task) ? `#${e.task}${t('title') ? ' ' + t('title') : ''}` : ''].filter(Boolean).join('  '));
        const ran = [PROVIDERS[t('provider')] || t('provider'), t('account'), t('model'), t('effort'), t('permission')].filter(Boolean);
        if (ran.length) out.appendLine('    ' + ran.join(' \u00b7 '));
        if (t('stage')) out.appendLine('    While ' + t('stage'));
        for (const l of t('message').split(/\r?\n/)) if (l.trim()) out.appendLine('    ' + l);
        out.appendLine('');
      }
      out.show(true);
    },

    async chooseProgram(task) {
      const progList = globalSetting('entomatica', 'programs', []), last = this.context.workspaceState.get('lastProgram');
      const offered = new Set(), items = [];
      const offer = (line, note) => {
        line = String(line || '').trim();
        const parts = splitCommand(line), found = parts.length && !isUncPath(parts[0]) ? which(parts[0]) : undefined;
        if (found && !isUncPath(found) && !offered.has(line)) { offered.add(line); items.push({ label: line, description: note, detail: found, line, command: [found, ...parts.slice(1)] }); }
      };
      offer(last, 'Used last time');
      for (const l of Array.isArray(progList) ? progList : []) offer(l);
      if (WINDOWS) {
        offer(which('pwsh') ? 'pwsh -NoLogo' : 'powershell -NoLogo', 'A plain shell with no agent');
      } else {
        const shellBin = (process.env.SHELL && which(process.env.SHELL)) ? process.env.SHELL : (which('bash') ? 'bash' : which('sh') ? 'sh' : '/bin/sh');
        const found = shellBin && !isUncPath(shellBin) ? which(shellBin) : undefined;
        const label = /\s/.test(shellBin) ? `"${shellBin.replace(/(["\\])/g, '\\$1')}"` : shellBin;
        if (found && !isUncPath(found) && !offered.has(label)) {
          offered.add(label);
          items.push({ label, description: 'A plain shell with no agent', detail: found, line: label, command: [found] });
        }
      }
      items.push({ label: 'Another program\u2026', other: true });
      const pick = await vscode.window.showQuickPick(items, { title: `Start #${task.id} ${short(task.title)}`, placeHolder: 'Which program runs in this task\u2019s terminal?' });
      if (!pick) return undefined;
      let chosen = pick;
      if (pick.other) {
        const typed = await vscode.window.showInputBox({ title: 'Program to run', prompt: 'A program on your PATH, with any arguments. Only run a program you trust.', value: typeof last === 'string' ? last : '' });
        if (!typed || !typed.trim()) return undefined;
        const parts = splitCommand(typed.trim()), found = which(parts[0]);
        if (!found) { this.err(`${parts[0]} was not found on your PATH.`); return undefined; }
        chosen = { line: typed.trim(), command: [found, ...parts.slice(1)] };
      }
      await this.context.workspaceState.update('lastProgram', chosen.line);
      return chosen.command;
    },

    tabColumn(automatic = false) {
      const groups = vscode.window.tabGroups && Array.isArray(vscode.window.tabGroups.all) ? vscode.window.tabGroups.all : undefined;
      const place = vscode.workspace.getConfiguration('entomatica').get('terminal.tabs', 'otherTabs');
      return computeTabColumn(groups, TAB_PLACES.includes(place) ? place : 'otherTabs', automatic);
    },

    openTerminal(task, args, automatic = false) {
      // A second click before the board has said that the first one started it: the same terminal, not another.
      const last = this.terminalStarts.get(task.id), open = this.terminals.get(task.id);
      if (open && last && last.terminal === open && last.attempt === task.attempt && Date.now() - last.at < MS.startSeen) return void open.show(automatic);
      const inEditor = vscode.workspace.getConfiguration('entomatica').get('terminal.location', 'editor') !== 'panel';
      const col = inEditor && vscode.TerminalLocation ? this.tabColumn(automatic) : undefined;
      const terminal = this.openCliTerminal({ name: `#${task.id} ${short(task.title)}`, args, showPreserve: automatic, location: inEditor && vscode.TerminalLocation ? (col !== undefined ? { viewColumn: col, ...(automatic ? { preserveFocus: true } : {}) } : vscode.TerminalLocation.Editor) : undefined });
      if (!terminal) return;
      this.terminalStarts.set(task.id, { terminal, attempt: task.attempt, at: Date.now() });
      this.terminals.set(task.id, terminal); this.setState(); this.saveReloadState?.();
    },

    adoptTerminals() {
      const root = this.root(), cli = cliPath(), tasks = Array.isArray(this.board?.tasks) ? this.board.tasks : [];
      let taken = 0;
      if (!root || !cli || !tasks.length) return taken;
      if (this.taskByIdBoard !== this.board) this.indexBoard(this.board);
      for (const t of vscode.window.terminals || []) {
        const o = t?.creationOptions;
        if (!o || t.exitStatus !== undefined || !(samePath(o.shellPath, cli) || isOurCommand(o.shellPath)) || !Array.isArray(o.shellArgs)) continue;
        const [flag, folder, verb, num] = o.shellArgs;
        if (flag !== '--project' || !samePath(folder, root) || !['start', 'run', 'attach'].includes(verb) || !/^[1-9]\d{0,8}$/.test(String(num))) continue;
        const id = Number(num), task = this.taskById.get(id);
        if (!task || !['running', 'starting'].includes(task.state) || this.terminals.has(id) || [...this.terminals.values()].includes(t)) continue;
        this.terminals.set(id, t); taken += 1;
      }
      if (taken > 0) this.saveReloadState?.();
      return taken;
    },

    async start(id, automatic = false, opts = {}) {
      if (!this.awake()) return;
      const board = this.state?.mode === 'board' ? this.board : undefined;
      if (!board) return;
      const task = id === undefined ? board.tasks.find((t) => t.state === 'queued' && t.ready !== false) : this.task(id);
      if (!task) return void this.info(id === undefined && board.tasks.some((t) => t.state === 'queued') ? 'every queued task waits for another one to be done.' : 'nothing is queued.');
      if (task.state === 'queued' && task.ready === false) {
        const open = (Array.isArray(task.needs) ? task.needs : []).filter((n) => this.task(n) && this.task(n).state !== 'done'), list = open.length ? open : task.needs || [];
        return void this.info(`task #${task.id} waits for ${numbered(list)}. It can start once ${list.length === 1 ? 'that one is' : 'they are'} done.`);
      }
      if (!this.root() || !cliPath()) return;
      if (!task.provider) { const cmd = await this.chooseProgram(task); if (cmd) this.openTerminal(task, [task.place === 'held' ? 'start' : 'run', String(task.id), '--', ...cmd], automatic); return; }
      if (task.place === 'panel') return this.startInPanel(task, automatic, opts);
      const resumeArg = typeof opts.resumePrompt === 'string' && opts.resumePrompt.trim() && task.session && this.has('resumePrompt')
        ? ['--resume-prompt', opts.resumePrompt.trim()]
        : [];
      this.openTerminal(task, ['start', String(task.id), ...resumeArg], automatic);
    },

    async offerPlace(task, why) {
      if ((await vscode.window.showWarningMessage(why, 'Change where it opens')) !== 'Change where it opens') return;
      const pick = await vscode.window.showQuickPick([{ label: 'Terminal', description: 'Closing the terminal or the editor leaves it running', value: 'held' }, { label: 'VS Code terminal', description: 'A terminal in this window. Closing it ends the session.', value: 'terminal' }], { title: `Where does #${task.id} ${short(task.title)} open?` });
      if (pick) await this.run(['edit', String(task.id), '--place', pick.value]);
    },

    async tryCommands(...cmds) { try { for (const [name, ...args] of cmds) await vscode.commands.executeCommand(name, ...args); } catch { /* older ext */ } },

    showTask(id) {
      return timings.measureTiming(this.channel('timing', 'Entomatica timings'), 'show', id, async () => {
        if (!this.terminals.has(id) && this.adoptTerminals()) this.setState();
        const task = this.task(id);
        if (this.terminals.has(id)) this.terminals.get(id).show();
        else if (task && task.held) this.openTerminal(task, ['attach', String(id)]);
        const term = this.terminals.get(id);
        if (term) { if (await this.until(() => vscode.window.activeTerminal === term, 1000)) await this.tryCommands(['workbench.action.terminal.scrollToBottom']); return; }
        if (!task) return;
        if (task.place === 'panel' && task.provider === 'antigravity') return this.showInAntigravity(task);
        if (task.place === 'panel' && task.provider === 'codex' && this.has('codex')) return this.showInRelayPanel('codex', task);
        if (task.place === 'panel' && task.provider === 'grok' && this.has('grok')) return this.showInRelayPanel('grok', task);
        if (task.place === 'panel' && !['antigravity', 'codex', 'grok'].includes(task.provider) && task.session && vscode.extensions.getExtension(CLAUDE_EXT)) return this.showInClaude(task);
        this.info(`#${id} ${short(task.title)} has no session this window can show.`);
      });
    },

    async stopTask(id) {
      const task = this.task(id);
      if (!task || !this.awake()) return;
      const yes = 'Stop it', inAgy = task.place === 'panel' && task.provider === 'antigravity';
      if (this.stopping()) return this.stopAnywhere(task, yes);
      if (!task.held && !inAgy) return this.tooOld('Stopping a task in a terminal or in Claude\u2019s panel from the board', VER.stopping);
      const detail = inAgy ? 'The editor window that has its conversation cancels it in Antigravity\u2019s panel, and the task moves to Review. A turn in the middle of its work stops there.' : 'This ends its session and the program running in it. Anything it has not saved is lost.';
      if (await this.confirmModal(`Stop task #${id} ${short(task.title)}?`, detail, yes)) await this.run(['stop', String(id)]);
    },

    async stopAnywhere(task, yes) {
      const id = task.id, name = `#${id} ${short(task.title)}`, place = task.held ? 'held' : task.place === 'panel' ? (['antigravity', 'codex', 'grok'].includes(task.provider) ? task.provider : 'claude') : 'terminal';
      if (!this.terminals.has(id) && this.adoptTerminals()) this.setState();
      const kept = 'Nothing is committed or merged, and anything it has not saved is lost.';
      const details = {
        held: 'This ends its session and the program running in it. Anything it has not saved is lost.',
        antigravity: 'The editor window that has its conversation cancels it in Antigravity\u2019s panel, and the task moves to Review. A turn in the middle of its work stops there.',
        codex: `The process that runs its conversation in Codex\u2019s panel interrupts the turn that is running, if one is, and waits up to 15 seconds for Codex to confirm it. The task moves to Review, and its conversation stays in Codex\u2019s panel, where Resume carries it on. ${kept}`,
        grok: `The process that runs its conversation in Grok\u2019s panel cancels the turn that is running, if one is. The task moves to Review, and its conversation stays in Grok\u2019s panel, where Resume carries it on. ${kept}`,
        claude: `The process that runs its conversation in Claude Code\u2019s panel ends it, and everything it started, within a few seconds. The panel then shows the conversation as ended. The task moves to Review. ${kept}`,
        terminal: `The command that runs it in its terminal${this.terminals.has(id) ? ' in this window' : ''} ends its program, and everything that program started, within a few seconds. The task moves to Review. ${kept}`,
      };
      const under = [], seen = new Set([id]);
      for (let lvl = [id]; lvl.length;) {
        const next = this.board.tasks.filter((x) => lvl.includes(x.parent) && !seen.has(x.id));
        for (const x of next) seen.add(x.id);
        under.push(...next.filter((x) => x.delegated_under && ['starting', 'running'].includes(x.state)));
        lvl = next.map((x) => x.id);
      }
      const also = under.length ? `\n\nThis also stops what it started: ${under.map((x) => `#${x.id} ${short(x.title)}`).join(', ')}.` : '';
      if (!(await this.confirmModal(`Stop task ${name}?`, details[place] + also, yes))) return;
      const out = await this.runQuiet(['stop', String(id)]), missed = [];
      const toStop = under.map(({ id: child }) => ({ child, now: this.task(child) })).filter(({ now }) => now && ['starting', 'running'].includes(now.state));
      const settled = await Promise.allSettled(toStop.map(({ child, now }) => this.runQuiet([now.ticket ? 'requeue' : 'stop', String(child)]).then((done) => ({ child, done }))));
      for (let i = 0; i < settled.length; i += 1) {
        const r = settled[i];
        if (r.status === 'rejected') missed.push(`#${toStop[i].child}: ${reason(r.reason)}`);
        else if (!r.value.done.ok) missed.push(`#${r.value.child}: ${r.value.done.error}`);
      }
      if (missed.length) this.err(`not everything ${name} started could be stopped. ${missed.join(' ')}`);
      await this.changed();
      if (out.ok) return void this.info(out.stdout.trim() || `${name} is stopping.`);
      const text = 'Entomatica: ' + (out.error || `task #${id} could not be stopped.`);
      if (RE.stopNoOwner.test(out.error)) { await this.autoResolveTask(task, true); }
      else if (RE.stopCannot.test(out.error)) {
        const show = this.terminals.has(id) ? 'Focus terminal' : (['claude', 'codex', 'grok'].includes(place) && task.session ? 'Open panel' : undefined);
        const more = { claude: ' A conversation in Claude\u2019s panel is ended in the panel itself.', codex: ' A turn in Codex\u2019s panel is stopped in the panel itself.', grok: ' A turn in Grok\u2019s panel is stopped in the panel itself.' }[place] || '';
        if (show && (await vscode.window.showWarningMessage(text + more, show)) === show) await this.showTask(id);
        else if (!show) await vscode.window.showWarningMessage(text + more);
      } else vscode.window.showErrorMessage(text);
    },

    async sendTo(id) {
      const task = this.task(id);
      if (!task || !this.awake()) return;
      const text = await vscode.window.showInputBox({ title: `Message for #${id} ${short(task.title)}`, prompt: 'One line. It is typed in when the session is waiting at its prompt, or left for it to read.' });
      if (text && text.trim()) await this.run(['send', String(id), '--text', text.trim()], true);
    },

    async typeIn(id, m, w) {
      const ask = positive(m.ask), answer = (ok) => { if (w && ask) w.postMessage({ type: 'typed', id, ask, ok }); return ok; }, task = this.task(id);
      if (!task || !this.awake()) return answer(false);
      const name = `#${id} ${short(task.title)}`;
      if (task.place === 'panel' && task.provider === 'antigravity') return answer(await this.sendInAntigravity(task, m));
      if (task.place === 'panel' && task.provider === 'codex' && this.has('codex')) return answer(await this.sendInRelayPanel('codex', task, m));
      if (task.place === 'panel' && task.provider === 'grok' && this.has('grok')) return answer(await this.sendInGrok(task, m));
      if (!task.held || !['running', 'starting'].includes(task.state) || task.ticket) { this.warn(`${name} has no live session to type into. Typing from a card works only while a task runs in a terminal that keeps running.`); return answer(false); }
      const key = typeof m.key === 'string' ? m.key : '', text = typeof m.text === 'string' ? m.text : '';
      let out;
      if (key && !text) { if (!TYPE_KEYS.includes(key)) return answer(false); out = await this.runQuiet(['type', String(id), '--key', key]); }
      else if (text && !key) {
        if (!text.trim()) return answer(false);
        if (text.length > LIM.typeMost) { this.warn(`that line is too long to type into ${name}. At most ${LIM.typeMost} characters go at once.`); return answer(false); }
        if (/[\u0000-\u001f\u007f]/.test(text)) { this.warn(`only one line of plain text can be typed into ${name}. Use the keys under the box for Enter, Tab and the others.`); return answer(false); }
        try { out = await this.withFile('type', text, (f) => this.runQuiet(['type', String(id), '--text-file', f, '--enter'])); } catch (e) { out = { ok: false, error: reason(e) }; }
      } else return answer(false);
      if (!out.ok) this.err(`nothing was typed into ${name}. ${out.error || 'The command did not say why.'}`);
      return answer(out.ok);
    },
  };
}

module.exports = { createSessionsMethods };
