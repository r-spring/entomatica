#!/usr/bin/env node
'use strict';
// Installs the packaged entomatica.vsix into the available VS Code / VSCodium CLI.
// Checks VSCODE_CLI, then `code`, then `codium`, and forwards extra arguments (such as --profile).
// Entomatica's own code (GNU GPL version 3; see LICENSE).

const cp = require('node:child_process');
const fs = require('node:fs');
const path = require('node:path');

function isRunnable(file, win) {
  try {
    if (!fs.statSync(file).isFile()) return false;
    if (!win) fs.accessSync(file, fs.constants.X_OK);
    return true;
  } catch { return false; }
}

function findOnPath(name, env = process.env, platform = process.platform, check = isRunnable) {
  if (!name) return undefined;
  const win = platform === 'win32';
  const mod = win ? path.win32 : path.posix;
  const delim = win ? ';' : ':';
  const exts = win && !/\.(?:exe|cmd|bat|com)$/i.test(name) ? ['.cmd', '.exe', '.bat', ''] : [''];
  if (/[\\/]/.test(name)) {
    for (const ext of exts) {
      const cand = name + ext;
      if (check(cand, win)) return cand;
    }
    return undefined;
  }
  const dirs = String((env && (env.PATH || env.Path)) || '').split(delim).filter(Boolean);
  for (const dir of dirs) {
    for (const ext of exts) {
      const cand = mod.join(dir, name + ext);
      if (check(cand, win)) return cand;
    }
  }
  return undefined;
}

function resolveEditorCli(env = process.env, platform = process.platform, check = isRunnable) {
  const custom = env && typeof env.VSCODE_CLI === 'string' ? env.VSCODE_CLI.trim() : '';
  if (custom) {
    const found = findOnPath(custom, env, platform, check);
    return found ? { cli: found, source: 'VSCODE_CLI' } : { error: `VSCODE_CLI (${custom}) was not found or is not executable.` };
  }
  for (const candidate of ['code', 'codium']) {
    const found = findOnPath(candidate, env, platform, check);
    if (found) return { cli: found, source: candidate };
  }
  return { error: 'Neither `code` nor `codium` was found on PATH. Set VSCODE_CLI to your editor CLI path and try again.' };
}

function main(argv = process.argv.slice(2)) {
  const vsix = path.resolve(__dirname, '..', 'entomatica.vsix');
  if (!fs.existsSync(vsix)) {
    console.error(`Entomatica: ${vsix} not found. Run "npm run package" first.`);
    process.exit(1);
  }
  const resolved = resolveEditorCli(process.env, process.platform);
  if (resolved.error) {
    console.error(`Entomatica: ${resolved.error}`);
    process.exit(1);
  }
  const args = ['--install-extension', vsix, '--force', ...argv];
  const useShell = process.platform === 'win32' && /\.(?:cmd|bat)$/i.test(resolved.cli);
  const res = cp.spawnSync(resolved.cli, args, { stdio: 'inherit', shell: useShell });
  if (res.error) {
    console.error(`Entomatica: failed to run ${resolved.cli}: ${res.error.message}`);
    process.exit(1);
  }
  process.exit(typeof res.status === 'number' ? res.status : 1);
}

if (require.main === module) main();

module.exports = { findOnPath, resolveEditorCli };
