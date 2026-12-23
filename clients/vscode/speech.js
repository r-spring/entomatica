'use strict';
// Dictate: the microphone recorded by a small local program, and the recording transcribed by local
// Whisper (whisper-cli) or local Parakeet (parakeet-cli). Nothing is sent over the network, and
// nothing is installed or downloaded. Nothing is kept after a pass: for the length of one, the audio
// and the program's text file are in this extension's private folder, which is then removed.
//
// Adapted from Robert's own Entomatical (the reference snapshot in this repository, imported from
// r-spring/entomatical, branch development/entomatica, revision 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee,
// GNU GPL version 3 by its LICENSE file):
//   src/voice.ts           (dictate: the recorder's 16 kHz PCM kept in memory, the
//                                                 silence tracker, the WAV header, Parakeet's text while
//                                                 you speak, transcribe for the local engines)
//   src/speech-process.ts  (trackSpeechChild: ask a child to end, then force it after
//                                                 two seconds; runSpeechFile with its time limit)
//   src/parakeet.ts        (speechEnv: what a speech program is given of the
//                                                 environment; parakeetArgs)
//   src/speech-settings.ts (the settings' names, and what is checked before recording)
// Changed: the cloud providers, whisper-stream's live mode, the folder search for programs and models,
// the model header checks and Parakeet's tools are not here. Silence ends a recording for both engines,
// not only Parakeet. The words are read from the text file, as the original did, and from what the
// program prints (`-np`, and `-nt` for Whisper) when that file is missing or empty. The audio and the
// text file go to a private folder of this extension (its global storage), removed after each pass,
// not the workspace. Settings are read from
// `entomatica.speech.*`, and Entomatical's are only read, when you ask to copy them.
const cp = require('child_process');
const fs = require('fs');
const path = require('path');

const ENGINES = { local: 'Local Whisper', parakeet: 'Local Parakeet' };
const SILENCE_MIN = 0.5;
const SILENCE_MAX = 60;
// Mean level of 16-bit samples (0-32767) at or above which a 100 ms chunk counts as speech. The
// original measured it on Robert's microphone: a quiet room about 5-7, speech a median of 170.
const SPEECH_LEVEL = 40;
// At most two minutes of 16 kHz mono 16-bit audio in one recording.
const MAX_AUDIO_BYTES = 120 * 32000;
const INITIAL_WAV_CAPACITY = 44 + 128 * 1024;
// Seconds of new audio between two passes of Parakeet's text while you speak.
const LIVE_STEP_SECONDS = 1;
const RECORD_LIMIT_MS = 120000;
const TRANSCRIBE_LIMIT_MS = 120000;
// The boxes a page may dictate into: its New task prompt, or the line typed into a held session.
const TARGET = /^(prompt|type:\d{1,9})$/;

// ---- Settings -----------------------------------------------------------------------------------

// What Dictate is set up with, from entomatica.speech.*: `get(key, fallback)` reads one setting.
function speechSettings(get) {
  const provider = get('provider', 'off');
  const engine = provider === 'local' || provider === 'parakeet' ? provider : 'off';
  const parakeet = engine === 'parakeet';
  const text = (key) => (typeof get(key, '') === 'string' ? get(key, '').trim() : '');
  return {
    provider: engine,
    executable: text(parakeet ? 'parakeetPath' : 'whisperPath'),
    modelPath: text(parakeet ? 'parakeetModelPath' : 'modelPath'),
    language: text('language') || 'en',
    silenceSeconds: get('silenceSeconds', 4),
    parakeet: { threads: get('parakeetThreads', 4), useGpu: get('parakeetUseGpu', true), gpuDevice: get('parakeetGpuDevice', 0) },
  };
}

const isFile = (file) => {
  try {
    return fs.statSync(file).isFile();
  } catch {
    return false;
  }
};

// Why Dictate cannot record with these settings, in words, or '' when it can. Checked before the
// microphone is opened.
function setupProblem(options) {
  if (options.provider === 'off') return 'no speech program is chosen';
  const engine = ENGINES[options.provider];
  const missing = [];
  for (const [label, value] of [[`${engine}'s program`, options.executable], [`${engine}'s model`, options.modelPath]]) {
    if (!value) missing.push(`${label} is not chosen`);
    else if (!path.isAbsolute(value) || !isFile(value)) missing.push(`${label} was not found at ${value}`);
  }
  if (missing.length) return missing.join(', and ');
  const name = path.basename(options.executable);
  if (options.provider === 'parakeet' && !/^parakeet-cli(\.exe)?$/i.test(name)) return `Local Parakeet runs parakeet-cli, not ${name}`;
  if (options.provider === 'local' && /^parakeet-cli(\.exe)?$/i.test(name)) return 'Local Whisper runs whisper-cli, not parakeet-cli';
  if (!/^(auto|[a-z]{2,3}(-[a-zA-Z]{2,4})?)$/.test(options.language)) return 'the language must be a code such as en, or auto';
  const silence = options.silenceSeconds;
  if (!(typeof silence === 'number' && Number.isFinite(silence) && silence >= SILENCE_MIN && silence <= SILENCE_MAX)) {
    return `the seconds of silence must be between ${SILENCE_MIN} and ${SILENCE_MAX}`;
  }
  if (options.provider === 'parakeet') {
    const p = options.parakeet;
    if (!Number.isSafeInteger(p.threads) || p.threads < 1) return 'Parakeet\u2019s threads must be a whole number of 1 or more';
    if (!Number.isSafeInteger(p.gpuDevice) || p.gpuDevice < 0) return 'Parakeet\u2019s GPU device must be a whole number of 0 or more';
    if (typeof p.useGpu !== 'boolean') return 'Parakeet\u2019s Use GPU must be on or off';
  }
  return '';
}

// ---- The programs -------------------------------------------------------------------------------

// What a speech program is given of the environment: what the system, its libraries, the sound
// system and the GPU need, and nothing that looks like a key or a token.
const SPEECH_ENV_EXACT = new Set([
  'PATH', 'PATHEXT', 'HOME', 'USER', 'LOGNAME', 'SHELL', 'LANG', 'TZ', 'TERM', 'TMPDIR', 'TMP', 'TEMP',
  'XDG_RUNTIME_DIR', 'XDG_CONFIG_HOME', 'XDG_CACHE_HOME', 'XDG_DATA_HOME', 'DISPLAY', 'WAYLAND_DISPLAY', 'DBUS_SESSION_BUS_ADDRESS',
  'PULSE_SERVER', 'PULSE_COOKIE', 'PULSE_LATENCY_MSEC', 'PIPEWIRE_REMOTE', 'PIPEWIRE_RUNTIME_DIR',
  'LD_LIBRARY_PATH', 'DYLD_LIBRARY_PATH', 'DYLD_FALLBACK_LIBRARY_PATH', '__CF_USER_TEXT_ENCODING',
  'SYSTEMROOT', 'WINDIR', 'COMSPEC', 'OS', 'NUMBER_OF_PROCESSORS', 'PROCESSOR_ARCHITECTURE', 'PROCESSOR_IDENTIFIER', 'PROCESSOR_LEVEL', 'PROCESSOR_REVISION',
  'USERPROFILE', 'HOMEDRIVE', 'HOMEPATH', 'APPDATA', 'LOCALAPPDATA', 'PROGRAMDATA', 'PROGRAMFILES', 'PROGRAMFILES(X86)', 'COMMONPROGRAMFILES', 'COMMONPROGRAMFILES(X86)',
  'CUDA_PATH', 'CUDA_VISIBLE_DEVICES', 'HIP_VISIBLE_DEVICES', 'ROCR_VISIBLE_DEVICES',
]);
const SPEECH_ENV_PREFIX = /^(?:LC_|ALSA_|GGML_|VK_|VULKAN_|OMP_|OPENBLAS_|PARAKEET_|WHISPER_|CUDA_PATH_)/i;
const SPEECH_ENV_SECRET = /(?:KEY|TOKEN|SECRET|PASSWORD|PASSWD|AUTH|CREDENTIAL|COOKIE)$/i;
// On Linux the program's own folder goes first on LD_LIBRARY_PATH, so that a folder that was moved
// still loads the libraries beside it.
function speechEnv(executable, sourceEnv = process.env, platform = process.platform) {
  const env = {};
  for (const [key, value] of Object.entries(sourceEnv)) {
    if (value !== undefined && (SPEECH_ENV_EXACT.has(key.toUpperCase()) || (SPEECH_ENV_PREFIX.test(key) && !SPEECH_ENV_SECRET.test(key)))) env[key] = value;
  }
  if (platform === 'linux' && executable && path.isAbsolute(executable)) env.LD_LIBRARY_PATH = [path.dirname(executable), env.LD_LIBRARY_PATH].filter(Boolean).join(':');
  return env;
}

// The recorder: 16 kHz mono signed 16-bit PCM on its output until it is ended. On Windows the one
// built from recorder/recorder.cs when this sidebar is packaged, which records the default input
// device with Windows' own waveIn; on Linux arecord from alsa-utils, on the default device.
function recorderFor(extensionFolder, platform = process.platform) {
  if (platform === 'win32') return { file: path.join(extensionFolder, 'bin', 'entomatica-rec.exe'), args: [] };
  return { file: 'arecord', args: ['-q', '-f', 'S16_LE', '-r', '16000', '-c', '1', '-t', 'raw', '-'] };
}

// One child process, and a way to end it: asked first, then forced two seconds later if it is still
// running. `closed` settles once it has gone.
function trackChild(child) {
  let settled = false, terminating = false, escalation, exitGrace;
  const closed = new Promise((resolve) => {
    const finish = () => {
      if (settled) return;
      settled = true;
      clearTimeout(escalation);
      clearTimeout(exitGrace);
      resolve();
    };
    const onExit = () => {
      if (settled || exitGrace) return;
      clearTimeout(escalation);
      exitGrace = setTimeout(() => {
        if (child.stdout && child.stdout.destroy) child.stdout.destroy();
        if (child.stderr && child.stderr.destroy) child.stderr.destroy();
        finish();
      }, 1500);
      if (exitGrace.unref) exitGrace.unref();
    };
    child.once('close', finish);
    child.once('exit', onExit);
    if ((child.exitCode !== null && child.exitCode !== undefined) || (child.signalCode !== null && child.signalCode !== undefined)) onExit();
    child.on('error', () => {
      if (!child.pid) finish();
    });
  });
  const running = () => !settled && child.pid && (child.exitCode === null || child.exitCode === undefined) && (child.signalCode === null || child.signalCode === undefined);
  const terminate = () => {
    if (terminating || settled) return;
    terminating = true;
    const signal = () => {
      if (!running()) return;
      escalation = setTimeout(() => {
        if (running()) child.kill('SIGKILL');
      }, 2000);
      if (escalation.unref) escalation.unref();
      child.kill('SIGTERM');
    };
    if (child.pid) signal();
    else child.once('spawn', signal);
  };
  return { closed, terminate };
}

const aborted = () => Object.assign(new Error('Cancelled'), { name: 'AbortError' });

// Run a speech program with arguments, never through a shell, and answer with what it printed on
// its output. A line starting `error:` on its error output is a failure: parakeet-cli can say one and
// still end with 0, as the original found. Its output holds your words, which may start that way, so
// it is not read for errors. Ended when `signal` aborts, or after the time limit.
function runFile(file, args, signal, limitMs = TRANSCRIBE_LIMIT_MS) {
  return new Promise((resolve, reject) => {
    if (signal.aborted) return reject(aborted());
    let timedOut = false, tracked;
    const stop = () => tracked && tracked.terminate();
    const timer = setTimeout(() => {
      timedOut = true;
      stop();
    }, limitMs);
    signal.addEventListener('abort', stop, { once: true });
    const child = cp.execFile(file, args, { env: speechEnv(file), windowsHide: true, encoding: 'utf8', maxBuffer: 4 * 1024 * 1024 }, (error, stdout, stderr) => {
      clearTimeout(timer);
      signal.removeEventListener('abort', stop);
      if (signal.aborted) return reject(aborted());
      if (timedOut) return reject(new Error(`timed out after ${Math.round(limitMs / 1000)} s`));
      if (error) return reject(error);
      if (/^error:/m.test(String(stderr || ''))) return reject(new Error('the program said it failed'));
      resolve(String(stdout || ''));
    });
    tracked = child && typeof child.once === 'function' ? trackChild(child) : undefined;
  });
}

// The words a program printed: its own report lines, timestamps and tags such as [BLANK_AUDIO]
// taken out. `-np` leaves the words on its output (Entomatical's docs/parakeet-cli.md: the CLI prints
// the text to stdout, and its diagnostics mostly elsewhere); these lines, matched exactly as the
// programs print them, are dropped in case one is printed there anyway.
const REPORT_LINE =
  /^\s*(ggml_|load_backend: |whisper_[a-z_]+:|parakeet_[a-z_]+:|main: |system_info: |output_txt: |Device \d+: |Loading Parakeet model from: |Successfully loaded Parakeet model$|Processing file: |Output written to: |Segments \(\d+\):$|Segment \d+: \[|Tokens \[\d+\]:$|\[\s*\d+\] id=)/;
function transcriptOf(stdout) {
  return String(stdout || '')
    .split(/\r?\n/)
    .filter((line) => !REPORT_LINE.test(line))
    .map((line) => line.replace(/\[\d{2}:\d{2}[:.\d]*\s*-->\s*\d{2}:\d{2}[:.\d]*\]/g, '').replace(/\[[A-Z_ ]{3,}\]/g, ''))
    .join(' ')
    .replace(/\s+/g, ' ')
    .trim();
}

function writeWavHeader(buffer, pcmLength) {
  buffer.write('RIFF', 0);
  buffer.writeUInt32LE(36 + pcmLength, 4);
  buffer.write('WAVEfmt ', 8);
  buffer.writeUInt32LE(16, 16);
  buffer.writeUInt16LE(1, 20);
  buffer.writeUInt16LE(1, 22);
  buffer.writeUInt32LE(16000, 24);
  buffer.writeUInt32LE(32000, 28);
  buffer.writeUInt16LE(2, 32);
  buffer.writeUInt16LE(16, 34);
  buffer.write('data', 36);
  buffer.writeUInt32LE(pcmLength, 40);
}

// `-otxt -of <output>` writes the words to <output>.txt, as the original had both programs do.
function engineArgs(options, audio, output) {
  if (options.provider === 'parakeet') {
    const p = options.parakeet;
    return ['-m', options.modelPath, '-t', String(p.threads), '-dev', String(p.gpuDevice), ...(p.useGpu === false ? ['-ng'] : []), '-np', '-otxt', '-of', output, '-f', audio];
  }
  return ['-m', options.modelPath, '-f', audio, '-l', options.language || 'en', '-nt', '-np', '-otxt', '-of', output];
}

// One pass of the engine over the audio so far. The audio, and the text file the program writes, are
// in a private folder of this extension, which is removed when the pass ends, however it ends. The
// words are the text file's, as with the original; only when it is missing or empty, what the
// program printed.
async function transcribe(wav, options, signal, tempRoot) {
  if (signal.aborted) throw aborted();
  await fs.promises.mkdir(tempRoot, { recursive: true });
  const dir = await fs.promises.mkdtemp(path.join(tempRoot, 'speech-'));
  try {
    const audio = path.join(dir, 'audio.wav'), output = path.join(dir, 'transcript');
    await fs.promises.writeFile(audio, wav, { mode: 0o600 });
    const stdout = await runFile(options.executable, engineArgs(options, audio, output), signal);
    if (signal.aborted) throw aborted();
    const written = await fs.promises.readFile(output + '.txt', 'utf8').then((text) => text.replace(/\s+/g, ' ').trim(), () => '');
    return written || transcriptOf(stdout);
  } catch (error) {
    if (signal.aborted) throw error;
    throw new Error(
      options.provider === 'parakeet'
        ? 'Local Parakeet could not transcribe. Check parakeet-cli, its model and its GPU settings in Settings.'
        : 'Local Whisper could not transcribe. Check whisper-cli, its model and the language in Settings.',
    );
  } finally {
    await fs.promises.rm(dir, { recursive: true, force: true, maxRetries: 3, retryDelay: 100 }).catch(() => {});
  }
}

function silenceTracker(seconds) {
  const limit = seconds * 1000;
  let lastSpeech = Date.now(), carry = Buffer.alloc(0);
  return {
    reset() {
      lastSpeech = Date.now();
    },
    // Whether the silence has now lasted long enough to end the recording.
    push(chunk) {
      const buffer = carry.length ? Buffer.concat([carry, chunk]) : chunk, usable = buffer.length - (buffer.length % 2);
      carry = Buffer.from(buffer.subarray(usable));
      let sum = 0;
      for (let i = 0; i < usable; i += 2) {
        const sample = buffer.readInt16LE(i);
        sum += sample * sample;
      }
      const now = Date.now();
      if (usable && Math.sqrt(sum / (usable / 2)) >= SPEECH_LEVEL) lastSpeech = now;
      return now - lastSpeech >= limit;
    },
  };
}

// Record until stop, silence or two minutes, then transcribe once. With Parakeet and `on.partial`,
// the recording so far is also transcribed about every second while it runs, each pass replacing
// the one before. `on`: recording(), transcribing(), partial(text), text(text), error(message).
// Answers with stop() (keep the text), cancel() (drop it) and `closed`, which settles once every
// child process has ended and every audio file is gone.
function record(options, on, { recorder, tempRoot }) {
  const problem = setupProblem(options);
  if (problem) throw new Error(problem);
  const rec = cp.spawn(recorder.file, recorder.args, { env: speechEnv(recorder.file), stdio: ['ignore', 'pipe', 'pipe'], windowsHide: true });
  const controller = new AbortController();
  const capture = trackChild(rec);
  const silence = silenceTracker(options.silenceSeconds);
  let stopping = false, bytes = 0, timer, deadline, wavBuffer = Buffer.allocUnsafe(INITIAL_WAV_CAPACITY);
  let live, liveAbort, liveBytes = 0, nextLiveAt = 0;
  const cancel = () => {
    controller.abort();
    if (liveAbort) liveAbort.abort();
    wavBuffer = undefined;
    clearTimeout(timer);
    clearTimeout(deadline);
    capture.terminate();
  };
  const fail = (message) => {
    if (controller.signal.aborted) return;
    cancel();
    on.error(message);
  };
  const stop = () => {
    if (!stopping && !controller.signal.aborted) {
      stopping = true;
      clearTimeout(timer);
      if (liveAbort) liveAbort.abort();
      on.transcribing();
      capture.terminate();
    }
    return closed;
  };
  rec.once('spawn', () => {
    if (stopping || controller.signal.aborted) return;
    silence.reset();
    timer = setTimeout(() => void stop(), RECORD_LIMIT_MS);
    if (timer.unref) timer.unref();
    on.recording();
  });
  rec.once('error', (error) =>
    fail(
      error && error.code === 'ENOENT'
        ? process.platform === 'win32'
          ? `The recorder is not in this sidebar's install (${recorder.file}). It is built from recorder/recorder.cs when the sidebar is packaged on Windows.`
          : 'arecord was not found. Install alsa-utils, then press Dictate again.'
        : 'The microphone recorder could not start. Check that a microphone is connected and allowed.',
    ),
  );
  // What the recorder says on its error output is not kept.
  if (rec.stderr && rec.stderr.resume) rec.stderr.resume();
  if (rec.stdout) {
    rec.stdout.on('data', (chunk) => {
      if (controller.signal.aborted || !wavBuffer) return;
      const room = MAX_AUDIO_BYTES - bytes;
      if (room > 0) {
        const kept = chunk.subarray(0, room), need = 44 + bytes + kept.length;
        if (need > wavBuffer.length) {
          let next = wavBuffer.length;
          while (next < need) next = Math.min(44 + MAX_AUDIO_BYTES, next * 2);
          const bigger = Buffer.allocUnsafe(next);
          wavBuffer.copy(bigger, 0, 0, 44 + bytes);
          wavBuffer = bigger;
        }
        kept.copy(wavBuffer, 44 + bytes);
        bytes += kept.length;
      }
      if (!stopping && silence.push(chunk)) void stop();
      // Parakeet's text while you speak: one pass at a time over all of it so far. A pass that fails
      // is skipped; the last pass says what went wrong.
      if (options.provider === 'parakeet' && on.partial && !live && !stopping) {
        const step = liveBytes === 0 ? LIVE_STEP_SECONDS : Math.max(LIVE_STEP_SECONDS, Math.min(8, Math.ceil(bytes / 32000 / 10)));
        const pcm = bytes - (bytes % 2);
        if (bytes - liveBytes >= step * 32000 && Date.now() >= nextLiveAt && pcm > 0) {
          liveBytes = bytes;
          liveAbort = new AbortController();
          writeWavHeader(wavBuffer, pcm);
          const started = Date.now();
          live = transcribe(Buffer.from(wavBuffer.subarray(0, 44 + pcm)), options, liveAbort.signal, tempRoot)
            .then(
              (text) => {
                if (text && !stopping && !controller.signal.aborted) on.partial(text);
              },
              () => {},
            )
            .finally(() => {
              nextLiveAt = Date.now() + Math.min(10000, Math.max(0, Date.now() - started));
              live = undefined;
            });
        }
      }
      if (bytes >= MAX_AUDIO_BYTES) void stop();
    });
  }
  rec.once('close', () => {
    if (!stopping) fail('The microphone recorder stopped by itself. Check the input device and that the microphone is allowed.');
  });
  const closed = capture.closed.then(async () => {
    // A pass still running, and its audio file, are gone before the last pass starts.
    await live;
    if (controller.signal.aborted) {
      wavBuffer = undefined;
      return;
    }
    const pcm = bytes - (bytes % 2);
    if (pcm < 3200 || !wavBuffer) {
      wavBuffer = undefined;
      return fail('No usable audio was recorded. Speak for a moment, then press Stop.');
    }
    writeWavHeader(wavBuffer, pcm);
    const wav = wavBuffer.subarray(0, 44 + pcm);
    wavBuffer = undefined;
    deadline = setTimeout(() => fail('Transcription took too long. Try a shorter recording or a smaller model.'), TRANSCRIBE_LIMIT_MS);
    if (deadline.unref) deadline.unref();
    try {
      const text = await transcribe(wav, options, controller.signal, tempRoot);
      if (controller.signal.aborted) return;
      if (text) on.text(text);
      else on.error(`No words were heard. If you spoke, check that ${ENGINES[options.provider]}'s program prints its words, and its model.`);
    } catch (error) {
      if (!controller.signal.aborted) on.error(error && error.message ? error.message : 'Transcription failed.');
    } finally {
      clearTimeout(deadline);
    }
  });
  return { stop, cancel, closed };
}

// ---- Entomatical's settings, read when you ask to copy them --------------------------------------

// VS Code's own settings file of the default profile, from this extension's storage folder:
// <User>/globalStorage/<id>, or <User>/profiles/<profile>/globalStorage/<id>.
function defaultSettingsFile(storageFolder) {
  let user = path.dirname(path.dirname(storageFolder));
  if (path.basename(path.dirname(user)).toLowerCase() === 'profiles') user = path.dirname(path.dirname(user));
  return path.join(user, 'settings.json');
}

// JSON with comments and trailing commas, as VS Code writes its settings.
function readJsonc(text) {
  let out = '', i = 0, inString = false;
  const s = String(text).replace(/^\uFEFF/, '');
  while (i < s.length) {
    const c = s[i];
    if (inString) {
      out += c;
      if (c === '\\') out += s[++i] || '';
      else if (c === '"') inString = false;
      i += 1;
    } else if (c === '"') {
      inString = true;
      out += c;
      i += 1;
    } else if (c === '/' && s[i + 1] === '/') {
      while (i < s.length && s[i] !== '\n') i += 1;
    } else if (c === '/' && s[i + 1] === '*') {
      const end = s.indexOf('*/', i + 2);
      i = end < 0 ? s.length : end + 2;
    } else {
      out += c;
      i += 1;
    }
  }
  return JSON.parse(out.replace(/,(\s*[}\]])/g, '$1'));
}

// Entomatical's speech settings that Entomatica has too, with notes on what is not copied.
const COPIED = {
  whisperPath: 'string',
  modelPath: 'string',
  parakeetPath: 'string',
  parakeetModelPath: 'string',
  language: 'string',
  silenceSeconds: 'number',
  parakeetThreads: 'number',
  parakeetUseGpu: 'boolean',
  parakeetGpuDevice: 'number',
};
function entomaticalSpeech(settings) {
  const values = {}, notes = [];
  const all = settings && typeof settings === 'object' && !Array.isArray(settings) ? settings : {};
  const read = (key) => all['entomatical.speech.' + key];
  const provider = read('provider');
  if (provider === 'local' || provider === 'parakeet') values.provider = provider;
  else if (typeof provider === 'string' && provider) notes.push(`Its speech service is ${provider}, which Entomatica does not use: choose Local Whisper or Local Parakeet in Settings.`);
  for (const [key, type] of Object.entries(COPIED)) {
    const value = read(key);
    if (typeof value !== type) continue;
    if (type === 'string' && (!value.trim() || value.length > 1000)) continue;
    values[key] = type === 'string' ? value.trim() : value;
  }
  // Entomatical's own default was Local Whisper.
  if (provider === undefined && values.whisperPath && values.modelPath) values.provider = 'local';
  for (const [folder, program, name] of [['whisperFolder', 'whisperPath', 'whisper-cli'], ['parakeetFolder', 'parakeetPath', 'parakeet-cli']]) {
    if (typeof read(folder) === 'string' && read(folder).trim() && !values[program]) notes.push(`Only a folder is set for ${name} there (${read(folder).trim()}): choose ${name} in it in Settings.`);
  }
  return { values, notes };
}

module.exports = { ENGINES, TARGET, speechSettings, setupProblem, speechEnv, recorderFor, trackChild, transcriptOf, record, defaultSettingsFile, readJsonc, entomaticalSpeech };
