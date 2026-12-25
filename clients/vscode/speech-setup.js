'use strict';
// Dictate's setup, the editor's half: what the setup screen of the board page (media/board/speech-setup.js)
// is told, and what its buttons do. It is offered once in a profile where Dictate is not set up, and
// opened by Dictate, or Set Up Dictate, after that. Looking at this computer starts when the screen
// opens. Downloading starts only from its button, and goes on if the page is closed. A setup is saved
// (saveSpeech in extension.js) only after the program has run once with it. New to this project. This file is GPLv3, as the rest
// of the sidebar.
const path = require('path');
const installer = require('./speech-install.js');
const speech = require('./speech.js');
const { hasWhisperHeader, hasParakeetHeader } = require('./speech-wizard.js');

const ANSWERED = 'speechSetupAnswered'; // globalState: the first-run offer was answered, in this profile
const text = (value) => (typeof value === 'string' && value.length <= 4000 ? value.trim() : '');
// Arguments as one line that splitCommand takes apart again: it knows both quotes and no escapes.
const joined = (args) => args.map((arg) => (arg && !/[\s"']/.test(arg) ? arg : arg.includes('"') ? `'${arg}'` : `"${arg}"`)).join(' ');

// `client` is the sidebar (extension.js). `parts` stands in for the installer and the check in a test.
function createSpeechSetup({ vscode, client, splitCommand, parts = {} }) {
  const { install, readSystem, check } = { install: installer.install, readSystem: installer.readSystem, check: speech.check, ...parts };
  const memo = client.context.globalState;
  const problem = () => speech.setupProblem(client.speechOptions());
  // What every open setup screen shows. `stage`: choose, installing, checking, done.
  let view = { stage: 'choose', error: '', folder: '' };
  let system, offered = false, running, told = 0;

  const post = (more = {}) => client.post({ type: 'speechSetup', ...view, ...more });
  const show = (change) => {
    view = { ...view, ...change };
    post();
  };

  // The setups for this computer, with what each still has to download into the folder shown.
  async function choices(folder) {
    const have = await installer.installedIn(folder);
    return installer.setupsFor(system, client.speechOptions().language).map((setup) => {
      const { files, download, room } = installer.needs(setup, have);
      return { id: setup.id, name: setup.name, about: setup.about, recommended: setup.recommended, why: setup.why, files, download, room };
    });
  }
  async function look(folder) {
    if (!system) system = await readSystem();
    const at = folder || view.folder || (await installer.knownFolder());
    const [setups, free] = await Promise.all([choices(at), installer.freeSpace(at)]);
    const own = client.speechOptions();
    show({
      ready: true, folder: at, setups, free,
      computer: installer.describeSystem(system), note: system.gpuNote,
      now: own.provider !== 'off' && !problem() ? speech.ENGINES[own.provider] : '',
      own: view.own || (own.provider === 'custom' ? { program: own.executable, model: own.modelPath, args: joined(own.args) } : { program: '', model: '', args: '{audio}' }),
      entomatical: await client.hasEntomaticalSpeech(),
    });
  }

  // Check a setup by running it once, and only then save it.
  async function finish(values, signal) {
    show({ stage: 'checking', error: '', progress: undefined });
    const kept = client.speechReader();
    const options = speech.speechSettings((key, fallback) => (key in values ? values[key] : kept(key, fallback)));
    const { took, writing } = await check(options, client.speechFolder(), signal);
    await client.saveSpeech(values);
    await memo.update(ANSWERED, true);
    show({ stage: 'done', took, writing, engine: speech.ENGINES[options.provider], error: '' });
  }

  // One piece of work at a time; Cancel, or the sidebar closing, ends it.
  async function work(step) {
    if (running) return;
    const controller = (running = new AbortController());
    try {
      await step(controller.signal);
    } catch (error) {
      const cancelled = controller.signal.aborted;
      show({ stage: 'choose', progress: undefined, error: cancelled ? '' : `${error && error.message ? error.message : error}`.replace(/\.?$/, '.') });
      await look().catch(() => {});
    } finally {
      running = undefined;
    }
  }
  const progress = (now) => {
    if (Date.now() - told < 250 && now.got < now.total) return;
    told = Date.now();
    show({ progress: now });
  };
  const folderProblem = (folder) => (!folder ? 'Choose a folder.' : path.isAbsolute(folder) ? '' : 'The folder must be a full path.');

  function start(id, folder) {
    const wrong = folderProblem(folder);
    if (wrong) return show({ error: wrong });
    return work(async (signal) => {
      if (!system) system = await readSystem();
      const setup = installer.setupsFor(system, client.speechOptions().language).find((one) => one.id === id);
      if (!setup) throw new Error('This computer cannot run that choice');
      show({ stage: 'installing', error: '', folder, progress: { what: 'Starting', got: 0, total: 0 } });
      await finish(await install(setup, { folder, signal, onProgress: progress, system }), signal);
    });
  }

  // A model or program of your own. A Whisper or Parakeet model file is known by its header and runs in
  // the official program, downloaded if it is not here; anything else runs in the program you name.
  function useOwn(given, folder) {
    const own = { program: text(given.program), model: text(given.model), args: text(given.args) };
    show({ own, error: '' });
    const provider = own.model && hasParakeetHeader(own.model) ? 'parakeet' : own.model && hasWhisperHeader(own.model) ? 'local' : '';
    if (!own.program && !provider) return show({ error: own.model ? 'That is not a Whisper or Parakeet model file (ggml-*.bin), so name the program that runs it too.' : 'Choose a model file, a program, or both.' });
    return work(async (signal) => {
      if (own.program && provider && /^(whisper|parakeet)-cli(\.exe)?$/i.test(path.basename(own.program))) {
        // A parakeet-cli of your own may use the graphics card, whatever an earlier setup of ours needed.
        return finish(provider === 'parakeet' ? { provider, parakeetPath: own.program, parakeetModelPath: own.model, parakeetUseGpu: true, parakeetThreads: 4 }
          : { provider, whisperPath: own.program, modelPath: own.model }, signal);
      }
      if (own.program) {
        // The line as it was shown is the arguments as they are kept, whatever quotes they hold.
        const now = client.speechOptions(), same = now.provider === 'custom' && own.args === joined(now.args);
        return finish({ provider: 'custom', customPath: own.program, customModelPath: own.model, customArgs: same ? now.args : splitCommand(own.args) }, signal);
      }
      const wrong = folderProblem(folder);
      if (wrong) throw new Error(wrong);
      if (!system) system = await readSystem();
      const best = installer.setupsFor(system, client.speechOptions().language)[0];
      if (!best) throw new Error('There is no official program to download for this computer, so name the program that runs it too');
      show({ stage: 'installing', folder, progress: { what: 'Starting', got: 0, total: 0 } });
      return finish(await install({ program: best.program }, { folder, signal, onProgress: progress, system, ownModel: { path: own.model, provider } }), signal);
    });
  }

  async function browse(what) {
    const folder = what === 'folder';
    const picked = await vscode.window.showOpenDialog({
      title: folder ? 'Where should Dictate\u2019s programs and models go?' : what === 'model' ? 'Your model file' : 'Your dictation program',
      canSelectFolders: folder, canSelectFiles: !folder, canSelectMany: false, openLabel: folder ? 'Install here' : 'Choose',
    });
    const file = picked && picked[0] && picked[0].fsPath;
    if (!file) return undefined;
    if (folder) return look(installer.folderIn(file));
    return show({ own: { ...view.own, [what]: file } });
  }

  // From the page: { do, ... }.
  async function handle(message) {
    switch (message.do) {
      case 'look':
        // Work under way is shown as it stands; a finished setup starts again from the choices.
        if (running) return post();
        view = { ...view, stage: 'choose', error: '' };
        return look();
      case 'folder':
        return running || folderProblem(text(message.folder)) ? undefined : look(text(message.folder));
      case 'browse':
        if (view.own) view.own = { ...view.own, ...(message.own && typeof message.own === 'object' ? { program: text(message.own.program), model: text(message.own.model), args: text(message.own.args) } : {}) };
        return ['folder', 'model', 'program'].includes(message.what) ? browse(message.what) : undefined;
      case 'install':
        return start(message.setup, text(message.folder));
      case 'own':
        return useOwn(message, text(message.folder));
      case 'cancel':
        if (running) running.abort();
        return undefined;
      case 'copy':
        await client.copySpeechSetup();
        if (!problem()) await memo.update(ANSWERED, true);
        return look();
      // No, or closed without an answer: not offered again. Dictate still opens it.
      case 'no':
        return memo.update(ANSWERED, true);
      default:
        return undefined;
    }
  }

  return {
    handle,
    // A page has just opened: offered to one page of the window, once in a profile.
    offer(webview) {
      if (offered || memo.get(ANSWERED) || !problem()) return;
      offered = true;
      webview.postMessage({ type: 'speechSetup', open: true, first: true, ...view });
    },
    // Dictate was pressed with nothing set up, or Set Up Dictate was run.
    message: (why = '') => ({ type: 'speechSetup', open: true, first: false, why, ...view }),
    dispose() {
      if (running) running.abort();
    },
  };
}

module.exports = { createSpeechSetup, ANSWERED };
