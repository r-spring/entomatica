'use strict';
// Copies of `entomatica-codex` and `entomatica-claude` (+ `entomatica`) kept under Entomatica's
// home so VS Code profile settings never point into a removed extension version folder.
//
// Entomatica's own code (GNU GPL version 3). Pattern adapted from r-spring/entomatical
// (~/.entomatical/entomatical-codex, wrapper/build.ps1; development/entomatica at 1a7e7f0, GPL-3.0).
const crypto = require('crypto');
const fs = require('fs');
const path = require('path');
const { parseVersion, atLeast, isFile, readJson, writeJsonAtomic } = require('./host-util');

const WINDOWS = process.platform === 'win32';
const EXE = WINDOWS ? '.exe' : '';
const relayIn = (home) => path.join(home, 'entomatica-codex' + EXE);
const wrapperIn = (home) => path.join(home, 'bin', 'entomatica-claude' + EXE);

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
      const aside = path.join(home, `${name}-${Date.now()}-in-use${EXE}`);
      fs.renameSync(file, aside);
      try { fs.renameSync(fresh, file); } catch (error) { fs.renameSync(aside, file); throw error; }
    }
  } finally {
    fs.rmSync(fresh, { force: true });
  }
  writeJsonAtomic(note, { version, size: source.size, time: source.mtimeMs }, 0, { mode: 0o600, dirMode: 0o700 });
  const stale = new RegExp(`^${name}-\\d+-in-use(\\.exe)?$`);
  for (const old of fs.readdirSync(home)) {
    if (stale.test(old)) try { fs.rmSync(path.join(home, old), { force: true }); } catch {}
  }
  return file;
}

const keepRelay = (from, home, version) => keepCopy('entomatica-codex', from, home, version);

// Keep both Claude panel binaries from `cli`'s folder (`entomatica` first so a new wrapper never meets an older one).
function keepWrapper(cli, home, version) {
  const [from, to] = [path.dirname(cli), path.dirname(wrapperIn(home))];
  keepCopy('entomatica', cli, to, version);
  return keepCopy('entomatica-claude', path.join(from, 'entomatica-claude' + EXE), to, version);
}

module.exports = { keepRelay, keepWrapper, relayIn, wrapperIn };
