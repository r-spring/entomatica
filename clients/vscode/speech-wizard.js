'use strict';
// Local Whisper / Parakeet folder & GGML model verification wizard (F221) plus the local Parakeet
// audio-file transcription command wrapper.
//
// Zero downloads, zero installs, zero cloud services: this module only inspects folders and files
// already on this computer, validates binary & GGML model headers, saves explicit user-confirmed
// settings, and runs the configured local `parakeet-cli` directly (never through a shell).
//
// Adapted from Robert's own Entomatical (the reference snapshot in this repository, imported from
// r-spring/entomatical, branch development/entomatica, revision
// 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee, GNU GPL version 3 by its LICENSE file):
//   src/whisper-model.ts   (hasWhisperHeader, hasParakeetHeader)
//   src/speech-settings.ts (discoverWhisper, local folder & model checks,
//                                                 parakeetFiles workflow)
//   src/parakeet.ts        (validateParakeetControls, parakeetArgs,
//                                                 runParakeet error handling)
// Changed: cloud providers and automatic binary/model downloads are completely removed; settings
// target `entomatica.speech.*`; every subprocess runs directly with `windowsHide: true` and the
// sanitized environment from `./speech.js`.

const cp = require('child_process');
const fs = require('fs');
const os = require('os');
const path = require('path');
const { speechEnv, trackChild } = require('./speech.js');

const LOCAL_ENGINES = {
  local: { id: 'local', label: 'Local Whisper', binaryBase: 'whisper-cli' },
  parakeet: { id: 'parakeet', label: 'Local Parakeet', binaryBase: 'parakeet-cli' },
};
const AUDIO_EXTENSIONS = ['wav', 'flac', 'mp3', 'ogg'];
const AUDIO_EXT_RE = /\.(wav|flac|mp3|ogg)$/i;
const GGML_MAGIC = 0x67676d6c;
const DEFAULT_DISCOVER_MAX_ENTRIES = 5000;
const DEFAULT_DISCOVER_MAX_DEPTH = 4;
const DEFAULT_FILE_TIMEOUT_MS = 5 * 60 * 1000;

let lastDetails = 'No Parakeet file transcription has run in this window yet.';

function lastParakeetDetails() {
  return lastDetails;
}

// ---- GGML model header verification -------------------------------------------------------------

function readModelHeader(filePath) {
  let fd;
  try {
    fd = fs.openSync(filePath, 'r');
    const buf = Buffer.alloc(48);
    return fs.readSync(fd, buf, 0, buf.length, 0) === buf.length ? buf : undefined;
  } catch {
    return undefined;
  } finally {
    if (fd !== undefined) {
      try { fs.closeSync(fd); } catch {}
    }
  }
}

/** Recognizes local Whisper GGML model headers (vocab, audio/text ctx, state width, mel bins). */
function hasWhisperHeader(filePath) {
  const h = readModelHeader(filePath);
  if (!h) return false;
  const vocab = h.readInt32LE(4);
  const audioState = h.readInt32LE(12);
  const textState = h.readInt32LE(28);
  const mels = h.readInt32LE(40);
  return (
    h.readUInt32LE(0) === GGML_MAGIC
    && vocab >= 51864 && vocab <= 51866
    && h.readInt32LE(8) === 1500
    && h.readInt32LE(24) === 448
    && audioState > 0 && audioState === textState
    && (mels === 80 || mels === 128)
  );
}

/** Recognizes local Parakeet TDT GGML model headers (layout only, not full tensor checksum). */
function hasParakeetHeader(filePath) {
  const h = readModelHeader(filePath);
  return Boolean(
    h
    && h.readUInt32LE(0) === GGML_MAGIC
    && h.readInt32LE(4) === 8192
    && h.readInt32LE(12) === 1024
    && h.readInt32LE(16) === 8
    && h.readInt32LE(20) === 24
    && h.readInt32LE(24) === 128
    && h.readInt32LE(32) === 512
    && h.readInt32LE(36) === 8,
  );
}

function isRegularFile(filePath) {
  try {
    return fs.statSync(filePath).isFile();
  } catch {
    return false;
  }
}

function verifyModelFile(filePath, engine = 'local') {
  if (engine !== 'local' && engine !== 'parakeet') {
    return { ok: false, engine, path: String(filePath || ''), error: 'Only local Whisper and local Parakeet engines are supported.' };
  }
  const p = typeof filePath === 'string' ? filePath.trim() : '';
  if (!p || !path.isAbsolute(p)) {
    return { ok: false, engine, path: p, error: 'Model path must be an absolute local file path.' };
  }
  if (!isRegularFile(p)) {
    return { ok: false, engine, path: p, error: `Model file not found at ${p}.` };
  }
  const valid = engine === 'parakeet' ? hasParakeetHeader(p) : hasWhisperHeader(p);
  if (!valid) {
    const name = LOCAL_ENGINES[engine].label;
    return { ok: false, engine, path: p, error: `File does not carry a valid ${name} GGML header.` };
  }
  const label = path.basename(p).replace(/^ggml-/i, '').replace(/\.bin$/i, '');
  return { ok: true, engine, path: p, label };
}

// ---- Local folder discovery & verification (zero downloads, zero network) -----------------------

function expectedBinaryName(engine, platform = process.platform) {
  const base = engine === 'parakeet' ? 'parakeet-cli' : 'whisper-cli';
  return platform === 'win32' ? `${base}.exe` : base;
}

/**
 * Inspect an existing local directory for `whisper-cli` / `parakeet-cli` and compatible GGML
 * model files. Bounded to `maxDepth` and `maxEntries`, reporting `truncated: true` if capped.
 */
function discoverLocalSpeech(folder, engine = 'local', opts = {}) {
  const platform = opts.platform || process.platform;
  const maxEntries = Number.isInteger(opts.maxEntries) && opts.maxEntries > 0 ? opts.maxEntries : DEFAULT_DISCOVER_MAX_ENTRIES;
  const maxDepth = Number.isInteger(opts.maxDepth) && opts.maxDepth >= 0 ? opts.maxDepth : DEFAULT_DISCOVER_MAX_DEPTH;
  const issues = [];

  if (engine !== 'local' && engine !== 'parakeet') {
    return { engine, folder: '', executable: undefined, models: [], ready: false, truncated: false, issues: ['Only local Whisper and local Parakeet are supported.'] };
  }
  if (!folder || typeof folder !== 'string' || !path.isAbsolute(folder)) {
    return { engine, folder: String(folder || ''), executable: undefined, models: [], ready: false, truncated: false, issues: ['Choose an existing absolute local folder.'] };
  }
  let stat;
  try { stat = fs.statSync(folder); } catch { stat = undefined; }
  if (!stat || !stat.isDirectory()) {
    return { engine, folder, executable: undefined, models: [], ready: false, truncated: false, issues: [`Folder does not exist: ${folder}`] };
  }

  const files = [];
  const queue = [{ dir: folder, depth: 0 }];
  let entries = 0;
  let entryCapped = false;
  let depthCapped = 0;
  let skippedDirs = 0;

  while (queue.length > 0 && !entryCapped) {
    const { dir, depth } = queue.shift();
    let children;
    try { children = fs.readdirSync(dir, { withFileTypes: true }); } catch { skippedDirs += 1; continue; }
    for (const child of children) {
      if (++entries > maxEntries) {
        entryCapped = true;
        break;
      }
      const full = path.join(dir, child.name);
      if (child.isFile()) {
        files.push(full);
      } else if (child.isDirectory() && !child.name.startsWith('.') && child.name !== 'node_modules') {
        if (depth < maxDepth) queue.push({ dir: full, depth: depth + 1 });
        else depthCapped += 1;
      }
    }
  }
  const truncated = entryCapped || depthCapped > 0 || skippedDirs > 0;

  const targetName = expectedBinaryName(engine, platform);
  const exeMatches = files
    .filter((f) => {
      const base = path.basename(f);
      return platform === 'win32' ? base.toLowerCase() === targetName : base === targetName;
    })
    .sort((a, b) => a.length - b.length || a.localeCompare(b));
  const executable = exeMatches[0];

  const models = files
    .filter((f) => /^ggml-.+\.bin$/i.test(path.basename(f)) && (engine === 'parakeet' ? hasParakeetHeader(f) : hasWhisperHeader(f)))
    .map((f) => ({ label: path.basename(f).replace(/^ggml-/i, '').replace(/\.bin$/i, ''), path: f }))
    .sort((a, b) => a.label.localeCompare(b.label) || a.path.localeCompare(b.path));

  if (!executable) issues.push(`Missing ${targetName} in ${folder}.`);
  if (!models.length) issues.push(`No compatible ${LOCAL_ENGINES[engine].label} GGML model (ggml-*.bin) found in ${folder}.`);
  if (entryCapped) issues.push(`Folder scan stopped after ${maxEntries} entries; pick a narrower subfolder if files were missed.`);
  if (depthCapped > 0) issues.push(`${depthCapped} nested subfolder${depthCapped === 1 ? '' : 's'} skipped past depth ${maxDepth}; pick a narrower subfolder if files were missed.`);
  if (skippedDirs > 0) issues.push(`${skippedDirs} subfolder${skippedDirs === 1 ? '' : 's'} could not be read.`);

  return {
    engine,
    folder,
    executable,
    models,
    ready: Boolean(executable && models.length > 0),
    truncated,
    issues,
  };
}

/** Verify a configured local Whisper or local Parakeet setup without invoking any binary or network. */
function verifyLocalSpeechSetup(options, { platform = process.platform } = {}) {
  const issues = [];
  const provider = options && options.provider;
  if (provider !== 'local' && provider !== 'parakeet') {
    issues.push(`Unsupported speech provider "${String(provider || 'off')}": only local Whisper and local Parakeet are allowed (zero cloud services).`);
    return { ok: false, provider: String(provider || 'off'), issues };
  }
  const targetName = expectedBinaryName(provider, platform);
  const exe = typeof options.executable === 'string' ? options.executable.trim() : '';
  if (!exe || !path.isAbsolute(exe) || !isRegularFile(exe)) {
    issues.push(`Local executable not found: ${exe || '(not set)'}.`);
  } else {
    const base = path.basename(exe);
    const match = platform === 'win32' ? base.toLowerCase() === targetName : base === targetName;
    if (!match) issues.push(`Expected ${targetName}, got ${base}.`);
  }
  const modelCheck = verifyModelFile(options.modelPath, provider);
  if (!modelCheck.ok) issues.push(modelCheck.error);
  return { ok: issues.length === 0, provider, issues };
}

// ---- Guided local setup wizard (zero downloads, zero installs, explicit confirmation) -----------

async function runLocalSpeechWizard({ vscode, config, discover = discoverLocalSpeech, platform = process.platform }) {
  const pickedEngine = await vscode.window.showQuickPick(
    [
      {
        engine: 'parakeet',
        label: 'Local Parakeet (parakeet-cli)',
        description: 'Existing local folder · zero downloads, zero cloud',
        detail: 'Verify a local folder containing parakeet-cli and a compatible ggml-parakeet-*.bin model.',
      },
      {
        engine: 'local',
        label: 'Local Whisper (whisper-cli)',
        description: 'Existing local folder · zero downloads, zero cloud',
        detail: 'Verify a local folder containing whisper-cli and a compatible ggml-*.bin model.',
      },
    ],
    {
      title: 'Entomatica: Set Up Local Speech (Zero Downloads / Zero Cloud)',
      placeHolder: 'Choose which local speech program you already have on this computer',
    },
  );
  if (!pickedEngine) return { configured: false, cancelled: true, reason: 'engine-cancelled' };

  const engine = pickedEngine.engine;
  const label = LOCAL_ENGINES[engine].label;
  const pickedFolder = await vscode.window.showOpenDialog({
    title: `Choose your existing ${label} folder (contains ${expectedBinaryName(engine, platform)} and GGML models)`,
    canSelectFolders: true,
    canSelectFiles: false,
    canSelectMany: false,
  });
  if (!pickedFolder || !pickedFolder[0]) return { configured: false, cancelled: true, reason: 'folder-cancelled' };

  const folder = pickedFolder[0].fsPath;
  const found = discover(folder, engine, { platform });
  if (!found.ready) {
    await vscode.window.showWarningMessage(
      `Entomatica: ${label} setup is incomplete in ${folder}. ${found.issues.join(' ')} Nothing was changed, downloaded, or installed.`,
    );
    return { configured: false, cancelled: false, reason: 'incomplete-folder', issues: found.issues };
  }

  let chosenModel = found.models[0];
  if (found.models.length > 1) {
    const pickedModel = await vscode.window.showQuickPick(
      found.models.map((m) => ({ label: m.label, description: m.path, model: m })),
      { title: `Choose a verified ${label} model` },
    );
    if (!pickedModel) return { configured: false, cancelled: true, reason: 'model-cancelled' };
    chosenModel = pickedModel.model;
  }

  const exeKey = engine === 'parakeet' ? 'parakeetPath' : 'whisperPath';
  const modelKey = engine === 'parakeet' ? 'parakeetModelPath' : 'modelPath';
  const saveLabel = 'Save local speech settings';
  const confirm = await vscode.window.showInformationMessage(
    `Save ${label} setup?`,
    {
      modal: true,
      detail: [
        `Provider: ${engine} (${label})`,
        `${exeKey}: ${found.executable}`,
        `${modelKey}: ${chosenModel.path}`,
        '',
        'Nothing will be downloaded, installed, or sent over the network.',
      ].join('\n'),
    },
    saveLabel,
  );
  if (confirm !== saveLabel) return { configured: false, cancelled: true, reason: 'confirm-cancelled' };

  const target = vscode.ConfigurationTarget ? vscode.ConfigurationTarget.Global : 1;
  await config.update('provider', engine, target);
  await config.update(exeKey, found.executable, target);
  await config.update(modelKey, chosenModel.path, target);
  return {
    configured: true,
    cancelled: false,
    provider: engine,
    executable: found.executable,
    modelPath: chosenModel.path,
  };
}

// ---- Parakeet local audio-file transcription command wrapper ------------------------------------

function validateParakeetOptions(options) {
  const p = (options && options.parakeet) || {};
  if (p.threads !== undefined && (!Number.isSafeInteger(p.threads) || p.threads < 1)) {
    throw new Error('Parakeet threads must be a positive whole number.');
  }
  if (p.gpuDevice !== undefined && (!Number.isSafeInteger(p.gpuDevice) || p.gpuDevice < 0)) {
    throw new Error('Parakeet GPU device must be a whole number of 0 or more.');
  }
  for (const key of ['useGpu', 'printSegments', 'quiet']) {
    if (p[key] !== undefined && typeof p[key] !== 'boolean') {
      throw new Error(`Invalid Parakeet ${key} setting.`);
    }
  }
}

function buildParakeetFileArgs(options, audioFiles, outputPrefix) {
  validateParakeetOptions(options);
  if (!Array.isArray(audioFiles) || audioFiles.length === 0) {
    throw new Error('Choose at least one local audio file for Parakeet.');
  }
  const p = (options && options.parakeet) || {};
  const args = [
    '-m', options.modelPath,
    '-t', String(p.threads ?? 4),
    '-dev', String(p.gpuDevice ?? 0),
  ];
  if (p.useGpu === false) args.push('-ng');
  if (p.printSegments) args.push('-ps');
  if (p.quiet) args.push('-np');
  if (outputPrefix) {
    if (audioFiles.length !== 1 || !path.isAbsolute(outputPrefix)) {
      throw new Error('Parakeet text export needs one input file and an absolute output prefix.');
    }
    args.push('-otxt', '-of', outputPrefix);
  }
  for (const file of audioFiles) {
    if (typeof file !== 'string' || !path.isAbsolute(file) || !isRegularFile(file)) {
      throw new Error(`Audio file does not exist: ${String(file || '')}`);
    }
    if (!AUDIO_EXT_RE.test(file)) {
      throw new Error(`Unsupported audio format for ${path.basename(file)} (expected ${AUDIO_EXTENSIONS.join(', ')}).`);
    }
    args.push('-f', file);
  }
  return args;
}

function runCommandDirect(file, args, { env, signal, timeoutMs = DEFAULT_FILE_TIMEOUT_MS, execFile = cp.execFile }) {
  return new Promise((resolve, reject) => {
    if (signal && signal.aborted) return reject(Object.assign(new Error('Cancelled'), { name: 'AbortError' }));
    let timedOut = false;
    let tracked;
    const stop = () => tracked && tracked.terminate();
    const timer = setTimeout(() => {
      timedOut = true;
      stop();
    }, timeoutMs);
    if (timer && typeof timer.unref === 'function') timer.unref();
    if (signal) signal.addEventListener('abort', stop, { once: true });
    let child;
    try {
      child = execFile(
        file,
        args,
        { env, windowsHide: true, encoding: 'utf8', maxBuffer: 8 * 1024 * 1024 },
        (err, stdout, stderr) => {
          clearTimeout(timer);
          if (signal) signal.removeEventListener('abort', stop);
          if (signal && signal.aborted) return reject(Object.assign(new Error('Cancelled'), { name: 'AbortError' }));
          if (timedOut) return reject(new Error(`Parakeet timed out after ${Math.round(timeoutMs / 1000)} s.`));
          if (err) return reject(Object.assign(err, { stdout: String(stdout || ''), stderr: String(stderr || '') }));
          resolve({ stdout: String(stdout || ''), stderr: String(stderr || '') });
        },
      );
    } catch (err) {
      clearTimeout(timer);
      if (signal) signal.removeEventListener('abort', stop);
      return reject(err);
    }
    tracked = child && typeof child.once === 'function' ? trackChild(child) : undefined;
  });
}

async function transcribeParakeetFiles(options, audioFiles, opts = {}) {
  const check = verifyLocalSpeechSetup({ ...options, provider: 'parakeet' }, { platform: opts.platform || process.platform });
  if (!check.ok) throw new Error(check.issues.join(' '));
  const args = buildParakeetFileArgs(options, audioFiles, opts.outputPrefix);
  const started = Date.now();
  lastDetails = 'Parakeet is transcribing\u2026';
  try {
    const res = await runCommandDirect(options.executable, args, {
      env: speechEnv(options.executable, opts.sourceEnv, opts.platform),
      signal: opts.signal,
      timeoutMs: opts.timeoutMs,
      execFile: opts.execFile,
    });
    const durationMs = Date.now() - started;
    const stderrText = res.stderr.trim();
    const stderrStatus = stderrText ? `stderr: ${stderrText.slice(0, 1000)}${stderrText.length > 1000 ? '\u2026' : ''}` : 'stderr: (empty)';
    lastDetails = `Parakeet completed in ${durationMs} ms.\n${stderrStatus}\nTranscript length: ${res.stdout.length} characters.`;
    if (/^error:/mi.test(res.stderr)) {
      throw new Error('Parakeet reported an error while transcribing. Check Parakeet details.');
    }
    return { ...res, durationMs, files: audioFiles.slice(), outputPrefix: opts.outputPrefix };
  } catch (err) {
    const durationMs = Date.now() - started;
    if (opts.signal && opts.signal.aborted) {
      lastDetails = `Parakeet was cancelled after ${durationMs} ms.`;
    } else {
      lastDetails = `Parakeet failed after ${durationMs} ms.\n\n${err && err.message ? err.message : String(err)}`;
    }
    throw err;
  }
}

async function runParakeetFileCommand({ vscode, options, transcribe = transcribeParakeetFiles, platform = process.platform }) {
  const check = verifyLocalSpeechSetup({ ...options, provider: 'parakeet' }, { platform });
  if (!check.ok) throw new Error(check.issues.join(' '));

  const picked = await vscode.window.showOpenDialog({
    title: 'Transcribe local audio files with Parakeet',
    canSelectMany: true,
    canSelectFiles: true,
    canSelectFolders: false,
    filters: { Audio: AUDIO_EXTENSIONS },
  });
  if (!picked || !picked.length) return { transcribed: 0, cancelled: true };

  const mode = await vscode.window.showQuickPick(
    ['Open transcripts in the editor', 'Save text files to a folder'],
    { title: 'Parakeet output' },
  );
  if (!mode) return { transcribed: 0, cancelled: true };

  const filePaths = picked.map((u) => u.fsPath);
  if (mode === 'Open transcripts in the editor') {
    const res = await transcribe(options, filePaths, { platform });
    const doc = await vscode.workspace.openTextDocument({ language: 'plaintext', content: res.stdout });
    await vscode.window.showTextDocument(doc, { preview: false });
    return { transcribed: filePaths.length, mode: 'editor', stdout: res.stdout };
  }

  const outFolder = await vscode.window.showOpenDialog({
    title: 'Save Parakeet transcripts here',
    canSelectFolders: true,
    canSelectFiles: false,
    canSelectMany: false,
  });
  if (!outFolder || !outFolder[0]) return { transcribed: 0, cancelled: true };

  const targetDir = outFolder[0].fsPath;
  const outputs = filePaths.map((f) => path.join(targetDir, `${path.parse(f).name}.txt`));
  const norm = (p) => (platform === 'linux' ? p : p.toLowerCase());
  if (new Set(outputs.map(norm)).size !== outputs.length || outputs.some((f) => fs.existsSync(f))) {
    throw new Error('A transcript filename already exists or two inputs share the same name. Choose another output folder.');
  }

  const saved = [];
  for (let i = 0; i < filePaths.length; i += 1) {
    const tmpDir = await fs.promises.mkdtemp(path.join(os.tmpdir(), 'entomatica-parakeet-'));
    try {
      const prefix = path.join(tmpDir, 'transcript');
      await transcribe(options, [filePaths[i]], { outputPrefix: prefix, platform });
      const text = await fs.promises.readFile(`${prefix}.txt`);
      await fs.promises.writeFile(outputs[i], text, { flag: 'wx', mode: 0o600 });
      saved.push(outputs[i]);
    } finally {
      await fs.promises.rm(tmpDir, { recursive: true, force: true }).catch(() => {});
    }
  }
  return { transcribed: saved.length, mode: 'files', saved };
}

module.exports = {
  LOCAL_ENGINES,
  AUDIO_EXTENSIONS,
  GGML_MAGIC,
  hasWhisperHeader,
  hasParakeetHeader,
  verifyModelFile,
  discoverLocalSpeech,
  verifyLocalSpeechSetup,
  runLocalSpeechWizard,
  validateParakeetOptions,
  buildParakeetFileArgs,
  transcribeParakeetFiles,
  runParakeetFileCommand,
  lastParakeetDetails,
};
