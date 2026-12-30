'use strict';
// Opens the board's real page in a headless browser, through ../harness.html and its made-up tasks,
// for tests of what a person sees and clicks. Only the page runs: no command, agent or model.
//   npm run test:page
// Needs playwright-core and a Chromium or Chrome. PLAYWRIGHT_CORE names playwright-core's folder
// where Node does not find it. Without them these tests fail: they are run only where asked for.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const http = require('node:http');
const path = require('node:path');
const { after, test } = require('node:test');

const root = path.join(__dirname, '..', '..');
const TYPES = { '.html': 'text/html', '.css': 'text/css', '.js': 'text/javascript', '.svg': 'image/svg+xml' };

let browser, server, missing = '';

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

async function start() {
  if (browser || missing) return;
  let playwright;
  try { playwright = require(process.env.PLAYWRIGHT_CORE || 'playwright-core'); } catch { missing = 'playwright-core is not installed'; return; }
  for (const options of launchOptions()) {
    try { browser = await playwright.chromium.launch(options); break; } catch { /* the next one */ }
  }
  if (!browser) { missing = 'no Chromium or Chrome to open the page in'; return; }
  server = http.createServer((request, response) => {
    const file = path.join(root, decodeURIComponent(request.url.split('?')[0]));
    fs.readFile(file, (error, body) => {
      response.writeHead(error ? 404 : 200, { 'content-type': TYPES[path.extname(file)] || 'application/octet-stream' });
      response.end(body);
    });
  });
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
}

after(async () => {
  await browser?.close();
  server?.close();
});

/**
 * One test, in a page of its own. `query` is what the harness takes in its address, such as
 * 'layout=lanes&command=0.28.0'. `run(page, { sent, errors })` gets Playwright's page; `sent(type)` is
 * what the page asked its host for so far, of that type or all of it. An error thrown in the page
 * fails the test: `errors` holds them, and one that is expected is taken out of it.
 */
function pageTest(name, query, run, { width = 1200, height = 800 } = {}) {
  test(name, async () => {
    await start();
    if (missing) throw new Error(missing + '. Name playwright-core\'s folder in PLAYWRIGHT_CORE');
    const errors = [];
    const page = await browser.newPage({ viewport: { width, height } });
    try {
      page.setDefaultTimeout(10000);
      page.on('pageerror', (error) => errors.push(String(error.stack || error)));
      await page.goto('http://127.0.0.1:' + server.address().port + '/test/harness.html?' + query);
      // By a timer, not by frames: a busy computer may draw none for a while.
      // Ready is asked for before anything has come: the page is there once it has its state, and a board its look too.
      await page.waitForFunction(() => window.harnessSent?.some((m) => m.type === 'ready') && state.mode !== 'loading' && (state.mode !== 'board' || lookArrived) && document.body.innerText.trim(), null, { polling: 100 });
      const sent = (type) => page.evaluate((wanted) => window.harnessSent.filter((m) => !wanted || m.type === wanted), type || '');
      await run(page, { sent, errors });
      assert.deepEqual(errors, [], 'the page threw');
    } finally {
      await page.close();
    }
  });
}

module.exports = { pageTest };
