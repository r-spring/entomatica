#!/usr/bin/env node
'use strict';
// Installs repo-level pre-commit and pre-push hooks into <git-common-dir>/hooks
// without modifying global or local core.hooksPath (Node 18+, zero dependencies).

const { execFileSync } = require('node:child_process');
const fs = require('node:fs');
const path = require('node:path');

const MARKER = '# entomatica-privacy-hook';

function git(args) {
  return execFileSync('git', args, { encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'] }).trim();
}

function buildHook(mode) {
  return [
    '#!/bin/sh',
    MARKER,
    'set -eu',
    'repo_root="$(git rev-parse --show-toplevel 2>/dev/null || pwd)"',
    'script="$repo_root/tools/privacy-check.js"',
    'if [ ! -f "$script" ]; then',
    '  echo "privacy-check: missing $script" >&2',
    '  exit 1',
    'fi',
    'if ! command -v node >/dev/null 2>&1; then',
    '  echo "privacy-check: node not found on PATH" >&2',
    '  exit 1',
    'fi',
    `exec node "$script" ${mode}`,
    '',
  ].join('\n');
}

function main() {
  const args = process.argv.slice(2);
  const force = args.includes('--force');
  const unknown = args.filter((arg) => arg !== '--force');
  if (unknown.length > 0) {
    process.stderr.write('Usage: node tools/install-hooks.js [--force]\n');
    process.exit(2);
  }

  const commonDirRaw = git(['rev-parse', '--git-common-dir']);
  const commonDir = path.resolve(process.cwd(), commonDirRaw);
  const hooksDir = path.join(commonDir, 'hooks');
  const targets = [
    { name: 'pre-commit', mode: '--staged' },
    { name: 'pre-push', mode: '--pre-push' },
  ];

  // Check every target before writing so a conflict leaves hooks untouched.
  for (const target of targets) {
    const hookPath = path.join(hooksDir, target.name);
    if (fs.existsSync(hookPath) && !force) {
      const existing = fs.readFileSync(hookPath, 'utf8');
      if (!existing.includes(MARKER)) {
        process.stderr.write(
          `install-hooks: refusing to overwrite custom hook ${hookPath} (re-run with --force)\n`,
        );
        process.exit(1);
      }
    }
  }

  fs.mkdirSync(hooksDir, { recursive: true });
  for (const target of targets) {
    const hookPath = path.join(hooksDir, target.name);
    fs.writeFileSync(hookPath, buildHook(target.mode), { encoding: 'utf8', mode: 0o755 });
    try {
      fs.chmodSync(hookPath, 0o755);
    } catch {
      // Windows filesystems may ignore POSIX chmod bits.
    }
    console.log(`installed ${hookPath}`);
  }

  try {
    const hooksPath = git(['config', '--get', 'core.hooksPath']);
    if (hooksPath) {
      console.log(`note: core.hooksPath is unchanged (${hooksPath}); ensure it chains to ${hooksDir}`);
    }
  } catch {
    // No core.hooksPath configured; Git runs hooksDir directly.
  }
}

main();
