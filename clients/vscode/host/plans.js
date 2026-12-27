'use strict';
// Plans (pick, preview, approve/run, presets), capability profiles editor, agent chat,
// and external workspace integrations (Obsidian, Asana, Issues, Vault).
//
// Extracted from clients/vscode/extension.js (GPL-3.0-only).

const crypto = require('crypto');
const fs = require('fs');
const path = require('path');
const { isObj, parseJson, reason } = require('../host-util.js');
const {
  CHAT_THROTTLE_MS, LIM, PLAN_DOCS, PLAN_EXAMPLE, PRESET_BAD_KEYS, PROVIDERS, RE, VER,
  idValidator, normalizePlanPresets, planSetup, positive, validNonFlag, validProfileName,
} = require('./helpers.js');

function createPlansMethods(rt) {
  const { vscode } = rt;

  const intOut = (c, title, text) => { const o = c.channel('int:' + title, title); o.clear(); o.appendLine(text); o.show(true); };
  const INTEGRATIONS = {
    obsidianContext: {
      label: 'Obsidian context', fn: 'obsidianContext',
      steps: (root) => [
        { key: 'action', pick: [{ label: 'link', description: 'Link an existing Obsidian note to a task' }, { label: 'create', description: 'Create a new Obsidian note for a task' }, { label: 'unlink', description: 'Unlink an Obsidian note from a task' }], opts: { title: 'Obsidian context action' } },
        { key: 'id', opts: { prompt: 'Task ID', validateInput: idValidator } },
        { key: 'folder', when: (r) => r.action !== 'unlink', opts: { prompt: 'Obsidian vault folder (absolute path)', value: root } },
        { key: 'note', when: (r) => r.action === 'link', opts: { prompt: 'Note path inside the vault (relative path)' } },
        { key: 'title', when: (r) => r.action === 'create', opts: { prompt: 'Note title' } },
        { key: 'prompt', when: (r) => r.action === 'create', optional: true, keepRaw: true, omitEmpty: true, opts: { prompt: 'Initial prompt (optional)' }, map: (v) => (v.trim() ? v : undefined) },
        { key: 'writeBack', when: (r) => r.action !== 'unlink', pick: ['No', 'Yes'], opts: { title: 'Write task updates back to the note?' }, map: (v) => (v === 'Yes' ? true : undefined) },
      ],
      done: (_, res, a) => vscode.window.showInformationMessage(res.message || `Obsidian context ${a.action} complete for #${res.id}.`),
    },
    obsidianScan: {
      label: 'Obsidian scan', fn: 'obsidianScan',
      steps: (root) => [{ key: 'folder', opts: { prompt: 'Obsidian vault folder to scan (absolute path)', value: root } }],
      done: (c, res) => { intOut(c, 'Entomatica Obsidian', res.notes.map((n) => (typeof n === 'string' ? n : JSON.stringify(n))).join('\n')); vscode.window.showInformationMessage(`Found ${res.notes.length} note${res.notes.length === 1 ? '' : 's'} in Obsidian vault.`); },
    },
    asanaContext: {
      label: 'Asana context', fn: 'asanaContext',
      steps: [
        { key: 'action', pick: [{ label: 'link', description: 'Link an Asana task to a board task' }, { label: 'unlink', description: 'Unlink an Asana task from a board task' }], opts: { title: 'Asana context action' } },
        { key: 'id', opts: { prompt: 'Board task ID', validateInput: idValidator } },
        { key: 'task', when: (r) => r.action === 'link', opts: { prompt: 'Asana task GID' } },
        ...[['project', 'Asana project GID (optional)'], ['name', 'Display name (optional)'], ['url', 'Asana task URL (optional)']].map(([key, prompt]) => ({ key, when: (r) => r.action === 'link', optional: true, omitEmpty: true, opts: { prompt } })),
        { key: 'writeBack', when: (r) => r.action === 'link', pick: ['No', 'Yes'], opts: { title: 'Write task updates back to Asana?' }, map: (v) => (v === 'Yes' ? true : undefined) },
      ],
      done: (_, res, a) => vscode.window.showInformationMessage(res.message || `Asana context ${a.action} complete for #${res.id}.`),
    },
    asanaRefresh: {
      label: 'Asana refresh', fn: 'asanaRefresh',
      steps: [
        { key: 'action', pick: [{ label: 'workspaces', description: 'List Asana workspaces' }, { label: 'projects', description: 'List Asana projects in a workspace' }, { label: 'tasks', description: 'List open Asana tasks in a project' }], opts: { title: 'Refresh Asana' } },
        { key: 'workspace', when: (r) => r.action === 'projects', opts: { prompt: 'Asana workspace GID' } },
        { key: 'project', when: (r) => r.action === 'tasks', opts: { prompt: 'Asana project GID' } },
      ],
      done: (c, res, a) => { intOut(c, 'Entomatica Asana', JSON.stringify(res, null, 2)); vscode.window.showInformationMessage(`Asana ${a.action}: ${res.items.length} item${res.items.length === 1 ? '' : 's'}.`); },
    },
    issuesList: {
      label: 'Issues list', fn: 'issuesList',
      steps: [{ key: 'state', pick: ['open', 'closed', 'all'], opts: { title: 'Issue state' } }, { key: 'search', optional: true, omitEmpty: true, opts: { prompt: 'Search query (optional)' } }],
      done: (c, res, a) => { intOut(c, 'Entomatica Issues', JSON.stringify(res.issues, null, 2)); vscode.window.showInformationMessage(`Found ${res.issues.length} ${a.state} issue${res.issues.length === 1 ? '' : 's'}.`); },
    },
    vaultUpload: {
      label: 'Vault upload', fn: 'vaultUpload',
      steps: [{ key: 'id', opts: { prompt: 'Task ID to upload to encrypted vault', validateInput: idValidator } }],
      done: (_, res, a) => {
        if (res.cancelled) return;
        if (res.state === 'uploaded') vscode.window.showInformationMessage(`Uploaded task #${a.id} to encrypted vault.`);
        else vscode.window.showWarningMessage(`Entomatica: task #${a.id} was not uploaded to the encrypted vault. ${typeof res.why === 'string' && res.why ? res.why : 'The command did not say why.'}`);
      },
    },
  };

  return {
    async runIntegration(key) {
      if (!this.awake()) return undefined;
      const spec = INTEGRATIONS[key];
      const args = await this.runPrompts(typeof spec.steps === 'function' ? spec.steps(this.root() || '') : spec.steps);
      if (!args) return undefined;
      if (!args.writeBack) delete args.writeBack;
      if (!args.prompt) delete args.prompt;
      try {
        const res = await this.integrations[spec.fn](args);
        if (res) spec.done(this, res, args);
        return res;
      } catch (e) { vscode.window.showErrorMessage(`${spec.label} failed: ${reason(e)}`); return undefined; }
    },

    readChat(force = false) {
      if (!this.root() || !this.has('wave5')) return Promise.resolve();
      if (this.chatReading) return this.chatReading;
      if (!force && this.chatReadAt && Date.now() - this.chatReadAt < CHAT_THROTTLE_MS) return Promise.resolve();
      this.chatReadAt = Date.now();
      this.chatReading = (async () => {
        const { ok, data } = await this.cliJson(['chat', 'read', '--json'], { timeout: 15000, quiet: true, kind: 'array' });
        if (!ok || this.gone) return;
        const json = JSON.stringify(data);
        if (json === this.lastChatJson) return;
        this.lastChatJson = json;
        this.chatMessages = data;
        this.post({ type: 'chat', messages: data });
      })().finally(() => { this.chatReading = undefined; });
      return this.chatReading;
    },

    async loadProfileEditorState() {
      let [listOut, tplOut] = await Promise.all([this.runQuiet(['profiles', 'list', '--json', '--full'], 15000), this.runQuiet(['profiles', 'templates', '--json'], 15000)]);
      if (!listOut.ok && /unknown|unexpected|unrecognized/i.test(listOut.error || '')) listOut = await this.runQuiet(['profiles', 'list', '--json'], 15000);
      const errors = [];
      const parse = (out, what, check, fb) => {
        try { if (!out.ok) throw new Error(out.error); const f = JSON.parse(out.stdout || fb); if (!check(f)) throw new Error(fb === '[]' ? 'the command did not answer with a list' : 'the command did not say what it holds'); return f; }
        catch (e) { errors.push(`${what} could not be read: ${reason(e)}`); return undefined; }
      };
      const profiles = parse(listOut, 'The saved profiles', Array.isArray, '[]') || [], templates = parse(tplOut, 'The templates', Array.isArray, '[]') || [], full = [];
      const whole = async (row) => {
        if (!row || !validProfileName(row.name) || isObj(row.profile)) return row;
        const got = parse(await this.runQuiet(['profiles', 'show', row.name, '--json'], 15000), `The profile "${row.name}"`, (d) => isObj(d?.profile), '{}');
        return got ? { ...row, profile: got.profile, ...(isObj(got.attestations) ? { attestations: got.attestations } : {}) } : row;
      };
      for (let i = 0; i < profiles.length; i += 6) full.push(...(await Promise.all(profiles.slice(i, i + 6).map(whole))));
      return { profiles: full, templates, scopes: { personal: true, board: Boolean(this.root()) }, errors };
    },

    async handleProfileMessage(m, w) {
      const action = m.type.replace(/^profile/, '').toLowerCase(), requestId = m.requestId, scope = m.scope === 'board' ? 'board' : 'personal';
      // The page waits for an answer to each of these, so a refusal is one too.
      if (!this.guard(VER.wave5, 'Capability profiles')) return void w.postMessage({ type: 'profileEditorResult', action, requestId, error: this.refusal(VER.wave5) });
      try {
        let saved;
        if (action === 'save') {
          const res = await this.withFile('profile', JSON.stringify(m.profile || {}), (f) => this.runQuiet(['profiles', 'save', '--scope', scope, '--data-file', f, '--json'], 15000));
          if (!res.ok) throw new Error(res.error || 'Could not save capability profile.');
          saved = parseJson(res.stdout, {})?.profile;
        } else if (action !== 'load') {
          if (!validProfileName(m.name)) throw new Error('Invalid capability profile name.');
          const name = m.name.trim();
          let args;
          if (action === 'delete') {
            if (!(await this.confirmModal(`Delete ${scope} capability profile "${name}"?`, '', 'Delete'))) return void w.postMessage({ type: 'profileEditorResult', action: 'delete', requestId, cancelled: true });
            args = ['profiles', 'delete', name, '--scope', scope, '--json'];
          } else if (action === 'verify') {
            const prov = m.provider === undefined ? 'claude' : m.provider;
            if (typeof prov !== 'string' || !Object.hasOwn(PROVIDERS, prov)) throw new Error('Invalid provider.');
            args = ['profiles', 'verify', name, '--provider', prov, '--json'];
          } else if (action === 'apply') {
            const taskId = positive(Number(m.taskId));
            if (!taskId) throw new Error('Invalid task ID.');
            args = ['profiles', 'apply', String(taskId), name, '--json'];
          }
          if (args) { const res = await this.runQuiet(args, 15000); if (!res.ok) throw new Error(res.error || `Could not ${action} capability profile.`); }
        }
        w.postMessage({ type: 'profileEditorResult', action, requestId, state: await this.loadProfileEditorState(), saved, profile: m.name, provider: m.provider, taskId: m.taskId });
      } catch (e) { w.postMessage({ type: 'profileEditorResult', action, requestId, error: reason(e) }); }
    },

    async pickPlan(webview) {
      if (!this.guard(VER.wave5, 'Run a plan')) return undefined;
      const folder = path.join(this.root(), '.entomatica', 'plans');
      const out = await this.runQuiet(['plans', 'list', '--json'], 30000);
      const found = out.ok ? parseJson(out.stdout, undefined) : undefined;
      if (!Array.isArray(found)) return this.err(`the plans could not be listed. ${out.error || ''}`.trim());
      const items = found.filter((p) => p && RE.planRel.test(p.rel)).map((p) => ({ label: p.name || p.rel, description: p.rel, detail: p.error ? `Cannot run: ${p.error}` : p.about || '', plan: p }));
      if (!items.length) return this.noPlans();
      const pick = await vscode.window.showQuickPick(items, { title: 'Run a plan', placeHolder: 'Pick a plan. Its agent and settings come next.', matchOnDescription: true, matchOnDetail: true });
      if (!pick) return undefined;
      const { rel, error } = pick.plan, file = path.join(folder, ...rel.split('/'));
      const wrong = async (why) => { if ((await this.warn(`plan ${rel} cannot run. ${why}`, 'Open file')) === 'Open file') await vscode.window.showTextDocument(vscode.Uri.file(file)); };
      if (error) return wrong(error);
      let plan, hash;
      try {
        const st = await fs.promises.stat(file);
        if (st.size > 1024 * 1024) return wrong('Plan files must be 1 MiB or smaller.');
        const bytes = await fs.promises.readFile(file);
        hash = crypto.createHash('sha256').update(bytes).digest('hex');
        plan = JSON.parse(bytes.toString('utf8').replace(/^\uFEFF/, ''));
      } catch (e) { return wrong(reason(e)); }
      const opened = { file: rel, plan, hash, presets: normalizePlanPresets(this.context.globalState.get('planPresets', [])) };
      return webview ? webview.postMessage({ type: 'planSetupOpen', ...opened }) : this.pageDo('planSetup', opened);
    },

    async noPlans() {
      const answer = await this.info('this project has no plan yet. A plan is a JSON file in .entomatica/plans/shared that lists steps, each a task with a title and a goal.', 'Make an example', 'Open the docs');
      if (answer === 'Open the docs') return vscode.env.openExternal(vscode.Uri.parse(PLAN_DOCS));
      if (answer !== 'Make an example') return undefined;
      const out = await this.runQuiet(['plans', 'resolve-path', 'shared/example.plan.json'], 15000);
      try {
        if (!out.ok || !out.stdout.trim()) throw new Error(out.error || 'The command did not say where plans go.');
        const file = out.stdout.trim();
        await fs.promises.writeFile(file, JSON.stringify(PLAN_EXAMPLE, null, 2) + '\n', { flag: 'wx' });
        return await vscode.window.showTextDocument(vscode.Uri.file(file));
      } catch (e) { return this.err(`the example was not made. ${reason(e)}`); }
    },

    async planCommand(verb, file, setup) {
      const out = await this.withFile('plan-setup', JSON.stringify(setup), (at) => this.runQuiet(['plans', verb, file, '--setup-file', at, '--json'], 30000));
      if (out.ok || !/Unknown option --setup-file/.test(out.error)) return out;
      return { ...out, error: `Run a plan needs a newer entomatica command than ${this.command}. Install the current one: this window starts using it by itself.` };
    },

    validPlanFile(raw) {
      if (!validNonFlag(raw)) return '';
      const file = raw.trim();
      return RE.planRel.test(file) && !file.includes('..') ? file : '';
    },

    async runPlan(m) {
      const no = (text) => { vscode.window.showErrorMessage(text); return false; };
      const file = this.validPlanFile(m.file);
      if (!file) return no('Invalid plan file path.');
      const { setup, error } = planSetup(m);
      if (error) return no(error);
      if (m.digest !== undefined && m.digest !== null && m.digest !== '' && (typeof m.digest !== 'string' || !RE.planDigest.test(m.digest))) return no('Invalid plan approval digest.');
      if (!(await this.confirmModal(`Add the tasks of plan "${file}" to Queued?`, 'A copy of the plan as it is now is kept with them. Nothing is started.', 'Run plan'))) return undefined;
      const app = await this.planCommand('approve', file, setup);
      if (!app.ok) return no(`Entomatica: plan "${file}" was not run, and nothing was queued. ${app.error}`);
      let made;
      try { made = JSON.parse(app.stdout || '{}'); } catch (e) { return no(`Entomatica: approving plan "${file}" gave invalid JSON, so nothing was queued. ${reason(e)}`); }
      if (m.digest && made.digest !== m.digest) return no(`Entomatica: plan "${file}" has changed since its preview, or its values have, so nothing was queued. Preview it again, then Run plan.`);
      if (m.hash && made.plan_hash !== m.hash) return no(`Entomatica: plan "${file}" has changed since you opened it, so nothing was queued. Open it again from Run a plan\u2026`);
      if (!validNonFlag(made.snapshot)) return no(`Entomatica: approving plan "${file}" did not say where its copy is, so nothing was queued.`);
      const ran = Array.isArray(made.ran) ? made.ran.filter(Number.isInteger) : [];
      if (ran.length && !(await this.confirmModal(`Plan "${file}" was run before. Add its tasks a second time?`, `Its last run is ${ran.map((n) => `#${n}`).join(', ')} on the board.`, 'Run again'))) return undefined;
      const launched = await this.runQuiet(['plans', 'run', made.snapshot.trim(), ...(ran.length ? ['--again'] : []), '--json'], 30000);
      if (!launched.ok) return no(`Entomatica: plan "${file}" was not run. ${launched.error}`);
      let count = 0;
      try { count = Object.keys(JSON.parse(launched.stdout).created).length; } catch { /* said without a number */ }
      this.info(`${count === 1 ? 'the task' : count ? `the ${count} tasks` : 'the tasks'} of plan "${file}" ${count === 1 ? 'is' : 'are'} in Queued. Nothing was started.`);
      return true;
    },

    async handlePlanMessage(m, w) {
      const said = (preview, error) => void w.postMessage({ type: 'planPreviewResult', preview, error, file: m.file });
      if (!this.guard(VER.wave5, 'Run a plan')) {
        if (m.type === 'planPreview') said(null, this.refusal(VER.wave5));
        if (m.type === 'planRun') w.postMessage({ type: 'planRunResult', ok: false, error: this.refusal(VER.wave5), file: m.file });
        return;
      }
      if (m.type === 'planPreview') {
        const file = this.validPlanFile(m.file);
        if (!file) return said(null, 'Invalid plan file path.');
        const { setup, error } = planSetup(m);
        if (error) return said(null, error);
        const res = await this.planCommand('preview', file, setup).catch((e) => ({ ok: false, error: reason(e) }));
        if (!res.ok) return said(null, res.error || 'Plan preview failed.');
        let preview;
        try { preview = JSON.parse(res.stdout || '{}'); } catch (e) { return said(null, reason(e)); }
        if (m.hash && preview.plan_hash !== m.hash) return said(null, 'The plan\u2019s file was changed while this window was open. Open it again from Run a plan\u2026');
        return said(preview, null);
      }
      if (m.type === 'planRun') {
        const ran = await this.runPlan(m).catch((e) => { this.err(reason(e)); return false; });
        return void w.postMessage({ type: 'planRunResult', ok: ran === true, ...(ran === undefined ? { cancelled: true } : {}), file: m.file });
      }
      const presets = normalizePlanPresets(this.context.globalState.get('planPresets', [])), rawName = typeof m.name === 'string' ? m.name.trim() : '', rawId = typeof m.id === 'string' ? m.id.trim() : '';
      if ((rawName && PRESET_BAD_KEYS.has(rawName)) || (rawId && PRESET_BAD_KEYS.has(rawId))) return void w.postMessage({ type: 'planPresets', presets });
      if (m.type === 'planPresetSave') {
        if (!rawName || rawName.length > 120) return void w.postMessage({ type: 'planPresets', presets });
        const id = rawId || rawName, settings = isObj(m.settings) ? m.settings : (isObj(m.preset) ? m.preset : {}), idx = presets.findIndex((p) => p.id === id || p.name === rawName);
        if (idx < 0 && presets.length >= LIM.planPresets) { this.warn(`At most ${LIM.planPresets} plan presets can be saved.`); return void w.postMessage({ type: 'planPresets', presets }); }
        const candidate = presets.slice();
        if (idx >= 0) candidate[idx] = { id, name: rawName, settings }; else candidate.push({ id, name: rawName, settings });
        if (Buffer.byteLength(JSON.stringify(candidate), 'utf8') > LIM.planPresetsBytes) { this.warn('Plan presets exceed the 64 KiB storage limit.'); return void w.postMessage({ type: 'planPresets', presets }); }
        presets.splice(0, presets.length, ...candidate);
      } else if (rawId || rawName) presets.splice(0, presets.length, ...presets.filter((p) => (rawId ? p.id !== rawId : p.name !== rawName)));
      await this.context.globalState.update('planPresets', presets);
      for (const to of new Set([w, ...[...this.sinks].map((s) => s.webview)])) to.postMessage({ type: 'planPresets', presets });
    },
  };
}

module.exports = { createPlansMethods };
