'use strict';
// Copies of `entomatica-codex` and `entomatica-claude` (+ `entomatica`) kept under Entomatica's
// home so VS Code profile settings never point into a removed extension version folder.
// Entomatica's own code (GPL-3.0-only).
const crypto = require('crypto');
const fs = require('fs');
const path = require('path');
const { parseVersion, compareVersions, isFileAsync, parseJson, readJson, relayBeside, tmpFile, writeJsonAtomic, writeJsonAtomicAsync } = require('./host-util');

const WINDOWS = process.platform === 'win32';
const EXE = WINDOWS ? '.exe' : '';
const relayIn = (home, win = WINDOWS) => path.join(home, 'entomatica-codex' + (win ? '.exe' : ''));
// The name a running copy is moved aside under: its own for each move, as several windows may do it at once.
const asideOf = (home, name) => path.join(home, `${name}-${Date.now()}-${crypto.randomInt(1e9)}-in-use${EXE}`);
const staleOf = (name) => new RegExp(`^${name}-\\d+(-\\d+)?-in-use(\\.exe)?$`);
const wrapperIn = (home, win = WINDOWS) => path.join(home, 'bin', 'entomatica-claude' + (win ? '.exe' : ''));
const grokRelayIn = (home, win = WINDOWS) => path.join(home, 'bin', 'entomatica-grok' + (win ? '.exe' : ''));

// The note records the source, not the state of the copy after a failed update.
// Packagers may give different releases the same source timestamps and file sizes.
function currentCopy(kept, staged, source, version) {
  if (!kept || !staged?.isFile() || staged.size !== kept.size) return false;
  if (parseVersion(version)) {
    const order = compareVersions(kept.version, version);
    if (order !== 0) return order > 0;
  }
  return kept.size === source.size && kept.time === source.mtimeMs;
}

// Make the copy of `name` in `home` match `from` (command `version`). A newer copy stays; a running
// copy is moved aside (permitted on Windows) and pruned on a later start.
function keepCopy(name, from, home, version) {
  const file = path.join(home, name + EXE);
  const note = path.join(home, name + '.json');
  const source = fs.statSync(from);
  const staged = fs.statSync(file, { throwIfNoEntry: false });
  if (staged && currentCopy(readJson(note), staged, source, version)) {
    try {
      if (!WINDOWS) fs.accessSync(file, fs.constants.X_OK);
      return file;
    } catch { /* replace a copy which lost its executable bit */ }
  }
  fs.mkdirSync(home, { recursive: true, mode: 0o700 });
  const fresh = tmpFile(path.join(home, name), 4);
  try {
    fs.copyFileSync(from, fresh);
    if (!WINDOWS) fs.chmodSync(fresh, 0o755);
    try { fs.renameSync(fresh, file); } catch {
      let aside = asideOf(home, name);
      // Gone already: another window, doing the same, has just moved it.
      try { fs.renameSync(file, aside); } catch (error) { if (error.code !== 'ENOENT') throw error; aside = ''; }
      try { fs.renameSync(fresh, file); } catch (error) { if (aside) try { fs.renameSync(aside, file); } catch { /* the first error says why */ } throw error; }
    }
  } finally {
    try { fs.rmSync(fresh, { force: true }); } catch { /* pruning only */ }
  }
  writeJsonAtomic(note, { version, size: source.size, time: source.mtimeMs }, 0, { mode: 0o600, dirMode: 0o700 });
  const stale = staleOf(name);
  for (const old of fs.readdirSync(home)) {
    if (stale.test(old)) try { fs.rmSync(path.join(home, old), { force: true }); } catch {}
  }
  return file;
}

// The board asks again with every change, and a copy can take seconds: callers that come meanwhile share it.
const copying = new Map();
function keepCopyAsync(name, from, home, version) {
  const key = JSON.stringify([name, from, home, version]);
  if (!copying.has(key)) copying.set(key, copyOnce(name, from, home, version).finally(() => copying.delete(key)));
  return copying.get(key);
}

async function copyOnce(name, from, home, version) {
  const file = path.join(home, name + EXE);
  const note = path.join(home, name + '.json');
  const source = await fs.promises.stat(from);
  const staged = await fs.promises.stat(file).catch(() => null);
  const kept = staged && parseJson(await fs.promises.readFile(note, 'utf8').catch(() => null), null);
  if (currentCopy(kept, staged, source, version)
    && (WINDOWS || await fs.promises.access(file, fs.constants.X_OK).then(() => true, () => false))) return file;
  await fs.promises.mkdir(home, { recursive: true, mode: 0o700 });
  const fresh = tmpFile(path.join(home, name), 4);
  try {
    await fs.promises.copyFile(from, fresh);
    if (!WINDOWS) await fs.promises.chmod(fresh, 0o755);
    try { await fs.promises.rename(fresh, file); } catch {
      let aside = asideOf(home, name);
      try { await fs.promises.rename(file, aside); } catch (error) { if (error.code !== 'ENOENT') throw error; aside = ''; }
      try { await fs.promises.rename(fresh, file); } catch (error) { if (aside) await fs.promises.rename(aside, file).catch(() => {}); throw error; }
    }
  } finally {
    await fs.promises.rm(fresh, { force: true }).catch(() => {});
  }
  await writeJsonAtomicAsync(note, { version, size: source.size, time: source.mtimeMs }, 0, { mode: 0o600, dirMode: 0o700 });
  const stale = staleOf(name);
  for (const old of await fs.promises.readdir(home).catch(() => [])) {
    if (stale.test(old)) await fs.promises.rm(path.join(home, old), { force: true }).catch(() => {});
  }
  return file;
}

const keepRelay = (from, home, version) => keepCopy('entomatica-codex', from, home, version);
const keepRelayAsync = (from, home, version) => keepCopyAsync('entomatica-codex', from, home, version);

// Keep both Claude panel binaries from `cli`'s resolved folder (`entomatica` first so a new wrapper never meets an older one).
async function keepWrapperAsync(cli, home, version) {
  const to = path.dirname(wrapperIn(home));
  const engineSrc = relayBeside(cli, 'entomatica', WINDOWS);
  const wrapperSrc = relayBeside(cli, 'entomatica-claude', WINDOWS);
  await keepCopyAsync('entomatica', engineSrc, to, version);
  return keepCopyAsync('entomatica-claude', wrapperSrc, to, version);
}

// Keep Grok relay binary (+ sibling entomatica if present) under ENTOMATICA_HOME/bin.
async function keepGrokRelayAsync(from, home, version, cli) {
  const to = path.dirname(grokRelayIn(home));
  const engineSrc = cli ? relayBeside(cli, 'entomatica', WINDOWS) : path.join(path.dirname(from), 'entomatica' + EXE);
  if (engineSrc && await isFileAsync(engineSrc)) await keepCopyAsync('entomatica', engineSrc, to, version);
  return keepCopyAsync('entomatica-grok', from, to, version);
}

module.exports = {
  keepRelay, keepRelayAsync, keepWrapperAsync, keepGrokRelayAsync,
  relayIn, wrapperIn, grokRelayIn,
};
