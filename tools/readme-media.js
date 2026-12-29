#!/usr/bin/env node
'use strict';
// Records the README's GIFs into docs/media from the board's real page, through
// clients/vscode/test/harness.html, with the made-up tasks below. No command, agent or model runs.
//   node tools/readme-media.js [board|layouts|themes ...]
// Needs Chrome, ffmpeg on PATH, and playwright-core (PLAYWRIGHT_CORE names its folder if it is not
// installed where Node finds it).
const { chromium } = require(process.env.PLAYWRIGHT_CORE || 'playwright-core');
const { execFileSync } = require('child_process');
const fs = require('fs'), http = require('http'), os = require('os'), path = require('path');
const root = path.join(__dirname, '..', 'clients', 'vscode'), out = path.join(__dirname, '..', 'docs', 'media');
const cargoToml = fs.readFileSync(path.join(__dirname, '..', 'Cargo.toml'), 'utf8');
const commandVersion = (/^name = "entomatica"\r?\nversion = "([^"]+)"/m.exec(cargoToml) || [])[1] || '0.31.2';
const TYPES = { '.html': 'text/html', '.css': 'text/css', '.js': 'text/javascript', '.svg': 'image/svg+xml' };

// Runs in the page: `tasks`, `task`, `board`, `prefs`, `look` and `post` are the harness's own.
function sample() {
  const held = { place: 'held', held: true, pid: 4100, isolated: true };
  tasks.splice(0, tasks.length,
    task(41, 'Add dark mode to settings', 'running', { ...held, provider: 'claude', model: 'opus', effort: 'high', attention: 'working', line: 'Editing src/theme.ts' }),
    task(42, 'Speed up the search index', 'running', { ...held, provider: 'codex', model: 'gpt-6.2-sol', effort: 'high', attention: 'working', line: 'Running the benchmarks' }),
    task(43, 'Pick a date format', 'running', { ...held, provider: 'claude', model: 'opus', attention: 'asked', line: 'Use the reader’s own locale? 1. Yes  2. No' }),
    task(44, 'Fix the login redirect', 'review', { provider: 'grok', exit_code: 0, isolated: true, checks: 'passed', has_checks: true, line: 'Fixed. All 48 tests pass.' }),
    task(45, 'Write the API guide', 'queued', { provider: 'antigravity', prompt: 'Write the API guide.' }),
    task(46, 'Tidy the release notes', 'queued', { provider: 'codex', prompt: 'Tidy the release notes.', needs: [44], ready: false }),
    task(47, 'Upgrade the test runner', 'done', { provider: 'claude', exit_code: 0, line: 'Upgraded.' }));
  tasks.forEach((t, i) => { t.updated = now - 90 - i * 140; });
  window.demoPost = () => {
    board.limit = 4; delete board.deliver;
    board.occupied = tasks.filter((t) => t.state === 'running').length;
    post({ type: 'board', trusted: true, board: JSON.parse(JSON.stringify(board)) });
  };
  window.demoSet = (id, change) => {
    const t = tasks.find((x) => x.id === id);
    Object.assign(t, change, { updated: Math.floor(Date.now() / 1000) });
    t.group = group(t.state, t.attention);
    demoPost();
  };
  post({ type: 'events', events: [] });
  post({ type: 'prefs', prefs: { ...prefs } });
  demoPost();
}

async function record(browser, base, name, height, query, play) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'entomatica-gif-')), frames = [];
  const page = await browser.newPage({ viewport: { width: 1200, height } });
  page.setDefaultTimeout(5000);
  page.on('pageerror', (e) => console.error(name + ': ' + e.message));
  await page.goto(base + '/test/harness.html?command=' + encodeURIComponent(commandVersion) + '&' + query);
  await page.waitForTimeout(700);
  await page.evaluate(sample);
  await page.waitForTimeout(400);
  // One still, held for `seconds` in the GIF.
  const shot = async (seconds, settle = 250) => {
    await page.waitForTimeout(settle);
    const file = path.join(dir, String(frames.length).padStart(3, '0') + '.png');
    await page.screenshot({ path: file });
    const safeFile = file.replace(/\\/g, '/').replace(/'/g, "'\\''");
    frames.push("file '" + safeFile + "'\nduration " + seconds);
  };
  await play(page, shot);
  frames.push(frames[frames.length - 1].split('\n')[0]);
  const list = path.join(dir, 'list.txt');
  fs.writeFileSync(list, frames.join('\n'));
  fs.mkdirSync(out, { recursive: true });
  const target = path.join(out, name + '.gif');
  execFileSync('ffmpeg', ['-v', 'error', '-y', '-f', 'concat', '-safe', '0', '-i', list, '-vf',
    'split[a][b];[a]palettegen=stats_mode=diff[p];[b][p]paletteuse=dither=none:diff_mode=rectangle', '-fps_mode', 'vfr', target]);
  await page.close();
  fs.rmSync(dir, { recursive: true });
  console.log(target + ' ' + Math.round(fs.statSync(target).size / 1024) + ' KB');
}

const setLook = (page, change) => page.evaluate((c) => { look = { ...look, ...c }; post({ type: 'look', look }); }, change);

const GIFS = {
  // A task from New task to Done.
  board: [620, 'layout=lanes', async (page, shot) => {
    const title = 'Add an export button';
    await shot(1.4);
    await page.locator('button').filter({ hasText: /^\W*Task$/ }).first().click();
    await shot(0.8);
    await page.locator('#task-prompt').pressSequentially(title.slice(0, 7));
    await shot(0.3, 60);
    await page.locator('#task-prompt').pressSequentially(title.slice(7, 14));
    await shot(0.3, 60);
    await page.locator('#task-prompt').pressSequentially(title.slice(14));
    await shot(0.7, 60);
    await page.locator('.ea-run select, .compose select, select').filter({ visible: true }).first().selectOption('claude');
    await shot(1.6);
    await page.keyboard.press('Escape');
    await page.mouse.move(600, 610);
    await page.evaluate(() => document.activeElement?.blur());
    await page.evaluate((t) => { tasks.push(task(48, t, 'queued', { provider: 'claude', model: 'opus', isolated: true, updated: now, prompt: t })); demoPost(); }, title);
    await shot(1.2);
    await page.evaluate(() => demoSet(48, { state: 'running', place: 'held', held: true, attention: 'working', line: 'Reading src/toolbar.ts' }));
    await shot(1.2);
    await page.evaluate(() => demoSet(48, { line: 'Running the tests' }));
    await shot(1.0);
    await page.evaluate(() => demoSet(48, { state: 'review', held: false, exit_code: 0, checks: 'passed', has_checks: true, line: 'Export button added. Tests pass.' }));
    await shot(1.8);
    await page.evaluate(() => demoSet(48, { state: 'done' }));
    await shot(1.8);
  }],
  layouts: [675, 'layout=control', async (page, shot) => {
    for (const layout of ['starter', 'operator', 'control', 'lanes', 'inbox', 'focus', 'table', 'orbit', 'tracks', 'rundown', 'rails', 'timesheet', 'edition', 'deck']) {
      await setLook(page, { layout });
      await shot(1.5, 600);
    }
  }],
  themes: [400, 'layout=lanes', async (page, shot) => {
    for (const palette of ['paper', 'spruce', 'graphite', 'harbour-dark', 'harbour-light', 'vivid', 'soft', 'colorblind', 'mono']) {
      await setLook(page, { palette });
      await shot(1.3, 500);
    }
  }],
};

function launchOptions() {
  const list = [];
  const seen = new Set();
  const addExec = (candidate) => {
    if (!candidate || seen.has(candidate)) return;
    seen.add(candidate);
    if (fs.existsSync(candidate)) list.push({ executablePath: candidate });
  };
  addExec(process.env.CHROME_PATH);
  list.push({}, { channel: 'chrome' });
  if (process.platform === 'linux') {
    for (const candidate of ['/usr/bin/chromium', '/usr/bin/chromium-browser', '/usr/bin/google-chrome', '/usr/bin/google-chrome-stable']) {
      addExec(candidate);
    }
  }
  return list;
}

const rootResolved = path.resolve(root);
const server = http.createServer((request, response) => {
  let reqPath;
  try {
    reqPath = decodeURIComponent((request.url || '/').split('?')[0]);
  } catch {
    response.writeHead(400);
    response.end('Bad Request');
    return;
  }
  const file = path.resolve(rootResolved, '.' + reqPath);
  if (file !== rootResolved && !file.startsWith(rootResolved + path.sep)) {
    response.writeHead(403);
    response.end('Forbidden');
    return;
  }
  fs.readFile(file, (error, body) => {
    response.writeHead(error ? 404 : 200, { 'content-type': TYPES[path.extname(file)] || 'application/octet-stream' });
    response.end(body);
  });
}).listen(0, '127.0.0.1', async () => {
  let browser;
  try {
    let lastError;
    for (const options of launchOptions()) {
      try {
        browser = await chromium.launch(options);
        break;
      } catch (err) {
        lastError = err;
      }
    }
    if (!browser) throw lastError || new Error('No Chromium or Chrome found to launch');
    const wanted = process.argv.length > 2 ? process.argv.slice(2) : Object.keys(GIFS);
    await Promise.all(wanted.map((name) => record(browser, 'http://127.0.0.1:' + server.address().port, name, ...GIFS[name])));
  } catch (error) {
    console.error(error);
    process.exitCode = 1;
  } finally {
    await browser?.close();
    server.close();
  }
});
