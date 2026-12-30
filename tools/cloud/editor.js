'use strict';
// Tries the sidebar in a real VSCodium, with no screen, on Linux: a cloud session or GitHub's machine.
//   cargo build --locked && xvfb-run -a node tools/cloud/editor.js [SCENE.js]
// It makes a project of its own with two queued tasks, opens the board in the editor and checks that both
// are on it. A picture is left in .scratch/editor/board.png. No task is started and no model is called.
// SCENE.js may export async ({ window, board, shot, project, cli }) => { ... }, run once the board is up:
// `window` is the editor's window and `board` the board's page, both as Playwright has them.
// Needs what tools/cloud/setup.sh installs.
const assert = require('node:assert/strict');
const { execFileSync } = require('node:child_process');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');

function isExecutableFile(file) {
  try {
    if (!fs.statSync(file).isFile()) return false;
    fs.accessSync(file, fs.constants.X_OK);
    return true;
  } catch {
    return false;
  }
}

function unwrapElectronBinary(candidate) {
  try {
    const real = fs.realpathSync(candidate);
    // Package-manager installs put a shell wrapper at <dir>/bin/codium and the Electron binary at <dir>/codium.
    if (path.basename(path.dirname(real)) === 'bin') {
      const electron = path.join(path.dirname(path.dirname(real)), path.basename(real));
      if (isExecutableFile(electron)) return electron;
    }
    return real;
  } catch {
    return candidate;
  }
}

function resolveCodium() {
  if (process.env.VSCODIUM) return process.env.VSCODIUM;
  const cloudBin = '/opt/vscodium/codium';
  if (fs.existsSync(cloudBin)) return cloudBin;
  for (const dir of String(process.env.PATH || '').split(path.delimiter).filter(Boolean)) {
    const candidate = path.join(dir, 'codium');
    if (isExecutableFile(candidate)) return unwrapElectronBinary(candidate);
  }
  return cloudBin;
}

const root = path.join(__dirname, '..', '..');
const command = process.env.ENTOMATICA_BIN || path.join(root, 'target', 'debug', 'entomatica');
const codium = resolveCodium();
const driver = process.env.PLAYWRIGHT_CORE || '/opt/entomatica-tools/node_modules/playwright-core';
const TASKS = ['Try the board in the cloud', 'A second queued task'];

async function until(what, look, seconds = 60) {
  const end = Date.now() + seconds * 1000;
  for (;;) {
    const found = await look().catch(() => null);
    if (found) return found;
    if (Date.now() > end) throw new Error(`Waited ${seconds} seconds for ${what}`);
    await new Promise((resolve) => setTimeout(resolve, 250));
  }
}

async function main() {
  for (const [what, file] of [['the command (cargo build --locked)', command], ['VSCodium (tools/cloud/setup.sh)', codium], ['playwright-core (tools/cloud/setup.sh)', driver]]) {
    if (!fs.existsSync(file)) throw new Error(`Missing ${what}: ${file}`);
  }
  const base = fs.mkdtempSync(path.join(os.tmpdir(), 'ento-editor-'));
  const [home, project, user, shots] = [path.join(base, 'home'), path.join(base, 'project'), path.join(base, 'user'), path.join(root, '.scratch', 'editor')];
  const [xdgConfig, xdgData, xdgCache] = [path.join(base, 'xdg-config'), path.join(base, 'xdg-data'), path.join(base, 'xdg-cache')];
  for (const dir of [home, project, path.join(user, 'User'), shots, xdgConfig, xdgData, xdgCache]) fs.mkdirSync(dir, { recursive: true });
  // A home of its own, and nothing of a board this may itself be run from.
  const env = Object.fromEntries(Object.entries(process.env).filter(([name]) => !name.startsWith('ENTOMATICA_')));
  Object.assign(env, {
    HOME: home,
    ENTOMATICA_HOME: path.join(home, '.entomatica'),
    XDG_CONFIG_HOME: xdgConfig,
    XDG_DATA_HOME: xdgData,
    XDG_CACHE_HOME: xdgCache,
  });
  delete env.ELECTRON_RUN_AS_NODE;
  const cli = (...args) => execFileSync(command, ['--project', project, ...args], { env, encoding: 'utf8' });
  execFileSync('git', ['init', '-q', project], { env });
  cli('init', '3');
  for (const title of TASKS) cli('add', '--provider', 'claude', '--prompt', 'Made up, and never started', title);
  fs.writeFileSync(path.join(user, 'User', 'settings.json'), JSON.stringify({
    'entomatica.path': command, 'workbench.startupEditor': 'none', 'security.workspace.trust.enabled': false,
    'telemetry.telemetryLevel': 'off', 'update.mode': 'none', 'extensions.autoUpdate': false, 'window.titleBarStyle': 'custom',
  }));

  const { _electron } = require(driver);
  const app = await _electron.launch({
    executablePath: codium, env, timeout: 60000,
    args: ['--no-sandbox', '--disable-gpu', '--disable-updates', '--skip-welcome', '--skip-release-notes', '--disable-workspace-trust',
      `--user-data-dir=${user}`, `--extensions-dir=${path.join(base, 'extensions')}`, `--extensionDevelopmentPath=${path.join(root, 'clients', 'vscode')}`, project],
  });
  let window;
  const shot = (name) => window.screenshot({ path: path.join(shots, `${name}.png`) });
  try {
    window = await app.firstWindow({ timeout: 60000 });
    await window.setViewportSize({ width: 1400, height: 900 }).catch(() => { /* the window keeps its size */ });
    await window.waitForSelector('.monaco-workbench', { timeout: 60000 });
    await until('the board’s command in the palette', async () => {
      await window.keyboard.press('Escape');
      await window.keyboard.press('F1');
      await window.waitForSelector('.quick-input-widget input', { timeout: 5000 });
      await window.keyboard.type('Entomatica: Open Board in Editor');
      const row = window.locator('.quick-input-list .monaco-list-row', { hasText: 'Open Board in Editor' }).first();
      await row.click({ timeout: 5000 });
      return true;
    });
    const board = await until('both tasks on the board', async () => {
      for (const frame of window.frames()) {
        const text = await frame.evaluate(() => document.body?.innerText || '').catch(() => '');
        if (TASKS.every((title) => text.includes(title))) return frame;
      }
      return null;
    });
    // A first run offers to set up dictation, in a box over the board.
    await board.getByRole('button', { name: /want dictation/ }).click({ timeout: 10000 }).catch(() => { /* it was not offered */ });
    await shot('board');
    const scene = process.argv[2];
    if (scene) await require(path.resolve(scene))({ window, board, shot, project, cli });
    assert.equal(JSON.parse(cli('list', '--json')).tasks.filter((t) => t.state !== 'queued').length, 0, 'a task was started');
    console.log(`The board opened in VSCodium with both tasks. Pictures: ${shots}`);
  } catch (error) {
    if (window) await shot('failed').catch(() => {});
    throw error;
  } finally {
    await app.close().catch(() => {});
    fs.rmSync(base, { recursive: true, force: true, maxRetries: 5, retryDelay: 200 });
  }
}

main().then(() => process.exit(0), (error) => { console.error(error); process.exit(1); });
