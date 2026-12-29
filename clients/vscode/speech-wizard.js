'use strict';
// Local Whisper / Parakeet folder & GGML model verification wizard (F221) plus the local Parakeet
// audio-file transcription wrapper. Zero downloads, zero installs, zero cloud services.
// Adapted from r-spring/entomatical (development/entomatica at 1a7e7f0, GPL-3.0):
// src/whisper-model.ts, src/speech-settings.ts, src/parakeet.ts.
// Changed: local-only, `windowsHide: true`, sanitized env, ./host-util + ./speech.js helpers, O(N) BFS.

const cp = require('child_process');
const fs = require('fs');
const os = require('os');
const path = require('path');
const { isFile, isUncPath, setTimer } = require('./host-util');
const { speechEnv, trackChild, parakeetProblem, parakeetBaseArgs } = require('./speech.js');

const LOCAL_ENGINES = {
  local: { id: 'local', label: 'Local Whisper', binaryBase: 'whisper-cli' },
  parakeet: { id: 'parakeet', label: 'Local Parakeet', binaryBase: 'parakeet-cli' },
};
const AUDIO_EXTENSIONS = ['wav', 'flac', 'mp3', 'ogg'];
const AUDIO_EXT_RE = /\.(wav|flac|mp3|ogg)$/i;
const GGML_MAGIC = 0x67676d6c;
const PARAKEET_HEADER = [[4, 8192], [12, 1024], [16, 8], [20, 24], [24, 128], [32, 512], [36, 8]];
const DEFAULT_DISCOVER_MAX_ENTRIES = 5000, DEFAULT_DISCOVER_MAX_DEPTH = 4, DEFAULT_FILE_TIMEOUT_MS = 5 * 60 * 1000;

const isLocalEngine = (e) => e === 'local' || e === 'parakeet';
const expectedBinaryName = (engine, platform = process.platform) => `${engine === 'parakeet' ? 'parakeet-cli' : 'whisper-cli'}${platform === 'win32' ? '.exe' : ''}`;
const modelLabel = (p) => path.basename(p).replace(/^ggml-/i, '').replace(/\.bin$/i, '');
const binaryMatches = (file, target, platform) => { const b = path.basename(file); return platform === 'win32' ? b.toLowerCase() === target : b === target; };

function readModelHeader(filePath) {
  if (typeof filePath !== 'string' || !filePath || isUncPath(filePath)) return undefined;
  let fd;
  try { fd = fs.openSync(filePath, 'r'); const buf = Buffer.alloc(48); return fs.readSync(fd, buf, 0, 48, 0) === 48 ? buf : undefined; }
  catch { return undefined; } finally { if (fd !== undefined) try { fs.closeSync(fd); } catch {} }
}

async function readModelHeaderAsync(filePath) {
  if (typeof filePath !== 'string' || !filePath || isUncPath(filePath)) return undefined;
  let handle;
  try {
    handle = await fs.promises.open(filePath, 'r');
    const buf = Buffer.alloc(48);
    const { bytesRead } = await handle.read(buf, 0, 48, 0);
    return bytesRead === 48 ? buf : undefined;
  } catch { return undefined; } finally { if (handle) await handle.close().catch(() => {}); }
}

function isWhisperHeaderBuf(h) {
  if (!h || h.readUInt32LE(0) !== GGML_MAGIC) return false;
  const vocab = h.readInt32LE(4), audioState = h.readInt32LE(12), mels = h.readInt32LE(40);
  return vocab >= 51864 && vocab <= 51866 && h.readInt32LE(8) === 1500 && h.readInt32LE(24) === 448
    && audioState > 0 && audioState === h.readInt32LE(28) && (mels === 80 || mels === 128);
}

function isParakeetHeaderBuf(h) {
  return Boolean(h && h.readUInt32LE(0) === GGML_MAGIC && PARAKEET_HEADER.every(([off, val]) => h.readInt32LE(off) === val));
}

function hasWhisperHeader(filePath) { return isWhisperHeaderBuf(readModelHeader(filePath)); }
function hasParakeetHeader(filePath) { return isParakeetHeaderBuf(readModelHeader(filePath)); }

function verifyModelFile(filePath, engine = 'local') {
  if (!isLocalEngine(engine)) return { ok: false, engine, path: String(filePath || ''), error: 'Only local Whisper and local Parakeet engines are supported.' };
  const p = typeof filePath === 'string' ? filePath.trim() : '';
  if (!p || isUncPath(p) || !path.isAbsolute(p)) return { ok: false, engine, path: p, error: 'Model path must be an absolute local file path.' };
  if (!isFile(p)) return { ok: false, engine, path: p, error: `Model file not found at ${p}.` };
  if (!(engine === 'parakeet' ? hasParakeetHeader(p) : hasWhisperHeader(p))) return { ok: false, engine, path: p, error: `File does not carry a valid ${LOCAL_ENGINES[engine].label} GGML header.` };
  return { ok: true, engine, path: p, label: modelLabel(p) };
}

async function detectModelProviderAsync(filePath) {
  const h = await readModelHeaderAsync(filePath);
  return isParakeetHeaderBuf(h) ? 'parakeet' : isWhisperHeaderBuf(h) ? 'local' : '';
}

function finalizeDiscovery({ folder, engine, platform, files, models, maxEntries, maxDepth, entryCapped, depthCapped, skippedDirs }) {
  const targetName = expectedBinaryName(engine, platform);
  const matchingBins = files.filter((f) => binaryMatches(f, targetName, platform)).sort((a, b) => a.length - b.length || a.localeCompare(b));
  const checkExec = platform !== 'win32' && process.platform !== 'win32';
  const executable = checkExec ? matchingBins.find((f) => isFile(f, true)) : matchingBins[0];
  const nonExecBinary = !executable && checkExec ? matchingBins[0] : undefined;
  const sortedModels = models.sort((a, b) => a.label.localeCompare(b.label) || a.path.localeCompare(b.path));
  const issues = [];
  if (!executable) {
    if (nonExecBinary) issues.push(`Found ${targetName} at ${nonExecBinary}, but it is not executable (run chmod +x "${nonExecBinary}").`);
    else issues.push(`Missing ${targetName} in ${folder}.`);
  }
  if (!sortedModels.length) issues.push(`No compatible ${LOCAL_ENGINES[engine].label} GGML model (ggml-*.bin) found in ${folder}.`);
  if (entryCapped) issues.push(`Folder scan stopped after ${maxEntries} entries; pick a narrower subfolder if files were missed.`);
  if (depthCapped > 0) issues.push(`${depthCapped} nested subfolder${depthCapped === 1 ? '' : 's'} skipped past depth ${maxDepth}; pick a narrower subfolder if files were missed.`);
  if (skippedDirs > 0) issues.push(`${skippedDirs} subfolder${skippedDirs === 1 ? '' : 's'} could not be read.`);
  return { engine, folder, executable, models: sortedModels, ready: Boolean(executable && sortedModels.length), truncated: entryCapped || depthCapped > 0 || skippedDirs > 0, issues };
}

function discoverOptions(folder, engine, opts) {
  const platform = opts.platform || process.platform;
  const maxEntries = Number.isInteger(opts.maxEntries) && opts.maxEntries > 0 ? opts.maxEntries : DEFAULT_DISCOVER_MAX_ENTRIES;
  const maxDepth = Number.isInteger(opts.maxDepth) && opts.maxDepth >= 0 ? opts.maxDepth : DEFAULT_DISCOVER_MAX_DEPTH;
  const empty = (f, msg) => ({ engine, folder: f, executable: undefined, models: [], ready: false, truncated: false, issues: [msg] });
  const bad = !isLocalEngine(engine) ? empty('', 'Only local Whisper and local Parakeet are supported.')
    : (!folder || typeof folder !== 'string' || isUncPath(folder) || !path.isAbsolute(folder)) ? empty(String(folder || ''), 'Choose an existing absolute local folder.')
    : null;
  return { platform, maxEntries, maxDepth, empty, bad };
}

const dirIdentity = (st, fallbackPath) => (st && (st.dev || st.ino) ? `${st.dev}:${st.ino}` : fallbackPath);

function walkEntries(queueItem, children, files, queue, state, maxEntries, maxDepth, visited) {
  for (const child of children) {
    if (++state.entries > maxEntries) { state.entryCapped = true; break; }
    const full = path.join(queueItem.dir, child.name);
    if (child.isFile()) {
      files.push(full);
    } else if (child.isDirectory() && !child.name.startsWith('.') && child.name !== 'node_modules') {
      let key = full;
      try { key = dirIdentity(fs.statSync(full), full); } catch { /* fall back to path */ }
      if (visited && visited.has(key)) continue;
      if (visited) visited.add(key);
      if (queueItem.depth < maxDepth) queue.push({ dir: full, depth: queueItem.depth + 1 }); else state.depthCapped++;
    } else if (child.isSymbolicLink()) {
      let target;
      try { target = fs.statSync(full); } catch { continue; }
      if (target.isFile()) {
        files.push(full);
      } else if (target.isDirectory() && !child.name.startsWith('.') && child.name !== 'node_modules') {
        const key = dirIdentity(target, full);
        if (visited && visited.has(key)) continue;
        if (visited) visited.add(key);
        if (queueItem.depth < maxDepth) queue.push({ dir: full, depth: queueItem.depth + 1 }); else state.depthCapped++;
      }
    }
  }
}

async function walkEntriesAsync(queueItem, children, files, queue, state, maxEntries, maxDepth, visited) {
  for (const child of children) {
    if (++state.entries > maxEntries) { state.entryCapped = true; break; }
    const full = path.join(queueItem.dir, child.name);
    if (child.isFile()) {
      files.push(full);
    } else if (child.isDirectory() && !child.name.startsWith('.') && child.name !== 'node_modules') {
      const st = await fs.promises.stat(full).catch(() => undefined);
      const key = dirIdentity(st, full);
      if (visited && visited.has(key)) continue;
      if (visited) visited.add(key);
      if (queueItem.depth < maxDepth) queue.push({ dir: full, depth: queueItem.depth + 1 }); else state.depthCapped++;
    } else if (child.isSymbolicLink()) {
      const target = await fs.promises.stat(full).catch(() => undefined);
      if (!target) continue;
      if (target.isFile()) {
        files.push(full);
      } else if (target.isDirectory() && !child.name.startsWith('.') && child.name !== 'node_modules') {
        const key = dirIdentity(target, full);
        if (visited && visited.has(key)) continue;
        if (visited) visited.add(key);
        if (queueItem.depth < maxDepth) queue.push({ dir: full, depth: queueItem.depth + 1 }); else state.depthCapped++;
      }
    }
  }
}

function discoverLocalSpeech(folder, engine = 'local', opts = {}) {
  const { platform, maxEntries, maxDepth, empty, bad } = discoverOptions(folder, engine, opts);
  if (bad) return bad;
  let stat; try { stat = fs.statSync(folder); } catch {}
  if (!stat || !stat.isDirectory()) return empty(folder, `Folder does not exist: ${folder}`);
  const visited = new Set([dirIdentity(stat, folder)]);
  const files = [], queue = [{ dir: folder, depth: 0 }], state = { entries: 0, entryCapped: false, depthCapped: 0, skippedDirs: 0 };
  for (let qi = 0; qi < queue.length && !state.entryCapped; qi++) {
    let children; try { children = fs.readdirSync(queue[qi].dir, { withFileTypes: true }); } catch { state.skippedDirs++; continue; }
    walkEntries(queue[qi], children, files, queue, state, maxEntries, maxDepth, visited);
  }
  const models = files
    .filter((f) => /^ggml-.+\.bin$/i.test(path.basename(f)) && (engine === 'parakeet' ? hasParakeetHeader(f) : hasWhisperHeader(f)))
    .map((f) => ({ label: modelLabel(f), path: f }));
  return finalizeDiscovery({ folder, engine, platform, files, models, maxEntries, maxDepth, ...state });
}

async function discoverLocalSpeechAsync(folder, engine = 'local', opts = {}) {
  const { platform, maxEntries, maxDepth, empty, bad } = discoverOptions(folder, engine, opts);
  if (bad) return bad;
  const stat = await fs.promises.stat(folder).catch(() => undefined);
  if (!stat || !stat.isDirectory()) return empty(folder, `Folder does not exist: ${folder}`);
  const visited = new Set([dirIdentity(stat, folder)]);
  const files = [], queue = [{ dir: folder, depth: 0 }], state = { entries: 0, entryCapped: false, depthCapped: 0, skippedDirs: 0 };
  for (let qi = 0; qi < queue.length && !state.entryCapped; qi++) {
    const children = await fs.promises.readdir(queue[qi].dir, { withFileTypes: true }).catch(() => undefined);
    if (!children) { state.skippedDirs++; continue; }
    await walkEntriesAsync(queue[qi], children, files, queue, state, maxEntries, maxDepth, visited);
  }
  const candidateModels = files.filter((f) => /^ggml-.+\.bin$/i.test(path.basename(f)));
  const checked = await Promise.all(candidateModels.map(async (f) => {
    const h = await readModelHeaderAsync(f);
    return (engine === 'parakeet' ? isParakeetHeaderBuf(h) : isWhisperHeaderBuf(h)) ? { label: modelLabel(f), path: f } : null;
  }));
  return finalizeDiscovery({ folder, engine, platform, files, models: checked.filter(Boolean), maxEntries, maxDepth, ...state });
}

function verifyLocalSpeechSetup(options, { platform = process.platform } = {}) {
  const issues = [], provider = options?.provider;
  if (!isLocalEngine(provider)) {
    return { ok: false, provider: String(provider || 'off'), issues: [`Unsupported speech provider "${String(provider || 'off')}": only local Whisper and local Parakeet are allowed (zero cloud services).`] };
  }
  const targetName = expectedBinaryName(provider, platform), exe = typeof options.executable === 'string' ? options.executable.trim() : '';
  if (!exe || isUncPath(exe) || !path.isAbsolute(exe) || !isFile(exe, false)) issues.push(`Local executable not found: ${exe || '(not set)'}.`);
  else if (platform !== 'win32' && !isFile(exe, true)) issues.push(`Local executable at ${exe} is not executable (run chmod +x "${exe}").`);
  else if (!binaryMatches(exe, targetName, platform)) issues.push(`Expected ${targetName}, got ${path.basename(exe)}.`);
  const modelCheck = verifyModelFile(options.modelPath, provider);
  if (!modelCheck.ok) issues.push(modelCheck.error);
  return { ok: issues.length === 0, provider, issues };
}

async function runLocalSpeechWizard({ vscode, config, discover = discoverLocalSpeechAsync, platform = process.platform }) {
  const cancel = (r) => ({ configured: false, cancelled: true, reason: r });
  const pickedEngine = await vscode.window.showQuickPick([
    { engine: 'parakeet', label: 'Local Parakeet (parakeet-cli)', description: 'Existing local folder \u00b7 zero downloads, zero cloud', detail: 'Verify a local folder containing parakeet-cli and a compatible ggml-parakeet-*.bin model.' },
    { engine: 'local', label: 'Local Whisper (whisper-cli)', description: 'Existing local folder \u00b7 zero downloads, zero cloud', detail: 'Verify a local folder containing whisper-cli and a compatible ggml-*.bin model.' },
  ], { title: 'Entomatica: Set Up Local Speech (Zero Downloads / Zero Cloud)', placeHolder: 'Choose which local speech program you already have on this computer' });
  if (!pickedEngine) return cancel('engine-cancelled');

  const engine = pickedEngine.engine, label = LOCAL_ENGINES[engine].label;
  const pickedFolder = await vscode.window.showOpenDialog({
    title: `Choose your existing ${label} folder (contains ${expectedBinaryName(engine, platform)} and GGML models)`,
    canSelectFolders: true, canSelectFiles: false, canSelectMany: false,
  });
  if (!pickedFolder?.[0]) return cancel('folder-cancelled');

  const folder = pickedFolder[0].fsPath, found = await discover(folder, engine, { platform });
  if (!found.ready) {
    await vscode.window.showWarningMessage(`Entomatica: ${label} setup is incomplete in ${folder}. ${found.issues.join(' ')} Nothing was changed, downloaded, or installed.`);
    return { configured: false, cancelled: false, reason: 'incomplete-folder', issues: found.issues };
  }

  let chosenModel = found.models[0];
  if (found.models.length > 1) {
    const picked = await vscode.window.showQuickPick(found.models.map((m) => ({ label: m.label, description: m.path, model: m })), { title: `Choose a verified ${label} model` });
    if (!picked) return cancel('model-cancelled');
    chosenModel = picked.model;
  }

  const exeKey = engine === 'parakeet' ? 'parakeetPath' : 'whisperPath', modelKey = engine === 'parakeet' ? 'parakeetModelPath' : 'modelPath', saveLabel = 'Save local speech settings';
  const detail = [`Provider: ${engine} (${label})`, `${exeKey}: ${found.executable}`, `${modelKey}: ${chosenModel.path}`, '', 'Nothing will be downloaded, installed, or sent over the network.'].join('\n');
  if (await vscode.window.showInformationMessage(`Save ${label} setup?`, { modal: true, detail }, saveLabel) !== saveLabel) return cancel('confirm-cancelled');

  const target = vscode.ConfigurationTarget ? vscode.ConfigurationTarget.Global : 1;
  const linuxParakeet = engine === 'parakeet' && platform === 'linux';
  const values = {
    [exeKey]: found.executable,
    [modelKey]: chosenModel.path,
    ...(linuxParakeet ? { parakeetUseGpu: false, parakeetThreads: Math.max(1, Math.min(8, Math.floor((os.cpus().length || 4) / 2))) } : {}),
    provider: engine,
  };
  if (typeof config.updateMany === 'function') {
    await config.updateMany(values, target);
  } else {
    for (const [k, v] of Object.entries(values)) await config.update(k, v, target);
  }
  return { configured: true, cancelled: false, provider: engine, executable: found.executable, modelPath: chosenModel.path };
}

function validateParakeetOptions(options) { const err = parakeetProblem(options?.parakeet, true); if (err) throw new Error(err); }

function buildParakeetFileArgs(options, audioFiles, outputPrefix) {
  validateParakeetOptions(options);
  if (!Array.isArray(audioFiles) || !audioFiles.length) throw new Error('Choose at least one local audio file for Parakeet.');
  const args = parakeetBaseArgs(options);
  if (outputPrefix) {
    if (audioFiles.length !== 1 || isUncPath(outputPrefix) || !path.isAbsolute(outputPrefix)) throw new Error('Parakeet text export needs one input file and an absolute output prefix.');
    args.push('-otxt', '-of', outputPrefix);
  }
  for (const file of audioFiles) {
    if (typeof file !== 'string' || isUncPath(file) || !path.isAbsolute(file) || !isFile(file)) throw new Error(`Audio file does not exist: ${String(file || '')}`);
    if (!AUDIO_EXT_RE.test(file)) throw new Error(`Unsupported audio format for ${path.basename(file)} (expected ${AUDIO_EXTENSIONS.join(', ')}).`);
    args.push('-f', file);
  }
  return args;
}

function runCommandDirect(file, args, { env, signal, timeoutMs = DEFAULT_FILE_TIMEOUT_MS, execFile = cp.execFile }) {
  return new Promise((resolve, reject) => {
    if (signal?.aborted) return reject(Object.assign(new Error('Cancelled'), { name: 'AbortError' }));
    let timedOut = false, tracked;
    const stop = () => tracked?.terminate();
    const timer = setTimer(() => { timedOut = true; stop(); }, timeoutMs);
    signal?.addEventListener('abort', stop, { once: true });
    const cleanup = () => { clearTimeout(timer); signal?.removeEventListener('abort', stop); };
    try {
      const child = execFile(file, args, { env, windowsHide: true, encoding: 'utf8', maxBuffer: 8 * 1024 * 1024 }, (err, stdout, stderr) => {
        cleanup();
        if (signal?.aborted) return reject(Object.assign(new Error('Cancelled'), { name: 'AbortError' }));
        if (timedOut) return reject(new Error(`Parakeet timed out after ${Math.round(timeoutMs / 1000)} s.`));
        if (err) return reject(Object.assign(err, { stdout: String(stdout || ''), stderr: String(stderr || '') }));
        resolve({ stdout: String(stdout || ''), stderr: String(stderr || '') });
      });
      tracked = child && typeof child.once === 'function' ? trackChild(child) : undefined;
    } catch (err) { cleanup(); reject(err); }
  });
}

const requireParakeet = (options, platform) => {
  const c = verifyLocalSpeechSetup({ ...options, provider: 'parakeet' }, { platform });
  if (!c.ok) throw new Error(c.issues.join(' '));
};

async function transcribeParakeetFiles(options, audioFiles, opts = {}) {
  requireParakeet(options, opts.platform || process.platform);
  const args = buildParakeetFileArgs(options, audioFiles, opts.outputPrefix), started = Date.now();
  const res = await runCommandDirect(options.executable, args, {
    env: speechEnv(options.executable, opts.sourceEnv, opts.platform), signal: opts.signal, timeoutMs: opts.timeoutMs, execFile: opts.execFile,
  });
  const said = /^error:\s*(.*)$/mi.exec(res.stderr);
  if (said) throw new Error(`Parakeet could not transcribe${said[1].trim() ? `: ${said[1].trim().slice(0, 200)}` : ''}.`);
  return { ...res, durationMs: Date.now() - started, files: audioFiles.slice(), outputPrefix: opts.outputPrefix };
}

async function runParakeetFileCommand({ vscode, options, transcribe = transcribeParakeetFiles, platform = process.platform, signal: ending }) {
  requireParakeet(options, platform);
  const picked = await vscode.window.showOpenDialog({ title: 'Transcribe local audio files with Parakeet', canSelectMany: true, canSelectFiles: true, canSelectFolders: false, filters: { Audio: AUDIO_EXTENSIONS } });
  if (!picked?.length) return { transcribed: 0, cancelled: true };
  const mode = await vscode.window.showQuickPick(['Open transcripts in the editor', 'Save text files to a folder'], { title: 'Parakeet output' });
  if (!mode) return { transcribed: 0, cancelled: true };

  // Cancel on the notification stops it, and so does the window closing (`signal`).
  const runWithProgress = (title, fn) => {
    const ctrl = new AbortController(), stop = () => ctrl.abort();
    if (ending?.aborted) stop(); else ending?.addEventListener('abort', stop, { once: true });
    if (typeof vscode.window?.withProgress === 'function') {
      const location = vscode.ProgressLocation?.Notification ?? 15;
      return vscode.window.withProgress({ location, title, cancellable: true }, (progress, token) => {
        const sub = token?.onCancellationRequested?.(stop);
        if (token?.isCancellationRequested) stop();
        return Promise.resolve(fn(progress, ctrl.signal)).finally(() => { sub?.dispose?.(); ending?.removeEventListener('abort', stop); });
      });
    }
    return fn({ report() {} }, ctrl.signal);
  };

  const filePaths = picked.map((u) => u.fsPath);
  if (mode === 'Open transcripts in the editor') {
    const res = await runWithProgress('Parakeet: Transcribing audio files', async (progress, signal) => {
      progress.report({ message: `${filePaths.length} file${filePaths.length === 1 ? '' : 's'}` });
      try { return await transcribe(options, filePaths, { platform, signal }); }
      catch (err) { if (signal.aborted || err?.name === 'AbortError') return null; throw err; }
    });
    if (!res) return { transcribed: 0, cancelled: true, mode: 'editor' };
    await vscode.window.showTextDocument(await vscode.workspace.openTextDocument({ language: 'plaintext', content: res.stdout }), { preview: false });
    return { transcribed: filePaths.length, mode: 'editor', stdout: res.stdout };
  }
  const outFolder = await vscode.window.showOpenDialog({ title: 'Save Parakeet transcripts here', canSelectFolders: true, canSelectFiles: false, canSelectMany: false });
  if (!outFolder?.[0]) return { transcribed: 0, cancelled: true };

  const outputs = filePaths.map((f) => path.join(outFolder[0].fsPath, `${path.parse(f).name}.txt`));
  const norm = (p) => (platform === 'linux' ? p : p.toLowerCase());
  if (new Set(outputs.map(norm)).size !== outputs.length || outputs.some((f) => fs.existsSync(f))) {
    throw new Error('A transcript filename already exists or two inputs share the same name. Choose another output folder.');
  }
  const saved = [];
  let wasCancelled = false;
  await runWithProgress('Parakeet: Transcribing audio files', async (progress, signal) => {
    for (let i = 0; i < filePaths.length; i++) {
      if (signal.aborted) { wasCancelled = true; break; }
      progress.report({ message: `${i + 1}/${filePaths.length}: ${path.basename(filePaths[i])}` });
      const tmpDir = await fs.promises.mkdtemp(path.join(os.tmpdir(), 'entomatica-parakeet-'));
      try {
        const prefix = path.join(tmpDir, 'transcript');
        await transcribe(options, [filePaths[i]], { outputPrefix: prefix, platform, signal });
        if (signal.aborted) { wasCancelled = true; break; }
        await fs.promises.writeFile(outputs[i], await fs.promises.readFile(`${prefix}.txt`), { flag: 'wx', mode: 0o600 });
        saved.push(outputs[i]);
        progress.report({ increment: 100 / filePaths.length });
      } catch (err) {
        if (signal.aborted || err?.name === 'AbortError') { wasCancelled = true; break; }
        throw err;
      } finally { await fs.promises.rm(tmpDir, { recursive: true, force: true }).catch(() => {}); }
    }
  });
  return { transcribed: saved.length, ...(wasCancelled ? { cancelled: true } : {}), mode: 'files', saved };
}

module.exports = {
  LOCAL_ENGINES, AUDIO_EXTENSIONS, GGML_MAGIC, hasWhisperHeader, hasParakeetHeader, detectModelProviderAsync, verifyModelFile,
  discoverLocalSpeech, discoverLocalSpeechAsync, verifyLocalSpeechSetup, runLocalSpeechWizard, validateParakeetOptions,
  buildParakeetFileArgs, transcribeParakeetFiles, runParakeetFileCommand,
};
