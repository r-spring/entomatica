'use strict';
// Dictate: the microphone recorded by a small local program, and the recording transcribed by local
// Whisper (whisper-cli), local Parakeet (parakeet-cli), or a program of your own. Entomatica sends no
// audio or words off this computer; what your own program does is its own.
//
// Loading a model takes seconds and transcribing takes about one, so the speech program is started
// when you press Dictate, loads while you speak, and is given the recording on its input when you
// stop. One program per dictation, ended with it: nothing is left running. The recording is written to
// disk only for a program of your own that asks for a file ({audio}); that file, and the text file a
// program writes, are in this extension's private folder until the words are read.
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
// not only Parakeet. The program is started with the recording, not after it, and reads the audio from
// its input (`-f -`), so Parakeet's text while you speak, which loaded the model again for every pass,
// is gone. The words are read from the text file, as the original did, and from what the program prints
// when that file is missing or empty. Which program, which language and the pause that ends a recording
// are settings (`entomatica.speech.*`); where the programs and models are is kept in a file of this
// extension's (KEPT, below). Entomatical's settings are only read, when you ask to copy them.
const cp = require('child_process');
const fs = require('fs');
const os = require('os');
const path = require('path');

const ENGINES = { local: 'Local Whisper', parakeet: 'Local Parakeet', custom: 'Your own program' };
const SILENCE_MIN = 0.5;
const SILENCE_MAX = 60;
// Mean level of 16-bit samples (0-32767) at or above which a 100 ms chunk counts as speech. The
// original measured it on Robert's microphone: a quiet room about 5-7, speech a median of 170.
const SPEECH_LEVEL = 40;
// At most two minutes of 16 kHz mono 16-bit audio in one recording.
const MAX_AUDIO_BYTES = 120 * 32000;
const INITIAL_WAV_CAPACITY = 44 + 128 * 1024;
const RECORD_LIMIT_MS = 120000;
const TRANSCRIBE_LIMIT_MS = 120000;
// The boxes a page may dictate into: its New task prompt, the line typed into a held session, or the
// box to try it in at the end of its setup.
const TARGET = /^(prompt|setup|type:\d{1,9})$/;

// ---- Settings -----------------------------------------------------------------------------------

// What Set Up Dictate finds or is told: each engine's program and model, and how Parakeet runs. They
// were ten settings nobody types by hand. They are one JSON object in this extension's own storage,
// so no project's settings can name the program Dictate runs.
const KEPT = {
  whisperPath: 'string', modelPath: 'string', parakeetPath: 'string', parakeetModelPath: 'string',
  customPath: 'string', customModelPath: 'string', customArgs: 'list',
  parakeetThreads: 'number', parakeetUseGpu: 'boolean', parakeetGpuDevice: 'number',
};
// Only those names, each with a value of its kind.
function keptValues(from) {
  const fits = (key, value) => (KEPT[key] === 'list' ? Array.isArray(value) && value.every((v) => typeof v === 'string') : typeof value === KEPT[key]);
  const given = from && typeof from === 'object' && !Array.isArray(from) ? from : {};
  return Object.fromEntries(Object.keys(KEPT).filter((key) => fits(key, given[key])).map((key) => [key, given[key]]));
}
// Undefined when there is no such file yet, or it cannot be read.
function readKept(file) {
  try {
    return keptValues(JSON.parse(fs.readFileSync(file, 'utf8')));
  } catch {
    return undefined;
  }
}
// Whole or not at all: another window may read it at any time.
function writeKept(file, values) {
  fs.mkdirSync(path.dirname(file), { recursive: true });
  const next = `${file}.${process.pid}.tmp`;
  fs.writeFileSync(next, JSON.stringify(keptValues(values), null, 2) + '\n', { mode: 0o600 });
  fs.renameSync(next, file);
}

// What Dictate is set up with: `get(key, fallback)` reads one value, of the settings or of the above.
function speechSettings(get) {
  const provider = get('provider', 'off');
  const engine = Object.keys(ENGINES).includes(provider) ? provider : 'off';
  const [program, model] = { parakeet: ['parakeetPath', 'parakeetModelPath'], custom: ['customPath', 'customModelPath'] }[engine] || ['whisperPath', 'modelPath'];
  const args = get('customArgs', ['{audio}']);
  const text = (key) => (typeof get(key, '') === 'string' ? get(key, '').trim() : '');
  return {
    provider: engine,
    executable: text(program),
    modelPath: text(model),
    args: Array.isArray(args) ? args : ['{audio}'],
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
  // A program of your own may need no model file.
  const model = options.provider === 'custom' && !options.modelPath ? [] : [[`${engine}'s model`, options.modelPath]];
  for (const [label, value] of [[`${engine}'s program`, options.executable], ...model]) {
    if (!value) missing.push(`${label} is not chosen`);
    else if (!path.isAbsolute(value) || !isFile(value)) missing.push(`${label} was not found at ${value}`);
  }
  if (missing.length) return missing.join(', and ');
  const name = path.basename(options.executable);
  if (options.provider === 'parakeet' && !/^parakeet-cli(\.exe)?$/i.test(name)) return `Local Parakeet runs parakeet-cli, not ${name}`;
  if (options.provider === 'custom' && !options.args.every((arg) => typeof arg === 'string')) return 'your own program\u2019s arguments must each be text';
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

// The words a program printed: its own report lines, timestamps and tags such as [BLANK_AUDIO]
// taken out. The words go to its output and its diagnostics mostly elsewhere (Entomatical's
// docs/parakeet-cli.md); these lines, matched exactly as the programs print them, are dropped in case
// one is printed there anyway.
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

// `-f -` reads the audio from the program's input, which both programs do only once their model is
// loaded. `-otxt -of <output>` writes the words to <output>.txt.
function engineArgs(options, output, audio) {
  if (options.provider === 'custom') {
    const fill = { '{audio}': audio, '{model}': options.modelPath, '{output}': output };
    return options.args.map((arg) => arg.replace(/\{(audio|model|output)\}/g, (name) => fill[name]));
  }
  const out = ['-otxt', '-of', output, '-f', '-'];
  if (options.provider === 'parakeet') {
    const p = options.parakeet;
    return ['-m', options.modelPath, '-t', String(p.threads), '-dev', String(p.gpuDevice), ...(p.useGpu === false ? ['-ng'] : []), ...out];
  }
  return ['-m', options.modelPath, '-l', options.language || 'en', '-nt', ...out];
}

// Your own program says what went wrong in its own words: the last line of its error output.
const engineFailure = (options, stderr = '') =>
  options.provider === 'custom'
    ? `Your own dictation program could not transcribe${stderr.trim() ? ': ' + stderr.trim().split(/\r?\n/).pop().slice(0, 200) : ''}. Check it and its arguments in Set Up Dictate.`
    : options.provider === 'parakeet'
    ? 'Local Parakeet could not transcribe. Set Up Dictate checks parakeet-cli and its model again.'
    : 'Local Whisper could not transcribe. Set Up Dictate checks whisper-cli and its model again; the language is in Settings.';

// The last line of the report both programs print once the text file is written. The words are taken
// then: ending the program at once skips the seconds it can spend letting go of the graphics card.
const REPORT_DONE = /^\w+_print_timings:\s+total time/m;
const KEPT_OUTPUT = 4 * 1024 * 1024;

// The speech program for one dictation, started now so that its model loads meanwhile, never through a
// shell. transcribe(wav) gives it the audio and answers with its words; stop() ends it. A program of
// your own that wants the audio as a file is started once there is one. `onEarlyEnd(message)` is called
// if it ends before it was given anything. `closed` settles once it has ended and its folder is
// gone. A line starting `error:` on its error output is a failure: parakeet-cli can say one and still
// end with 0, as the original found. Its output holds your words, which may start that way, so it is
// not read for errors.
function startEngine(options, tempRoot, onEarlyEnd) {
  fs.mkdirSync(tempRoot, { recursive: true });
  const dir = fs.mkdtempSync(path.join(tempRoot, 'speech-')), output = path.join(dir, 'transcript');
  const audio = options.provider === 'custom' && options.args.some((arg) => typeof arg === 'string' && arg.includes('{audio}')) ? path.join(dir, 'audio.wav') : '';
  let child, tracked, stdout = '', stderr = '', code, problem, sent = false, stopped = false, reported, release, gone;
  const finished = new Promise((resolve) => (reported = resolve)); // its report is done, or it has ended
  const released = new Promise((resolve) => (release = resolve)); // its files are no longer needed
  const ended = new Promise((resolve) => (gone = resolve));
  const closed = Promise.all([ended, released]).then(() => fs.promises.rm(dir, { recursive: true, force: true, maxRetries: 3, retryDelay: 100 }).catch(() => {}));
  const launch = () => {
    child = cp.spawn(options.executable, engineArgs(options, output, audio), { env: speechEnv(options.executable), stdio: ['pipe', 'pipe', 'pipe'], windowsHide: true });
    // Someone is waiting for it, so on a busy computer it goes a little ahead of other programs: measured
    // with every core busy, its model was ready about a second sooner of thirteen.
    try {
      if (child.pid) os.setPriority(child.pid, os.constants.priority.PRIORITY_ABOVE_NORMAL);
    } catch {
      // Not allowed (Linux asks for a privilege), or it has already ended: it runs as any other program.
    }
    child.once('error', (error) => (problem = error));
    child.once('close', (value) => (code = value));
    // It ended before it read the audio: how it ended says why.
    child.stdin.on('error', () => {});
    child.stdout.setEncoding('utf8');
    child.stderr.setEncoding('utf8');
    child.stdout.on('data', (text) => (stdout = (stdout + text).slice(-KEPT_OUTPUT)));
    child.stderr.on('data', (text) => {
      stderr = (stderr + text).slice(-65536);
      if (sent && options.provider !== 'custom' && REPORT_DONE.test(stderr)) reported();
    });
    tracked = trackChild(child);
    void tracked.closed.then(() => {
      gone();
      reported();
      if (sent || stopped) return;
      release();
      onEarlyEnd(engineFailure(options, stderr));
    });
  };
  // Ends it, or says it has ended when it was never started.
  const terminate = () => (tracked ? tracked.terminate() : gone());
  if (!audio) {
    try {
      launch();
    } catch (error) {
      fs.rmSync(dir, { recursive: true, force: true });
      throw error;
    }
  }
  return {
    closed,
    // From the report Whisper and Parakeet print: the milliseconds spent on the audio, its model's loading
    // left out. Undefined for a program of your own, which prints none.
    writing() {
      const time = (name) => Number((new RegExp(`^\\w+_print_timings:\\s+${name} time =\\s*([\\d.]+) ms`, 'm').exec(stderr) || [])[1]);
      const spent = time('total') - time('load');
      return Number.isFinite(spent) && spent >= 0 ? Math.round(spent) : undefined;
    },
    // The time limit runs from here, not from the start: it may have waited through a long recording.
    async transcribe(wav, limitMs = TRANSCRIBE_LIMIT_MS) {
      sent = true;
      let late = false;
      const timer = setTimeout(() => {
        late = true;
        terminate();
      }, limitMs);
      try {
        if (audio) {
          await fs.promises.writeFile(audio, wav, { mode: 0o600 });
          if (stopped) return '';
          launch();
        }
        child.stdin.end(audio ? undefined : wav);
        await finished;
        if (late) throw new Error('Transcription took too long. Try a shorter recording or a smaller model.');
        if (options.provider !== 'custom' && /^error:/m.test(stderr)) throw new Error(engineFailure(options, stderr));
        const written = await fs.promises.readFile(output + '.txt', 'utf8').then((text) => text.replace(/\s+/g, ' ').trim(), () => '');
        if (written) return written;
        await ended;
        if (problem || code !== 0) throw new Error(engineFailure(options, problem ? problem.message : stderr));
        return transcriptOf(stdout);
      } finally {
        clearTimeout(timer);
        terminate();
        release();
      }
    },
    stop() {
      stopped = true;
      release();
      terminate();
    },
  };
}

// Whether these settings work, and how fast: the program is started, given ten seconds of quiet, and must
// end well. Quiet is nearly as much work as speech, and no microphone is opened. Answers with { took, writing }:
// the milliseconds in all, and those spent on the ten seconds once its model was loaded, when it says.
const CHECK_SECONDS = 10;
async function check(options, tempRoot, signal) {
  const problem = setupProblem(options);
  if (problem) throw new Error(problem);
  const wav = Buffer.alloc(44 + CHECK_SECONDS * 32000), started = Date.now();
  writeWavHeader(wav, CHECK_SECONDS * 32000);
  const engine = startEngine(options, tempRoot, () => {});
  const stop = () => engine.stop();
  signal.addEventListener('abort', stop, { once: true });
  try {
    await engine.transcribe(wav);
    if (signal.aborted) throw new Error('Cancelled');
    return { took: Date.now() - started, writing: engine.writing() };
  } finally {
    signal.removeEventListener('abort', stop);
    engine.stop();
    await engine.closed;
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

// Record until stop, silence or two minutes, then transcribe once. `on`: recording(), once the
// microphone is giving audio; transcribing(); text(text, { seconds, waited }), with the seconds of audio
// and the milliseconds from the end of the recording to its words; error(message). Answers with stop()
// (keep the text), cancel() (drop it) and `closed`, which settles once every child process has ended and
// every file is gone.
function record(options, on, { recorder, tempRoot }) {
  const problem = setupProblem(options);
  if (problem) throw new Error(problem);
  const rec = cp.spawn(recorder.file, recorder.args, { env: speechEnv(recorder.file), stdio: ['ignore', 'pipe', 'pipe'], windowsHide: true });
  const capture = trackChild(rec);
  const silence = silenceTracker(options.silenceSeconds);
  let stopping = false, cancelled = false, bytes = 0, timer, endedAt = 0, wavBuffer = Buffer.allocUnsafe(INITIAL_WAV_CAPACITY), engine;
  const cancel = () => {
    cancelled = true;
    wavBuffer = undefined;
    clearTimeout(timer);
    capture.terminate();
    if (engine) engine.stop();
  };
  const fail = (message) => {
    if (cancelled) return;
    cancel();
    on.error(message);
  };
  const stop = () => {
    if (!stopping && !cancelled) {
      stopping = true;
      endedAt = Date.now();
      clearTimeout(timer);
      on.transcribing();
      capture.terminate();
    }
    return closed;
  };
  try {
    engine = startEngine(options, tempRoot, fail);
  } catch (error) {
    cancel();
    throw error;
  }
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
      if (cancelled || !wavBuffer) return;
      // The first audio: only now is the microphone on, so only now does the button say so.
      if (!bytes && !stopping) {
        silence.reset();
        timer = setTimeout(() => void stop(), RECORD_LIMIT_MS);
        if (timer.unref) timer.unref();
        on.recording();
      }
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
      if (bytes >= MAX_AUDIO_BYTES) void stop();
    });
  }
  rec.once('close', () => {
    if (!stopping) fail('The microphone recorder stopped by itself. Check the input device and that the microphone is allowed.');
  });
  const closed = capture.closed.then(async () => {
    try {
      if (cancelled) return;
      const pcm = bytes - (bytes % 2);
      if (pcm < 3200) return fail('No usable audio was recorded. Speak for a moment, then press Stop.');
      writeWavHeader(wavBuffer, pcm);
      const wav = wavBuffer.subarray(0, 44 + pcm);
      wavBuffer = undefined;
      const text = await engine.transcribe(wav);
      if (cancelled) return;
      if (text) on.text(text, { seconds: pcm / 32000, waited: Date.now() - endedAt });
      else on.error(`No words were heard. If you spoke, check that ${ENGINES[options.provider]}'s program prints its words, and its model.`);
    } catch (error) {
      if (!cancelled) on.error(error && error.message ? error.message : 'Transcription failed.');
    } finally {
      engine.stop();
      await engine.closed;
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
  else if (typeof provider === 'string' && provider) notes.push(`Its speech service is ${provider}, which Entomatica does not use: choose Local Whisper or Local Parakeet in Set Up Dictate.`);
  for (const [key, type] of Object.entries(COPIED)) {
    const value = read(key);
    if (typeof value !== type) continue;
    if (type === 'string' && (!value.trim() || value.length > 1000)) continue;
    values[key] = type === 'string' ? value.trim() : value;
  }
  // Entomatical's own default was Local Whisper.
  if (provider === undefined && values.whisperPath && values.modelPath) values.provider = 'local';
  for (const [folder, program, name] of [['whisperFolder', 'whisperPath', 'whisper-cli'], ['parakeetFolder', 'parakeetPath', 'parakeet-cli']]) {
    if (typeof read(folder) === 'string' && read(folder).trim() && !values[program]) notes.push(`Only a folder is set for ${name} there (${read(folder).trim()}): name ${name} in it in Set Up Dictate.`);
  }
  return { values, notes };
}

module.exports = { ENGINES, TARGET, KEPT, keptValues, readKept, writeKept, speechSettings, setupProblem, speechEnv, recorderFor, trackChild, transcriptOf, record, check, defaultSettingsFile, readJsonc, entomaticalSpeech };
