'use strict';
// Dictate's setup: what it recommends, its downloads, and a program of your own. Downloads come from a
// stand-in for the network and are unpacked by a stand-in for tar, so nothing here uses the network, a
// microphone or a speech program. The program of your own is Node, on throwaway files.
const test = require('node:test');
const assert = require('node:assert');
const crypto = require('crypto');
const fs = require('fs');
const os = require('os');
const path = require('path');
const installer = require('../speech-install.js');
const speech = require('../speech.js');
const { createSpeechSetup, ANSWERED } = require('../speech-setup.js');

function execTmpRoot() {
  if (process.platform === 'win32') return os.tmpdir();
  for (const base of [os.tmpdir(), '/var/tmp', __dirname]) {
    const probe = path.join(base, `.ento-speech-probe-${process.pid}-${Date.now()}`);
    try {
      fs.writeFileSync(probe, '', { mode: 0o755 });
      let ok = true;
      try { fs.accessSync(probe, fs.constants.X_OK); } catch { ok = false; }
      fs.rmSync(probe, { force: true });
      if (ok) return base;
    } catch { /* next */ }
  }
  return os.tmpdir();
}

const GB = 1024 ** 3;
const scratch = fs.mkdtempSync(path.join(execTmpRoot(), 'entomatica-speech-'));
test.after(() => fs.rmSync(scratch, { recursive: true, force: true, maxRetries: 5, retryDelay: 200 }));
const pc = (more = {}) => ({ platform: 'win32', arch: 'x64', memory: 16 * GB, threads: 16, gpu: null, gpuNote: '', ...more });
const card = { name: 'RTX', memory: 8 * GB, driver: 560 };

test('the setup recommended follows the card, the processor, the memory and the language', () => {
  const best = (system, language) => (installer.setupsFor(system, language).find((s) => s.recommended) || {}).id;
  assert.equal(best(pc({ gpu: card })), 'parakeet-processor', 'it starts sooner than the card does');
  assert.equal(best(pc({ gpu: card, threads: 12 })), 'parakeet-card', 'long recordings take a smaller processor too long');
  assert.equal(best(pc({ threads: 8 })), 'parakeet-processor');
  assert.equal(best(pc({ gpu: card }), 'ja'), 'whisper-card', 'Parakeet does not write Japanese');
  assert.equal(best(pc({ gpu: { ...card, driver: 520 } })), 'parakeet-processor', 'a driver too old for the build');
  assert.equal(best(pc({ gpu: { ...card, memory: 2 * GB } })), 'parakeet-processor');
  assert.equal(best(pc()), 'parakeet-processor');
  assert.equal(best(pc({ threads: 4 })), 'whisper-processor');
  assert.equal(best(pc({ platform: 'linux' })), 'parakeet-processor');
  assert.deepEqual(installer.setupsFor(pc({ platform: 'darwin' })), [], 'no official program to offer');
  assert.deepEqual(installer.setupsFor(pc({ gpu: card })).map((s) => s.id), ['parakeet-processor', 'parakeet-card', 'whisper-card', 'whisper-processor'], 'the recommended one is first');
});

test('a driver that does not answer is said, not taken for no card', async () => {
  const given = { platform: 'win32', arch: 'x64', memory: 1, threads: 1, env: { SystemRoot: 'C:\\Windows' }, exists: () => true };
  const found = await installer.readSystem({ ...given, run: async () => 'Small, 2048, 551.61\r\nNVIDIA GeForce RTX 4070, 12282, 566.03\r\n' });
  assert.deepEqual(found.gpu, { name: 'NVIDIA GeForce RTX 4070', memory: 12282 * 1024 * 1024, driver: 566 });
  const silent = await installer.readSystem({ ...given, run: async () => { throw new Error('no answer'); } });
  assert.equal(silent.gpu, null);
  assert.match(silent.gpuNote, /did not answer/);
});

// Small files in place of the real ones, for the length of a test.
function smallFiles(t) {
  const files = {}, was = [];
  const small = (entry, content) => {
    was.push([entry, { ...entry }]);
    files[entry.url] = Buffer.from(content);
    Object.assign(entry, { size: files[entry.url].length, sha256: crypto.createHash('sha256').update(files[entry.url]).digest('hex') });
    if (entry.unpacked) entry.unpacked = 1;
  };
  small(installer.PROGRAMS['win-processor'], 'the programs');
  small(installer.MODELS['parakeet-small'], 'the parakeet model');
  small(installer.MODELS['whisper-base-en'], 'the whisper model');
  t.after(() => was.forEach(([entry, before]) => Object.assign(entry, before)));
  const asked = [];
  const open = async (url) => {
    asked.push(url);
    return { status: 200, body: (async function* () { yield files[url].subarray(0, 5); yield files[url].subarray(5); })() };
  };
  const run = async (_tar, args) => {
    const inner = path.join(args[args.indexOf('-C') + 1], 'Release');
    fs.mkdirSync(inner, { recursive: true });
    for (const name of ['whisper-cli.exe', 'parakeet-cli.exe']) fs.writeFileSync(path.join(inner, name), 'program');
  };
  return { files, asked, open, run };
}
const every = (folder) => (fs.existsSync(folder) ? fs.readdirSync(folder, { recursive: true, withFileTypes: true }).filter((e) => e.isFile()).map((e) => e.name).sort() : []);

test('installing downloads what is missing, checks it, and is found by another profile', async (t) => {
  const { asked, open, run } = smallFiles(t);
  const where = { platform: 'win32', env: { LOCALAPPDATA: path.join(scratch, 'local') } };
  const folder = path.join(scratch, 'my speech'), signal = new AbortController().signal;
  const setup = installer.setupsFor(pc()).find((s) => s.id === 'parakeet-processor');
  assert.equal(await installer.knownFolder(where), path.join(scratch, 'local', 'Entomatica', 'speech'));
  const seen = [];
  const values = await installer.install(setup, { folder, signal, open, run, where, system: pc(), onProgress: (p) => seen.push(p) });
  assert.equal(values.provider, 'parakeet');
  assert.equal(values.parakeetUseGpu, false);
  assert.equal(values.parakeetThreads, 8);
  assert.ok(fs.existsSync(values.parakeetPath) && fs.existsSync(values.parakeetModelPath));
  assert.equal(seen.at(-1).got, seen.at(-1).total);
  assert.equal(asked.length, 2);
  assert.deepEqual(every(folder), ['entomatica-speech.json', 'ggml-parakeet-tdt-0.6b-v3-q4_k.bin', 'parakeet-cli.exe', 'whisper-cli.exe'], 'no archive or part is left');

  assert.equal(await installer.knownFolder(where), folder, 'another profile is offered the same folder');
  assert.equal(installer.needs(setup, await installer.installedIn(folder)).download, 0);
  await installer.install(setup, { folder, signal, open, run, where, system: pc() });
  assert.equal(asked.length, 2, 'nothing is downloaded again');
  const whisper = installer.setupsFor(pc()).find((s) => s.id === 'whisper-processor');
  assert.equal(installer.needs(whisper, await installer.installedIn(folder)).files.length, 1, 'only its model is missing');
});

test('a file that is not the one expected is thrown away, and Cancel leaves nothing half done', async (t) => {
  const { files, open, run } = smallFiles(t);
  const where = { platform: 'win32', env: { LOCALAPPDATA: path.join(scratch, 'local-2') } };
  const setup = installer.setupsFor(pc()).find((s) => s.id === 'whisper-processor');
  const bad = path.join(scratch, 'bad'), entry = installer.MODELS['whisper-base-en'];
  const real = files[entry.url];
  files[entry.url] = Buffer.from('x'.repeat(real.length));
  await assert.rejects(installer.install(setup, { folder: bad, signal: new AbortController().signal, open, run, where }), /not the file expected/);
  assert.deepEqual(every(bad), ['entomatica-speech.json', 'parakeet-cli.exe', 'whisper-cli.exe'], 'the programs, whole and checked, are kept');
  assert.deepEqual((await installer.installedIn(bad)).models, []);

  const stop = new AbortController(), cancelled = path.join(scratch, 'cancelled');
  const slow = async (_url, signal) => ({ status: 200, body: (async function* () {
    yield Buffer.from('the');
    await new Promise((_, fail) => {
      signal.addEventListener('abort', () => fail(signal.reason));
      stop.abort(); // the press on Cancel, once some of it has arrived
    });
  })() });
  await assert.rejects(installer.install(setup, { folder: cancelled, signal: stop.signal, open: slow, run, where }), /Cancelled/);
  assert.deepEqual(every(cancelled), []);
  // What a closed window left is cleared by the next install; another window's download is not touched.
  const models = path.join(cancelled, 'models'), gone = require('node:child_process').spawnSync(process.execPath, ['-e', '']).pid;
  fs.mkdirSync(models, { recursive: true });
  for (const pid of [gone, process.ppid]) fs.writeFileSync(path.join(models, `a.bin.${pid}.part`), 'half');
  const missing = async () => ({ status: 404, body: null });
  await assert.rejects(installer.install(setup, { folder: cancelled, signal: new AbortController().signal, open: missing, run, where }), /answered 404/);
  assert.deepEqual(every(cancelled), [`a.bin.${process.ppid}.part`]);
});

// The setup screen's editor half, with a stand-in for the sidebar.
function setupScreen(parts) {
  const kept = new Map(), saved = {}, posted = [];
  const read = (key, fallback) => (key in saved ? saved[key] : fallback);
  const client = {
    context: { globalState: { get: (key) => kept.get(key), update: async (key, value) => void kept.set(key, value) } },
    speechOptions: () => speech.speechSettings(read), speechReader: () => read, speechFolder: () => path.join(scratch, 'passes'),
    saveSpeech: async (values) => void Object.assign(saved, values),
    hasEntomaticalSpeech: async () => false, post: (message) => void posted.push(message),
  };
  // As extension.js takes a line apart: both quotes, no escapes.
  const splitCommand = (line) => [...line.matchAll(/"([^"]*)"|'([^']*)'|(\S+)/g)].map((m) => m[1] ?? m[2] ?? m[3]);
  const setup = createSpeechSetup({ vscode: { window: { showWarningMessage: async () => 'Run and verify' } }, client, splitCommand, parts: { readSystem: async () => pc(), ...parts } });
  return { setup, saved, posted, kept, last: () => posted.at(-1) };
}

test('setup is offered once in a profile, and saves its settings only after the program has run', async () => {
  const s = setupScreen({ install: async () => ({ provider: 'local', whisperPath: 'W', modelPath: 'M' }), check: async () => { throw new Error('it did not start'); } });
  const offers = [], page = { postMessage: (m) => offers.push(m) };
  s.setup.offer(page);
  s.setup.offer(page);
  assert.equal(offers.length, 1, 'one page of the window is asked');
  assert.equal(offers[0].first, true);
  const folder = path.join(scratch, 'screen');
  await s.setup.handle({ do: 'folder', folder });
  assert.equal(s.last().setups[0].id, 'parakeet-processor');
  await s.setup.handle({ do: 'install', setup: 'whisper-processor', folder: 'speech' });
  assert.match(s.last().error, /full path/);
  await s.setup.handle({ do: 'install', setup: 'whisper-processor', folder });
  assert.equal(s.last().stage, 'choose');
  assert.match(s.last().error, /did not start/);
  assert.deepEqual(s.saved, {}, 'a program that does not run is not set');

  await s.setup.handle({ do: 'no' });
  assert.equal(s.kept.get(ANSWERED), true);
  const again = setupScreen({});
  again.kept.set(ANSWERED, true);
  again.setup.offer(page);
  assert.equal(offers.length, 1, 'No is remembered');

  const good = setupScreen({ install: async () => ({ provider: 'local', whisperPath: 'W', modelPath: 'M' }), check: async () => ({ took: 1234, writing: 200 }) });
  await good.setup.handle({ do: 'install', setup: 'whisper-processor', folder });
  assert.deepEqual(good.saved, { provider: 'local', whisperPath: 'W', modelPath: 'M' });
  assert.equal(good.last().stage, 'done');
  assert.deepEqual([good.last().took, good.last().writing], [1234, 200]);
});

test('the setup screen gives a program of your own its arguments back unchanged, and an empty box means none', async () => {
  const folder = path.join(scratch, 'own');
  const s = setupScreen({ check: async () => ({ took: 1, writing: 1 }) });
  await s.setup.handle({ do: 'look' });
  assert.equal(s.last().own.args, '{audio}', 'where nothing is set yet');
  await s.setup.handle({ do: 'own', program: '/bin/say', model: '', args: '', folder });
  assert.deepEqual([s.saved.provider, s.saved.customPath, s.saved.customArgs], ['custom', '/bin/say', []]);
  // One nobody could type: both quotes and a space. Shown, and saved again as it was.
  const args = ['--as', 'a b', '--say "it"', '', `both " and '`];
  s.saved.customArgs = args;
  const again = setupScreen({ check: async () => ({ took: 1, writing: 1 }) });
  Object.assign(again.saved, s.saved);
  await again.setup.handle({ do: 'look' });
  const shown = again.last().own;
  assert.equal(shown.args.startsWith(`--as "a b" '--say "it"' ""`), true);
  await again.setup.handle({ do: 'own', ...shown, folder });
  assert.deepEqual(again.saved.customArgs, args);
  await again.setup.handle({ do: 'own', ...shown, args: `--as "a b" '--say "it"'`, folder });
  assert.deepEqual(again.saved.customArgs, ['--as', 'a b', '--say "it"']);
});

test('a program of your own is given the recording as a file or on its input, and its printed words are used', async () => {
  const mic = path.join(scratch, 'mic.js'), own = path.join(scratch, 'own.js'), passes = path.join(scratch, 'passes');
  fs.writeFileSync(mic, "process.stdout.on('error', () => process.exit(0)); setInterval(() => process.stdout.write(Buffer.alloc(3200, 60)), 50);");
  fs.writeFileSync(own, "const fs = require('fs'); const wav = fs.readFileSync(process.argv[2] === 'file' ? process.argv[3] : 0); if (process.argv[2] === 'fail') { console.error('no such voice'); process.exit(3); } console.log(wav.toString('latin1', 0, 4), wav.length > 44, process.argv[2]);");
  const dictate = (args) => new Promise((resolve) => {
    const options = { ...speech.speechSettings((key, fallback) => ({ provider: 'custom', customPath: process.execPath, customArgs: [own, ...args] })[key] ?? fallback) };
    let said;
    const run = speech.record(options, { recording: () => setTimeout(() => run.stop(), 300), transcribing() {}, text: (words) => (said = words), error: (why) => (said = 'ERROR ' + why) }, { recorder: { file: process.execPath, args: [mic] }, tempRoot: passes });
    void run.closed.then(() => resolve(said));
  });
  const [file, input, failed] = await Promise.all([dictate(['file', '{audio}']), dictate(['input']), dictate(['fail'])]);
  assert.equal(file, 'RIFF true file');
  assert.equal(input, 'RIFF true input');
  assert.match(failed, /ERROR .*no such voice/);
  assert.deepEqual(every(passes), [], 'no recording is left');

  // The setup's check: how long it took, and how long on the audio when its report says.
  fs.writeFileSync(own, "require('fs').readFileSync(0); console.error('whisper_print_timings:     load time =   900.00 ms\\nwhisper_print_timings:    total time =  1300.50 ms');");
  const options = speech.speechSettings((key, fallback) => ({ provider: 'custom', customPath: process.execPath, customArgs: [own] })[key] ?? fallback);
  const checked = await speech.check(options, passes, new AbortController().signal);
  assert.equal(checked.writing, 401);
  assert.ok(checked.took > 0);
});

test('a file held by a virus scanner is tried again, an archive a closed window left goes, and what is here needs no room', async (t) => {
  const { asked, open, run } = smallFiles(t);
  const where = { platform: 'win32', env: { LOCALAPPDATA: path.join(scratch, 'local-3') } };
  const folder = path.join(scratch, 'held'), signal = new AbortController().signal;
  const setup = installer.setupsFor(pc()).find((s) => s.id === 'whisper-processor');
  const left = path.join(folder, 'downloads', installer.PROGRAMS['win-nvidia'].url.split('/').pop());
  fs.mkdirSync(path.dirname(left), { recursive: true });
  fs.writeFileSync(left, 'whole');
  const rename = fs.promises.rename;
  let held = 0;
  t.mock.method(fs.promises, 'rename', async (...args) => {
    if (String(args[0]).endsWith('.part') && !held++) throw Object.assign(new Error('busy'), { code: 'EBUSY' });
    return rename(...args);
  });
  const seen = [];
  await installer.install(setup, { folder, signal, open, run, where, onProgress: (p) => seen.push(p.what) });
  assert.equal(asked.length, 2, 'nothing is downloaded twice');
  assert.ok(seen.includes('Unpacking the speech programs'));
  assert.equal(fs.existsSync(left), false);
  t.mock.method(fs.promises, 'statfs', async () => ({ bavail: 1, bsize: 1 }));
  assert.equal((await installer.install(setup, { folder, signal, open, run, where })).provider, 'local');
});

test('the setup screen says when it unpacks, and an older look does not take back the folder', async () => {
  const s = setupScreen({ install: async (_setup, { onProgress }) => {
    onProgress({ what: 'Speech programs', got: 1, total: 9 });
    onProgress({ what: 'Unpacking the speech programs', got: 2, total: 9 });
    return { provider: 'local' };
  }, check: async () => ({ took: 1 }) });
  const late = path.join(scratch, 'late'), folder = path.join(scratch, 'chosen');
  const look = s.setup.handle({ do: 'folder', folder: late });
  await s.setup.handle({ do: 'install', setup: 'whisper-processor', folder });
  await look;
  assert.ok(s.posted.some((m) => m.progress?.what === 'Unpacking the speech programs'));
  assert.deepEqual([s.last().stage, s.last().folder], ['done', folder]);
});

test('a recording of silence is no words, a cancelled check starts nothing, and a helper left running is no failure', async () => {
  const quiet = path.join(scratch, 'quiet.js'), passes = path.join(scratch, 'passes-2'), mark = path.join(scratch, 'started');
  const options = (...args) => speech.speechSettings((key, fallback) => ({ provider: 'custom', customPath: process.execPath, customArgs: [quiet, ...args] })[key] ?? fallback);
  fs.writeFileSync(quiet, "const fs = require('fs'); fs.writeFileSync(process.argv[3], ''); fs.readFileSync(0); if (process.argv[4]) require('child_process').spawn(process.execPath, ['-e', 'setTimeout(() => {}, 4000)'], { stdio: 'inherit' }).unref(); else fs.writeFileSync(process.argv[2] + '.txt', '[00:00:00.000 --> 00:00:02.000]  [BLANK_AUDIO]\\n');");
  const stop = new AbortController();
  stop.abort();
  await assert.rejects(speech.check(options('{output}', mark), passes, stop.signal), /Cancelled/);
  assert.equal(fs.existsSync(mark), false);
  await speech.check(options('{output}', mark, 'helper'), passes, new AbortController().signal);

  const mic = path.join(scratch, 'mic-2.js');
  fs.writeFileSync(mic, "process.stdout.on('error', () => process.exit(0)); setInterval(() => process.stdout.write(Buffer.alloc(3200, 60)), 50);");
  let said;
  const run = speech.record(options('{output}', mark), { recording: () => setTimeout(() => run.stop(), 300), transcribing() {}, text: (words) => (said = words), error: (why) => (said = 'ERROR ' + why) }, { recorder: { file: process.execPath, args: [mic] }, tempRoot: passes });
  await run.closed;
  assert.match(said, /^ERROR No words were heard/);
});

test('Linux speech-install: XDG_DATA_HOME defaultFolder, resolveTar, .tar.gz unpack with chmod 0755, arm64, and NVIDIA note', async (t) => {
  // 1. defaultFolder respects ENTOMATICA_HOME, absolute XDG_DATA_HOME, and falls back to ~/.local/share.
  assert.equal(
    installer.defaultFolder({ platform: 'linux', env: { XDG_DATA_HOME: '/custom/data' }, home: '/home/u' }),
    path.join('/custom/data', 'entomatica', 'speech'),
  );
  assert.equal(
    installer.defaultFolder({ platform: 'linux', env: { XDG_DATA_HOME: 'relative/ignored' }, home: '/home/u' }),
    path.join('/home/u', '.local', 'share', 'entomatica', 'speech'),
  );
  assert.equal(
    installer.defaultFolder({ platform: 'linux', env: { ENTOMATICA_HOME: '/opt/ento' }, home: '/home/u' }),
    path.join('/opt/ento', 'speech'),
  );

  // 2. resolveTar returns tar.exe on win32 and POSIX tar on linux.
  assert.match(installer.resolveTar('win32', { SystemRoot: 'C:\\Windows' }), /tar\.exe$/i);
  const linuxTar = installer.resolveTar('linux', process.env);
  assert.ok(linuxTar === '/usr/bin/tar' || linuxTar === '/bin/tar' || linuxTar === 'tar');

  // 3. Linux x64 and arm64 both resolve official processor setups, and arm64 metadata is pinned.
  assert.match(installer.PROGRAMS['linux-processor-arm64'].sha256, /^[0-9a-f]{64}$/);
  assert.ok(installer.PROGRAMS['linux-processor-arm64'].size > 0);
  assert.equal(
    installer.setupsFor(pc({ platform: 'linux', arch: 'arm64' })).find((s) => s.recommended)?.program,
    'linux-processor-arm64',
  );

  // 4. Linux nvidia-smi lookup via PATH reports GPU + CPU-only download note.
  const linuxSys = await installer.readSystem({
    platform: 'linux',
    arch: 'x64',
    memory: 16 * GB,
    threads: 16,
    env: { PATH: '/fake/bin:/usr/bin' },
    exists: (p) => p === path.join('/fake/bin', 'nvidia-smi'),
    run: async (file) => {
      assert.equal(file, path.join('/fake/bin', 'nvidia-smi'));
      return 'NVIDIA GeForce RTX 4080, 16384, 565.57\n';
    },
  });
  assert.equal(linuxSys.gpu?.name, 'NVIDIA GeForce RTX 4080');
  assert.match(linuxSys.gpuNote, /processor only/i);

  // 5. Linux .tar.gz unpack uses -xzf, avoids polluting LD_LIBRARY_PATH with tar's dir, and chmods binaries 0755.
  for (const [arch, progId] of [['x64', 'linux-processor'], ['arm64', 'linux-processor-arm64']]) {
    const entry = installer.PROGRAMS[progId];
    const model = installer.MODELS['whisper-base-en'];
    const savedProg = { ...entry };
    const savedModel = { ...model };
    const fakeArchive = Buffer.from(`fake-tgz-${arch}`);
    const fakeModel = Buffer.from(`fake-model-${arch}`);
    Object.assign(entry, { size: fakeArchive.length, unpacked: 1, sha256: crypto.createHash('sha256').update(fakeArchive).digest('hex') });
    Object.assign(model, { size: fakeModel.length, sha256: crypto.createHash('sha256').update(fakeModel).digest('hex') });
    t.after(() => { Object.assign(entry, savedProg); Object.assign(model, savedModel); });

    const files = { [entry.url]: fakeArchive, [model.url]: fakeModel };
    const open = async (url) => ({ status: 200, body: (async function* () { yield files[url]; })() });
    let tarCall = null;
    const run = async (tarBin, args, opts) => {
      tarCall = { tarBin, args, opts };
      const inner = path.join(args[args.indexOf('-C') + 1], entry.inner);
      fs.mkdirSync(inner, { recursive: true });
      // Write binaries non-executable (0644) to verify unpack() restores +x (0755).
      fs.writeFileSync(path.join(inner, 'whisper-cli'), '#!/bin/sh\n', { mode: 0o644 });
      fs.writeFileSync(path.join(inner, 'parakeet-cli'), '#!/bin/sh\n', { mode: 0o644 });
    };
    const where = { platform: 'linux', env: { XDG_DATA_HOME: path.join(scratch, `xdg-${arch}`) }, home: scratch };
    const folder = path.join(scratch, `linux-speech-${arch}`);
    const setup = installer.setupsFor(pc({ platform: 'linux', arch }), 'en').find((s) => s.id === 'whisper-processor');
    const values = await installer.install(setup, { folder, signal: new AbortController().signal, open, run, where, system: pc({ platform: 'linux', arch }) });
    assert.equal(tarCall.args[0], '-xzf');
    assert.ok(!String(tarCall.opts.env.LD_LIBRARY_PATH || '').split(':').includes(path.dirname(tarCall.tarBin)));
    assert.equal(values.provider, 'local');
    if (process.platform !== 'win32') {
      fs.accessSync(values.whisperPath, fs.constants.X_OK);
      const parakeetBin = path.join(path.dirname(values.whisperPath), 'parakeet-cli');
      fs.accessSync(parakeetBin, fs.constants.X_OK);
    }
    const have = await installer.installedIn(folder);
    assert.ok(have.programs.includes(progId));
    assert.ok(have.models.includes('whisper-base-en'));

    // Non-executable binary is rejected by installedIn on Linux.
    if (process.platform !== 'win32') {
      fs.chmodSync(values.whisperPath, 0o644);
      const afterNoExec = await installer.installedIn(folder);
      assert.equal(afterNoExec.programs.includes(progId), false);
    }
  }

  // 6. Speech setup UI/host on Linux with NVIDIA GPU shows CPU-only note and keeps useOwn Parakeet safe on CPU.
  const parakeetBin = path.join(scratch, 'parakeet-cli');
  const parakeetModel = path.join(scratch, 'ggml-parakeet-test.bin');
  fs.writeFileSync(parakeetBin, '#!/bin/sh\n', { mode: 0o755 });
  const hdr = Buffer.alloc(64);
  hdr.writeUInt32LE(0x67676d6c, 0);
  for (const [off, val] of [[4, 8192], [12, 1024], [16, 8], [20, 24], [24, 128], [32, 512], [36, 8]]) hdr.writeInt32LE(val, off);
  fs.writeFileSync(parakeetModel, hdr);

  const linuxScreen = setupScreen({
    readSystem: async () => pc({ platform: 'linux', arch: 'x64', gpu: card, gpuNote: '' }),
    check: async () => ({ took: 50, writing: 10 }),
  });
  await linuxScreen.setup.handle({ do: 'look' });
  assert.match(linuxScreen.last().note, /processor only/i);
  await linuxScreen.setup.handle({ do: 'own', program: parakeetBin, model: parakeetModel, args: '', folder: scratch });
  assert.equal(linuxScreen.saved.provider, 'parakeet');
  assert.equal(linuxScreen.saved.parakeetUseGpu, false);
  assert.equal(linuxScreen.saved.parakeetThreads, 8);
});
