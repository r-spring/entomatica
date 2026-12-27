'use strict';
// Copies of `entomatica-codex` and `entomatica-claude` (+ `entomatica`) kept under Entomatica's
// home so VS Code profile settings never point into a removed extension version folder.
//
// Entomatica's own code (GNU GPL version 3). Pattern adapted from r-spring/entomatical
// (~/.entomatical/entomatical-codex, wrapper/build.ps1; development/entomatica at 1a7e7f0, GPL-3.0).
const crypto = require('crypto');
const fs = require('fs');
const path = require('path');
const { parseVersion, atLeast, isFile, readJson, writeJsonAtomic, writeJsonAtomicAsync } = require('./host-util');

const WINDOWS = process.platform === 'win32';
const EXE = WINDOWS ? '.exe' : '';
const relayIn = (home, win = WINDOWS) => path.join(home, 'entomatica-codex' + (win ? '.exe' : ''));
// The name a running copy is moved aside under: its own for each move, as several windows may do it at once.
const asideOf = (home, name) => path.join(home, `${name}-${Date.now()}-${crypto.randomInt(1e9)}-in-use${EXE}`);
const staleOf = (name) => new RegExp(`^${name}-\\d+(-\\d+)?-in-use(\\.exe)?$`);
const wrapperIn = (home, win = WINDOWS) => path.join(home, 'bin', 'entomatica-claude' + (win ? '.exe' : ''));
const grokRelayIn = (home, win = WINDOWS) => path.join(home, 'bin', 'entomatica-grok' + (win ? '.exe' : ''));

// Make the copy of `name` in `home` match `from` (command `version`). A newer copy stays; a running
// copy is moved aside (permitted on Windows) and pruned on a later start.
function keepCopy(name, from, home, version) {
  const file = path.join(home, name + EXE);
  const note = path.join(home, name + '.json');
  const source = fs.statSync(from);
  const kept = isFile(file) ? readJson(note) : null;
  if (kept && ((kept.size === source.size && kept.time === source.mtimeMs) || (parseVersion(kept.version) && !atLeast(version, kept.version)))) return file;
  fs.mkdirSync(home, { recursive: true, mode: 0o700 });
  const fresh = path.join(home, `${name}.${process.pid}.${crypto.randomBytes(4).toString('hex')}.tmp`);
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

async function keepCopyAsync(name, from, home, version) {
  const file = path.join(home, name + EXE);
  const note = path.join(home, name + '.json');
  const source = await fs.promises.stat(from);
  const hasFile = await fs.promises.stat(file).then((s) => s.isFile(), () => false);
  const kept = hasFile ? await fs.promises.readFile(note, 'utf8').then((t) => { try { return JSON.parse(t); } catch { return null; } }, () => null) : null;
  if (kept && ((kept.size === source.size && kept.time === source.mtimeMs) || (parseVersion(kept.version) && !atLeast(version, kept.version)))) return file;
  await fs.promises.mkdir(home, { recursive: true, mode: 0o700 });
  const fresh = path.join(home, `${name}.${process.pid}.${crypto.randomBytes(4).toString('hex')}.tmp`);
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

// Keep both Claude panel binaries from `cli`'s folder (`entomatica` first so a new wrapper never meets an older one).
function keepWrapper(cli, home, version) {
  const [from, to] = [path.dirname(cli), path.dirname(wrapperIn(home))];
  keepCopy('entomatica', cli, to, version);
  return keepCopy('entomatica-claude', path.join(from, 'entomatica-claude' + EXE), to, version);
}

async function keepWrapperAsync(cli, home, version) {
  const [from, to] = [path.dirname(cli), path.dirname(wrapperIn(home))];
  await keepCopyAsync('entomatica', cli, to, version);
  return keepCopyAsync('entomatica-claude', path.join(from, 'entomatica-claude' + EXE), to, version);
}

// Keep Grok relay binary (+ sibling entomatica if present) under ENTOMATICA_HOME/bin.
function keepGrokRelay(from, home, version, cli) {
  const to = path.dirname(grokRelayIn(home));
  if (cli && isFile(cli)) keepCopy('entomatica', cli, to, version);
  return keepCopy('entomatica-grok', from, to, version);
}

async function keepGrokRelayAsync(from, home, version, cli) {
  const to = path.dirname(grokRelayIn(home));
  if (cli && await fs.promises.stat(cli).then((s) => s.isFile(), () => false)) await keepCopyAsync('entomatica', cli, to, version);
  return keepCopyAsync('entomatica-grok', from, to, version);
}

module.exports = {
  keepRelay, keepRelayAsync, keepWrapper, keepWrapperAsync, keepGrokRelay, keepGrokRelayAsync,
  relayIn, wrapperIn, grokRelayIn,
};
