'use strict';
// Long Horizon (preview, queue, local checks, grading, insights, backfill) and Speech/Dictation.
//
// Extracted from clients/vscode/extension.js (adapted in parts from r-spring/entomatical,
// branch development/entomatica, revision 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee, GPL-3.0).
// Licensed GPL-3.0-only.

const fs = require('fs');
const path = require('path');
const speech = require('../speech.js');
const timings = require('../timings.js');
const { isObj, parseJson, reason, writeJsonAtomicAsync } = require('../host-util.js');
const {
  DICTATE_TERMINAL, HORIZON_CHOICES, HORIZON_SETTING, LIM, RE, SKIP_SHELL_ASKED, VIEW, short,
} = require('./helpers.js');

function createHorizonSpeechMethods(rt) {
  const { vscode, gradePart } = rt;

  return {
    horizonOn() { return vscode.workspace.getConfiguration('entomatica').get(HORIZON_SETTING, false) === true; },

    horizonSel(s) {
      if (!isObj(s)) return [];
      const encoded = JSON.stringify(s);
      return Buffer.byteLength(encoded, 'utf8') <= LIM.horizonJson ? ['--selection-json', encoded] : [];
    },

    horizonId(m) { return typeof m.requestId === 'string' && RE.horizonId.test(m.requestId) ? m.requestId : undefined; },
    horizonSet(s) { if (isObj(s)) { this.horizonStatus = s; this.post({ type: 'horizon', horizon: s }); } },
    horizonSaveResult(w, rid, kind, ok, good, bad) { w.postMessage({ type: 'longHorizonSaved', requestId: rid, kind, ok }); vscode.window[ok ? 'showInformationMessage' : 'showErrorMessage'](ok ? good : bad); },

    async horizonPreview(m, w) {
      const rid = this.horizonId(m), prompt = typeof m.prompt === 'string' && m.prompt.length <= LIM.prompt ? m.prompt : '';
      if (!this.horizonOn() || !rid || !prompt.trim()) return;
      try {
        const out = await this.withFile('horizon-prompt', prompt, (f) => this.runQuiet(['horizon', 'preview', '--prompt-file', f, ...this.horizonSel(m.selection), '--json'], 30000));
        const p = out.ok ? JSON.parse(out.stdout || '{}') : null;
        if (!isObj(p) || typeof p.plan !== 'string' || !p.bucket) throw new Error();
        w.postMessage({ type: 'longHorizonPreview', requestId: rid, ...p, advisorySnapshot: p.advisorySnapshot ?? p.advisory_snapshot, livePending: p.livePending ?? (p.live_pending || 0), choices: isObj(p.choices) ? p.choices : HORIZON_CHOICES });
      } catch { w.postMessage({ type: 'longHorizonPreview', requestId: rid, invalidClass: true }); vscode.window.showErrorMessage('Long Horizon class unavailable. Reopen the preview.'); }
    },

    async horizonQueue(m, w) {
      const rid = this.horizonId(m), prompt = typeof m.prompt === 'string' && m.prompt.length <= LIM.prompt ? m.prompt : '', q = typeof m.question === 'string' ? m.question : '';
      if (!this.horizonOn() || !rid || !prompt.trim() || !q.trim() || q.length > LIM.horizonQ) return rid ? void w.postMessage({ type: 'longHorizonSaved', requestId: rid, kind: 'queue', ok: false }) : undefined;
      const out = await this.withFile('horizon-prompt', prompt, (f) => this.runQuiet(['horizon', 'queue', '--prompt-file', f, '--question', q.trim(), ...this.horizonSel(m.selection), '--request-id', rid, '--json'], 30000)).catch(() => ({ ok: false }));
      this.horizonSaveResult(w, rid, 'queue', out.ok, 'Long Horizon question queued locally. No worker started.', 'Could not queue the research question. Check access to the LongHoriZen inbox and try again.');
    },

    async horizonLocal(m, w) {
      const rid = this.horizonId(m), kind = ['remaining', 'tick'].includes(m.kind) ? m.kind : undefined;
      const vals = Array.isArray(m.values) && m.values.length && m.values.every(Number.isSafeInteger) ? m.values : undefined;
      const prev = Array.isArray(m.preview) && m.preview.length && m.preview.every(Number.isSafeInteger) ? m.preview : undefined;
      if (!this.horizonOn() || !rid || !kind || !vals || !prev) return rid ? void w.postMessage({ type: 'longHorizonSaved', requestId: rid, kind: 'local', ok: false }) : undefined;
      const out = await this.runQuiet(['horizon', 'local', '--kind', kind, '--values', vals.join(','), '--preview', prev.join(','), '--request-id', rid, '--json'], 30000).catch(() => ({ ok: false }));
      this.horizonSaveResult(w, rid, 'local', out.ok, 'Long Horizon check saved. Preview the research queue to compare results. No worker started.', 'Could not save the local check. Check the numbers and inbox permissions.');
    },

    canGrade() { return this.horizonOn() && this.horizonStatus?.auto === true && this.horizonStatus.grading === true; },
    gradeTask(id, m = {}) { return this.canGrade() && ['pass', 'miss'].includes(m.verdict) ? this.run(['horizon', 'grade', String(id), m.verdict]) : undefined; },

    // Asked as Finish is pressed, before anything is done. Closing it leaves the task as it was.
    // Answers the grade, '' for none, or undefined for no Finish.
    async askGrade(task, given) {
      if (['pass', 'miss'].includes(given)) return given;
      this.gradeSkipped.delete(task.id);
      if (!this.canGrade() || task.grade || !this.part(gradePart)) return '';
      const a = await vscode.window.showInformationMessage(`Finish #${task.id} ${short(task.title)}: was the work good enough?`,
        { modal: true, detail: 'Long Horizon keeps your answer beside the model and effort it ran with. Skip finishes it without one. Settings can turn this question off.' }, 'Pass', 'Miss', 'Skip');
      if (a === 'Skip') this.gradeSkipped.add(task.id);
      return a === 'Skip' ? '' : a ? a.toLowerCase() : undefined;
    },

    // Says a task is finished. The grade is an offer: nothing waits for it, and closing the notice is an answer.
    finishedNote(id, text, verdict) {
      if (this.gradeSkipped.delete(id) || verdict || !this.canGrade()) return void this.info(text);
      Promise.resolve(this.info(text, 'Pass', 'Miss')).then((a) => (a ? this.gradeTask(id, { verdict: a.toLowerCase() }) : undefined)).catch(() => {});
    },

    // Only once the board has said that nobody chose: until its status is here, a pause someone set is not known.
    async horizonEnsureAuto() {
      const root = this.root(), now = this.horizonStatus;
      if (!root || !this.on() || !this.horizonOn() || this.horizonAutoAttempted.has(root) || now?.auto !== false || now.auto_explicit !== false) return;
      this.horizonAutoAttempted.add(root);
      const { ok, data } = await this.cliJson(['horizon', 'toggle', '--on', '--json'], { timeout: 15000, quiet: true });
      if (ok) this.horizonSet(data);
    },

    async horizonToggle(m = {}) {
      if (!this.horizonOn() || !this.awake()) return;
      const want = typeof m.on === 'boolean' ? m.on : (typeof m.enabled === 'boolean' ? m.enabled : undefined);
      const { ok, data, out } = await this.cliJson(['horizon', 'toggle', ...(want === true ? ['--on'] : want === false ? ['--off'] : []), '--json'], { timeout: 15000, quiet: true });
      if (!out.ok) return void this.err('could not toggle Long Horizon. ' + (out.error || ''));
      if (ok) this.horizonSet(data);
      await this.changed();
    },

    async horizonInsights(m = {}, w) {
      if (!this.horizonOn() || !this.awake()) return;
      if (this.canGrade()) await this.runQuiet(['horizon', 'checks', '--json'], 20000).catch(() => {});
      const data = await this.postCli(w, 'longHorizonInsights', ['horizon', 'insights', ...(m.allProjects === true ? ['--all-projects'] : []), '--json'], (d, o) => (d ? { ok: true, data: d } : { ok: false, error: o.ok ? 'Invalid Long Horizon insights response.' : o.error || 'Could not load Long Horizon insights.' }), { timeout: 20000 });
      if (data?.status) this.horizonSet(data.status);
    },

    async horizonBackfill(m = {}, w) {
      if (!this.horizonOn() || !this.awake()) return;
      const r = await this.postCli(w, 'longHorizonBackfilled', ['horizon', 'backfill', '--json'], (d, o) => (d ? { ok: true, report: d } : { ok: false, error: o.ok ? 'Invalid backfill response.' : o.error || 'Backfill failed.' }), { timeout: 30000 });
      if (r) await this.horizonInsights({ allProjects: m.allProjects === true }, w);
    },

    async horizonRecord(id, raw, prompt) {
      if (!this.horizonOn() || !id || !isObj(raw) || !prompt) return;
      const encoded = JSON.stringify(raw);
      if (Buffer.byteLength(encoded, 'utf8') > LIM.horizonJson) return void this.err('the Long Horizon record exceeded the maximum payload size and was not kept.');
      const out = await this.withFile('horizon-prompt', prompt, (f) => this.runQuiet(['horizon', 'attach', String(id), '--prompt-file', f, '--raw-json', encoded], 15000));
      if (!out.ok) this.err('the Long Horizon record was not kept. ' + (out.error || ''));
    },

    speechOptions() { return speech.speechSettings(this.speechReader()); },
    speechFile() { const s = this.context.globalStorageUri?.fsPath; return s ? path.join(s, 'speech-programs.json') : ''; },
    speechFolder() { const s = this.context.globalStorageUri?.fsPath; return s ? path.join(s, 'speech') : ''; },
    oldSpeech() { const s = vscode.workspace.getConfiguration('entomatica.speech'); return speech.keptValues(Object.fromEntries(Object.keys(speech.KEPT).map((k) => [k, ((s.inspect && s.inspect(k)) || {}).globalValue]))); },

    speechReader() {
      const s = vscode.workspace.getConfiguration('entomatica.speech'), file = this.speechFile();
      let kept;
      if (file) {
        let st; try { st = fs.statSync(file); } catch { st = undefined; }
        const c = this.speechKeepCache;
        if (st && st.isFile() && c && c.file === file && c.mtimeMs === st.mtimeMs && c.size === st.size) kept = c.kept;
        else if (st && st.isFile()) {
          kept = speech.readKept(file);
          this.speechKeepCache = kept ? { file, mtimeMs: st.mtimeMs, size: st.size, kept } : undefined;
        } else { this.speechKeepCache = undefined; }
      }
      const vals = kept || this.oldSpeech();
      return (k, fb) => (Object.hasOwn(speech.KEPT, k) ? (Object.hasOwn(vals, k) ? vals[k] : fb) : s.get(k, fb));
    },

    async saveSpeech(values) {
      const kept = speech.keptValues(values);
      if (Object.keys(kept).length) {
        const file = this.speechFile();
        if (!file) throw new Error('This editor gives Entomatica no folder to keep the setup in');
        let existing;
        try { const parsed = parseJson(await fs.promises.readFile(file, 'utf8'), undefined); if (parsed !== undefined) existing = speech.keptValues(parsed); } catch { /* absent */ }
        await writeJsonAtomicAsync(file, speech.keptValues({ ...(existing || this.oldSpeech()), ...kept }), 2, { mode: 0o600 });
        this.speechKeepCache = undefined;
      }
      const s = vscode.workspace.getConfiguration('entomatica.speech');
      for (const k of ['language', 'silenceSeconds', 'provider']) if (Object.hasOwn(values, k)) await s.update(k, values[k], vscode.ConfigurationTarget.Global);
    },

    dictate(w, target) {
      if (typeof target !== 'string' || !speech.TARGET.test(target)) return undefined;
      return this.dictation ? (this.dictation.state === 'recording' ? this.stopDictation() : undefined) : this.startDictation({ owner: w, target });
    },

    startDictation(who) {
      if (this.dictation) return undefined;
      const opts = this.speechOptions(), problem = speech.setupProblem(opts);
      if (problem) { this.paintDictation(); return this.setUpDictation(opts.provider === 'off' ? '' : problem, who.owner); }
      const tempRoot = this.speechFolder();
      if (!tempRoot) { this.paintDictation(); return this.err('Dictate has no private folder for its audio in this editor.'); }
      const run = { ...who, state: 'starting', ended: '' };
      this.dictation = run; this.paintDictation();
      const setSt = (st) => { if (this.dictation === run && run.state !== 'cancelling') { run.state = st; this.paintDictation(); } };
      try {
        run.handle = speech.record(opts, {
          recording: () => setSt('recording'), transcribing: () => setSt('stopping'),
          text: (text, took) => {
            if (took) this.channel('timing', 'Entomatica timings').appendLine(timings.formatTimingLine('dictate', undefined, took.waited, `after ${took.seconds.toFixed(1)} s of audio`));
            if (this.dictation !== run || run.state === 'cancelling' || typeof text !== 'string') return;
            const words = text.replace(/[\u0000-\u001f\u007f-\u009f]+/g, ' ').trim();
            if (!words) return;
            if (run.terminal) { if ((vscode.window.terminals || []).includes(run.terminal)) run.terminal.sendText(' ' + words, false); return; }
            run.ended = 'done';
            if ([...this.sinks].some((s) => s.webview === run.owner)) run.owner.postMessage({ type: 'dictated', target: run.target, text: words });
          },
          error: (text) => { run.ended = 'failed'; this.err(text); },
        }, this.speechRecorder ? { recorder: this.speechRecorder, tempRoot } : { recorders: speech.recordersFor(this.folder), tempRoot });
      } catch (e) { this.dictation = undefined; this.paintDictation(); return this.err('Dictate could not start: ' + reason(e)); }
      run.closed = run.handle.closed.then(() => { if (this.dictation === run) this.dictation = undefined; this.paintDictation(undefined, run); });
      return undefined;
    },

    stopDictation() { const r = this.dictation; if (!r || !r.handle) return undefined; if (r.state === 'starting') return this.cancelDictation(); if (r.state === 'recording') r.handle.stop(); return r.closed; },
    cancelDictation() { const r = this.dictation; if (!r || !r.handle) return Promise.resolve(); if (r.state !== 'cancelling') { r.state = 'cancelling'; r.ended = 'cancelled'; r.handle.cancel(); this.paintDictation(); } return r.closed; },

    paintDictation(only, ended) {
      const run = this.dictation, state = run ? (run.state === 'cancelling' ? 'stopping' : run.state) : '';
      for (const s of this.sinks) {
        if (only && s.webview !== only) continue;
        const mine = !!run && run.owner === s.webview, end = ended && ended.owner === s.webview ? { target: ended.target, ended: ended.ended || 'done' } : {};
        s.webview.postMessage({ type: 'dictating', state, target: mine ? run.target : '', elsewhere: !!run && !mine, ...end });
      }
      if (!!run !== !!this.dictatingShown) { this.dictatingShown = !!run; vscode.commands.executeCommand('setContext', 'entomatica.dictating', !!run); }
      if (!run) { if (this.dictationItem) this.dictationItem.hide(); return; }
      if (!this.dictationItem) this.dictationItem = vscode.window.createStatusBarItem(vscode.StatusBarAlignment.Left, 1000);
      Object.assign(this.dictationItem, {
        text: { starting: '$(mic) Starting the microphone\u2026', recording: '$(mic-filled) Dictating: click to stop', stopping: '$(loading~spin) Finishing dictation\u2026' }[state] || '$(mic) Dictate',
        tooltip: `Entomatica is recording your microphone for ${run.terminal ? 'the terminal' : 'the box you chose'}. Click to stop and keep the words${run.terminal ? ', or press F8 in the terminal' : ''}. Cancel Dictation in the Command Palette drops them.`,
        command: 'entomatica.stopDictation',
      });
      this.dictationItem.show();
    },

    async setUpDictation(problem = '', page) {
      const m = this.speechSetup.message(problem ? `Dictate cannot record yet: ${problem}.` : '');
      if (page) return void page.postMessage(m);
      await vscode.commands.executeCommand(VIEW + '.focus');
      const open = [...this.sinks].find((s) => s.kind === 'sidebar') || [...this.sinks][0];
      this.hand(m, open ? [open] : []);
    },

    speechSettingsFile() { return this.context.globalStorageUri?.fsPath ? speech.defaultSettingsFile(this.context.globalStorageUri.fsPath) : ''; },

    async readEntomaticalSpeechFile(file = this.speechSettingsFile()) {
      return speech.entomaticalSpeech(speech.readJsonc(await fs.promises.readFile(file, 'utf8')));
    },

    async hasEntomaticalSpeech() {
      try { return !!(await this.readEntomaticalSpeechFile()).values.provider; } catch { return false; }
    },

    async copySpeechSetup() {
      const file = this.speechSettingsFile();
      let found;
      try { found = await this.readEntomaticalSpeechFile(file); }
      catch (e) { return this.warn(`VS Code's settings could not be read from ${file || 'its folder'} (${reason(e)}). Choose a setup, or name your own program, in Set Up Dictate.`); }
      const keys = Object.keys(found.values);
      if (!keys.length) return this.warn(`no speech settings of Entomatical that Entomatica can use were found in ${file}.${found.notes.length ? ' ' + found.notes.join(' ') : ''}`);
      const lines = keys.map((k) => `${k}: ${typeof found.values[k] === 'string' ? found.values[k] : JSON.stringify(found.values[k])}${/Path$/.test(k) && !(path.isAbsolute(found.values[k]) && fs.existsSync(found.values[k])) ? '   (not found there)' : ''}`);
      const detail = [`Found in ${file}:`, '', ...lines, ...(found.notes.length ? ['', ...found.notes] : []), '', 'They are saved as Entomatica\u2019s own setup. Entomatical\u2019s settings are not changed, and the programs and models stay where they are.'].join('\n');
      if (!(await this.confirmModal('Copy your Dictate setup from Entomatical?', detail, 'Copy these settings', 'info'))) return undefined;
      try { await this.saveSpeech(found.values); } catch (e) { return this.err('the setup could not be saved. ' + reason(e)); }
      const problem = speech.setupProblem(this.speechOptions());
      return problem ? this.warn(`copied, but Dictate cannot record yet: ${problem}. Choose a setup, or name your own program, in Set Up Dictate.`) : this.info('copied. Press Dictate to record.');
    },

    async dictateTerminal() {
      if (this.dictation) return this.dictation.state === 'recording' ? this.stopDictation() : undefined;
      const terminal = vscode.window.activeTerminal;
      if (!terminal) return this.info('open a terminal and click in it, then press F8 or run Dictate into the Terminal.');
      const memo = this.context.globalState;
      if (memo && !memo.get(SKIP_SHELL_ASKED)) {
        const cfg = vscode.workspace.getConfiguration('terminal.integrated'), own = (cfg.inspect('commandsToSkipShell') || {}).globalValue, list = Array.isArray(own) ? own : [];
        if (!list.includes(DICTATE_TERMINAL)) {
          await memo.update(SKIP_SHELL_ASKED, true);
          const ok = await this.confirmModal('Let F8 reach Dictate in a terminal?', [`A terminal sends F8 to its program. To have F8 start and stop Dictate there, ${DICTATE_TERMINAL} is added to Terminal \u203a Integrated: Commands To Skip Shell in your user settings. Asked only this once.`, `To undo it, take ${DICTATE_TERMINAL} out of that setting. Without it, run Dictate into the Terminal from the Command Palette.`], 'Add it', 'info');
          if (ok) {
            if (cfg.get('sendKeybindingsToShell', false)) this.warn('Terminal \u203a Integrated: Send Keybindings To Shell is on, so F8 still goes to the terminal\u2019s program. Turn it off to use F8 for Dictate.');
            else if (!list.includes('-' + DICTATE_TERMINAL)) await cfg.update('commandsToSkipShell', [...list, DICTATE_TERMINAL], vscode.ConfigurationTarget.Global);
          }
        }
      }
      return this.dictation ? undefined : this.startDictation({ terminal });
    },
  };
}

module.exports = { createHorizonSpeechMethods };
