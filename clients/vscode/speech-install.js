'use strict';
// Dictate's downloads: what this computer can run, which speech program and model suit it, and
// installing them in one folder that every profile and editor of this user shares. Nothing here runs
// until the setup screen is opened, and nothing is downloaded until its button is pressed
// (speech-setup.js).
//
// Every download is named below with its exact version, size and SHA-256, and a file that does not
// match is thrown away. The programs are the official builds of whisper.cpp, which holds both
// whisper-cli and parakeet-cli; the models are the ones its authors publish. New to this project.
// This file is GPLv3, as the rest of the sidebar.
const cp = require('child_process');
const crypto = require('crypto');
const fs = require('fs');
const https = require('https');
const os = require('os');
const path = require('path');

const MB = 1024 * 1024;
const GB = 1024 * MB;

// ---- What can be downloaded ---------------------------------------------------------------------

const TAG = 'b5907';
const RELEASE = `https://github.com/ggml-org/whisper.cpp/releases/download/${TAG}/`;
const PARAKEET = 'https://huggingface.co/ggml-org/parakeet-GGUF/resolve/35156454d1a39de06863303dd209fd2bed6ee079/';
const WHISPER = 'https://huggingface.co/ggerganov/whisper.cpp/resolve/5359861c739e955e79d9a303bcbc70fb988958b1/';

// `inner` is the folder the programs are in once unpacked; `unpacked` is about how much room they take.
const PROGRAMS = {
  'win-nvidia': {
    name: 'Speech programs for NVIDIA cards', platform: 'win32', arch: 'x64', gpu: true, inner: 'Release', unpacked: 1268 * MB,
    url: RELEASE + 'whisper-bin-win-cuda-12.4.0-x64.zip', size: 735571214, sha256: '34f872ce724ca1ff0a4afca481853e5ee74250f8cb22153e499f953562846039',
  },
  'win-processor': {
    name: 'Speech programs', platform: 'win32', arch: 'x64', gpu: false, inner: 'Release', unpacked: 30 * MB,
    url: RELEASE + 'whisper-bin-x64.zip', size: 9168428, sha256: 'ecca07b277d943e9b9f4712856a144b857271a6b333104e511e1988e80db582b',
  },
  'linux-processor': {
    name: 'Speech programs', platform: 'linux', arch: 'x64', gpu: false, inner: 'whisper-bin-ubuntu-x64', unpacked: 40 * MB,
    url: RELEASE + 'whisper-bin-ubuntu-x64.tar.gz', size: 10413708, sha256: 'a6199027fe5b4239c84171d2bca4c0ff44ec86a515494d5a39b237b212d429bd',
  },
};
const MODELS = {
  'parakeet-large': { name: 'Parakeet model', provider: 'parakeet', url: PARAKEET + 'ggml-parakeet-tdt-0.6b-v3-q8_0.bin', size: 668757119, sha256: '4d64e9e96c2792186d072fde0034df0ad670cf680a2f53069052ead827fd600e' },
  'parakeet-small': { name: 'Parakeet model', provider: 'parakeet', url: PARAKEET + 'ggml-parakeet-tdt-0.6b-v3-q4_k.bin', size: 415611879, sha256: '8b205b8b39c6535e153de6fb11c51db46125d45c4f16ba496fe41a0fe71b885e' },
  'whisper-turbo': { name: 'Whisper Turbo model', provider: 'local', url: WHISPER + 'ggml-large-v3-turbo-q5_0.bin', size: 574041195, sha256: '394221709cd5ad1f40c46e6031ca61bce88931e6e088c188294c6d5a55ffa7e2' },
  'whisper-base-en': { name: 'Whisper Base model, English', provider: 'local', url: WHISPER + 'ggml-base.en-q5_1.bin', size: 59721011, sha256: '4baf70dd0d7c4247ba2b81fafd9c01005ac77c2f9ef064e00dcf195d0e2fdd2f' },
  'whisper-base': { name: 'Whisper Base model', provider: 'local', url: WHISPER + 'ggml-base-q5_1.bin', size: 59707625, sha256: '422f1ae452ade6f30a004d7e5c6a43195e4433bc370bf23fac9cc591f01a8898' },
};
const fileOf = (entry) => entry.url.slice(entry.url.lastIndexOf('/') + 1);

// The languages Parakeet v3 writes. Anything else needs Whisper.
const PARAKEET_LANGUAGES = new Set('bg cs da de el en es et fi fr hr hu it lt lv mt nl pl pt ro ru sk sl sv uk'.split(' '));

// ---- This computer ------------------------------------------------------------------------------

function runProgram(file, args, { signal, timeout = 0 } = {}) {
  return new Promise((resolve, reject) => {
    cp.execFile(file, args, { windowsHide: true, encoding: 'utf8', signal, timeout, maxBuffer: MB }, (error, stdout) => (error ? reject(error) : resolve(String(stdout || ''))));
  });
}

// Its memory, processor threads and, on Windows, its NVIDIA card as the driver's own nvidia-smi says
// it. `gpuNote` is said when a driver is there and did not answer, which is not the same as no card.
async function readSystem({ platform = process.platform, arch = process.arch, env = process.env, memory = os.totalmem(), threads = os.cpus().length, run = runProgram, exists = fs.existsSync } = {}) {
  const system = { platform, arch, memory, threads, gpu: null, gpuNote: '' };
  if (platform !== 'win32') return system; // no official NVIDIA build to download elsewhere
  const smi = path.join(env.SystemRoot || env.SYSTEMROOT || 'C:\\Windows', 'System32', 'nvidia-smi.exe');
  if (!exists(smi)) return system;
  try {
    const cards = (await run(smi, ['--query-gpu=name,memory.total,driver_version', '--format=csv,noheader,nounits'], { timeout: 8000 }))
      .split(/\r?\n/)
      .map((line) => line.split(',').map((part) => part.trim()))
      .filter((parts) => parts.length === 3 && Number(parts[1]) > 0)
      .map(([name, mib, driver]) => ({ name, memory: Number(mib) * MB, driver: parseInt(driver, 10) || 0 }))
      .sort((a, b) => b.memory - a.memory);
    if (cards.length) system.gpu = cards[0];
    else system.gpuNote = 'An NVIDIA driver is here, but it named no card.';
  } catch {
    system.gpuNote = 'An NVIDIA driver is here, but it did not answer, so its card is not counted.';
  }
  return system;
}

const gigabytes = (bytes) => `${Math.round(bytes / GB)} GB`;
function describeSystem(system) {
  const card = system.gpu ? `${system.gpu.name} (${gigabytes(system.gpu.memory)})` : system.platform === 'win32' ? 'no NVIDIA card found' : '';
  return [card, `${system.threads} processor threads`, `${gigabytes(system.memory)} memory`].filter(Boolean).join(', ');
}

// Free bytes where a folder is, or would be made. Undefined when it cannot be read.
async function freeSpace(folder) {
  for (let at = folder; ; at = path.dirname(at)) {
    try {
      const s = await fs.promises.statfs(at);
      return s.bavail * s.bsize;
    } catch (error) {
      if (error.code !== 'ENOENT' || path.dirname(at) === at) return undefined;
    }
  }
}

// ---- What suits it ------------------------------------------------------------------------------

// CUDA 12.4 asks for driver 551 or newer. 4 GB leaves room for the model and the screen.
const cardRuns = (gpu) => !!gpu && gpu.driver >= 551 && gpu.memory >= 4 * GB * 0.95;

// The setups this computer can run, the recommended one first. The recommendation is a starting point
// from what the computer has; the check after installing says how long it really takes.
// Parakeet on a large processor comes before a graphics card, because the card's libraries take longer to
// load. Single runs on a 32-thread computer with every thread busy, in seconds from Stop to the words:
//   recording     card    processor, 8 threads used    4 used
//   2 seconds     10.9    0.9
//   6 seconds      0.9    0.8
//   30 seconds     0.8    4.0                          6.1
// So the card is ahead for long recordings, and with fewer than 16 threads (half are used) it goes first.
function setupsFor(system, language = 'en') {
  const lang = String(language || 'en').toLowerCase().split('-')[0];
  const program = (gpu) => Object.keys(PROGRAMS).find((id) => PROGRAMS[id].platform === system.platform && PROGRAMS[id].arch === system.arch && PROGRAMS[id].gpu === gpu);
  const card = cardRuns(system.gpu) ? program(true) : undefined, processor = program(false);
  const parakeet = PARAKEET_LANGUAGES.has(lang), strong = system.threads >= 8 && system.memory >= 8 * GB * 0.95;
  const all = [
    card && { id: 'parakeet-card', program: card, model: 'parakeet-large', name: 'Parakeet, on your NVIDIA card', about: 'Best for long dictation. It takes longer to start, so one short sentence can wait several seconds. English and 24 other European languages.' },
    card && { id: 'whisper-card', program: card, model: 'whisper-turbo', name: 'Whisper Turbo, on your NVIDIA card', about: 'Accurate, in about 100 languages.' },
    processor && { id: 'parakeet-processor', program: processor, model: 'parakeet-small', name: 'Parakeet, on the processor', about: 'Starts quickly, so a short sentence comes back soonest. A much smaller download. English and 24 other European languages.' },
    processor && { id: 'whisper-processor', program: processor, model: lang === 'en' ? 'whisper-base-en' : 'whisper-base', name: 'Whisper Base, on the processor', about: 'The smallest download, for any computer. It makes more mistakes.' },
  ].filter(Boolean);
  const [best, why] = strong && parakeet && processor && (!card || system.threads >= 16)
    ? ['parakeet-processor', 'your processor and memory are enough, and it starts quickly']
    : card
      ? [parakeet ? 'parakeet-card' : 'whisper-card', parakeet ? 'your graphics card can do more than this processor' : 'your graphics card can run it, and Parakeet does not write your language']
      : ['whisper-processor', parakeet ? 'it is the lightest, for this processor and memory' : 'Parakeet does not write your language'];
  return all
    .map((setup) => ({ ...setup, recommended: setup.id === best, why: setup.id === best ? why : '' }))
    .sort((a, b) => b.recommended - a.recommended);
}

// ---- Where it goes ------------------------------------------------------------------------------

const RECORD = 'entomatica-speech.json';

// This user's own folder for shared program files. ENTOMATICA_HOME, which moves the command's folder,
// moves this with it.
function defaultFolder({ platform = process.platform, env = process.env, home = os.homedir() } = {}) {
  if (env.ENTOMATICA_HOME && path.isAbsolute(env.ENTOMATICA_HOME)) return path.join(env.ENTOMATICA_HOME, 'speech');
  if (platform === 'win32') return path.join(env.LOCALAPPDATA || path.join(home, 'AppData', 'Local'), 'Entomatica', 'speech');
  if (platform === 'darwin') return path.join(home, 'Library', 'Application Support', 'Entomatica', 'speech');
  return path.join(env.XDG_DATA_HOME && path.isAbsolute(env.XDG_DATA_HOME) ? env.XDG_DATA_HOME : path.join(home, '.local', 'share'), 'entomatica', 'speech');
}
// Beside the default folder: the folder really used, so that another profile finds it.
const pointerFile = (where) => path.join(path.dirname(defaultFolder(where)), 'speech-folder.json');

async function readJson(file) {
  try {
    const value = JSON.parse(await fs.promises.readFile(file, 'utf8'));
    return value && typeof value === 'object' && !Array.isArray(value) ? value : {};
  } catch {
    return {};
  }
}
async function writeJson(file, value) {
  await fs.promises.mkdir(path.dirname(file), { recursive: true });
  const next = `${file}.${process.pid}.new`;
  await fs.promises.writeFile(next, JSON.stringify(value, null, 2) + '\n');
  await fs.promises.rename(next, file);
}

// The folder to offer: where it was installed before, or the default.
async function knownFolder(where) {
  const { folder } = await readJson(pointerFile(where));
  return typeof folder === 'string' && path.isAbsolute(folder) && fs.existsSync(path.join(folder, RECORD)) ? folder : defaultFolder(where);
}

// A folder picked in a dialog gets one of its own inside it, as installers do, unless it is one already.
function folderIn(picked) {
  const own = /^(entomatica speech|speech)$/i.test(path.basename(picked)) || fs.existsSync(path.join(picked, RECORD));
  return own ? picked : path.join(picked, 'Entomatica Speech');
}

const programFolder = (folder, id) => path.join(folder, 'programs', `${id}-${TAG}`);
function programFile(folder, id, provider) {
  const name = provider === 'parakeet' ? 'parakeet-cli' : 'whisper-cli';
  return path.join(programFolder(folder, id), PROGRAMS[id].inner, name + (PROGRAMS[id].platform === 'win32' ? '.exe' : ''));
}
const modelFile = (folder, id) => path.join(folder, 'models', fileOf(MODELS[id]));

const sizeOf = (file) => {
  try {
    const s = fs.statSync(file);
    return s.isFile() ? s.size : -1;
  } catch {
    return -1;
  }
};
// What the folder's record says was installed and checked, and is still there.
async function installedIn(folder) {
  const record = await readJson(path.join(folder, RECORD));
  const listed = (key) => (Array.isArray(record[key]) ? record[key] : []);
  return {
    programs: Object.keys(PROGRAMS).filter((id) => listed('programs').includes(`${id}-${TAG}`) && sizeOf(programFile(folder, id, 'parakeet')) > 0 && sizeOf(programFile(folder, id, 'local')) > 0),
    models: Object.keys(MODELS).filter((id) => listed('models').includes(fileOf(MODELS[id])) && sizeOf(modelFile(folder, id)) === MODELS[id].size),
  };
}

// What a setup still has to download into a folder: each file, and the room it all takes.
function needs(setup, have) {
  const program = setup.program && !have.programs.includes(setup.program) ? PROGRAMS[setup.program] : undefined;
  const model = setup.model && !have.models.includes(setup.model) ? MODELS[setup.model] : undefined;
  const files = [program, model].filter(Boolean).map((entry) => ({ name: entry.name, file: fileOf(entry), from: new URL(entry.url).hostname, size: entry.size }));
  return {
    files,
    download: files.reduce((sum, file) => sum + file.size, 0),
    room: (program ? program.size + program.unpacked : 0) + (model ? model.size : 0),
  };
}

// ---- Installing ---------------------------------------------------------------------------------

const STALLED_MS = 60000;
const BLOCK = 4 * MB; // read and written in blocks this large, not in the few KB the network hands over

// Answers with { status, body }, following redirects to https addresses only. Node's https and not its
// fetch: on a busy computer the same file came at 40 to 80 MB a second with this and at 3 with fetch.
function openUrl(url, signal, hops = 5) {
  return new Promise((resolve, reject) => {
    const { protocol, hostname } = new URL(url);
    if (protocol !== 'https:' || !hops) return reject(new Error(`${hostname} sent the download somewhere it should not go`));
    const lost = (error) => reject(new Error(`${hostname} could not be reached (${error.message})`));
    https
      .get(url, { signal, highWaterMark: BLOCK, headers: { 'user-agent': 'entomatica' } }, (response) => {
        const { statusCode: status, headers } = response;
        if (status < 300 || status >= 400 || !headers.location) return resolve({ status, body: response });
        response.resume();
        return resolve(openUrl(new URL(headers.location, url).href, signal, hops - 1));
      })
      .on('error', lost);
    return undefined;
  });
}

// One file, hashed as it arrives, under another name until it is whole and matches.
async function download(entry, to, { signal, onBytes = () => {}, open = openUrl }) {
  const part = `${to}.${process.pid}.part`, from = new URL(entry.url).hostname;
  await fs.promises.mkdir(path.dirname(to), { recursive: true });
  const stalled = new AbortController();
  let timer, file;
  const alive = () => {
    clearTimeout(timer);
    timer = setTimeout(() => stalled.abort(), STALLED_MS);
  };
  try {
    alive();
    file = await fs.promises.open(part, 'w'); // before asking, so that nothing waits between the answer and reading it
    const { status, body } = await open(entry.url, AbortSignal.any([signal, stalled.signal]));
    if (status !== 200) {
      if (body && body.destroy) body.destroy();
      throw new Error(`${from} answered ${status} for ${fileOf(entry)}`);
    }
    const hash = crypto.createHash('sha256');
    let got = 0, held = [], bytes = 0;
    const write = async () => {
      const block = Buffer.concat(held, bytes);
      held = [];
      bytes = 0;
      hash.update(block);
      await file.appendFile(block);
    };
    for await (const chunk of body) {
      got += chunk.length;
      if (got > entry.size) throw new Error(`${fileOf(entry)} from ${from} is larger than it should be`);
      alive();
      held.push(chunk);
      bytes += chunk.length;
      if (bytes >= BLOCK) await write();
      onBytes(got);
    }
    await write();
    await file.close();
    file = undefined;
    if (got !== entry.size || hash.digest('hex') !== entry.sha256) throw new Error(`${fileOf(entry)} from ${from} is not the file expected, so it was thrown away`);
    await fs.promises.rename(part, to);
  } catch (error) {
    if (signal.aborted) throw Object.assign(new Error('Cancelled'), { name: 'AbortError' });
    if (stalled.signal.aborted) throw new Error(`${from} stopped sending. Check the connection and try again`);
    throw error.code === 'ECONNRESET' ? new Error(`${from} closed the connection. Try again`) : error;
  } finally {
    clearTimeout(timer);
    if (file) await file.close().catch(() => {});
    await fs.promises.rm(part, { force: true }).catch(() => {});
  }
}

// What an install left half done when its window was closed: up to a gigabyte nothing would ever use.
// The number in the name is the process that was writing it.
async function clearHalfDone(folder) {
  const running = (pid) => {
    try {
      return process.kill(pid, 0);
    } catch (error) {
      return error.code !== 'ESRCH';
    }
  };
  for (const inner of ['downloads', 'models', 'programs']) {
    for (const name of await fs.promises.readdir(path.join(folder, inner)).catch(() => [])) {
      const [, pid] = /\.(\d+)\.(?:part|new)$/.exec(name) || [];
      if (pid && !running(Number(pid))) await fs.promises.rm(path.join(folder, inner, name), { recursive: true, force: true }).catch(() => {});
    }
  }
}

// Windows' virus scanner can hold new files open for a moment.
async function moveFolder(from, to) {
  for (let i = 0; ; i += 1) {
    try {
      return await fs.promises.rename(from, to);
    } catch (error) {
      if (i >= 20 || !['EPERM', 'EBUSY', 'EACCES'].includes(error.code)) throw error;
      await new Promise((done) => setTimeout(done, 500));
    }
  }
}

// Unpacked by the system's own tar, which reads zip files on Windows 10 and later.
async function unpack(id, archive, folder, { signal, run, env = process.env }) {
  const to = programFolder(folder, id), next = `${to}.${process.pid}.new`;
  const tar = PROGRAMS[id].platform === 'win32' ? path.join(env.SystemRoot || env.SYSTEMROOT || 'C:\\Windows', 'System32', 'tar.exe') : 'tar';
  try {
    await fs.promises.mkdir(next, { recursive: true });
    await run(tar, ['-xf', archive, '-C', next], { signal });
    for (const provider of ['parakeet', 'local']) {
      const inside = path.join(next, path.relative(to, programFile(folder, id, provider)));
      if (sizeOf(inside) <= 0) throw new Error(`${path.basename(inside)} is not in ${path.basename(archive)}`);
    }
    // Only an unfinished or damaged copy of the same version can be here: a whole one is not unpacked again.
    await fs.promises.rm(to, { recursive: true, force: true, maxRetries: 5, retryDelay: 200 });
    await moveFolder(next, to);
  } finally {
    await fs.promises.rm(next, { recursive: true, force: true, maxRetries: 5, retryDelay: 200 }).catch(() => {});
  }
}

// Downloads what a setup lacks into a folder and answers with Dictate's settings for it. A setup may
// have only a program, for a model of your own (`ownModel`, { path, provider }). onProgress({ what, got,
// total }) counts bytes over every file. Cancelling leaves what was already whole and checked.
async function install(setup, { folder, signal, onProgress = () => {}, open, run = runProgram, where, ownModel, system }) {
  if (typeof folder !== 'string' || !path.isAbsolute(folder)) throw new Error('The folder must be a full path');
  await clearHalfDone(folder);
  const have = await installedIn(folder), need = needs(setup, have);
  const free = await freeSpace(folder);
  if (free !== undefined && free < need.room + 200 * MB) throw new Error(`There is not enough room in ${folder}: it needs ${(need.room / GB).toFixed(1)} GB and ${(free / GB).toFixed(1)} GB is free`);
  await fs.promises.mkdir(folder, { recursive: true });
  let before = 0;
  const bytes = (what) => (got) => onProgress({ what, got: before + got, total: need.download });
  // Read again each time, so that two windows installing different setups both stay in the record.
  const note = async (key, value) => {
    const file = path.join(folder, RECORD), record = await readJson(file);
    record.version = 1;
    record[key] = [...new Set([...(Array.isArray(record[key]) ? record[key] : []), value])];
    await writeJson(file, record);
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
      await fs.promises.rmdir(path.dirname(archive)).catch(() => {}); // only when it is empty
    }
    await note('programs', `${setup.program}-${TAG}`);
  }
  if (setup.model && !have.models.includes(setup.model)) {
    const entry = MODELS[setup.model];
    await download(entry, modelFile(folder, setup.model), { signal, open, onBytes: bytes(entry.name) });
    await note('models', fileOf(entry));
  }
  await writeJson(pointerFile(where), { folder });
  return settingsFor(setup, folder, { ownModel, system });
}

// What a setup in a folder saves: Dictate's program, and where it and its model are.
function settingsFor(setup, folder, { ownModel, system } = {}) {
  const provider = ownModel ? ownModel.provider : MODELS[setup.model].provider;
  const model = ownModel ? ownModel.path : modelFile(folder, setup.model), program = programFile(folder, setup.program, provider);
  if (provider !== 'parakeet') return { provider, whisperPath: program, modelPath: model };
  const gpu = PROGRAMS[setup.program].gpu, threads = (system && system.threads) || os.cpus().length;
  // Half of the threads are the processor's real cores; more than eight adds little.
  return { provider, parakeetPath: program, parakeetModelPath: model, parakeetUseGpu: gpu, parakeetThreads: gpu ? 4 : Math.max(1, Math.min(8, Math.floor(threads / 2))) };
}

module.exports = { TAG, PROGRAMS, MODELS, readSystem, describeSystem, freeSpace, setupsFor, defaultFolder, knownFolder, folderIn, installedIn, needs, download, install, settingsFor };
