'use strict';
// Dictate's setup (editor half): feeds media/board/speech-setup.js and runs its actions. Offered
// once per profile where Dictate is unconfigured; downloads on click; saves only after check(). GPLv3.
const path = require('path');
const { isUncPath, reason } = require('./host-util');
const speech = require('./speech.js');
const getInstaller = () => require('./speech-install.js');
const getSpeechWizard = () => require('./speech-wizard.js');

const ANSWERED = 'speechSetupAnswered';
const text = (v) => (typeof v === 'string' && v.length <= 4000 ? v.trim() : '');
const joined = (args) => args.map((a) => {
  if (a && !/[\s"']/.test(a)) return a;
  if (!a) return '""';
  if (a.includes('"') && !a.includes("'")) return `'${a}'`;
  return `"${a.replace(/\\(?="|$)/g, '\\\\').replace(/"/g, '\\"')}"`;
}).join(' ');
const folderProblem = (f) => (!f ? 'Choose a folder.' : isUncPath(f) ? 'The folder cannot be a network (UNC) path.' : path.isAbsolute(f) ? '' : 'The folder must be a full path.');
const cleanOwn = (g) => ({ program: text(g.program), model: text(g.model), args: text(g.args) });

function createSpeechSetup({ vscode, client, splitCommand, parts = {} }) {
  const install = (...a) => (parts.install || getInstaller().install)(...a);
  const readSystem = (...a) => (parts.readSystem || getInstaller().readSystem)(...a);
  const check = parts.check || speech.check;
  const memo = client.context.globalState, problem = () => speech.setupProblem(client.speechOptions());
  let view = { stage: 'choose', error: '', folder: '' }, system, offered = false, running, told = 0, looks = 0;

  const post = (more = {}) => client.post({ type: 'speechSetup', ...view, ...more });
  const show = (change) => { view = { ...view, ...change }; post(); };
  const ensureSystem = async () => (system || (system = await readSystem()));
  const onProgress = (now) => { if (Date.now() - told >= 250 || now.what !== view.progress?.what || now.got >= now.total) { told = Date.now(); show({ progress: now }); } };

  // Only the newest look is shown, and none that an install or a check has overtaken.
  async function look(folder) {
    const turn = ++looks, installer = getInstaller();
    await ensureSystem();
    const at = folder || view.folder || (await installer.knownFolder());
    const [have, free, entomatical] = await Promise.all([installer.installedIn(at), installer.freeSpace(at), client.hasEntomaticalSpeech()]);
    if (turn !== looks) return;
    const setups = installer.setupsFor(system, client.speechOptions().language).map(({ id, name, about, recommended, why, program, model }) => ({ id, name, about, recommended, why, ...installer.needs({ program, model }, have) }));
    const own = client.speechOptions();
    const note = system.gpuNote || (system.platform === 'linux' && system.gpu && !setups.some((s) => s.id.endsWith('-card'))
      ? 'Official Linux downloads run on the processor only; to use this NVIDIA card, build whisper.cpp/parakeet-cli locally and choose "My own model or program".'
      : '');
    show({
      ready: true, folder: at, setups, free, entomatical, computer: installer.describeSystem(system), note,
      now: own.provider !== 'off' && !problem() ? speech.ENGINES[own.provider] : '',
      own: view.own || (own.provider === 'custom' ? { program: own.executable, model: own.modelPath, args: joined(own.args) } : { program: '', model: '', args: '{audio}' }),
    });
  }

  async function finish(values, signal) {
    show({ stage: 'checking', error: '', progress: undefined });
    const kept = client.speechReader(), options = speech.speechSettings((k, fb) => (k in values ? values[k] : kept(k, fb)));
    const { took, writing } = await check(options, client.speechFolder(), signal);
    await client.saveSpeech(values);
    await memo.update(ANSWERED, true);
    show({ stage: 'done', took, writing, engine: speech.ENGINES[options.provider], error: '' });
  }

  async function work(step) {
    if (running) return;
    const ctrl = (running = new AbortController());
    looks++;
    try { await step(ctrl.signal); } catch (err) {
      show({ stage: 'choose', progress: undefined, error: ctrl.signal.aborted ? '' : reason(err).replace(/\.?$/, '.') });
      await look().catch(() => {});
    } finally { running = undefined; }
  }

  function start(id, folder) {
    const wrong = folderProblem(folder);
    if (wrong) return show({ error: wrong });
    return work(async (signal) => {
      const sys = await ensureSystem(), setup = getInstaller().setupsFor(sys, client.speechOptions().language).find((s) => s.id === id);
      if (!setup) throw new Error('This computer cannot run that choice');
      show({ stage: 'installing', error: '', folder, progress: { what: 'Starting', got: 0, total: 0 } });
      await finish(await install(setup, { folder, signal, onProgress, system: sys }), signal);
    });
  }

  async function confirmCustomProgram(program, args, model) {
    if (vscode.workspace && vscode.workspace.isTrusted === false) {
      show({ error: 'Trust this workspace before running a custom dictation program.' });
      return false;
    }
    const warn = vscode.window && typeof vscode.window.showWarningMessage === 'function' ? vscode.window.showWarningMessage : null;
    if (!warn) {
      show({ error: 'Running a custom dictation program requires confirmation in VS Code.' });
      return false;
    }
    const detail = [
      `Program: ${program}`,
      `Arguments: ${args.length ? joined(args) : '(none)'}`,
      ...(model ? [`Model: ${model}`] : []),
      '',
      'Entomatica will run this program once now with 10 seconds of silence to verify it, then save it for Dictate.',
    ].join('\n');
    const yes = 'Run and verify';
    return (await warn.call(vscode.window, 'Run this dictation program?', { modal: true, detail }, yes)) === yes;
  }

  async function useOwn(given, folder) {
    const own = cleanOwn(given); show({ own, error: '' });
    if (isUncPath(own.program) || isUncPath(own.model)) {
      return show({ error: 'Network (UNC) paths cannot be used for Dictate programs or models.' });
    }
    const provider = own.model ? await getSpeechWizard().detectModelProviderAsync(own.model) : '';
    if (!own.program && !provider) return show({ error: own.model ? 'That is not a Whisper or Parakeet model file (ggml-*.bin), so name the program that runs it too.' : 'Choose a model file, a program, or both.' });
    return work(async (signal) => {
      if (own.program && provider && /^(whisper|parakeet)-cli(\.exe)?$/i.test(path.basename(own.program))) {
        const sys = provider === 'parakeet' ? await ensureSystem() : undefined;
        const useGpu = Boolean(sys && sys.platform !== 'linux' && sys.gpu && sys.gpu.memory >= 4 * 1024 * 1024 * 1024 * 0.95 && sys.gpu.driver >= 551);
        const values = provider === 'parakeet'
          ? { provider, parakeetPath: own.program, parakeetModelPath: own.model, parakeetUseGpu: useGpu, parakeetThreads: useGpu ? 4 : Math.max(1, Math.min(8, Math.floor((sys?.threads || 4) / 2))) }
          : { provider, whisperPath: own.program, modelPath: own.model };
        const previewArgs = provider === 'parakeet' ? ['-m', own.model, '-t', String(values.parakeetThreads), '-dev', '0', ...(useGpu ? [] : ['-ng']), '-otxt', '-of', '<temp>', '-f', '-'] : ['-m', own.model, '-l', client.speechOptions().language || 'en', '-nt', '-otxt', '-of', '<temp>', '-f', '-'];
        if (!(await confirmCustomProgram(own.program, previewArgs, own.model))) return;
        return finish(values, signal);
      }
      if (own.program) {
        const now = client.speechOptions(), same = now.provider === 'custom' && own.args === joined(now.args);
        const resolvedArgs = same ? now.args : splitCommand(own.args);
        if (!(await confirmCustomProgram(own.program, resolvedArgs, own.model))) return;
        return finish({ provider: 'custom', customPath: own.program, customModelPath: own.model, customArgs: resolvedArgs }, signal);
      }
      const wrong = folderProblem(folder);
      if (wrong) throw new Error(wrong);
      const sys = await ensureSystem(), best = getInstaller().setupsFor(sys, client.speechOptions().language)[0];
      if (!best) throw new Error('There is no official program to download for this computer, so name the program that runs it too');
      show({ stage: 'installing', folder, progress: { what: 'Starting', got: 0, total: 0 } });
      return finish(await install({ program: best.program }, { folder, signal, onProgress, system: sys, ownModel: { path: own.model, provider } }), signal);
    });
  }

  async function browse(what) {
    const isFolder = what === 'folder';
    const picked = await vscode.window.showOpenDialog({
      title: isFolder ? 'Where should Dictate\u2019s programs and models go?' : what === 'model' ? 'Your model file' : 'Your dictation program',
      canSelectFolders: isFolder, canSelectFiles: !isFolder, canSelectMany: false, openLabel: isFolder ? 'Install here' : 'Choose',
    });
    const file = picked?.[0]?.fsPath;
    if (!file) return undefined;
    return isFolder ? look(getInstaller().folderIn(file)) : show({ own: { ...view.own, [what]: file } });
  }

  const actions = {
    look: () => (running ? post() : ((view = { ...view, stage: 'choose', error: '' }), look())),
    folder: (m) => (running || folderProblem(text(m.folder)) ? undefined : look(text(m.folder))),
    browse: (m) => { if (view.own && m.own && typeof m.own === 'object') view.own = { ...view.own, ...cleanOwn(m.own) }; return ['folder', 'model', 'program'].includes(m.what) ? browse(m.what) : undefined; },
    install: (m) => start(m.setup, text(m.folder)),
    own: (m) => useOwn(m, text(m.folder)),
    cancel: () => { running?.abort(); },
    copy: async () => { await client.copySpeechSetup(); if (!problem()) await memo.update(ANSWERED, true); return look(); },
    no: () => memo.update(ANSWERED, true),
  };

  return {
    handle: async (m) => (m && typeof m.do === 'string' && Object.hasOwn(actions, m.do) ? actions[m.do](m) : undefined),
    offer(webview) { if (!offered && !memo.get(ANSWERED) && problem()) { offered = true; webview.postMessage({ type: 'speechSetup', open: true, first: true, ...view }); } },
    message: (why = '') => ({ type: 'speechSetup', open: true, first: false, why, ...view }),
    dispose() { running?.abort(); },
  };
}

module.exports = { createSpeechSetup, ANSWERED };
