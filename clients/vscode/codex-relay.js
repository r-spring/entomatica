'use strict';
// The copy of `entomatica-codex` that Codex's setting names. chatgpt.cliExecutable is one setting for
// every VS Code profile, and a program it names that is not there stops Codex's panel in all of them.
// The program beside the command may go: a released sidebar carries its own in a folder named by its
// version, which VS Code removes after an update. So the setting names a copy in Entomatica's home,
// which each window with a board brings up to date.
//
// Entomatica's own code (GNU GPL version 3). That the relay's program lives in the app's own home
// folder is as in the original app (~/.entomatical/entomatical-codex, wrapper/build.ps1;
// r-spring/entomatical development/entomatica at 1a7e7f0, GNU GPL version 3).
const fs = require('fs');
const path = require('path');

const WINDOWS = process.platform === 'win32';
const NOTE = 'entomatica-codex.json'; // what the copy was made from: { version, size, time }
const ASIDE = /^entomatica-codex-\d+-in-use(\.exe)?$/;

const relayIn = (home) => path.join(home, WINDOWS ? 'entomatica-codex.exe' : 'entomatica-codex');

const numbers = (text) => (/^(\d+)\.(\d+)\.(\d+)/.exec(String(text || '')) || [0, 0, 0, 0]).slice(1).map(Number);
function older(version, than) {
  const [a, b] = [numbers(version), numbers(than)];
  for (let i = 0; i < 3; i += 1) if (a[i] !== b[i]) return a[i] < b[i];
  return false;
}

// Make the copy in `home` the program at `from`, which is of command `version`, and answer with its
// path. A copy from a newer command stays: another profile may run an older sidebar. A copy that
// runs is moved aside, which Windows allows, and goes once nothing runs it.
function keepRelay(from, home, version) {
  const file = relayIn(home);
  const note = path.join(home, NOTE);
  const source = fs.statSync(from);
  let kept;
  try {
    if (fs.statSync(file).isFile()) kept = JSON.parse(fs.readFileSync(note, 'utf8'));
  } catch {
    kept = undefined; // no copy, or not known what it was made from
  }
  if (kept && ((kept.size === source.size && kept.time === source.mtimeMs) || older(version, kept.version))) return file;
  fs.mkdirSync(home, { recursive: true, mode: 0o700 });
  const fresh = path.join(home, `entomatica-codex.${process.pid}.tmp`);
  try {
    fs.copyFileSync(from, fresh);
    if (!WINDOWS) fs.chmodSync(fresh, 0o755);
    try {
      fs.renameSync(fresh, file);
    } catch {
      const aside = path.join(home, `entomatica-codex-${Date.now()}-in-use${WINDOWS ? '.exe' : ''}`);
      fs.renameSync(file, aside);
      try {
        fs.renameSync(fresh, file);
      } catch (error) {
        // Never leave the setting naming nothing.
        fs.renameSync(aside, file);
        throw error;
      }
    }
  } finally {
    fs.rmSync(fresh, { force: true });
  }
  fs.writeFileSync(note, JSON.stringify({ version, size: source.size, time: source.mtimeMs }) + '\n', { encoding: 'utf8', mode: 0o600 });
  for (const name of fs.readdirSync(home)) {
    if (!ASIDE.test(name)) continue;
    try {
      fs.rmSync(path.join(home, name), { force: true });
    } catch {
      // still running: another start removes it
    }
  }
  return file;
}

module.exports = { keepRelay, relayIn };
