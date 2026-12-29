'use strict';
// Webview HTML/CSP, sidebar & editor-tab attachment, sink flushing/greeting, look/themes,
// settings bridge, prefs sync, workspace source inspection, and clipboard helper.
//
// Extracted from clients/vscode/extension.js (adapted in parts from r-spring/entomatical,
// branch development/entomatica, revision 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee, GPL-3.0).
// Licensed GPL-3.0-only.

const fs = require('fs');
const os = require('os');
const path = require('path');
const { isObj, parseJson, reason, safeNonce } = require('../host-util.js');
const {
  ALL_SINK_TYPES, LAZY_JSON, LIM, PAGE, PARTS, PART_LIST_JSON, RE, SETTINGS_HERE,
  VIEW, WEBVIEW_ALLOWED_SETTINGS, WORKSPACES,
  exec, normalizePlanPresets, policyPrefArgs, sinkVisible, stable,
} = require('./helpers.js');

function createBoardHtmlMethods(rt) {
  const { vscode, cliPath } = rt;

  return {
    flushSink(webview) {
      for (const s of this.sinks) {
        if (s.webview !== webview || !s.dirty || !sinkVisible(s)) continue;
        if (!s.dirtyTypes || !s.dirtyTypes.size || s.greetedMode !== this.state?.mode) {
          s.dirty = false;
          s.dirtyTypes?.clear();
          this.greet(s.webview, true);
          continue;
        }
        const types = new Set(s.dirtyTypes);
        s.dirty = false;
        s.dirtyTypes.clear();
        this.sendSinkTypes(s, types);
      }
    },

    sendSinkTypes(sink, types, { greet = false, flush = false } = {}) {
      if (!this.state) return;
      const send = (m) => sink.webview.postMessage(m), want = (t) => types.has(t);
      if (want('state')) send({ type: 'state', state: this.state });
      if (greet) {
        send({ type: 'notifications', items: this.bell.list(), unread: this.bell.unreadCount() });
        send({ type: 'planPresets', presets: normalizePlanPresets(this.context.globalState.get('planPresets', [])) });
      }
      if (this.state.mode !== 'board' || !this.board) return;
      if (want('board')) send({ type: 'board', trusted: this.trusted, board: this.board });
      if (want('events') && this.events.length) send({ type: 'events', events: this.events });
      if (want('prStatus')) for (const known of this.prMessages()) send(known);
      if (want('prList')) send(this.prCache ? this.prListMessage() : { type: 'prConfig', refreshSeconds: this.prRefreshSeconds() });
      if (want('prefs')) send({ type: 'prefs', prefs: this.prefs });
      if (want('look')) send({ type: 'look', look: this.look || {} });
      if (want('accounts')) send({ type: 'accounts', accounts: this.accounts });
      for (const [k, v] of [['limits', this.limits], ['usage', this.usage], ['prompts', this.prompts], ['horizon', this.horizonStatus]]) if (want(k) && v) send({ type: k, [k]: v });
      if (want('chat') && this.chatMessages) send({ type: 'chat', messages: this.chatMessages });
      if (greet ? this.syncing : flush) send({ type: 'usageBusy', busy: this.syncing });
      if (want('models') && this.models) send(this.modelsMessage());
      if (want('screen')) for (const s of this.screens.values()) send(s);
      if (want('detail')) for (const d of this.details.values()) send(d);
      if (want('agents')) for (const [id, agents] of this.agents) send({ type: 'agents', id, reset: true, agents: [...agents.values()], gone: [] });
      if (want('swarm') && this.swarms?.size) for (const [id, swarm] of this.swarms) send({ type: 'swarm', id, swarm });
      if (want('processes')) this.sendProcesses(sink, sink.procs);
      if (want('finishing') && (!greet || flush || this.finishing.size)) send({ type: 'finishing', active: Object.fromEntries(this.finishing) });
      if (want('pendingFinishes') && (!greet || flush || this.pendingFinishes.size)) send({ type: 'pendingFinishes', active: this.pendingFinishesSnapshot() });
      if (want('finishLog')) for (const [id, log] of this.finishLogs.entries()) send({ type: 'finishLog', id, log });
      if (want('conflicts') && this.conflicts) send({ type: 'conflicts', conflicts: this.conflicts });
      if (want('addonSlots') && Array.isArray(this.addonSlots) && this.addonSlots.length) send({ type: 'addonSlots', slots: this.addonSlots });
    },

    greet(webview, flush = false) {
      let sink;
      for (const s of this.sinks) if (s.webview === webview) { s.dirty = false; s.dirtyTypes?.clear(); s.greetedMode = this.state?.mode; sink = s; }
      this.sendSinkTypes(sink || { webview, procs: [] }, ALL_SINK_TYPES, { greet: true, flush });
    },

    saveLook(look, from) {
      if (!isObj(look)) return;
      if (Buffer.byteLength(JSON.stringify(look)) > LIM.look) return void this.err('that look is larger than 512 KiB and was not saved.');
      this.lookWork = [{ look }];
      return this.showLook(look, from);
    },

    saveLookParts(m, from) {
      if (!this.has('lookParts')) return this.saveLook(m.look, from);
      const given = isObj(m.set) ? m.set : {};
      const set = Object.entries(given).filter(([id, v]) => PARTS.has(id) && (typeof v === 'boolean' || typeof v === 'string' || Number.isInteger(v)));
      const unset = (Array.isArray(m.unset) ? m.unset : []).filter((id) => PARTS.has(id));
      if (!set.length && !unset.length) return;
      this.lookWork.push({ set, unset });
      return this.showLook(m.look, from);
    },

    showLook(look, from) {
      if (this.takeLook(look)) for (const s of this.sinks) if (s.webview !== from) s.webview.postMessage({ type: 'look', look: this.look });
      if (!this.lookBusy) return this.writeLook();
    },

    takeLook(given) {
      const look = isObj(given) ? given : {};
      const nextStable = stable(look);
      if (this.look && nextStable === this.lookStable) return false;
      this.look = look;
      this.lookStable = nextStable;
      this.showParts();
      if (this.themes) this.themes.look(look);
      return true;
    },

    // The look as it is, read from the command when no board is open to have it.
    async readLook() {
      const cli = cliPath();
      if (!this.look && cli) { const out = await exec(cli, ['look']), read = out.ok ? parseJson(out.stdout, undefined) : undefined; if (read && !this.look) this.takeLook(read); }
      return this.look || {};
    },

    openThemeEditor() {
      if (!cliPath() || vscode.workspace.isTrusted === false) return vscode.window.showWarningMessage('The theme editor needs a trusted folder and the Entomatica command installed.');
      this.themes = this.themes || require('../theme-editor.js').createThemeEditor({ vscode, client: this });
      return this.themes.open();
    },

    async writeLook() {
      const cli = cliPath();
      this.lookBusy = true;
      try {
        while (cli && this.lookWork.length) {
          let item = this.lookWork.shift();
          if (!item.look && this.lookWork.length && !this.lookWork[0].look) {
            const setMap = new Map(item.set), unsetSet = new Set(item.unset);
            while (this.lookWork.length && !this.lookWork[0].look) {
              const next = this.lookWork.shift();
              for (const [id, v] of next.set) { unsetSet.delete(id); setMap.set(id, v); }
              for (const id of next.unset) { setMap.delete(id); unsetSet.add(id); }
            }
            item = { set: [...setMap.entries()], unset: [...unsetSet] };
          }
          const { look, set, unset } = item;
          const calls = look ? [() => this.withFile('look', JSON.stringify(look), (f) => exec(cli, ['look', '--set-file', f]))]
            : [set.length ? () => exec(cli, ['look', 'set', ...set.flatMap(([id, v]) => [id, String(v)])]) : null, unset.length ? () => exec(cli, ['look', 'unset', ...unset]) : null].filter(Boolean);
          let refused = false;
          for (const call of calls) { const out = await call().catch((e) => ({ ok: false, error: reason(e) })); if (!out.ok) { refused = true; this.err('the look was not saved. ' + out.error); } }
          if (this.lookWork.length || (look && !refused)) continue;
          const kept = await exec(cli, ['look']), now = kept.ok ? parseJson(kept.stdout, undefined) : undefined;
          if (now && !this.lookWork.length && this.takeLook(now)) this.post({ type: 'look', look: this.look });
        }
      } catch (e) { this.err('the look was not saved. ' + reason(e)); }
      finally { this.lookBusy = false; }
    },

    settingsMessage() {
      const config = vscode.workspace.getConfiguration('entomatica');
      const words = (text) => text.replace(/([a-z])([A-Z])/g, '$1 $2').replace(/^./, (c) => c.toUpperCase());
      const settings = Object.entries(SETTINGS_HERE).map(([key, about]) => {
        const name = key.slice('entomatica.'.length), parts = name.split('.').map(words), last = parts.pop(), seen = config.inspect ? config.inspect(name) : undefined;
        return {
          key, name: parts.length ? `${parts.join(' \u203a ')}: ${last}` : last, type: about.type,
          about: String(about.markdownDescription || about.description || '').replace(/[`*]|#(?=[\w.]+#)|(?<=[\w.])#/g, ''),
          value: config.get(name, about.default), own: !!seen && [seen.globalValue, seen.workspaceValue, seen.workspaceFolderValue].some((v) => v !== undefined),
          ...(!WEBVIEW_ALLOWED_SETTINGS.has(key) ? { readOnly: true } : {}),
          ...(about.enum ? { choices: about.enum.map((value, i) => [value, (about.enumItemLabels || [])[i] || value, false, (about.enumDescriptions || [])[i] || '']) } : {}),
          ...(about.minimum !== undefined ? { min: about.minimum } : {}), ...(about.maximum !== undefined ? { max: about.maximum } : {}),
        };
      });
      return { type: 'vscodeSettings', settings };
    },

    async setSetting(key, value) {
      const about = typeof key === 'string' && WEBVIEW_ALLOWED_SETTINGS.has(key) && Object.hasOwn(SETTINGS_HERE, key) ? SETTINGS_HERE[key] : undefined;
      if (!about) { this.post(this.settingsMessage()); return; }
      const strFits = (v) => typeof v === 'string' && v.length <= 512 && (!about.pattern || new RegExp(about.pattern).test(v));
      const fits = value === undefined || (about.enum ? about.enum.includes(value)
        : about.type === 'boolean' ? typeof value === 'boolean'
        : about.type === 'number' || about.type === 'integer' ? Number.isFinite(value) && (about.type !== 'integer' || Number.isInteger(value)) && value >= (about.minimum ?? -Infinity) && value <= (about.maximum ?? Infinity)
        : about.type === 'array' ? Array.isArray(value) && value.length <= 50 && value.every((v) => typeof v === 'string' && v.length <= 512) : strFits(value));
      if (fits) {
        const config = vscode.workspace.getConfiguration('entomatica'), name = key.slice('entomatica.'.length), seen = config.inspect(name) || {}, { Global, Workspace, WorkspaceFolder } = vscode.ConfigurationTarget;
        const has = [[WorkspaceFolder, seen.workspaceFolderValue], [Workspace, seen.workspaceValue], [Global, seen.globalValue]].filter(([, kept]) => kept !== undefined).map(([target]) => target);
        if (value === undefined) for (const target of has) await config.update(name, undefined, target);
        else await config.update(name, value, has[0] ?? Global);
      }
      this.post(this.settingsMessage());
    },

    savePref(key, value) {
      if (typeof key !== 'string' || !RE.pref.test(key)) return;
      const clear = value === null || value === undefined;
      if (!clear && (typeof value !== 'string' || Buffer.byteLength(value) > LIM.pref)) return;
      this.prefs_ = this.prefs_.then(async () => {
        const root = this.root(), cli = cliPath();
        if (!root || !cli || !this.on()) return;
        const out = clear ? await exec(cli, ['--project', root, 'pref', key, '--clear']) : await this.withFile('pref', value, (f) => exec(cli, ['--project', root, 'pref', key, '--value-file', f]));
        if (!out.ok) this.err('that was not remembered. ' + out.error);
        await this.changed();
      }).catch((e) => this.err('that was not remembered. ' + reason(e)));
      return this.prefs_;
    },

    syncPolicyPrefs() {
      const at = this.root();
      if (!at || !this.on() || !this.has('policy')) return Promise.resolve();
      if (!this.policySynced) this.policySynced = new Map();
      const pending = [];
      for (const item of policyPrefArgs(vscode.workspace.getConfiguration('entomatica'))) {
        const prev = this.policySynced.has(item.pref) ? this.policySynced.get(item.pref) : (typeof this.prefs[item.pref] === 'string' ? this.prefs[item.pref] : '');
        if (prev !== item.value) { this.policySynced.set(item.pref, item.value); pending.push(item); }
      }
      if (!pending.length) return Promise.resolve();
      const synced = this.policySynced;
      this.prefs_ = this.prefs_.then(async () => {
        for (const item of pending) {
          const cli = cliPath(), kept = !!cli && this.root() === at && this.on() && (await exec(cli, ['--project', at, ...item.args])).ok;
          // Not kept, as while the board is busy: it is sent again with the next change of settings or of what the board keeps.
          if (!kept && synced.get(item.pref) === item.value) synced.delete(item.pref);
        }
      }).catch(() => {});
      return this.prefs_;
    },

    async pageDo(what, value, needAwake = true) {
      if (needAwake && !this.awake()) return;
      await vscode.commands.executeCommand(VIEW + '.focus');
      this.hand({ type: 'do', what, value });
    },

    // Says something to the page once: one that is still loading hears it when it says it is ready.
    hand(message, sinks = [...this.sinks]) {
      if (!sinks.length) this.asked = message;
      for (const s of sinks) if (s.ready === false) s.held.push(message); else s.webview.postMessage(message);
    },

    focusBoard() { return this.pageDo('focus', undefined, false); },

    async exportTheme(name, text) {
      if (typeof text !== 'string' || Buffer.byteLength(text) > LIM.theme) return;
      const safe = String(name || '').replace(/[^\w .-]+/g, ' ').trim().slice(0, 60) || 'theme';
      const target = await vscode.window.showSaveDialog({ title: 'Export theme', defaultUri: vscode.Uri.file(path.join(this.root() || os.homedir(), safe + '.json')), filters: { 'Entomatica theme': ['json'] } });
      if (target) try { await vscode.workspace.fs.writeFile(target, Buffer.from(text, 'utf8')); } catch (e) { this.err('the theme was not exported. ' + reason(e)); }
    },

    async importTheme(w) {
      const picked = await vscode.window.showOpenDialog({ title: 'Import theme', canSelectMany: false, filters: { 'Entomatica theme': ['json'] } });
      if (!picked || !picked[0]) return;
      try {
        if ((await vscode.workspace.fs.stat(picked[0])).size > LIM.theme) throw new Error('Theme files must be 64 KiB or smaller.');
        w.postMessage({ type: 'importedTheme', text: Buffer.from(await vscode.workspace.fs.readFile(picked[0])).toString('utf8') });
      } catch (e) { w.postMessage({ type: 'importedTheme', error: reason(e) }); }
    },

    async workspaceSources(ws, w) {
      if (!WORKSPACES.includes(ws)) return;
      const folder = path.join(this.media().fsPath, 'board'), files = {};
      const pairs = [[ws + '.js', 'workspaces/' + ws + '.js'], [ws + '.css', 'workspaces/' + ws + '.css'], ['time.js', 'workspaces/time.js'], ['time.css', 'workspaces/time.css'], ['kit.js', 'workspaces/kit.js'], ['kit.css', 'workspaces/kit.css'], ['customize.js', 'workspaces/customize.js'], ['manifest.js', 'manifest.js'], ['Author guide', 'workspaces/GUIDE.md']];
      await Promise.all(pairs.map(async ([label, f]) => {
        try { files[label] = await fs.promises.readFile(path.join(folder, f), 'utf8'); } catch { /* absent */ }
      }));
      w.postMessage({ type: 'workspaceSources', workspace: ws, files });
    },

    async copyText(text) {
      if (typeof text !== 'string' || !text || text.length > 1 << 20) return;
      await vscode.env.clipboard.writeText(text);
      if (vscode.window.setStatusBarMessage) vscode.window.setStatusBarMessage(`Entomatica: copied ${text.length} character${text.length === 1 ? '' : 's'}`, 2000);
    },

    media() { return vscode.Uri.joinPath(this.context.extensionUri, 'media'); },

    html(webview, kind) {
      const file = (n) => webview.asWebviewUri(vscode.Uri.joinPath(this.media(), ...n.split('/'))), nonce = safeNonce();
      const styles = PAGE.coreStyles || PAGE.styles, scripts = PAGE.coreScripts || PAGE.scripts;
      return `<!DOCTYPE html>\n<html lang="en">\n<head>\n<meta charset="utf-8">\n<meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src ${webview.cspSource} 'nonce-${nonce}'; script-src 'nonce-${nonce}';">\n<meta name="viewport" content="width=device-width, initial-scale=1">\n${styles.map((n) => `<link rel="stylesheet" href="${file(n)}">`).join('\n')}\n<title>Entomatica</title>\n</head>\n<body data-view="${kind}">\n<script type="application/json" id="board-parts" nonce="${nonce}">${PART_LIST_JSON}</script>\n<script type="application/json" id="board-lazy" nonce="${nonce}">${LAZY_JSON}</script>\n${scripts.map((n) => `<script nonce="${nonce}" src="${file(n)}"></script>`).join('\n')}\n</body>\n</html>`;
    },

    attach(webview, visible, kind = 'sidebar') {
      webview.options = { enableScripts: true, localResourceRoots: [this.media()] };
      const sink = { webview, visible: typeof visible === 'function' ? visible : () => true, watch: [], detail: [], procs: [], kind: kind === 'editor' ? 'editor' : 'sidebar', offer: false, dirty: false, dirtyTypes: new Set(), greetedMode: undefined, ready: false, held: [] };
      this.sinks.add(sink);
      const l = webview.onDidReceiveMessage((m) => this.handle(m, webview).catch((e) => this.err(reason(e))));
      webview.html = this.html(webview, sink.kind);
      if (sinkVisible(sink)) this.seen();
      return () => {
        this.sinks.delete(sink);
        if (sink.offer) this.post({ type: 'peerDraft', available: false, from: sink.kind });
        this.cardTerminals.detach(webview);
        if (this.dictation && this.dictation.owner === webview) this.cancelDictation();
        l.dispose(); this.watch(); if (sink.agent) this.askAgents();
      };
    },

    showIn(view) {
      this.views.add(view); view.title = this.boardName();
      const detach = this.attach(view.webview, () => view.visible);
      view.onDidDispose(() => { this.views.delete(view); detach(); });
      view.onDidChangeVisibility(() => {
        this.watch();
        if (!view.visible) { if (this.dictation?.owner === view.webview) this.cancelDictation(); return; }
        this.flushSink(view.webview);
        if (!this.feed || !this.feed.greeted) this.refresh();
        this.seen();
      });
    },

    openDesk() {
      const root = this.root(), cli = cliPath();
      if (!root || !cli || vscode.workspace.isTrusted === false) return vscode.window.showWarningMessage('Open a trusted Entomatica project with the command installed.');
      if (this.desk && vscode.window.terminals.includes(this.desk) && this.desk.creationOptions.cwd === root) return this.desk.show();
      this.desk = this.openCliTerminal({ name: 'Entomatica \u00b7 Live board', args: ['watch'], location: vscode.TerminalLocation.Editor });
    },

    openPanel() {
      if (this.panel) return this.panel.reveal();
      const panel = vscode.window.createWebviewPanel('entomatica.boardTab', 'Entomatica', vscode.ViewColumn.Active, { enableScripts: true, retainContextWhenHidden: true, localResourceRoots: [this.media()] });
      const detach = this.attach(panel.webview, () => panel.visible, 'editor');
      panel.onDidChangeViewState(() => { this.watch(); if (panel.visible) { this.flushSink(panel.webview); this.seen(); } else if (this.dictation?.owner === panel.webview) this.cancelDictation(); });
      panel.onDidDispose(() => { detach(); this.panel = undefined; });
      this.panel = panel;
    },
  };
}

module.exports = { createBoardHtmlMethods };
