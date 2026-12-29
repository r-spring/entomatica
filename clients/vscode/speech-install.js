'use strict';
// Dictate's downloads: hardware inspection, recommended whisper.cpp / Parakeet setups, and
// SHA-256-verified installation into a shared user folder. Nothing runs until the setup screen
// opens, and nothing downloads until explicitly triggered (speech-setup.js). GPLv3.
const cp = require('child_process');
const crypto = require('crypto');
const fs = require('fs');
const https = require('https');
const os = require('os');
const path = require('path');
const { isObj, isUncPath, parseJson, writeJsonAtomicAsync } = require('./host-util');
const { speechEnv } = require('./speech.js');

const MB = 1024 * 1024, GB = 1024 * MB, TAG = 'b5907', RECORD = 'entomatica-speech.json', STALLED_MS = 60000, BLOCK = 4 * MB;
const RELEASE = `https://github.com/ggml-org/whisper.cpp/releases/download/${TAG}/`;
const PARAKEET = 'https://huggingface.co/ggml-org/parakeet-GGUF/resolve/35156454d1a39de06863303dd209fd2bed6ee079/';
const WHISPER = 'https://huggingface.co/ggerganov/whisper.cpp/resolve/5359861c739e955e79d9a303bcbc70fb988958b1/';

const PROGRAMS = {
  'win-nvidia': { name: 'Speech programs for NVIDIA cards', platform: 'win32', arch: 'x64', gpu: true, inner: 'Release', unpacked: 1268 * MB, url: RELEASE + 'whisper-bin-win-cuda-12.4.0-x64.zip', size: 735571214, sha256: '34f872ce724ca1ff0a4afca481853e5ee74250f8cb22153e499f953562846039' },
  'win-processor': { name: 'Speech programs', platform: 'win32', arch: 'x64', gpu: false, inner: 'Release', unpacked: 30 * MB, url: RELEASE + 'whisper-bin-x64.zip', size: 9168428, sha256: 'ecca07b277d943e9b9f4712856a144b857271a6b333104e511e1988e80db582b' },
  'linux-processor': { name: 'Speech programs', platform: 'linux', arch: 'x64', gpu: false, inner: 'whisper-bin-ubuntu-x64', unpacked: 40 * MB, url: RELEASE + 'whisper-bin-ubuntu-x64.tar.gz', size: 10413708, sha256: 'a6199027fe5b4239c84171d2bca4c0ff44ec86a515494d5a39b237b212d429bd' },
  'linux-processor-arm64': { name: 'Speech programs', platform: 'linux', arch: 'arm64', gpu: false, inner: 'whisper-bin-ubuntu-arm64', unpacked: 20 * MB, url: RELEASE + 'whisper-bin-ubuntu-arm64.tar.gz', size: 4623550, sha256: 'da2e86ac058e1db0281167355428665b82c0d92e4506d186a3894bec55ceefef' },
};
const MODELS = {
  'parakeet-large': { name: 'Parakeet model', provider: 'parakeet', url: PARAKEET + 'ggml-parakeet-tdt-0.6b-v3-q8_0.bin', size: 668757119, sha256: '4d64e9e96c2792186d072fde0034df0ad670cf680a2f53069052ead827fd600e' },
  'parakeet-small': { name: 'Parakeet model', provider: 'parakeet', url: PARAKEET + 'ggml-parakeet-tdt-0.6b-v3-q4_k.bin', size: 415611879, sha256: '8b205b8b39c6535e153de6fb11c51db46125d45c4f16ba496fe41a0fe71b885e' },
  'whisper-turbo': { name: 'Whisper Turbo model', provider: 'local', url: WHISPER + 'ggml-large-v3-turbo-q5_0.bin', size: 574041195, sha256: '394221709cd5ad1f40c46e6031ca61bce88931e6e088c188294c6d5a55ffa7e2' },
  'whisper-base-en': { name: 'Whisper Base model, English', provider: 'local', url: WHISPER + 'ggml-base.en-q5_1.bin', size: 59721011, sha256: '4baf70dd0d7c4247ba2b81fafd9c01005ac77c2f9ef064e00dcf195d0e2fdd2f' },
  'whisper-base': { name: 'Whisper Base model', provider: 'local', url: WHISPER + 'ggml-base-q5_1.bin', size: 59707625, sha256: '422f1ae452ade6f30a004d7e5c6a43195e4433bc370bf23fac9cc591f01a8898' },
};
const PARAKEET_LANGUAGES = new Set('bg cs da de el en es et fi fr hr hu it lt lv mt nl pl pt ro ru sk sl sv uk'.split(' '));
const fileOf = (e) => e.url.slice(e.url.lastIndexOf('/') + 1);
const gigabytes = (b) => `${Math.round(b / GB)} GB`;
const cardRuns = (gpu) => Boolean(gpu && gpu.driver >= 551 && gpu.memory >= 4 * GB * 0.95);
const readObjAsync = async (file) => {
  try {
    const v = parseJson(await fs.promises.readFile(file, 'utf8'), {});
    return isObj(v) ? v : {};
  } catch { return {}; }
};
const sizeOfAsync = (file) => fs.promises.stat(file).then((s) => (s.isFile() ? s.size : -1), () => -1);
const isExecBinAsync = async (file, plat) => {
  if ((await sizeOfAsync(file)) <= 0) return false;
  if (plat === 'win32' || process.platform === 'win32') return true;
  return fs.promises.access(file, fs.constants.X_OK).then(() => true, () => false);
};
const existsAsync = (file) => fs.promises.access(file).then(() => true, () => false);
const runProgram = (file, args, { signal, timeout = 0, env } = {}) => new Promise((res, rej) => {
  cp.execFile(file, args, { windowsHide: true, encoding: 'utf8', signal, timeout, maxBuffer: MB, ...(env ? { env } : {}) }, (e, out) => (e ? rej(e) : res(String(out || ''))));
});

async function readSystem({ platform = process.platform, arch = process.arch, env = process.env, memory = os.totalmem(), threads = os.cpus().length, run = runProgram, exists = fs.existsSync } = {}) {
  const system = { platform, arch, memory, threads, gpu: null, gpuNote: '' };
  let smi;
  if (platform === 'win32') {
    const winSmi = path.join(env.SystemRoot || env.SYSTEMROOT || 'C:\\Windows', 'System32', 'nvidia-smi.exe');
    if (exists(winSmi)) smi = winSmi;
  } else if (platform === 'linux') {
    for (const dir of String(env.PATH || '/usr/bin:/bin').split(path.delimiter).filter(Boolean)) {
      const cand = path.join(dir, 'nvidia-smi');
      if (exists(cand)) { smi = cand; break; }
    }
  }
  if (!smi) return system;
  try {
    const out = await run(smi, ['--query-gpu=name,memory.total,driver_version', '--format=csv,noheader,nounits'], { timeout: 8000 });
    const cards = out
      .split(/\r?\n/).map((l) => l.split(',').map((p) => p.trim())).filter((p) => p.length === 3 && Number(p[1]) > 0)
      .map(([name, mib, driver]) => ({ name, memory: Number(mib) * MB, driver: parseInt(driver, 10) || 0 })).sort((a, b) => b.memory - a.memory);
    if (cards.length) {
      system.gpu = cards[0];
      if (platform === 'linux' && !Object.values(PROGRAMS).some((p) => p.platform === platform && p.arch === arch && p.gpu)) {
        system.gpuNote = 'Official Linux downloads run on the processor only; to use this NVIDIA card, build whisper.cpp/parakeet-cli locally and choose "My own model or program".';
      }
    } else system.gpuNote = 'An NVIDIA driver is here, but it named no card.';
  } catch { system.gpuNote = 'An NVIDIA driver is here, but it did not answer, so its card is not counted.'; }
  return system;
}

const describeSystem = (s) => [s.gpu ? `${s.gpu.name} (${gigabytes(s.gpu.memory)})` : s.platform === 'win32' || s.platform === 'linux' ? 'no NVIDIA card found' : '', `${s.threads} processor threads`, `${gigabytes(s.memory)} memory`].filter(Boolean).join(', ');

async function freeSpace(folder) {
  if (typeof folder !== 'string' || !folder || isUncPath(folder)) return undefined;
  for (let at = folder; ; at = path.dirname(at)) {
    try { const s = await fs.promises.statfs(at); return s.bavail * s.bsize; }
    catch (err) { if (err.code !== 'ENOENT' || path.dirname(at) === at) return undefined; }
  }
}

function setupsFor(system, language = 'en') {
  const lang = String(language || 'en').toLowerCase().split('-')[0];
  const findProg = (gpu) => Object.keys(PROGRAMS).find((id) => PROGRAMS[id].platform === system.platform && PROGRAMS[id].arch === system.arch && PROGRAMS[id].gpu === gpu);
  const card = cardRuns(system.gpu) ? findProg(true) : undefined, proc = findProg(false);
  const parakeet = PARAKEET_LANGUAGES.has(lang), strong = system.threads >= 8 && system.memory >= 8 * GB * 0.95;
  const all = [
    card && { id: 'parakeet-card', program: card, model: 'parakeet-large', name: 'Parakeet, on your NVIDIA card', about: 'Best for long dictation. It takes longer to start, so one short sentence can wait several seconds. English and 24 other European languages.' },
    card && { id: 'whisper-card', program: card, model: 'whisper-turbo', name: 'Whisper Turbo, on your NVIDIA card', about: 'Accurate, in about 100 languages.' },
    proc && { id: 'parakeet-processor', program: proc, model: 'parakeet-small', name: 'Parakeet, on the processor', about: 'Starts quickly, so a short sentence comes back soonest. A much smaller download. English and 24 other European languages.' },
    proc && { id: 'whisper-processor', program: proc, model: lang === 'en' ? 'whisper-base-en' : 'whisper-base', name: 'Whisper Base, on the processor', about: 'The smallest download, for any computer. It makes more mistakes.' },
  ].filter(Boolean);
  const [best, why] = strong && parakeet && proc && (!card || system.threads >= 16)
    ? ['parakeet-processor', 'your processor and memory are enough, and it starts quickly']
    : card
      ? [parakeet ? 'parakeet-card' : 'whisper-card', parakeet ? 'your graphics card can do more than this processor' : 'your graphics card can run it, and Parakeet does not write your language']
      : ['whisper-processor', parakeet ? 'it is the lightest, for this processor and memory' : 'Parakeet does not write your language'];
  return all.map((s) => ({ ...s, recommended: s.id === best, why: s.id === best ? why : '' })).sort((a, b) => b.recommended - a.recommended);
}

function defaultFolder({ platform = process.platform, env = process.env, home = os.homedir() } = {}) {
  if (env.ENTOMATICA_HOME && path.isAbsolute(env.ENTOMATICA_HOME)) return path.join(env.ENTOMATICA_HOME, 'speech');
  if (platform === 'win32') return path.join(env.LOCALAPPDATA || path.join(home, 'AppData', 'Local'), 'Entomatica', 'speech');
  if (platform === 'darwin') return path.join(home, 'Library', 'Application Support', 'Entomatica', 'speech');
  return path.join(env.XDG_DATA_HOME && path.isAbsolute(env.XDG_DATA_HOME) ? env.XDG_DATA_HOME : path.join(home, '.local', 'share'), 'entomatica', 'speech');
}

const pointerFile = (where) => path.join(path.dirname(defaultFolder(where)), 'speech-folder.json');
async function knownFolder(where) {
  const { folder } = await readObjAsync(pointerFile(where));
  return typeof folder === 'string' && !isUncPath(folder) && path.isAbsolute(folder) && await existsAsync(path.join(folder, RECORD)) ? folder : defaultFolder(where);
}
const folderIn = (picked) => (/^(entomatica speech|speech)$/i.test(path.basename(picked)) || fs.existsSync(path.join(picked, RECORD)) ? picked : path.join(picked, 'Entomatica Speech'));
const programFolder = (folder, id) => path.join(folder, 'programs', `${id}-${TAG}`);
const programFile = (folder, id, provider) => path.join(programFolder(folder, id), PROGRAMS[id].inner, (provider === 'parakeet' ? 'parakeet-cli' : 'whisper-cli') + (PROGRAMS[id].platform === 'win32' ? '.exe' : ''));
const modelFile = (folder, id) => path.join(folder, 'models', fileOf(MODELS[id]));

async function installedIn(folder) {
  const rec = await readObjAsync(path.join(folder, RECORD)), listed = (k) => (Array.isArray(rec[k]) ? rec[k] : []);
  const progList = listed('programs'), modelList = listed('models');
  const [programs, models] = await Promise.all([
    Promise.all(Object.keys(PROGRAMS).filter((id) => progList.includes(`${id}-${TAG}`)).map(async (id) => {
      const [a, b] = await Promise.all([
        isExecBinAsync(programFile(folder, id, 'parakeet'), PROGRAMS[id].platform),
        isExecBinAsync(programFile(folder, id, 'local'), PROGRAMS[id].platform),
      ]);
      return a && b ? id : null;
    })),
    Promise.all(Object.keys(MODELS).filter((id) => modelList.includes(fileOf(MODELS[id]))).map(async (id) => (
      (await sizeOfAsync(modelFile(folder, id))) === MODELS[id].size ? id : null
    ))),
  ]);
  return { programs: programs.filter(Boolean), models: models.filter(Boolean) };
}

function needs(setup, have) {
  const program = setup.program && !have.programs.includes(setup.program) ? PROGRAMS[setup.program] : undefined;
  const model = setup.model && !have.models.includes(setup.model) ? MODELS[setup.model] : undefined;
  const files = [program, model].filter(Boolean).map((e) => ({ name: e.name, file: fileOf(e), from: new URL(e.url).hostname, size: e.size }));
  return { files, download: files.reduce((s, f) => s + f.size, 0), room: (program ? program.size + program.unpacked : 0) + (model ? model.size : 0) };
}

function openUrl(url, signal, hops = 5) {
  return new Promise((resolve, reject) => {
    let parsed;
    try { parsed = new URL(url); } catch { return reject(new Error('The download address is not a valid URL')); }
    const { protocol, hostname } = parsed;
    if (protocol !== 'https:' || !hops) return reject(new Error(`${hostname} sent the download somewhere it should not go`));
    https.get(url, { signal, highWaterMark: BLOCK, headers: { 'user-agent': 'entomatica' } }, (res) => {
      if (res.statusCode < 300 || res.statusCode >= 400 || !res.headers.location) return resolve({ status: res.statusCode, body: res });
      res.resume();
      let next;
      try { next = new URL(res.headers.location, url).href; } catch { return reject(new Error(`${hostname} sent an invalid redirect address`)); }
      return resolve(openUrl(next, signal, hops - 1));
    }).on('error', (err) => reject(new Error(`${hostname} could not be reached (${err.message})`)));
  });
}

async function download(entry, to, { signal, onBytes = () => {}, open = openUrl }) {
  const part = `${to}.${process.pid}.part`, from = new URL(entry.url).hostname, stalled = new AbortController();
  await fs.promises.mkdir(path.dirname(to), { recursive: true });
  let timer, file;
  const alive = () => { clearTimeout(timer); timer = setTimeout(() => stalled.abort(), STALLED_MS); };
  try {
    alive();
    file = await fs.promises.open(part, 'w');
    const { status, body } = await open(entry.url, AbortSignal.any([signal, stalled.signal]));
    if (status !== 200) { body?.destroy?.(); throw new Error(`${from} answered ${status} for ${fileOf(entry)}`); }
    const hash = crypto.createHash('sha256');
    let got = 0, held = [], bytes = 0;
    const flush = async () => { const blk = Buffer.concat(held, bytes); held = []; bytes = 0; hash.update(blk); await file.appendFile(blk); };
    for await (const chunk of body) {
      got += chunk.length;
      if (got > entry.size) throw new Error(`${fileOf(entry)} from ${from} is larger than it should be`);
      alive(); held.push(chunk); bytes += chunk.length;
      if (bytes >= BLOCK) await flush();
      onBytes(got);
    }
    await flush(); await file.close(); file = undefined;
    if (got !== entry.size || hash.digest('hex') !== entry.sha256) throw new Error(`${fileOf(entry)} from ${from} is not the file expected, so it was thrown away`);
    await moveFolder(part, to);
  } catch (err) {
    if (signal.aborted) throw Object.assign(new Error('Cancelled'), { name: 'AbortError' });
    if (stalled.signal.aborted) throw new Error(`${from} stopped sending. Check the connection and try again`);
    throw err.code === 'ECONNRESET' ? new Error(`${from} closed the connection. Try again`) : err;
  } finally {
    clearTimeout(timer);
    if (file) await file.close().catch(() => {});
    await fs.promises.rm(part, { force: true }).catch(() => {});
  }
}

async function clearHalfDone(folder) {
  const running = (pid) => { try { return process.kill(pid, 0); } catch (e) { return e.code !== 'ESRCH'; } };
  for (const inner of ['downloads', 'models', 'programs']) {
    for (const name of await fs.promises.readdir(path.join(folder, inner)).catch(() => [])) {
      const [, pid] = /\.(\d+)\.(?:part|new)$/.exec(name) || [];
      if (pid && !running(Number(pid))) await fs.promises.rm(path.join(folder, inner, name), { recursive: true, force: true }).catch(() => {});
    }
  }
  // A whole archive is there only while it is unpacked. One nobody is unpacking was left by a closed window.
  if ((await fs.promises.readdir(path.join(folder, 'programs')).catch(() => [])).some((name) => name.endsWith('.new'))) return;
  for (const entry of Object.values(PROGRAMS)) await fs.promises.rm(path.join(folder, 'downloads', fileOf(entry)), { force: true }).catch(() => {});
}

// Tried again for a while: a virus scanner may hold what was just written.
async function moveFolder(from, to) {
  for (let i = 0; ; i++) {
    try { return await fs.promises.rename(from, to); } catch (err) {
      if (i >= 20 || !['EPERM', 'EBUSY', 'EACCES'].includes(err.code)) throw err;
      await new Promise((r) => setTimeout(r, 500));
    }
  }
}

function resolveTar(platform, env) {
  if (platform === 'win32') return path.join(env.SystemRoot || env.SYSTEMROOT || 'C:\\Windows', 'System32', 'tar.exe');
  for (const cand of ['/usr/bin/tar', '/bin/tar']) if (fs.existsSync(cand)) return cand;
  return 'tar';
}

async function unpack(id, archive, folder, { signal, run, env = process.env }) {
  const to = programFolder(folder, id), next = `${to}.${process.pid}.new`;
  const platform = PROGRAMS[id].platform;
  const tar = resolveTar(platform, env);
  try {
    await fs.promises.mkdir(next, { recursive: true });
    const tarFlag = /\.(?:tar\.gz|tgz)$/i.test(archive) ? '-xzf' : '-xf';
    await run(tar, [tarFlag, archive, '-C', next], { signal, env: speechEnv(null, env, platform) });
    for (const provider of ['parakeet', 'local']) {
      const inside = path.join(next, path.relative(to, programFile(folder, id, provider)));
      if ((await sizeOfAsync(inside)) <= 0) throw new Error(`${path.basename(inside)} is not in ${path.basename(archive)}`);
      if (platform !== 'win32') {
        try { await fs.promises.chmod(inside, 0o755); } catch { /* ignore */ }
      }
    }
    await fs.promises.rm(to, { recursive: true, force: true, maxRetries: 5, retryDelay: 200 });
    await moveFolder(next, to);
  } finally { await fs.promises.rm(next, { recursive: true, force: true, maxRetries: 5, retryDelay: 200 }).catch(() => {}); }
}

async function install(setup, { folder, signal, onProgress = () => {}, open, run = runProgram, where, ownModel, system }) {
  if (typeof folder !== 'string' || isUncPath(folder) || !path.isAbsolute(folder)) throw new Error('The folder must be a local full path');
  if (signal?.aborted) throw Object.assign(new Error('Cancelled'), { name: 'AbortError' });
  await clearHalfDone(folder);
  const have = await installedIn(folder), need = needs(setup, have), free = await freeSpace(folder);
  if (need.room && free !== undefined && free < need.room + 200 * MB) throw new Error(`There is not enough room in ${folder}: it needs ${(need.room / GB).toFixed(1)} GB and ${(free / GB).toFixed(1)} GB is free`);
  await fs.promises.mkdir(folder, { recursive: true });
  let before = 0;
  const bytes = (what) => (got) => onProgress({ what, got: before + got, total: need.download });
  const note = async (key, value) => {
    const file = path.join(folder, RECORD), rec = await readObjAsync(file);
    rec.version = 1; rec[key] = [...new Set([...(Array.isArray(rec[key]) ? rec[key] : []), value])];
    await writeJsonAtomicAsync(file, rec, 2);
  };
  if (setup.program && !have.programs.includes(setup.program)) {
    const entry = PROGRAMS[setup.program], archive = path.join(folder, 'downloads', fileOf(entry));
    try {
      await download(entry, archive, { signal, open, onBytes: bytes(entry.name) });
      before += entry.size;
      onProgress({ what: 'Unpacking the speech programs', got: before, total: need.download });
      await unpack(setup.program, archive, folder, { signal, run });
    } finally {
      await fs.promises.rm(archive, { force: true }).catch(() => {});
      await fs.promises.rmdir(path.dirname(archive)).catch(() => {});
    }
    await note('programs', `${setup.program}-${TAG}`);
  }
  if (setup.model && !have.models.includes(setup.model)) {
    const entry = MODELS[setup.model];
    await download(entry, modelFile(folder, setup.model), { signal, open, onBytes: bytes(entry.name) });
    await note('models', fileOf(entry));
  }
  await writeJsonAtomicAsync(pointerFile(where), { folder }, 2);
  return settingsFor(setup, folder, { ownModel, system });
}

function settingsFor(setup, folder, { ownModel, system } = {}) {
  const provider = ownModel ? ownModel.provider : MODELS[setup.model].provider;
  const model = ownModel ? ownModel.path : modelFile(folder, setup.model), program = programFile(folder, setup.program, provider);
  if (provider !== 'parakeet') return { provider, whisperPath: program, modelPath: model };
  const gpu = PROGRAMS[setup.program].gpu, threads = system?.threads || os.cpus().length;
  return { provider, parakeetPath: program, parakeetModelPath: model, parakeetUseGpu: gpu, parakeetThreads: gpu ? 4 : Math.max(1, Math.min(8, Math.floor(threads / 2))) };
}

module.exports = { TAG, PROGRAMS, MODELS, readSystem, describeSystem, freeSpace, setupsFor, defaultFolder, knownFolder, folderIn, installedIn, needs, download, install, settingsFor, resolveTar };
