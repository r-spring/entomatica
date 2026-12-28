#!/usr/bin/env node
'use strict';
// Makes the GitHub package of a release, in npm's form, from the programs it built:
//   node packages/npm/pack.js BINS OUT
// BINS holds win32-x64/ and linux-x64/, each with the four programs. OUT gets the .tgz of
// @r-spring/entomatica: GitHub takes only names that start with their owner. Run it on Linux, so that
// the programs keep their right to run.
const { execFileSync } = require('child_process');
const fs = require('fs');
const os = require('os');
const path = require('path');

const root = path.join(__dirname, '..', '..');
const rawArgs = process.argv.slice(2);
if (rawArgs.length !== 2 || !rawArgs[0] || !rawArgs[1]) {
  throw new Error('Use: node packages/npm/pack.js BINS OUT');
}
const [bins, out] = rawArgs.map((p) => path.resolve(p));
const cargoToml = fs.readFileSync(path.join(root, 'Cargo.toml'), 'utf8');
const versionMatch = /^name = "entomatica"\r?\nversion = "([^"]+)"/m.exec(cargoToml);
if (!versionMatch || !versionMatch[1]) {
  throw new Error('Could not read entomatica version from Cargo.toml');
}
const version = versionMatch[1];

const PROGRAMS = ['entomatica', 'entomatica-claude', 'entomatica-codex', 'entomatica-grok'];
const PLATFORMS = { 'win32-x64': '.exe', 'linux-x64': '' };

for (const [platform, ext] of Object.entries(PLATFORMS)) {
  for (const program of PROGRAMS) {
    const src = path.join(bins, platform, program + ext);
    if (!fs.existsSync(src)) {
      throw new Error(`Missing release binary: ${src}`);
    }
  }
}

const name = '@r-spring/entomatica';
fs.mkdirSync(out, { recursive: true });
const stage = fs.mkdtempSync(path.join(os.tmpdir(), 'entomatica-npm-pack-'));
try {
  for (const [platform, ext] of Object.entries(PLATFORMS)) {
    fs.mkdirSync(path.join(stage, 'bin', platform), { recursive: true });
    for (const program of PROGRAMS) {
      const to = path.join(stage, 'bin', platform, program + ext);
      fs.copyFileSync(path.join(bins, platform, program + ext), to);
      fs.chmodSync(to, 0o755);
    }
  }
  fs.copyFileSync(path.join(__dirname, 'README.md'), path.join(stage, 'README.md'));
  fs.copyFileSync(path.join(__dirname, 'entomatica.js'), path.join(stage, 'entomatica.js'));
  fs.chmodSync(path.join(stage, 'entomatica.js'), 0o755);
  fs.copyFileSync(path.join(root, 'LICENSE'), path.join(stage, 'LICENSE'));
  const about = {
    name,
    version,
    description: 'All your AI accounts in one workspace: Claude, Codex, Grok and Antigravity tasks on one board, from any terminal.',
    keywords: ['claude-code', 'codex', 'grok', 'antigravity', 'ai-agents', 'coding-agent', 'kanban', 'git-worktree', 'tui', 'cli'],
    homepage: 'https://entomati.ca',
    repository: { type: 'git', url: 'git+https://github.com/r-spring/entomatica.git' },
    bugs: 'https://github.com/r-spring/entomatica/issues',
    license: 'GPL-3.0-only',
    bin: { entomatica: 'entomatica.js' },
    os: ['win32', 'linux'],
    cpu: ['x64'],
    engines: { node: '>=18' },
    publishConfig: { registry: 'https://npm.pkg.github.com' },
  };
  fs.writeFileSync(path.join(stage, 'package.json'), JSON.stringify(about, null, 2) + '\n');
  if (process.platform === 'win32') {
    const npmCli = path.join(path.dirname(process.execPath), 'node_modules', 'npm', 'bin', 'npm-cli.js');
    if (!fs.existsSync(npmCli)) {
      throw new Error(`Could not locate npm-cli.js beside node (${npmCli})`);
    }
    execFileSync(process.execPath, [npmCli, 'pack', '--pack-destination', out], { cwd: stage, stdio: 'inherit' });
  } else {
    execFileSync('npm', ['pack', '--pack-destination', out], { cwd: stage, stdio: 'inherit' });
  }
} finally {
  fs.rmSync(stage, { recursive: true, force: true });
}
