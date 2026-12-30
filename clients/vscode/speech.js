'use strict';
// Dictate: local microphone recording + transcription via whisper-cli, parakeet-cli, or a custom
// program. No audio or words leave this computer. Starts the speech program alongside recording
// (`-f -`) so the model loads while speaking; ends every child process and cleans up temp files.
// Adapted from r-spring/entomatical (development/entomatica at 1a7e7f0, GPL-3.0): src/voice.ts,
// src/speech-process.ts, src/parakeet.ts, src/speech-settings.ts.
// Changed: local-only; silence stops all engines; stdin streaming; ./host-util helpers; O(1) chunk buffer.
const cp = require('child_process');
const fs = require('fs');
const os = require('os');
const path = require('path');
const { isFile, isUncPath, readJson, writeJsonAtomic, readJsonc, reason } = require('./host-util');

const ENGINES = { local: 'Local Whisper', parakeet: 'Local Parakeet', custom: 'Your own program' };
const SILENCE_MIN = 0.5, SILENCE_MAX = 60, SPEECH_LEVEL = 40;
const MAX_AUDIO_BYTES = 120 * 32000, INITIAL_WAV_CAPACITY = 44 + 128 * 1024;
const RECORD_LIMIT_MS = 120000, TRANSCRIBE_LIMIT_MS = 120000, KEPT_OUTPUT = 4 * 1024 * 1024, CHECK_SECONDS = 10;
const TARGET = /^(prompt|setup|type:\d{1,9})$/;
const KEPT = {
  whisperPath: 'string', modelPath: 'string', parakeetPath: 'string', parakeetModelPath: 'string',
  customPath: 'string', customModelPath: 'string', customArgs: 'list',
  parakeetThreads: 'number', parakeetUseGpu: 'boolean', parakeetGpuDevice: 'number',
};
const SPEECH_ENV_EXACT = new Set((
  'PATH PATHEXT HOME USER LOGNAME SHELL LANG TZ TERM TMPDIR TMP TEMP '
  + 'XDG_RUNTIME_DIR XDG_CONFIG_HOME XDG_CACHE_HOME XDG_DATA_HOME XDG_DATA_DIRS XDG_CONFIG_DIRS '
  + 'DISPLAY WAYLAND_DISPLAY DBUS_SESSION_BUS_ADDRESS '
  + 'PULSE_SERVER PULSE_COOKIE PULSE_LATENCY_MSEC PULSE_SOURCE '
  + 'PIPEWIRE_REMOTE PIPEWIRE_RUNTIME_DIR PIPEWIRE_NODE PIPEWIRE_LATENCY PIPEWIRE_CONFIG_DIR SPA_PLUGIN_DIR '
  + 'LD_LIBRARY_PATH DYLD_LIBRARY_PATH DYLD_FALLBACK_LIBRARY_PATH __CF_USER_TEXT_ENCODING '
  + 'SYSTEMROOT WINDIR COMSPEC OS NUMBER_OF_PROCESSORS PROCESSOR_ARCHITECTURE PROCESSOR_IDENTIFIER PROCESSOR_LEVEL PROCESSOR_REVISION '
  + 'USERPROFILE HOMEDRIVE HOMEPATH APPDATA LOCALAPPDATA PROGRAMDATA PROGRAMFILES PROGRAMFILES(X86) COMMONPROGRAMFILES COMMONPROGRAMFILES(X86) '
  + 'CUDA_PATH CUDA_VISIBLE_DEVICES HIP_VISIBLE_DEVICES ROCR_VISIBLE_DEVICES'
).split(' '));
const SPEECH_ENV_PREFIX = /^(?:LC_|ALSA_|GGML_|VK_|VULKAN_|OMP_|OPENBLAS_|PARAKEET_|WHISPER_|CUDA_PATH_)/i;
const SPEECH_ENV_SECRET = /(?:KEY|TOKEN|SECRET|PASSWORD|PASSWD|AUTH|CREDENTIAL|COOKIE)$/i;
const REPORT_LINE = /^\s*(ggml_|load_backend: |whisper_[a-z_]+:|parakeet_[a-z_]+:|main: |system_info: |output_txt: |Device \d+: |Loading Parakeet model from: |Successfully loaded Parakeet model$|Processing file: |Output written to: |Segments \(\d+\):$|Segment \d+: \[|Tokens \[\d+\]:$|\[\s*\d+\] id=)/;
const REPORT_DONE = /^\w+_print_timings:\s+total time/m;

const defer = () => { let resolve; return [new Promise((r) => (resolve = r)), resolve]; };

function keptValues(from) {
  const given = from && typeof from === 'object' && !Array.isArray(from) ? from : {};
  const fits = (k, v) => (KEPT[k] === 'list' ? Array.isArray(v) && v.every((s) => typeof s === 'string') : typeof v === KEPT[k]);
  return Object.fromEntries(Object.keys(KEPT).filter((k) => fits(k, given[k])).map((k) => [k, given[k]]));
}
const readKept = (file) => { const p = readJson(file, undefined); return p === undefined ? undefined : keptValues(p); };
const writeKept = (file, values) => writeJsonAtomic(file, keptValues(values), 2, { mode: 0o600 });

function speechSettings(get) {
  const raw = get('provider', 'off'), provider = Object.keys(ENGINES).includes(raw) ? raw : 'off';
  const [progKey, modelKey] = { parakeet: ['parakeetPath', 'parakeetModelPath'], custom: ['customPath', 'customModelPath'] }[provider] || ['whisperPath', 'modelPath'];
  const args = get('customArgs', ['{audio}']), text = (k) => (typeof get(k, '') === 'string' ? get(k, '').trim() : '');
  return {
    provider, executable: text(progKey), modelPath: text(modelKey), args: Array.isArray(args) ? args : ['{audio}'],
    language: text('language') || 'en', silenceSeconds: get('silenceSeconds', 4),
    parakeet: { threads: get('parakeetThreads', 4), useGpu: get('parakeetUseGpu', true), gpuDevice: get('parakeetGpuDevice', 0) },
  };
}

function parakeetProblem(p, optional = false) {
  const c = p || {};
  if ((!optional || c.threads !== undefined) && (!Number.isSafeInteger(c.threads) || c.threads < 1)) return optional ? 'Parakeet threads must be a positive whole number.' : 'Parakeet\u2019s threads must be a whole number of 1 or more';
  if ((!optional || c.gpuDevice !== undefined) && (!Number.isSafeInteger(c.gpuDevice) || c.gpuDevice < 0)) return optional ? 'Parakeet GPU device must be a whole number of 0 or more.' : 'Parakeet\u2019s GPU device must be a whole number of 0 or more';
  if (!optional && typeof c.useGpu !== 'boolean') return 'Parakeet\u2019s Use GPU must be on or off';
  if (optional) for (const k of ['useGpu', 'printSegments', 'quiet']) if (c[k] !== undefined && typeof c[k] !== 'boolean') return `Invalid Parakeet ${k} setting.`;
  return '';
}

function parakeetBaseArgs(options) {
  const p = options?.parakeet || {};
  return ['-m', options.modelPath, '-t', String(p.threads ?? 4), '-dev', String(p.gpuDevice ?? 0),
    ...(p.useGpu === false ? ['-ng'] : []), ...(p.printSegments ? ['-ps'] : []), ...(p.quiet ? ['-np'] : [])];
}

function setupProblem(options) {
  if (options.provider === 'off') return 'no speech program is chosen';
  const engine = ENGINES[options.provider], missing = [];
  const checks = [[`${engine}'s program`, options.executable], ...(options.provider === 'custom' && !options.modelPath ? [] : [[`${engine}'s model`, options.modelPath]])];
  for (const [label, value] of checks) {
    const isProgram = label.endsWith("'s program");
    if (!value) missing.push(`${label} is not chosen`);
    else if (isUncPath(value)) missing.push(`${label} cannot be a network (UNC) path`);
    else if (!path.isAbsolute(value) || !isFile(value, false)) missing.push(`${label} was not found at ${value}`);
    else if (isProgram && !isFile(value, true)) missing.push(`${label} at ${value} is not executable (run chmod +x "${value}")`);
  }
  if (missing.length) return missing.join(', and ');
  const name = path.basename(options.executable);
  if (options.provider === 'parakeet' && !/^parakeet-cli(\.exe)?$/i.test(name)) return `Local Parakeet runs parakeet-cli, not ${name}`;
  if (options.provider === 'custom' && !options.args.every((a) => typeof a === 'string')) return 'your own program\u2019s arguments must each be text';
  if (options.provider === 'local' && /^parakeet-cli(\.exe)?$/i.test(name)) return 'Local Whisper runs whisper-cli, not parakeet-cli';
  if (!/^(auto|[a-z]{2,3}(-[a-zA-Z]{2,4})?)$/.test(options.language)) return 'the language must be a code such as en, or auto';
  const s = options.silenceSeconds;
  if (!(typeof s === 'number' && Number.isFinite(s) && s >= SILENCE_MIN && s <= SILENCE_MAX)) return `the seconds of silence must be between ${SILENCE_MIN} and ${SILENCE_MAX}`;
  return options.provider === 'parakeet' ? parakeetProblem(options.parakeet, false) : '';
}

function speechEnv(executable, sourceEnv = process.env, platform = process.platform) {
  const env = {};
  for (const [k, v] of Object.entries(sourceEnv)) {
    if (v !== undefined && (SPEECH_ENV_EXACT.has(k.toUpperCase()) || (SPEECH_ENV_PREFIX.test(k) && !SPEECH_ENV_SECRET.test(k)))) env[k] = v;
  }
  if (platform === 'linux' && executable && path.isAbsolute(executable)) env.LD_LIBRARY_PATH = [path.dirname(executable), env.LD_LIBRARY_PATH].filter(Boolean).join(':');
  return env;
}

function findLinuxBinary(name, env = process.env) {
  for (const dir of String(env.PATH || '').split(path.delimiter).filter(Boolean)) {
    const cand = path.join(dir, name);
    if (isFile(cand, true)) return cand;
  }
  return undefined;
}
function linuxRecorderCandidates(env = process.env) {
  const specs = [
    ['pw-record', ['--raw', '--format=s16', '--rate=16000', '--channels=1', '-'], 'pw-record'],
    ['parecord', ['--raw', '--format=s16le', '--rate=16000', '--channels=1', '--latency-msec=100', '--process-time-msec=25'], 'parecord'],
    ['arecord', ['-q', '-f', 'S16_LE', '-r', '16000', '-c', '1', '-t', 'raw', '--buffer-time=100000', '--period-time=25000', '-'], 'arecord'],
    ['ffmpeg', ['-loglevel', 'error', '-f', 'pulse', '-i', 'default', '-ar', '16000', '-ac', '1', '-f', 's16le', 'pipe:1'], 'ffmpeg (pulse)'],
    ['ffmpeg', ['-loglevel', 'error', '-f', 'alsa', '-i', 'default', '-ar', '16000', '-ac', '1', '-f', 's16le', 'pipe:1'], 'ffmpeg (alsa)'],
  ];
  const found = [];
  for (const [bin, args, name] of specs) {
    const file = findLinuxBinary(bin, env);
    if (file) found.push({ file, args, name });
  }
  return found;
}
function recordersFor(extFolder, platform = process.platform, env = process.env) {
  if (platform === 'win32') return [{ file: path.join(extFolder, 'bin', 'entomatica-rec.exe'), args: [] }];
  const found = linuxRecorderCandidates(env);
  if (found.length) return found;
  return [{ file: 'arecord', args: ['-q', '-f', 'S16_LE', '-r', '16000', '-c', '1', '-t', 'raw', '--buffer-time=100000', '--period-time=25000', '-'], name: 'arecord' }];
}
function recorderFor(extFolder, platform = process.platform, env = process.env) {
  return recordersFor(extFolder, platform, env)[0];
}

function trackChild(child, { stopSignal = 'SIGTERM', firstWaitMs = 2000 } = {}) {
  let settled = false, terminating = false, escalation, hardKill, exitGrace;
  const ended = () => (child.exitCode !== null && child.exitCode !== undefined) || (child.signalCode !== null && child.signalCode !== undefined);
  const running = () => !settled && child.pid && !ended();
  const [closed, done] = defer();
  const finish = () => { if (!settled) { settled = true; clearTimeout(escalation); clearTimeout(hardKill); clearTimeout(exitGrace); done(); } };
  const onExit = () => { if (!settled && !exitGrace) { clearTimeout(escalation); clearTimeout(hardKill); exitGrace = setTimeout(() => { child.stdout?.destroy?.(); child.stderr?.destroy?.(); finish(); }, 1500); exitGrace.unref?.(); } };
  child.once('close', finish); child.once('exit', onExit);
  if (ended()) onExit();
  child.on('error', () => { if (!child.pid) finish(); });
  return {
    closed,
    terminate() {
      if (terminating || settled) return;
      terminating = true;
      const sig = () => {
        if (!running()) return;
        if (stopSignal === 'SIGINT') {
          escalation = setTimeout(() => {
            if (!running()) return;
            child.kill('SIGTERM');
            hardKill = setTimeout(() => { if (running()) child.kill('SIGKILL'); }, 1500);
            hardKill.unref?.();
          }, 500);
          escalation.unref?.();
          child.kill('SIGINT');
        } else {
          escalation = setTimeout(() => { if (running()) child.kill('SIGKILL'); }, firstWaitMs);
          escalation.unref?.();
          child.kill(stopSignal);
        }
      };
      if (child.pid) sig(); else child.once('spawn', sig);
    },
  };
}

const wordsOf = (lines) => lines
  .map((l) => l.replace(/\[\d{2}:\d{2}[:.\d]*\s*-->\s*\d{2}:\d{2}[:.\d]*\]/g, '').replace(/\[[A-Z_ ]{3,}\]/g, ''))
  .join(' ').replace(/\s+/g, ' ').trim();
const transcriptOf = (stdout) => wordsOf(String(stdout || '').split(/\r?\n/).filter((l) => !REPORT_LINE.test(l)));

function writeWavHeader(buf, pcmLen) {
  buf.write('RIFF', 0); buf.writeUInt32LE(36 + pcmLen, 4); buf.write('WAVEfmt ', 8);
  buf.writeUInt32LE(16, 16); buf.writeUInt16LE(1, 20); buf.writeUInt16LE(1, 22);
  buf.writeUInt32LE(16000, 24); buf.writeUInt32LE(32000, 28); buf.writeUInt16LE(2, 32); buf.writeUInt16LE(16, 34);
  buf.write('data', 36); buf.writeUInt32LE(pcmLen, 40);
}

function engineArgs(options, output, audio) {
  if (options.provider === 'custom') {
    const fill = { '{audio}': audio, '{model}': options.modelPath, '{output}': output };
    return options.args.map((a) => a.replace(/\{(audio|model|output)\}/g, (m) => fill[m]));
  }
  const out = ['-otxt', '-of', output, '-f', '-'];
  return options.provider === 'parakeet' ? [...parakeetBaseArgs(options), ...out] : ['-m', options.modelPath, '-l', options.language || 'en', '-nt', ...out];
}

const lastStderrLine = (stderr) => {
  const lines = String(stderr || '').trim().split(/\r?\n/).map((l) => l.trim()).filter(Boolean);
  return lines.length ? lines[lines.length - 1].slice(0, 200) : '';
};
const engineFailure = (options, stderr = '') => {
  const detail = lastStderrLine(stderr);
  const suffix = detail ? `: ${detail}` : '';
  if (options.provider === 'custom') return `Your own dictation program could not transcribe${suffix}. Check it and its arguments in Set Up Dictate.`;
  if (options.provider === 'parakeet') return `Local Parakeet could not transcribe${suffix}. Set Up Dictate checks parakeet-cli and its model again.`;
  return `Local Whisper could not transcribe${suffix}. Set Up Dictate checks whisper-cli and its model again; the language is in Settings.`;
};

function cappedChunks(limit) {
  let parts = [], head = 0, size = 0;
  return {
    push(s) {
      if (!s) return;
      parts.push(s); size += s.length;
      while (head < parts.length - 1 && size - parts[head].length >= limit) size -= parts[head++].length;
      if (head > 64) { parts = parts.slice(head); head = 0; }
    },
    text() { const j = head ? parts.slice(head).join('') : parts.join(''); return j.length > limit ? j.slice(-limit) : j; },
  };
}

function startEngine(options, tempRoot, onEarlyEnd) {
  fs.mkdirSync(tempRoot, { recursive: true });
  const dir = fs.mkdtempSync(path.join(tempRoot, 'speech-')), output = path.join(dir, 'transcript');
  const audio = options.provider === 'custom' && options.args.some((a) => typeof a === 'string' && a.includes('{audio}')) ? path.join(dir, 'audio.wav') : '';
  const stdoutBuf = cappedChunks(KEPT_OUTPUT), [finished, reported] = defer(), [released, release] = defer(), [ended, gone] = defer();
  const closed = Promise.all([ended, released]).then(() => fs.promises.rm(dir, { recursive: true, force: true, maxRetries: 3, retryDelay: 100 }).catch(() => {}));
  let child, tracked, stderr = '', code, problem, sent = false, stopped = false;

  const launch = () => {
    child = cp.spawn(options.executable, engineArgs(options, output, audio), { env: speechEnv(options.executable), stdio: ['pipe', 'pipe', 'pipe'], windowsHide: true });
    try { if (child.pid) os.setPriority(child.pid, os.constants.priority.PRIORITY_ABOVE_NORMAL); } catch {}
    child.once('error', (e) => (problem = e)); for (const end of ['exit', 'close']) child.once(end, (c) => (code = c));
    child.stdin.on('error', () => {}); child.stdout.setEncoding('utf8'); child.stderr.setEncoding('utf8');
    child.stdout.on('data', (t) => stdoutBuf.push(t));
    child.stderr.on('data', (t) => { stderr = (stderr + t).slice(-65536); if (sent && options.provider !== 'custom' && REPORT_DONE.test(stderr)) reported(); });
    tracked = trackChild(child);
    void tracked.closed.then(() => { gone(); reported(); if (!sent && !stopped) { release(); onEarlyEnd(engineFailure(options, stderr)); } });
  };
  const terminate = () => (tracked ? tracked.terminate() : gone());
  if (!audio) { try { launch(); } catch (err) { fs.rmSync(dir, { recursive: true, force: true }); throw err; } }
  return {
    closed,
    writing() {
      const time = (n) => Number((new RegExp(`^\\w+_print_timings:\\s+${n} time =\\s*([\\d.]+) ms`, 'm').exec(stderr) || [])[1]);
      const spent = time('total') - time('load');
      return Number.isFinite(spent) && spent >= 0 ? Math.round(spent) : undefined;
    },
    async transcribe(wav, limitMs = TRANSCRIBE_LIMIT_MS) {
      sent = true; let late = false;
      const timer = setTimeout(() => { late = true; terminate(); }, limitMs), tooLong = 'Transcription took too long. Try a shorter recording or a smaller model.';
      try {
        if (audio) { await fs.promises.writeFile(audio, wav, { mode: 0o600 }); if (stopped) return ''; if (late) throw new Error(tooLong); launch(); }
        child.stdin.end(audio ? undefined : wav);
        await finished;
        if (late) throw new Error(tooLong);
        if (options.provider !== 'custom' && /^error:/m.test(stderr)) throw new Error(engineFailure(options, stderr));
        const written = await fs.promises.readFile(output + '.txt', 'utf8').then((t) => wordsOf(t.split(/\r?\n/)), () => '');
        if (written) return written;
        await ended;
        if (problem || code !== 0) throw new Error(engineFailure(options, problem ? problem.message : stderr));
        return transcriptOf(stdoutBuf.text());
      } finally { clearTimeout(timer); terminate(); release(); }
    },
    stop() { stopped = true; release(); terminate(); },
  };
}

async function check(options, tempRoot, signal) {
  if (signal.aborted) throw new Error('Cancelled');
  const problem = setupProblem(options);
  if (problem) throw new Error(problem);
  const wav = Buffer.alloc(44 + CHECK_SECONDS * 32000), started = Date.now();
  writeWavHeader(wav, CHECK_SECONDS * 32000);
  const engine = startEngine(options, tempRoot, () => {}), stop = () => engine.stop();
  signal.addEventListener('abort', stop, { once: true });
  try {
    await engine.transcribe(wav);
    if (signal.aborted) throw new Error('Cancelled');
    return { took: Date.now() - started, writing: engine.writing() };
  } finally { signal.removeEventListener('abort', stop); engine.stop(); await engine.closed; }
}

function silenceTracker(seconds) {
  const limit = seconds * 1000;
  let lastSpeech = Date.now(), carry = Buffer.alloc(0);
  return {
    reset: () => { lastSpeech = Date.now(); },
    push(chunk) {
      const buf = carry.length ? Buffer.concat([carry, chunk]) : chunk, usable = buf.length - (buf.length % 2);
      carry = Buffer.from(buf.subarray(usable));
      let sum = 0;
      for (let i = 0; i < usable; i += 2) { const s = buf.readInt16LE(i); sum += s * s; }
      const now = Date.now();
      if (usable && Math.sqrt(sum / (usable / 2)) >= SPEECH_LEVEL) lastSpeech = now;
      return now - lastSpeech >= limit;
    },
  };
}

function record(options, on, { recorder, recorders, tempRoot, startTimeoutMs = 6000, stallTimeoutMs = 6000 }) {
  const problem = setupProblem(options);
  if (problem) throw new Error(problem);
  const winRec = process.platform === 'win32';
  const list = Array.isArray(recorders) && recorders.length ? recorders.slice() : recorder ? [recorder] : [];
  if (!list.length) throw new Error('No microphone recorder is configured.');
  const silence = silenceTracker(options.silenceSeconds);
  const [captureFinished, finishCapture] = defer();
  const allCaptures = [];
  let currentRec, currentCapture, stopping = false, cancelled = false, bytes = 0, timer, pipeTimer, killTimer, startTimer, stallTimer, endedAt = 0, wavBuffer = Buffer.allocUnsafe(INITIAL_WAV_CAPACITY), engine;
  const clearStopTimers = () => { clearTimeout(pipeTimer); clearTimeout(killTimer); clearTimeout(startTimer); clearTimeout(stallTimer); pipeTimer = killTimer = startTimer = stallTimer = undefined; };
  const cancel = () => {
    cancelled = true; wavBuffer = undefined; clearTimeout(timer); clearStopTimers();
    try { currentRec?.stdin?.end?.(); } catch {}
    currentCapture?.terminate();
    engine?.stop();
    finishCapture();
  };
  const fail = (m) => { if (!cancelled) { cancel(); on.error(m); } };
  const resetStall = () => {
    clearTimeout(stallTimer);
    if (!winRec && !stopping && !cancelled) {
      stallTimer = setTimeout(() => fail('The microphone recorder stopped delivering audio. Check PipeWire/PulseAudio/ALSA input and try again.'), stallTimeoutMs);
      stallTimer.unref?.();
    }
  };
  const stop = () => {
    if (!stopping && !cancelled) {
      stopping = true; endedAt = Date.now(); clearTimeout(timer); clearTimeout(startTimer); clearTimeout(stallTimer); on.transcribing();
      if (winRec) {
        try { currentRec?.stdin?.end?.(); } catch {}
        pipeTimer = setTimeout(() => {
          pipeTimer = undefined;
          try { currentRec?.stdout?.destroy?.(); } catch {}
          killTimer = setTimeout(() => { killTimer = undefined; currentCapture?.terminate(); }, 450);
          killTimer.unref?.();
        }, 350);
        pipeTimer.unref?.();
      } else {
        currentCapture?.terminate();
      }
    }
    return closed;
  };
  try { engine = startEngine(options, tempRoot, fail); } catch (err) { cancel(); throw err; }

  const spawnAttempt = (index) => {
    const active = list[index];
    const hasNext = !winRec && index + 1 < list.length;
    const recName = active.name || path.basename(active.file);
    const rec = cp.spawn(active.file, active.args, { env: speechEnv(active.file), stdio: [winRec ? 'pipe' : 'ignore', 'pipe', 'pipe'], windowsHide: true });
    rec.stdin?.on('error', () => {});
    const capture = trackChild(rec, winRec ? {} : { stopSignal: 'SIGINT' });
    currentRec = rec;
    currentCapture = capture;
    allCaptures.push(capture.closed);
    let recStderr = '', handedOff = false;
    const fallBackOrFail = (msg) => {
      if (handedOff || cancelled) return;
      handedOff = true;
      clearTimeout(startTimer); startTimer = undefined;
      if (!stopping && bytes === 0 && hasNext) {
        capture.terminate();
        spawnAttempt(index + 1);
        return;
      }
      fail(msg);
    };
    if (!winRec) {
      const waitMs = hasNext ? Math.min(startTimeoutMs, 3000) : startTimeoutMs;
      startTimer = setTimeout(() => {
        if (!bytes && !stopping && !cancelled) {
          const detail = lastStderrLine(recStderr);
          fallBackOrFail(detail
            ? `No audio arrived from ${recName}: ${detail}`
            : `No audio arrived from ${recName} within ${Math.round(waitMs / 1000)} seconds. Check your microphone and audio server (PipeWire/PulseAudio/ALSA).`);
        }
      }, waitMs);
      startTimer.unref?.();
    }
    rec.once('exit', () => { if (currentRec === rec) clearStopTimers(); });
    rec.once('error', (err) => fallBackOrFail(err?.code === 'ENOENT'
      ? process.platform === 'win32'
        ? `The recorder is not in this sidebar's install (${active.file}). It is built from recorder/recorder.cs when the sidebar is packaged on Windows.`
        : 'No Linux microphone recorder was found. Install a PipeWire (pw-record), PulseAudio (parecord), or ALSA (arecord) audio-utils package, or ffmpeg, then press Dictate again.'
      : 'The microphone recorder could not start. Check that a microphone is connected and allowed.'));
    if (rec.stderr) {
      rec.stderr.setEncoding?.('utf8');
      rec.stderr.on('data', (t) => { recStderr = (recStderr + String(t)).slice(-4096); });
    }
    rec.stdout?.on('data', (chunk) => {
      if (cancelled || handedOff || !wavBuffer) return;
      if (!bytes && !stopping) { clearTimeout(startTimer); startTimer = undefined; silence.reset(); timer = setTimeout(() => void stop(), RECORD_LIMIT_MS); timer.unref?.(); on.recording(); }
      resetStall();
      const room = MAX_AUDIO_BYTES - bytes;
      if (room > 0) {
        const kept = chunk.subarray(0, room), need = 44 + bytes + kept.length;
        if (need > wavBuffer.length) {
          let next = wavBuffer.length; while (next < need) next = Math.min(44 + MAX_AUDIO_BYTES, next * 2);
          const bigger = Buffer.allocUnsafe(next); wavBuffer.copy(bigger, 0, 0, 44 + bytes); wavBuffer = bigger;
        }
        kept.copy(wavBuffer, 44 + bytes); bytes += kept.length;
      }
      if ((!stopping && silence.push(chunk)) || bytes >= MAX_AUDIO_BYTES) void stop();
    });
    rec.once('close', () => {
      if (currentRec === rec) clearStopTimers();
      if (handedOff) return;
      if (!stopping) {
        const detail = recStderr.trim().split(/\r?\n/).pop();
        fallBackOrFail(detail
          ? `The microphone recorder stopped by itself: ${detail.slice(0, 240)}`
          : 'The microphone recorder stopped by itself. Check the input device and that the microphone is allowed.');
      }
    });
    void capture.closed.then(() => {
      if (!handedOff && (stopping || cancelled)) finishCapture();
    });
  };
  spawnAttempt(0);

  const closed = captureFinished.then(() => Promise.all(allCaptures)).then(async () => {
    try {
      if (cancelled) return;
      const pcm = bytes - (bytes % 2);
      if (pcm < 3200) return fail('No usable audio was recorded. Speak for a moment, then press Stop.');
      writeWavHeader(wavBuffer, pcm);
      const wav = wavBuffer.subarray(0, 44 + pcm); wavBuffer = undefined;
      const text = await engine.transcribe(wav);
      if (cancelled) return;
      if (text) on.text(text, { seconds: pcm / 32000, waited: Date.now() - endedAt });
      else on.error(`No words were heard. If you spoke, check that ${ENGINES[options.provider]}'s program prints its words, and its model.`);
    } catch (err) { if (!cancelled) on.error(err?.message ? reason(err) : 'Transcription failed.'); }
    finally { engine.stop(); await engine.closed; }
  });
  return { stop, cancel, closed };
}

function defaultSettingsFile(storageFolder) {
  let user = path.dirname(path.dirname(storageFolder));
  if (path.basename(path.dirname(user)).toLowerCase() === 'profiles') user = path.dirname(path.dirname(user));
  return path.join(user, 'settings.json');
}

const COPIED = {
  whisperPath: 'string', modelPath: 'string', parakeetPath: 'string', parakeetModelPath: 'string',
  language: 'string', silenceSeconds: 'number', parakeetThreads: 'number', parakeetUseGpu: 'boolean', parakeetGpuDevice: 'number',
};
function entomaticalSpeech(settings) {
  const values = {}, notes = [], all = settings && typeof settings === 'object' && !Array.isArray(settings) ? settings : {};
  const read = (k) => all['entomatical.speech.' + k], provider = read('provider');
  if (provider === 'local' || provider === 'parakeet') values.provider = provider;
  else if (typeof provider === 'string' && provider) notes.push(`Its speech service is ${provider}, which Entomatica does not use: choose Local Whisper or Local Parakeet in Set Up Dictate.`);
  for (const [k, type] of Object.entries(COPIED)) {
    const v = read(k);
    if (typeof v !== type || (type === 'string' && (!v.trim() || v.length > 1000))) continue;
    values[k] = type === 'string' ? v.trim() : v;
  }
  if (provider === undefined && values.whisperPath && values.modelPath) values.provider = 'local';
  for (const [folder, prog, name] of [['whisperFolder', 'whisperPath', 'whisper-cli'], ['parakeetFolder', 'parakeetPath', 'parakeet-cli']]) {
    if (typeof read(folder) === 'string' && read(folder).trim() && !values[prog]) notes.push(`Only a folder is set for ${name} there (${read(folder).trim()}): name ${name} in it in Set Up Dictate.`);
  }
  return { values, notes };
}

module.exports = {
  ENGINES, TARGET, KEPT, keptValues, readKept, writeKept, speechSettings, setupProblem,
  parakeetProblem, parakeetBaseArgs, speechEnv, recorderFor, recordersFor, trackChild, transcriptOf,
  record, check, defaultSettingsFile, readJsonc, entomaticalSpeech,
};
